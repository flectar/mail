//! The main window's sidebar on a Mac is AppKit's own. The app puts it under
//! what the look draws, and the look leaves the window clear there
//! (`SidebarMaterial`, ui/looks/apple/tokens.slint).
//!
//! A window's first frame is drawn before the app hears of the window, so the
//! look paints the sidebar in that one and shows AppKit's from the next one
//! on. It keeps painting it in a window whose frames can't let anything
//! through.
//!
//! Closing the window leaves the app running without one, and Slint makes
//! another when it comes back, which gets a sidebar of its own.

use crate::platform::system_sidebar::Sidebar;
use crate::{AppWindow, SidebarMaterial};
use objc2_app_kit::NSView;
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use std::cell::RefCell;
use std::mem::ManuallyDrop;

/// What the main window there is now got.
struct Placed {
    /// The address of the view the window draws in.
    view: usize,
    /// Its sidebar, unless the window can't show one.
    sidebar: Option<Sidebar>,
}

impl Placed {
    /// Whether this is what the window with `view` got. A new view can have
    /// the address of one that is gone, and then the sidebar isn't in it.
    fn is_for(&self, view: &NSView) -> bool {
        self.view == address(view)
            && self
                .sidebar
                .as_ref()
                .is_none_or(|sidebar| sidebar.is_in(view))
    }
}

thread_local! {
    /// Nothing of AppKit's is taken apart as the app ends.
    static PLACED: ManuallyDrop<RefCell<Option<Placed>>> =
        const { ManuallyDrop::new(RefCell::new(None)) };
}

/// Have AppKit's sidebar come and go with the look's, and be as wide.
pub(super) fn follow(app: &AppWindow) {
    let weak = app.as_weak();
    app.global::<SidebarMaterial>().on_shown_changed(move || {
        if let Some(app) = weak.upgrade() {
            show(&app);
        }
    });
    let weak = app.as_weak();
    app.global::<SidebarMaterial>()
        .on_full_width_changed(move || {
            if let Some(app) = weak.upgrade() {
                widen(&app);
            }
        });
}

/// The main window is about to show. Where that takes a new one, the look
/// paints the sidebar until the window has AppKit's.
pub(crate) fn before_show(app: &AppWindow) {
    if !app.window().has_winit_window() {
        app.global::<SidebarMaterial>().set_live(false);
        replace(None);
    }
}

/// The main window is about to draw a frame. A window that hasn't got its
/// sidebar yet gets it.
pub(crate) fn before_frame(app: &AppWindow) {
    let Some(view) = crate::window_chrome::view(app.window()) else {
        return;
    };
    let placed = PLACED.with(|placed| {
        placed
            .borrow()
            .as_ref()
            .is_some_and(|placed| placed.is_for(&view))
    });
    if !placed {
        place(app, &view);
    }
}

fn place(app: &AppWindow, view: &NSView) {
    let look = app.global::<SidebarMaterial>();
    // Without their alpha the window's frames would cover the sidebar, and
    // the look's clear ground would show as black.
    let sidebar = app
        .window()
        .presentation_may_use_transparency()
        .then(|| Sidebar::new(view, f64::from(look.get_full_width())))
        .flatten();
    look.set_margin(sidebar.as_ref().map_or(0.0, Sidebar::margin) as f32);
    look.set_live(sidebar.is_some());
    replace(Some(Placed {
        view: address(view),
        sidebar,
    }));
    show(app);
}

/// Take the sidebar out of the window it was in, and keep `placed`.
fn replace(placed: Option<Placed>) {
    let before = PLACED.with(|kept| kept.replace(placed));
    if let Some(sidebar) = before.and_then(|placed| placed.sidebar) {
        sidebar.remove();
    }
}

/// AppKit's sidebar is there while the look shows one. The look draws the
/// content over it as it folds away.
fn show(app: &AppWindow) {
    let shown = app.global::<SidebarMaterial>().get_shown();
    PLACED.with(|placed| {
        if let Some(Placed {
            sidebar: Some(sidebar),
            ..
        }) = &*placed.borrow()
        {
            sidebar.set_hidden(!shown);
        }
    });
}

/// The interface turns around, and AppKit's sidebar goes to its other side.
pub(super) fn turn() {
    PLACED.with(|placed| {
        if let Some(Placed {
            sidebar: Some(sidebar),
            ..
        }) = &*placed.borrow()
        {
            sidebar.turn();
        }
    });
}

/// AppKit's sidebar is as wide as the look's is when it's open, also while
/// that one folds away.
fn widen(app: &AppWindow) {
    let width = app.global::<SidebarMaterial>().get_full_width();
    PLACED.with(|placed| {
        if let Some(Placed {
            sidebar: Some(sidebar),
            ..
        }) = &*placed.borrow()
        {
            sidebar.set_width(f64::from(width));
        }
    });
}

fn address(view: &NSView) -> usize {
    std::ptr::from_ref(view).addr()
}
