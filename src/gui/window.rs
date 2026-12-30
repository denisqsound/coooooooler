//! Connects egui with a macOS window, without using the GPU.

use super::{raster::Painter, screen::Screen};
use anyhow::Result;
use egui::{
    FullOutput, Ui, ViewportBuilder, ViewportCommand, ViewportEvent, ViewportId, ViewportInfo,
};
use egui_winit::accesskit_winit;
use std::time::{Duration, Instant};
use winit::{
    application::ApplicationHandler,
    event::{StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

/// Limits animations to 60 frames per second. More would only cost power.
const MIN_FRAME_SPACING: Duration = Duration::from_micros(16_600);
/// How soon to try again if the display was not ready for the next frame.
const BUSY_DELAY: Duration = Duration::from_millis(2);
/// The display never becomes ready while macOS does not show the window.
const MAX_BUSY: Duration = Duration::from_millis(50);
/// The texture with all glyphs is this wide and grows downwards as needed.
const MAX_TEXTURE_SIDE: usize = 2048;

/// What the window shows.
pub trait App {
    /// Runs before every frame, and also on request while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context);
    fn ui(&mut self, ui: &mut Ui);
    /// Runs once before the app ends, however it ends.
    fn on_exit(&mut self);
}

/// Opens the window and returns when the app should end. The window can also start
/// hidden, with only the logic of the app running.
pub fn run<A: App>(
    window: ViewportBuilder,
    create: impl FnOnce(&egui::Context) -> A,
) -> Result<()> {
    let event_loop = EventLoop::with_user_event().build()?;
    let mut runner = Runner {
        proxy: event_loop.create_proxy(),
        builder: window,
        create: Some(create),
        open: None,
        result: Ok(()),
    };
    event_loop.run_app(&mut runner)?;
    runner.result
}

enum UserEvent {
    Repaint { at: Instant, pass: u64 },
    Accessibility(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for UserEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::Accessibility(event)
    }
}

struct Runner<A: App, F> {
    proxy: EventLoopProxy<UserEvent>,
    builder: ViewportBuilder,
    create: Option<F>,
    open: Option<OpenWindow<A>>,
    result: Result<()>,
}

impl<A: App, F: FnOnce(&egui::Context) -> A> Runner<A, F> {
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let Some(create) = self.create.take() else {
            return Ok(());
        };
        let ctx = egui::Context::default();
        ctx.options_mut(|options| {
            // Lets widgets ask for a second layout pass before anything is shown.
            options.max_passes = const { std::num::NonZeroUsize::new(2).unwrap() };
        });
        let proxy = self.proxy.clone();
        ctx.set_request_repaint_callback(move |info| {
            let _ = proxy.send_event(UserEvent::Repaint {
                at: Instant::now() + info.delay,
                pass: info.current_cumulative_pass_nr,
            });
        });

        // Stays hidden until there is something to see.
        let builder = self.builder.clone().with_visible(false);
        let window = egui_winit::create_window(&ctx, event_loop, &builder)?;
        let mut input = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            event_loop,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(MAX_TEXTURE_SIDE),
        );
        input.init_accesskit(event_loop, &window, self.proxy.clone());
        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &ctx, &window, true);

        let screen = Screen::new(&window)?;
        let app = create(&ctx);
        self.open = Some(OpenWindow {
            app,
            ctx,
            window,
            input,
            info,
            screen,
            painter: Painter::default(),
            started: Instant::now(),
            shown: self.builder.visible.unwrap_or(true),
            was_shown: false,
            closing: false,
            last_frame: None,
            next_frame: Some(Instant::now()),
        });
        Ok(())
    }

    fn close(&mut self) {
        if let Some(mut open) = self.open.take() {
            open.app.on_exit();
        }
    }

    /// Runs `action` and ends the app if it fails or if the window was closed.
    fn with_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        action: impl FnOnce(&mut OpenWindow<A>) -> Result<()>,
    ) {
        let Some(open) = &mut self.open else { return };
        self.result = action(open);
        if self.result.is_err() || open.closing {
            self.close();
            event_loop.exit();
        }
    }
}

impl<A: App, F: FnOnce(&egui::Context) -> A> ApplicationHandler<UserEvent> for Runner<A, F> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.result = self.open(event_loop);
        if self.result.is_err() {
            event_loop.exit();
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, _cause: StartCause) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.with_window(event_loop, |open| {
            open.on_user_event(event);
            Ok(())
        });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.with_window(event_loop, |open| match event {
            WindowEvent::RedrawRequested => open.frame(),
            event => {
                open.on_window_event(&event);
                Ok(())
            }
        });
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.with_window(event_loop, OpenWindow::run_due_frame);
        let next_frame = self.open.as_ref().and_then(|open| open.next_frame);
        event_loop.set_control_flow(next_frame.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    /// Also called when macOS ends the app, for example with ⌘Q or at logout. The
    /// process is gone right after that.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.close();
    }
}

struct OpenWindow<A> {
    app: A,
    ctx: egui::Context,
    window: Window,
    input: egui_winit::State,
    info: ViewportInfo,
    screen: Screen,
    painter: Painter,
    started: Instant,
    /// Whether the app wants the window to be on the screen.
    shown: bool,
    /// Whether the window has been on the screen since the app started.
    was_shown: bool,
    closing: bool,
    last_frame: Option<Instant>,
    next_frame: Option<Instant>,
}

impl<A: App> OpenWindow<A> {
    fn request_frame(&mut self, at: Instant) {
        let at = self
            .last_frame
            .map_or(at, |last| at.max(last + MIN_FRAME_SPACING));
        self.next_frame = Some(self.next_frame.map_or(at, |next| next.min(at)));
    }

    fn run_due_frame(&mut self) -> Result<()> {
        if self.next_frame.is_some_and(|next| next <= Instant::now()) {
            self.frame()?;
        }
        Ok(())
    }

    fn on_user_event(&mut self, event: UserEvent) {
        match event {
            UserEvent::Repaint { at, pass } => {
                // An older request was already answered by a later frame.
                let current = self.ctx.cumulative_pass_nr();
                if current == pass || current == pass + 1 {
                    self.request_frame(at);
                }
            }
            UserEvent::Accessibility(event) => match event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => {
                    self.ctx.enable_accesskit();
                    self.request_frame(Instant::now());
                }
                accesskit_winit::WindowEvent::ActionRequested(request) => {
                    self.input.on_accesskit_action_request(request);
                    self.request_frame(Instant::now());
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                    self.ctx.disable_accesskit();
                }
            },
        }
    }

    fn on_window_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.info.events.push(ViewportEvent::Close);
                self.request_frame(Instant::now());
            }
            WindowEvent::Occluded(occluded) => self.info.occluded = Some(*occluded),
            _ => {}
        }
        if self.input.on_window_event(&self.window, event).repaint {
            self.request_frame(Instant::now());
        }
    }

    fn frame(&mut self) -> Result<()> {
        let now = Instant::now();
        let visible = self.shown && self.info.visible() != Some(false);
        let waiting = self.last_frame.is_some_and(|last| now < last + MAX_BUSY);
        if visible && waiting && self.screen.is_busy() {
            self.next_frame = Some(now + BUSY_DELAY);
            return Ok(());
        }
        self.next_frame = None;
        self.last_frame = Some(now);

        let (mut commands, close_requested) = self.run_app(visible)?;
        if close_requested && !commands.contains(&ViewportCommand::CancelClose) {
            self.closing = true;
            return Ok(());
        }

        let shown = commands.iter().rev().find_map(|command| match command {
            ViewportCommand::Visible(visible) => Some(*visible),
            _ => None,
        });
        if shown == Some(true) && !self.shown {
            // Drawn before the window appears, so that it never appears empty.
            self.info.occluded = None;
            self.info.minimized = None;
            commands.extend(self.run_app(true)?.0);
        }
        self.shown = shown.unwrap_or(self.shown);
        // A minimized window and one of a hidden app are not visible either, but
        // only the user or an explicit command may bring them back.
        if shown == Some(true) || (self.shown && !self.was_shown) {
            self.window.set_visible(true);
            self.was_shown = true;
        } else if shown == Some(false) {
            self.window.set_visible(false);
            self.screen.clear();
            return_unused_memory();
        }

        commands.retain(|command| !matches!(command, ViewportCommand::Visible(_)));
        egui_winit::process_viewport_commands(
            &self.ctx,
            &mut self.info,
            commands,
            &self.window,
            &mut Vec::new(),
        );
        if !self.info.events.is_empty() {
            // The app asked to close the window. It hears about it in the next frame.
            self.request_frame(Instant::now());
        }
        Ok(())
    }

    /// Runs the app once and draws the result if the window is `visible`. Returns
    /// what the app wants from the window, and whether it was told to close.
    fn run_app(&mut self, visible: bool) -> Result<(Vec<ViewportCommand>, bool)> {
        egui_winit::update_viewport_info(&mut self.info, &self.ctx, &self.window, false);
        let mut input = self.input.take_egui_input(&self.window);
        input.time = Some(self.started.elapsed().as_secs_f64());
        let close_requested = self.info.close_requested();
        // Takes the events along, so that the app sees them only once.
        input.viewports.insert(ViewportId::ROOT, self.info.take());

        let app = &mut self.app;
        let output = self.ctx.run_ui(input, |ui| {
            app.logic(ui.ctx());
            if visible {
                app.ui(ui);
            }
        });
        let FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            mut viewport_output,
        } = output;

        self.input
            .handle_platform_output(&self.window, platform_output);
        self.painter.update_textures(&textures_delta);
        if visible {
            let primitives = self.ctx.tessellate(shapes, pixels_per_point);
            let size = self.window.inner_size();
            self.screen
                .draw(size.width as usize, size.height as usize, |canvas| {
                    self.painter.paint(canvas, pixels_per_point, &primitives);
                })?;
        }
        self.painter.free_textures(&textures_delta);

        let commands = viewport_output
            .remove(&ViewportId::ROOT)
            .map_or_else(Vec::new, |output| output.commands);
        Ok((commands, close_requested))
    }
}

/// Closing the window frees many small blocks. By default macOS keeps their pages
/// reserved for the app.
fn return_unused_memory() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
    }
    // SAFETY: no zone stands for all zones, and a goal of zero for as much as possible.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}
