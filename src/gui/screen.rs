//! Shows pixels in a window without using the GPU.

use super::raster::Canvas;
use anyhow::{Context, Result, bail, ensure};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::NSView;
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
use objc2_io_surface::{
    IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceHeight,
    kIOSurfacePixelFormat, kIOSurfaceWidth,
};
use objc2_quartz_core::{CALayer, CATransaction};
use winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

const BYTES_PER_PIXEL: usize = 4;

/// The content of a window.
///
/// macOS shows these surfaces directly, so there are no further copies of the
/// picture. While one is on the screen, the next picture goes into the other.
pub struct Screen {
    /// Layer of the whole window, which macOS keeps at the right size.
    window_layer: Retained<CALayer>,
    layer: Retained<CALayer>,
    /// The surface drawn last comes last.
    surfaces: Vec<Surface>,
}

impl Screen {
    pub fn new(window: &Window) -> Result<Self> {
        MainThreadMarker::new().context("windows only work on the main thread")?;
        let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
            bail!("the window does not belong to macOS");
        };
        // SAFETY: winit hands out a valid view, and this is the main thread.
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        view.setWantsLayer(true);
        let window_layer = view.layer().context("the window has no layer")?;

        // The layer of the view belongs to AppKit, which may replace its content.
        let layer = CALayer::new();
        layer.setOpaque(true);
        window_layer.addSublayer(&layer);
        Ok(Self {
            window_layer,
            layer,
            surfaces: Vec::new(),
        })
    }

    /// Whether macOS has not yet taken over the last picture. Drawing now could
    /// show parts of two pictures for a moment.
    pub fn is_busy(&self) -> bool {
        self.surfaces.len() == 2 && self.surfaces[0].0.is_in_use()
    }

    /// Lets `paint` fill a canvas, which starts out black, and shows the result.
    pub fn draw(
        &mut self,
        width: usize,
        height: usize,
        paint: impl FnOnce(&mut Canvas<'_>),
    ) -> Result<()> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        self.surfaces
            .retain(|surface| surface.size() == (width, height));
        let mut surface = if self.surfaces.len() < 2 {
            Surface::new(width, height)?
        } else {
            self.surfaces.remove(0)
        };
        surface.fill(paint)?;
        self.show(Some(&surface));
        self.surfaces.push(surface);
        Ok(())
    }

    /// Releases the memory of the pictures.
    pub fn clear(&mut self) {
        self.show(None);
        self.surfaces.clear();
    }

    fn show(&self, surface: Option<&Surface>) {
        CATransaction::begin();
        // Changes would fade in otherwise.
        CATransaction::setDisableActions(true);
        self.layer.setFrame(self.window_layer.bounds());
        // SAFETY: layers accept surfaces as their content.
        unsafe {
            self.layer
                .setContents(surface.map(|surface| surface.0.as_ref()));
        }
        CATransaction::commit();
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.layer.removeFromSuperlayer();
    }
}

struct Surface(CFRetained<IOSurfaceRef>);

impl Surface {
    fn new(width: usize, height: usize) -> Result<Self> {
        let number = |value: usize| CFNumber::new_i64(value as i64);
        let format = u32::from_be_bytes(*b"BGRA") as usize;
        // SAFETY: IOSurface defines these constants on every supported macOS.
        let keys: [&CFString; 4] = unsafe {
            [
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfacePixelFormat,
            ]
        };
        let values = [
            number(width),
            number(height),
            number(BYTES_PER_PIXEL),
            number(format),
        ];
        let properties = CFDictionary::from_slices(&keys, &values.each_ref().map(|value| &**value));
        // SAFETY: the properties have the documented types.
        unsafe { IOSurfaceRef::new(properties.as_opaque()) }
            .map(Self)
            .context("there is no memory for the window")
    }

    fn size(&self) -> (usize, usize) {
        (self.0.width(), self.0.height())
    }

    fn fill(&mut self, paint: impl FnOnce(&mut Canvas<'_>)) -> Result<()> {
        let options = IOSurfaceLockOptions::empty();
        // SAFETY: the seed is optional.
        let status = unsafe { self.0.lock(options, std::ptr::null_mut()) };
        ensure!(status == 0, "the window could not be drawn: {status}");

        let (width, height) = self.size();
        let stride = self.0.bytes_per_row() / BYTES_PER_PIXEL;
        // SAFETY: the surface has this many bytes, aligned for pixels, and stays
        // in place while it is locked. Nothing else in the app accesses it.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(self.0.base_address().cast().as_ptr(), stride * height)
        };
        pixels.fill(Canvas::BLACK);
        paint(&mut Canvas {
            pixels,
            width,
            height,
            stride,
        });

        // SAFETY: the same options as for locking.
        unsafe { self.0.unlock(options, std::ptr::null_mut()) };
        Ok(())
    }
}
