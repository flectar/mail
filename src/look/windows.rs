//! The Windows-style look on Windows itself: the main window's ground is the
//! material Windows draws behind it, Mica, or Mica Alt under a tab strip.
//!
//! The look names the material and draws its ground clear while the window
//! shows it (`WindowMaterial`, ui/looks/windows/tokens.slint). That takes two
//! things. Windows draws the material, which Windows 11 from its 2022 update
//! on does outside a contrast theme, and the window presents its frames with
//! their alpha, which it does if its ground was clear as it was made. So the
//! ground is clear for a window about to be made wherever Windows will draw
//! the material, and the window there is then says whether both hold. Where
//! either fails the look keeps the colors it has everywhere else, on a
//! window presented as in any other build. Windows isn't asked for a
//! material behind a window that can't show it, or the frame Windows draws
//! around that window would be the only part to stand on one.
//!
//! Windows draws the material light or dark by the window's dark mode, which
//! winit keeps the system's. The app's theme can be the other one, so a
//! window that shows the material gets the app's.
//!
//! In a contrast theme Windows draws one dark color in the material's place,
//! under an interface that may be light, so the look keeps its own ground.
//!
//! Hiding the main window to the tray destroys it, so each window Slint
//! makes for it is asked again.

use crate::platform::system_material::{self, Material};
use crate::{AppWindow, WindowMaterial};
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use std::cell::{Cell, RefCell};
use windows_sys::Win32::Foundation::HWND;

struct State {
    app: RefCell<Option<slint::Weak<AppWindow>>>,
    /// The material the look names.
    material: Cell<Material>,
    /// The app's theme is a dark one.
    dark: Cell<bool>,
    /// Windows showed a contrast theme when the main window was last asked.
    contrast: Cell<bool>,
    /// The main window there is now presents its frames without their alpha,
    /// so it can't show a material.
    opaque: Cell<bool>,
    /// Windows draws the material behind the main window there is now.
    drawn: Cell<bool>,
}

thread_local! {
    static STATE: State = const { State {
        app: RefCell::new(None),
        material: Cell::new(Material::Mica),
        dark: Cell::new(false),
        contrast: Cell::new(false),
        opaque: Cell::new(false),
        drawn: Cell::new(false),
    } };
}

/// Follow the material the look names. Startup calls it before the main
/// window is made.
pub(crate) fn follow(app: &AppWindow) {
    read(&app.global::<WindowMaterial>());
    STATE.with(|state| *state.app.borrow_mut() = Some(app.as_weak()));
    window_expected();
    let weak = app.as_weak();
    app.global::<WindowMaterial>().on_material_changed(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        read(&app.global::<WindowMaterial>());
        // A window made later is asked as it is created.
        if let Some(window) = crate::window_chrome::main_window() {
            request(window);
            show(&app);
        }
    });
}

/// A main window is about to be made. Where Windows will draw the material
/// its ground is clear from its first frame on, which also has the window
/// present its frames with their alpha.
pub(crate) fn window_expected() {
    if let Some(app) = app() {
        let expected = system_material::available() && !system_material::contrast_theme();
        app.global::<WindowMaterial>().set_live(expected);
    }
}

/// winit has created the main window, with no material of its own choosing
/// behind it. Windows is asked for the look's now, before the window's
/// first frame.
pub(crate) fn window_created(window: HWND) {
    // Nothing was asked for this window yet, and how it presents is known
    // once it is made.
    STATE.with(|state| {
        state.opaque.set(false);
        state.drawn.set(false);
    });
    request(window);
    show_later();
}

/// winit has handled a change of Windows' settings. A contrast theme may
/// have come or gone with it, and winit gave the window the system's dark
/// mode again.
pub(crate) fn settings_changed(window: HWND) {
    let contrast = system_material::contrast_theme();
    if STATE.with(|state| state.contrast.get()) != contrast {
        request(window);
        show_later();
    } else if STATE.with(|state| state.drawn.get()) {
        system_material::set_dark(window, STATE.with(|state| state.dark.get()));
    }
}

fn app() -> Option<AppWindow> {
    STATE.with(|state| state.app.borrow().as_ref().and_then(slint::Weak::upgrade))
}

/// Keep what the look says of its material.
fn read(look: &WindowMaterial<'_>) {
    let material = if look.get_tabbed() {
        Material::MicaAlt
    } else {
        Material::Mica
    };
    STATE.with(|state| {
        state.material.set(material);
        state.dark.set(look.get_dark());
    });
}

/// Ask Windows for the look's material behind `window`, as light or dark as
/// the app is, unless Windows shows a contrast theme or the window can't
/// show a material. A Windows that refuses the material keeps the window as
/// winit made it, and a window whose material a contrast theme ended is as
/// winit made it again: winit gave it the system's dark mode as it heard of
/// the theme, and the request is taken back here.
fn request(window: HWND) {
    STATE.with(|state| {
        let contrast = system_material::contrast_theme();
        state.contrast.set(contrast);
        let drawn = !contrast
            && !state.opaque.get()
            && system_material::request(window, state.material.get());
        if drawn {
            system_material::set_dark(window, state.dark.get());
        } else if state.drawn.get() {
            system_material::withdraw(window);
        }
        state.drawn.set(drawn);
    });
}

/// Tell the look whether the main window shows the material.
fn show(app: &AppWindow) {
    // Without their alpha the window's frames would cover the material, and
    // its clear ground would show as black.
    let opaque = !app.window().presentation_may_use_transparency();
    let (live, withdrawn) = STATE.with(|state| {
        state.opaque.set(opaque);
        let withdrawn = opaque && state.drawn.replace(false);
        (state.drawn.get(), withdrawn)
    });
    if withdrawn {
        give_back(app);
    }
    app.global::<WindowMaterial>().set_live(live);
}

/// The main window was asked a material it turned out unable to show. It is
/// again as winit made it, with no material and in the system's dark mode.
fn give_back(app: &AppWindow) {
    if let Some(window) = crate::window_chrome::main_window() {
        system_material::withdraw(window);
    }
    app.window()
        .with_winit_window(|window| window.set_theme(None));
}

/// Tell the look from the event loop. The window procedure, which hears of
/// the window first, runs while the window is being made and can't ask it
/// how it presents.
fn show_later() {
    let _ = slint::invoke_from_event_loop(|| {
        if let Some(app) = app() {
            show(&app);
        }
    });
}
