//! The Apple-style look on the systems it is made for: its icons are the
//! system's own symbols, and its menus (`menus`) and questions (`alerts`) are
//! AppKit's on a Mac and UIKit's on an iPhone and an iPad, and so are its colors
//! (`settings` and `uikit_colors`). On a Mac its sidebar (`sidebar`) is AppKit's
//! too, and its scroll bars are as chosen in System Settings.
//!
//! `ui/looks/apple/symbols.tsv` names the symbol of each icon, and
//! `scripts/check-looks.py` writes `roles` from it. The look's own drawings
//! are its icons on other systems.

mod alerts;
mod menus;
mod roles;
#[cfg(appkit_look)]
pub(crate) mod settings;
#[cfg(appkit_look)]
pub(crate) mod sidebar;
#[cfg(uikit_look)]
mod uikit_colors;

use crate::Icons;
use crate::platform::system_symbols;
use block2::RcBlock;
use i_slint_core::mirroring::is_right_to_left;
use objc2_foundation::{
    NSArray, NSDefaultRunLoopMode, NSRunLoop, NSRunLoopCommonModes, NSRunLoopMode,
};
use slint::{ComponentHandle, Global, Image, Model, ModelRc, ModelTracker};
use std::cell::RefCell;
use std::collections::HashMap;

/// An icon's size where the interface gives it none, in logical pixels.
/// The look's own drawings are that size.
const NATURAL_SIZE: u32 = 24;

/// A symbol's names, best first, and whether it shows from right to left.
type Symbol = (&'static [&'static str], bool);

thread_local! {
    /// The image of each list of names asked for so far. Icons with the
    /// same symbol show one image, in every window, and the image keeps
    /// what it drew.
    static SYMBOLS: RefCell<HashMap<Symbol, Image>> = RefCell::new(HashMap::new());
}

/// Show the system's symbols as `window`'s icons. Each window has icons of
/// its own, so each one calls this as it opens, before it draws, and again
/// when the interface turns around ([`turn`]). The system is asked for a
/// symbol only when an icon that shows it is drawn.
pub(crate) fn show<'a, W>(window: &'a W)
where
    W: ComponentHandle,
    Icons<'a>: Global<'a, W>,
{
    let right_to_left = is_right_to_left();
    roles::set(&Icons::get(window), |names| symbol(names, right_to_left));
}

/// The interface of the main window turns around, and with it what is the
/// system's there.
pub(crate) fn turn(app: &crate::AppWindow) {
    show(app);
    #[cfg(appkit_look)]
    sidebar::turn();
}

/// Draw with what the user chose in the system's settings, and give a Mac's
/// main window AppKit's sidebar. Startup calls it before the window is made.
pub(crate) fn follow(app: &crate::AppWindow) {
    #[cfg(appkit_look)]
    {
        settings::follow(app);
        sidebar::follow(app);
    }
    #[cfg(uikit_look)]
    uikit_colors::follow(app);
}

/// Show `window`'s menus and ask its questions with the system's own. Each
/// window has globals of its own, so each one calls this as it opens.
pub(crate) fn serve<'a, W>(window: &'a W)
where
    W: ComponentHandle + 'static,
    crate::SystemMenus<'a>: Global<'a, W, StaticSelf = crate::SystemMenus<'static>>,
    crate::SystemAlerts<'a>: Global<'a, W, StaticSelf = crate::SystemAlerts<'static>>,
{
    menus::serve(window);
    alerts::serve(window);
}

/// What a part of a window holds while the system shows a menu or a question
/// for it: the number that the answer will have. `close` closes what is shown
/// with the last of it, so also when that part of the window goes.
struct Held<F: Fn(i32)> {
    number: i32,
    close: F,
}

impl<F: Fn(i32) + 'static> Held<F> {
    fn model(number: i32, close: F) -> ModelRc<i32> {
        ModelRc::new(Self { number, close })
    }
}

impl<F: Fn(i32)> Model for Held<F> {
    type Data = i32;

    fn row_count(&self) -> usize {
        1
    }

    fn row_data(&self, row: usize) -> Option<i32> {
        (row == 0).then_some(self.number)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &()
    }
}

impl<F: Fn(i32)> Drop for Held<F> {
    fn drop(&mut self) {
        (self.close)(self.number);
    }
}

/// Do `work` once the event at hand is over, and what the system does in a loop
/// of its own, such as showing another menu.
fn once_over(work: impl Fn() + 'static) {
    // SAFETY: the name of a mode is a constant of Foundation's.
    from_the_run_loop(unsafe { NSDefaultRunLoopMode }, work);
}

/// Do `work` once the event at hand is over, also while a menu is open.
fn soon(work: impl Fn() + 'static) {
    // SAFETY: the name of the modes is a constant of Foundation's.
    from_the_run_loop(unsafe { NSRunLoopCommonModes }, work);
}

fn from_the_run_loop(mode: &NSRunLoopMode, work: impl Fn() + 'static) {
    let work = RcBlock::new(work);
    // SAFETY: the block runs in this thread's own run loop.
    unsafe {
        NSRunLoop::currentRunLoop().performInModes_block(&NSArray::from_slice(&[mode]), &work);
    }
}

/// The image of the newest of `names` that this system has.
fn symbol(names: &'static [&'static str], right_to_left: bool) -> Image {
    SYMBOLS.with_borrow_mut(|symbols| {
        symbols
            .entry((names, right_to_left))
            .or_insert_with(|| system_symbols::image(names, NATURAL_SIZE, right_to_left))
            .clone()
    })
}

/// The name of the symbol that `image` shows, for the parts of the system that
/// draw one themselves.
#[cfg(uikit_look)]
fn symbol_name(image: &Image) -> Option<&'static str> {
    let names = SYMBOLS.with_borrow(|symbols| {
        let mut symbols = symbols.iter();
        symbols
            .find(|(_, shown)| *shown == image)
            .map(|((names, _), _)| *names)
    })?;
    system_symbols::newest(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppWindow;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use std::cmp::Ordering;
    use std::rc::Rc;

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_window_shows_the_systems_symbols() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let icons = app.global::<Icons>();
        let own = icons.get_archive();

        show(&app);

        let shown = icons.get_archive();
        assert!(shown != own);
        let size = shown.size();
        assert_eq!((size.width, size.height), (NATURAL_SIZE, NATURAL_SIZE));
        // The system draws it at the size asked.
        let pixels = shown.to_rgba8_premultiplied().unwrap();
        assert_eq!(
            (pixels.width(), pixels.height()),
            (NATURAL_SIZE, NATURAL_SIZE)
        );
        assert!(pixels.as_slice().iter().any(|pixel| pixel.a == 255));
        // Icons with the same symbol show one image, and so does a window
        // that opens later.
        assert!(icons.get_archive_filled() == shown);
        assert!(symbol(&["archivebox"], false) == shown);

        // From right to left the system turns those with a direction around.
        // Most of an arrow's ink is in its head.
        let left_against_right = |arrow: Image| {
            let pixels = arrow.to_rgba8_premultiplied().unwrap();
            let line = NATURAL_SIZE as usize;
            let ink = |left: bool| {
                let side = pixels.as_slice().iter().enumerate();
                side.filter(|(at, _)| (at % line < line / 2) == left)
                    .map(|(_, pixel)| u32::from(pixel.a))
                    .sum::<u32>()
            };
            ink(true).cmp(&ink(false))
        };
        let arrow = || left_against_right(icons.get_arrow_left());
        assert_eq!(arrow(), Ordering::Greater);
        i_slint_core::mirroring::with_direction(true, || show(&app));
        assert_eq!(arrow(), Ordering::Less);
        let archive = icons.get_archive().to_rgba8_premultiplied().unwrap();
        assert!(archive.as_slice() == pixels.as_slice());
        show(&app);
        assert_eq!(arrow(), Ordering::Greater);
    }
}
