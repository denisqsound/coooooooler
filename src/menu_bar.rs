//! The menu bar icon with the speed and temperature of every fan.

use crate::{
    app_settings::ModeKind,
    engine::{Engine, FanStatus, Snapshot},
    policy,
};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSColor, NSControlSize, NSControlStateValueMixed,
    NSControlStateValueOff, NSControlStateValueOn, NSFont, NSFontWeightRegular,
    NSFontWeightSemibold, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSProgressIndicator,
    NSStatusBar, NSStatusItem, NSTextAlignment, NSTextField, NSVariableStatusItemLength, NSView,
};
use objc2_foundation::{
    NSActivityOptions, NSAppleEventManager, NSPoint, NSProcessInfo, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicBool, Ordering},
};

const APP_NAME: &str = "coooooooler";
const ROW_WIDTH: f64 = 280.0;
const ROW_HEIGHT: f64 = 44.0;
const ROW_INSET: f64 = 14.0;

/// Requests from outside the window that the window has to carry out.
#[derive(Default)]
pub struct WindowRequests {
    show: AtomicBool,
    quit: AtomicBool,
}

impl WindowRequests {
    pub fn request_show(&self) {
        self.show.store(true, Ordering::Relaxed);
    }

    pub fn request_quit(&self) {
        self.quit.store(true, Ordering::Relaxed);
    }

    pub fn take_show(&self) -> bool {
        self.show.swap(false, Ordering::Relaxed)
    }

    pub fn take_quit(&self) -> bool {
        self.quit.swap(false, Ordering::Relaxed)
    }
}

struct FanRow {
    view: Retained<NSView>,
    temperature: Retained<NSTextField>,
    speed: Retained<NSTextField>,
    load: Retained<NSProgressIndicator>,
}

impl FanRow {
    fn new(label: &str, mtm: MainThreadMarker) -> Self {
        let frame = |x: f64, y: f64, width: f64, height: f64| {
            NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
        };
        let view =
            NSView::initWithFrame(NSView::alloc(mtm), frame(0.0, 0.0, ROW_WIDTH, ROW_HEIGHT));
        let text = |rect: NSRect, semibold: bool, alignment: NSTextAlignment| {
            let field = NSTextField::labelWithString(&NSString::new(), mtm);
            // SAFETY: AppKit defines these constants on every supported macOS.
            let weight = unsafe {
                if semibold {
                    NSFontWeightSemibold
                } else {
                    NSFontWeightRegular
                }
            };
            field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
                13.0, weight,
            )));
            field.setAlignment(alignment);
            field.setFrame(rect);
            view.addSubview(&field);
            field
        };

        let name = text(
            frame(ROW_INSET, 21.0, 120.0, 17.0),
            true,
            NSTextAlignment::Left,
        );
        name.setStringValue(&NSString::from_str(label));
        let temperature = text(
            frame(140.0, 21.0, 40.0, 17.0),
            false,
            NSTextAlignment::Right,
        );
        temperature.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let speed = text(
            frame(180.0, 21.0, ROW_WIDTH - ROW_INSET - 180.0, 17.0),
            false,
            NSTextAlignment::Right,
        );

        let load = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            frame(ROW_INSET, 7.0, ROW_WIDTH - 2.0 * ROW_INSET, 8.0),
        );
        load.setIndeterminate(false);
        load.setControlSize(NSControlSize::Small);
        load.setMinValue(0.0);
        load.setMaxValue(1.0);
        view.addSubview(&load);

        Self {
            view,
            temperature,
            speed,
            load,
        }
    }

    fn update(&self, fan: &FanStatus) {
        let temperature = fan
            .temp_c
            .map_or_else(String::new, |temp_c| format!("{temp_c:.0}°"));
        self.temperature
            .setStringValue(&NSString::from_str(&temperature));
        self.speed.setStringValue(&NSString::from_str(&format!(
            "{:.0} rpm",
            fan.info.actual_rpm
        )));
        self.load
            .setDoubleValue(policy::load_of(&fan.info, fan.info.actual_rpm));
    }
}

struct Ivars {
    engine: Engine,
    requests: &'static WindowRequests,
    wake_window: Box<dyn Fn()>,
    rows: RefCell<Vec<FanRow>>,
    timer: RefCell<Option<Retained<NSTimer>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `Controller` does not
    // implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSMenuDelegate for Controller {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            self.rebuild(menu);
        }

        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, _menu: &NSMenu) {
            self.ivars().engine.refresh();
            self.start_timer();
        }

        #[unsafe(method(menuDidClose:))]
        fn menu_did_close(&self, _menu: &NSMenu) {
            if let Some(timer) = self.ivars().timer.take() {
                timer.invalidate();
            }
        }
    }

    impl Controller {
        #[unsafe(method(updateOpenMenu:))]
        fn update_open_menu(&self, _timer: &NSTimer) {
            self.update_rows(&self.ivars().engine.snapshot());
            self.ivars().engine.refresh();
        }

        #[unsafe(method(selectMode:))]
        fn select_mode(&self, item: &NSMenuItem) {
            if let Some(kind) = ModeKind::ALL.get(item.tag() as usize) {
                self.ivars()
                    .engine
                    .edit_settings(|settings| settings.select_mode_for_all(*kind));
            }
        }

        #[unsafe(method(openWindow:))]
        fn open_window(&self, _sender: Option<&AnyObject>) {
            self.show_window();
        }

        #[unsafe(method(reopen:withReplyEvent:))]
        fn reopen(&self, _event: &AnyObject, _reply: &AnyObject) {
            self.show_window();
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl Controller {
    fn new(ivars: Ivars, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ivars);
        // SAFETY: plain NSObject initialization.
        unsafe { msg_send![super(this), init] }
    }

    fn show_window(&self) {
        self.ivars().requests.request_show();
        (self.ivars().wake_window)();
    }

    fn start_timer(&self) {
        // SAFETY: the selector exists on `self` and takes the timer. The timer
        // is invalidated when the menu closes, which releases `self`.
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                1.0,
                self,
                sel!(updateOpenMenu:),
                None,
                true,
            )
        };
        // An open menu runs its own run loop mode, where default timers pause.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        if let Some(previous) = self.ivars().timer.replace(Some(timer)) {
            previous.invalidate();
        }
    }

    fn update_rows(&self, snapshot: &Snapshot) {
        for (row, fan) in self.ivars().rows.borrow().iter().zip(&snapshot.fans) {
            row.update(fan);
        }
    }

    fn rebuild(&self, menu: &NSMenu) {
        let mtm = self.mtm();
        let snapshot = self.ivars().engine.snapshot();
        menu.removeAllItems();

        let rows: Vec<_> = snapshot
            .fans
            .iter()
            .zip(&snapshot.settings.fans)
            .map(|(_, settings)| FanRow::new(&settings.label, mtm))
            .collect();
        for row in &rows {
            let item = NSMenuItem::new(mtm);
            item.setView(Some(&row.view));
            // Only shows values, so the keyboard should skip it.
            item.setEnabled(false);
            menu.addItem(&item);
        }
        if rows.is_empty() {
            menu.addItem(&self.item("No fan data yet", None, ""));
        }
        self.ivars().rows.replace(rows);
        self.update_rows(&snapshot);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        if snapshot.access.can_control() {
            let fans = &snapshot.settings.fans;
            for (tag, kind) in ModeKind::ALL.into_iter().enumerate() {
                let active = fans.iter().filter(|fan| fan.mode.kind() == kind).count();
                let item = self.item(kind.label(), Some(sel!(selectMode:)), "");
                item.setTag(tag as isize);
                item.setState(match active {
                    0 => NSControlStateValueOff,
                    count if count == fans.len() => NSControlStateValueOn,
                    _ => NSControlStateValueMixed,
                });
                menu.addItem(&item);
            }
        } else {
            menu.addItem(&self.item("macOS controls the fans", None, ""));
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        menu.addItem(&self.item(&format!("Open {APP_NAME}"), Some(sel!(openWindow:)), ""));
        menu.addItem(&self.item(&format!("Quit {APP_NAME}"), Some(sel!(quit:)), "q"));
    }

    /// Creates a menu item. Without an action it only shows text.
    fn item(&self, title: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
        // SAFETY: every action passed here is implemented by `self`, which
        // outlives the menu.
        unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(self.mtm()),
                &NSString::from_str(title),
                action,
                &NSString::from_str(key),
            );
            item.setTarget(Some(self));
            item.setEnabled(action.is_some());
            item
        }
    }
}

/// Keeps the menu bar icon alive.
pub struct MenuBar {
    status_item: Retained<NSStatusItem>,
    // The menu and Apple event manager only hold weak references to it.
    _controller: Retained<Controller>,
    _activity: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl MenuBar {
    /// Adds the icon. `wake_window` has to make the window look at `requests`,
    /// even while it is hidden. Returns `None` outside of the main thread.
    pub fn new(
        engine: Engine,
        requests: &'static WindowRequests,
        wake_window: impl Fn() + 'static,
    ) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let controller = Controller::new(
            Ivars {
                engine,
                requests,
                wake_window: Box::new(wake_window),
                rows: RefCell::default(),
                timer: RefCell::default(),
            },
            mtm,
        );

        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));

        let status_item =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = status_item.button(mtm) {
            let description = NSString::from_str("Fan speeds and temperatures");
            match NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("fanblades.fill"),
                Some(&description),
            ) {
                Some(image) => {
                    image.setTemplate(true);
                    button.setImage(Some(&image));
                }
                None => button.setTitle(&NSString::from_str("Fans")),
            }
            button.setToolTip(Some(&description));
        }
        status_item.setMenu(Some(&menu));

        // Opening the app again from Finder or Spotlight does not start a second
        // process, it sends this event to the running one.
        // SAFETY: `reopen:withReplyEvent:` has the signature AppKit expects.
        unsafe {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            let _: () = msg_send![
                &manager,
                setEventHandler: &*controller,
                andSelector: sel!(reopen:withReplyEvent:),
                forEventClass: u32::from_be_bytes(*b"aevt"),
                andEventID: u32::from_be_bytes(*b"rapp"),
            ];
        }

        // Without a visible window macOS would put the app to sleep and the fans
        // would stop following the temperature.
        let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
            &NSString::from_str("Steering the fans"),
        );

        Some(Self {
            status_item,
            _controller: controller,
            _activity: activity,
        })
    }
}

impl Drop for MenuBar {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.status_item);
    }
}

/// Shows the Dock icon only while the window is open, as menu bar apps do.
pub fn set_dock_icon_visible(visible: bool) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    NSApplication::sharedApplication(mtm).setActivationPolicy(if visible {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    });
}
