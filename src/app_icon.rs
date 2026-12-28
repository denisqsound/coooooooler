//! Icons of apps and programs, as Finder shows them.

use objc2::{AnyThread, rc::Retained};
use objc2_app_kit::{
    NSBitmapImageRep, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage, NSWorkspace,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::path::Path;

pub fn of_file(path: &Path) -> Retained<NSImage> {
    NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path.to_string_lossy()))
}

/// Renders an icon as premultiplied RGBA with `size` times `size` pixels.
pub fn pixels(path: &Path, size: usize) -> Option<Vec<u8>> {
    // SAFETY: without planes AppKit allocates the memory itself.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            size as isize,
            size as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            (size * 4) as isize,
            32,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;

    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    of_file(path).drawInRect(NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(size as f64, size as f64),
    ));
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();

    let data = bitmap.bitmapData();
    if data.is_null() {
        return None;
    }
    // SAFETY: the bitmap was created with exactly this many bytes and is alive.
    Some(unsafe { std::slice::from_raw_parts(data, size * size * 4) }.to_vec())
}
