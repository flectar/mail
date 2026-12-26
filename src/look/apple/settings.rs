//! What the user chose in System Settings, as the look draws with it on a
//! Mac: AppKit's colors, with the accent and the contrast that go with them,
//! and the way of the scroll bars.
//!
//! AppKit says when a color or the way of the scroll bars changes. What a
//! press beside a scroll bar's knob does changes without a word, so all of it
//! is read again as the app comes back to the front, which it does from
//! System Settings.

use crate::{AppWindow, AppleColors, ScrollBars, SystemColors};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceName, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplicationDidBecomeActiveNotification, NSColor, NSColorSpace,
    NSPreferredScrollerStyleDidChangeNotification, NSScroller, NSScrollerStyle,
    NSSystemColorsDidChangeNotification, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSNotificationName, NSString, NSUserDefaults,
};
use slint::{Color, ComponentHandle, Global};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

/// What the look takes from System Settings.
#[derive(Clone, PartialEq)]
struct Settings {
    light: AppleColors,
    dark: AppleColors,
    /// The scroll bars stay in view.
    bars_shown: bool,
    /// A press beside a bar's knob goes to the spot, not a page on.
    press_jumps: bool,
}

impl Settings {
    fn read() -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        // SAFETY: the names are constants of AppKit.
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        Some(Self {
            light: colors(light)?,
            dark: colors(dark)?,
            bars_shown: NSScroller::preferredScrollerStyle(main_thread) == NSScrollerStyle::Legacy,
            press_jumps: NSUserDefaults::standardUserDefaults()
                .boolForKey(&NSString::from_str("AppleScrollerPagingBehavior")),
        })
    }

    fn show<'a, W>(&self, window: &'a W)
    where
        SystemColors<'a>: Global<'a, W>,
        ScrollBars<'a>: Global<'a, W>,
    {
        let colors = SystemColors::get(window);
        colors.set_light(self.light.clone());
        colors.set_dark(self.dark.clone());
        let bars = ScrollBars::get(window);
        bars.set_always_shown(self.bars_shown);
        bars.set_press_jumps(self.press_jumps);
    }
}

/// AppKit's colors in the appearance of that name.
fn colors(appearance: &NSAppearanceName) -> Option<AppleColors> {
    let read = Cell::new(None);
    let block = RcBlock::new(|| read.set(current_colors()));
    NSAppearance::appearanceNamed(appearance)?.performAsCurrentDrawingAppearance(&block);
    drop(block);
    read.into_inner()
}

/// AppKit's colors in the appearance that is the current one.
fn current_colors() -> Option<AppleColors> {
    Some(AppleColors {
        content: srgb(NSColor::textBackgroundColor())?,
        label: srgb(NSColor::labelColor())?,
        secondary_label: srgb(NSColor::secondaryLabelColor())?,
        tertiary_label: srgb(NSColor::tertiaryLabelColor())?,
        link: srgb(NSColor::linkColor())?,
        accent: srgb(NSColor::controlAccentColor())?,
        selected_content: srgb(NSColor::selectedContentBackgroundColor())?,
        unemphasized_selection: srgb(NSColor::unemphasizedSelectedContentBackgroundColor())?,
        focus: srgb(NSColor::keyboardFocusIndicatorColor())?,
        separator: srgb(NSColor::separatorColor())?,
        fill: srgb(NSColor::systemFillColor())?,
        secondary_fill: srgb(NSColor::secondarySystemFillColor())?,
        tertiary_fill: srgb(NSColor::tertiarySystemFillColor())?,
        quaternary_fill: srgb(NSColor::quaternarySystemFillColor())?,
        red: srgb(NSColor::systemRedColor())?,
        gray: srgb(NSColor::systemGrayColor())?,
    })
}

fn srgb(color: Retained<NSColor>) -> Option<Color> {
    let color = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some(Color::from_argb_f32(
        color.alphaComponent() as f32,
        color.redComponent() as f32,
        color.greenComponent() as f32,
        color.blueComponent() as f32,
    ))
}

thread_local! {
    static APP: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
    /// What the windows show, which one that opens later gets too.
    static SHOWN: RefCell<Option<Settings>> = const { RefCell::new(None) };
}

/// Draw with what the user chose, now and as it changes.
pub(super) fn follow(app: &AppWindow) {
    APP.set(Some(app.as_weak()));
    refresh();
    let app_center = NSNotificationCenter::defaultCenter();
    let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: the names are constants of AppKit.
    unsafe {
        observe(&app_center, NSSystemColorsDidChangeNotification);
        observe(&app_center, NSPreferredScrollerStyleDidChangeNotification);
        observe(&app_center, NSApplicationDidBecomeActiveNotification);
        // Increase Contrast.
        observe(
            &workspace_center,
            NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
        );
    }
}

/// Read what the user chose again after each notification of that name.
fn observe(center: &NSNotificationCenter, name: &NSNotificationName) {
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        let _ = slint::invoke_from_event_loop(refresh);
    });
    // SAFETY: the block takes nothing with it and only asks the event loop,
    // which any thread may do.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    // It lasts as long as the app.
    std::mem::forget(observer);
}

/// Read what the user chose, and show it in every window if it changed.
fn refresh() {
    let app = APP.with_borrow(|app| app.as_ref().and_then(slint::Weak::upgrade));
    let (Some(app), Some(settings)) = (app, Settings::read()) else {
        return;
    };
    let first = SHOWN.with_borrow(Option::is_none);
    if SHOWN.with_borrow(|shown| shown.as_ref() == Some(&settings)) {
        return;
    }
    settings.show(&app);
    SHOWN.set(Some(settings));
    // The windows beside the main one follow it.
    if !first {
        app.invoke_appearance_changed();
    }
}

/// Draw `window` as the one in front, or as one behind it. A Mac takes the
/// accent out of a window that isn't in front, and leaves it to an app that
/// draws its own controls to do the same.
pub(crate) fn set_in_front<'a, W>(window: &'a W, in_front: bool)
where
    SystemColors<'a>: Global<'a, W>,
{
    SystemColors::get(window).set_in_front(in_front);
}

/// Draw `window`, which has globals of its own, as the main window is drawn.
pub(crate) fn copy<'a, W>(window: &'a W)
where
    SystemColors<'a>: Global<'a, W>,
    ScrollBars<'a>: Global<'a, W>,
{
    SHOWN.with_borrow(|shown| {
        if let Some(settings) = shown {
            settings.show(window);
        }
    });
}
