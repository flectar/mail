//! What the look takes from Windows' own settings: the accent color, the
//! colors of a contrast theme, the way of the scroll bars and how long the
//! pointer rests on a menu's entry before that one's own menu opens.
//!
//! Windows 11 draws with a darker shade of the chosen accent on the light
//! theme and with a lighter one on the dark, and hands apps every shade. The
//! look takes them as they are (`WindowsAccent`,
//! ui/looks/windows/tokens.slint), so its buttons and switches are the ones
//! of the apps beside it. In a contrast theme it draws with that theme's
//! eight colors alone (`WindowsContrast`). Its scroll bars hide while nothing
//! scrolls and the pointer rests, unless the user has Windows always show
//! them (`ScrollBars`). Until Windows says otherwise the look has the shades
//! of the default blue, no contrast theme, bars that hide and menus that open
//! after 400 ms (`WindowsMenus`).
//!
//! Windows tells the settings object of a change whether or not the app has
//! a window then, as when it is closed to the tray.

use crate::platform::system_material;
use crate::{AppWindow, ScrollBars, WindowsAccent, WindowsContrast, WindowsMenus};
use slint::{Color, ComponentHandle, Global, Timer, TimerMode};
use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Duration;
use windows::Foundation::TypedEventHandler;
use windows::UI::ViewManagement::{UIColorType, UIElementType, UISettings};
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETMENUSHOWDELAY, SystemParametersInfoW};

/// How long the bars stay after the pointer's last move
/// (ScrollViewerSeparatorContractDelay).
const BARS_STAY: Duration = Duration::from_secs(2);

/// What a window draws with.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    accent: Shades,
    contrast: Option<Contrast>,
    /// The scroll bars always show.
    bars_stay: bool,
    /// How long the pointer rests on an entry before its menu opens, in
    /// milliseconds.
    menu_wait: i64,
}

/// The shades of the accent.
#[derive(Clone, Copy, PartialEq)]
struct Shades {
    light_3: Color,
    light_2: Color,
    base: Color,
    dark_1: Color,
    dark_2: Color,
    dark_3: Color,
}

/// The colors of the contrast theme in use.
#[derive(Clone, Copy, PartialEq)]
struct Contrast {
    window: Color,
    window_text: Color,
    hotlight: Color,
    gray_text: Color,
    highlight: Color,
    highlight_text: Color,
    button_face: Color,
    button_text: Color,
}

impl Shown {
    /// What the user has chosen in Windows. `None` for a part Windows
    /// doesn't tell.
    fn read(settings: &UISettings) -> (Option<Shades>, Option<Contrast>, bool) {
        let contrast = system_material::contrast_theme()
            .then(|| Contrast::read(settings).ok())
            .flatten();
        // A Windows without the setting (before its version 1903) hides them.
        let bars_hide = settings.AutoHideScrollBars().unwrap_or(true);
        (Shades::read(settings).ok(), contrast, !bars_hide)
    }

    /// What the main window draws with.
    fn of(app: &AppWindow) -> Self {
        Self {
            accent: Shades::of(&app.global::<WindowsAccent>()),
            contrast: Contrast::of(&app.global::<WindowsContrast>()),
            bars_stay: app.global::<ScrollBars>().get_always_shown(),
            menu_wait: app.global::<WindowsMenus>().get_second_after(),
        }
    }

    fn show<'a, W>(self, window: &'a W)
    where
        WindowsAccent<'a>: Global<'a, W>,
        WindowsContrast<'a>: Global<'a, W>,
        ScrollBars<'a>: Global<'a, W>,
        WindowsMenus<'a>: Global<'a, W>,
    {
        self.accent.show(&WindowsAccent::get(window));
        let contrast = WindowsContrast::get(window);
        if let Some(colors) = self.contrast {
            colors.show(&contrast);
        }
        contrast.set_on(self.contrast.is_some());
        ScrollBars::get(window).set_always_shown(self.bars_stay);
        WindowsMenus::get(window).set_second_after(self.menu_wait);
    }
}

impl Shades {
    fn read(settings: &UISettings) -> windows::core::Result<Self> {
        let shade = |name| settings.GetColorValue(name).map(color);
        Ok(Self {
            light_3: shade(UIColorType::AccentLight3)?,
            light_2: shade(UIColorType::AccentLight2)?,
            base: shade(UIColorType::Accent)?,
            dark_1: shade(UIColorType::AccentDark1)?,
            dark_2: shade(UIColorType::AccentDark2)?,
            dark_3: shade(UIColorType::AccentDark3)?,
        })
    }

    fn of(look: &WindowsAccent<'_>) -> Self {
        Self {
            light_3: look.get_light_3(),
            light_2: look.get_light_2(),
            base: look.get_base(),
            dark_1: look.get_dark_1(),
            dark_2: look.get_dark_2(),
            dark_3: look.get_dark_3(),
        }
    }

    fn show(self, look: &WindowsAccent<'_>) {
        look.set_light_3(self.light_3);
        look.set_light_2(self.light_2);
        look.set_base(self.base);
        look.set_dark_1(self.dark_1);
        look.set_dark_2(self.dark_2);
        look.set_dark_3(self.dark_3);
    }
}

impl Contrast {
    fn read(settings: &UISettings) -> windows::core::Result<Self> {
        let of = |element| settings.UIElementColor(element).map(color);
        Ok(Self {
            window: of(UIElementType::Window)?,
            window_text: of(UIElementType::WindowText)?,
            hotlight: of(UIElementType::Hotlight)?,
            gray_text: of(UIElementType::GrayText)?,
            highlight: of(UIElementType::Highlight)?,
            highlight_text: of(UIElementType::HighlightText)?,
            button_face: of(UIElementType::ButtonFace)?,
            button_text: of(UIElementType::ButtonText)?,
        })
    }

    fn of(look: &WindowsContrast<'_>) -> Option<Self> {
        look.get_on().then(|| Self {
            window: look.get_window(),
            window_text: look.get_window_text(),
            hotlight: look.get_hotlight(),
            gray_text: look.get_gray_text(),
            highlight: look.get_highlight(),
            highlight_text: look.get_highlight_text(),
            button_face: look.get_button_face(),
            button_text: look.get_button_text(),
        })
    }

    fn show(self, look: &WindowsContrast<'_>) {
        look.set_window(self.window);
        look.set_window_text(self.window_text);
        look.set_hotlight(self.hotlight);
        look.set_gray_text(self.gray_text);
        look.set_highlight(self.highlight);
        look.set_highlight_text(self.highlight_text);
        look.set_button_face(self.button_face);
        look.set_button_text(self.button_text);
    }
}

fn color(color: windows::UI::Color) -> Color {
    Color::from_rgb_u8(color.R, color.G, color.B)
}

/// Windows tells of changes for as long as this lives.
static SETTINGS: OnceLock<UISettings> = OnceLock::new();

/// What Windows waits before a menu's second one opens, in milliseconds.
fn menu_wait() -> Option<i64> {
    let mut wait = 0_u32;
    // SAFETY: Windows writes the number into `wait`, which outlives the call.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETMENUSHOWDELAY,
            0,
            std::ptr::from_mut(&mut wait).cast(),
            0,
        )
    };
    (read != 0).then_some(i64::from(wait))
}

/// Draw as the user has chosen in Windows, now and as that changes.
pub(super) fn follow(app: &AppWindow) {
    let Ok(settings) = UISettings::new() else {
        return;
    };
    // Windows calls these on a thread of its own.
    let _ = settings.ColorValuesChanged(&TypedEventHandler::new(|_, _| {
        let _ = slint::invoke_from_event_loop(changed);
        Ok(())
    }));
    let _ = settings.AutoHideScrollBarsChanged(&TypedEventHandler::new(|_, _| {
        let _ = slint::invoke_from_event_loop(changed);
        Ok(())
    }));
    show(app, &settings);
    let _ = SETTINGS.set(settings);
}

/// Windows' colors, the way of its scroll bars or its menus' wait changed, or
/// only its light or dark mode, which leaves all of these as they are. The
/// windows beside the main one follow it.
pub(super) fn changed() {
    if let (Some(app), Some(settings)) = (super::app(), SETTINGS.get())
        && show(&app, settings)
    {
        app.invoke_appearance_changed();
    }
}

/// Have the main window draw with what Windows says now. False where it
/// already does.
fn show(app: &AppWindow, settings: &UISettings) -> bool {
    let before = Shown::of(app);
    let (accent, contrast, bars_stay) = Shown::read(settings);
    let now = Shown {
        accent: accent.unwrap_or(before.accent),
        contrast,
        bars_stay,
        menu_wait: menu_wait().unwrap_or(before.menu_wait),
    };
    if now == before {
        return false;
    }
    now.show(app);
    true
}

/// Draw `window`, which has globals of its own, as the main window is drawn.
pub(crate) fn copy<'a, W>(app: &AppWindow, window: &'a W)
where
    WindowsAccent<'a>: Global<'a, W>,
    WindowsContrast<'a>: Global<'a, W>,
    ScrollBars<'a>: Global<'a, W>,
    WindowsMenus<'a>: Global<'a, W>,
{
    Shown::of(app).show(window);
}

/// The window the pointer moved over last, whose bars show until the pointer
/// has rested a while.
struct Pointer {
    /// Whether it is this window. One opened later may be where a closed one
    /// was in memory.
    is: Box<dyn Fn(&slint::Window) -> bool>,
    bars_go: Box<dyn Fn()>,
    rested: Timer,
}

thread_local! {
    static POINTER: RefCell<Option<Pointer>> = const { RefCell::new(None) };
}

/// The pointer moved over `window`, and its scroll bars show, as every
/// ScrollViewer under a moving mouse has its own shown.
pub(crate) fn pointer_moved<W>(window: &W)
where
    W: ComponentHandle + 'static,
    for<'a> ScrollBars<'a>: Global<'a, W>,
{
    let bars = window.global::<ScrollBars>();
    if !bars.get_pointer_moves() {
        bars.set_pointer_moves(true);
    }
    POINTER.with_borrow_mut(|pointer| {
        if let Some(pointer) = pointer
            && (pointer.is)(window.window())
        {
            pointer.rested.restart();
            return;
        }
        // The bars of the window it left go at once.
        if let Some(left) = pointer.take() {
            (left.bars_go)();
        }
        let weak = window.as_weak();
        let is = move |other: &slint::Window| {
            weak.upgrade()
                .is_some_and(|window| std::ptr::eq(window.window(), other))
        };
        let weak = window.as_weak();
        let bars_go = move || {
            if let Some(window) = weak.upgrade() {
                window.global::<ScrollBars>().set_pointer_moves(false);
            }
        };
        let rested = Timer::default();
        rested.start(TimerMode::SingleShot, BARS_STAY, bars_go.clone());
        *pointer = Some(Pointer {
            is: Box::new(is),
            bars_go: Box::new(bars_go),
            rested,
        });
    });
}
