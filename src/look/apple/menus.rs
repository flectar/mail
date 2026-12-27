//! The app's menus as the system's own, AppKit's on a Mac and UIKit's on an
//! iPhone and an iPad. A window asks for a menu with what is in it
//! (`SystemMenus` in ui/looks/apple/system-menu.slint), gets a number for it,
//! and hears under that number what became of it.
//!
//! The menus say what the app's own say, with what Apple makes of a menu: the
//! capital letters titles have in some languages, no keys beside them, and in a
//! right click's only what can be chosen now
//! (<https://developer.apple.com/design/human-interface-guidelines/menus>,
//! <https://developer.apple.com/design/human-interface-guidelines/context-menus>).
//! That a Mac's have no icons is the app's choice: Apple asks for few of them,
//! and macOS 27 hides symbols in menus by itself.

mod content;

use crate::direction::from_the_left;
use crate::{MenuAnswer, MenuRequest, SystemMenus};
use content::Choice;
use slint::{ComponentHandle, Global, ModelRc, Weak};
use std::cell::{Cell, RefCell};

#[cfg(appkit_look)]
#[path = "menus/appkit.rs"]
mod system;
#[cfg(uikit_look)]
#[path = "menus/uikit.rs"]
mod system;

/// The menu that is open, or opens in a moment.
struct Open {
    number: i32,
    menu: system::Menu,
    choices: Vec<Choice>,
    /// Where its answer goes.
    menus: Weak<SystemMenus<'static>>,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    static LAST: Cell<i32> = const { Cell::new(0) };
}

/// Show the menus of `window` as the system's.
pub(super) fn serve<'a, W>(window: &'a W)
where
    W: ComponentHandle + 'static,
    SystemMenus<'a>: Global<'a, W, StaticSelf = SystemMenus<'static>>,
{
    if !system::available() {
        return;
    }
    let menus = SystemMenus::get(window);
    menus.on_show({
        let window = window.as_weak();
        let menus = menus.as_weak();
        move |request| match open(&window, &menus, request) {
            Some(number) => super::Held::model(number, close),
            None => ModelRc::default(),
        }
    });
    menus.set_live(true);
}

/// Open a menu once the event that asks for it is over. The number stands for
/// it from now on. None when nothing is in it.
fn open<W: ComponentHandle + 'static>(
    window: &Weak<W>,
    menus: &Weak<SystemMenus<'static>>,
    mut request: MenuRequest,
) -> Option<i32> {
    let (page, choices) = content::pages(&request);
    if page.is_empty() {
        return None;
    }
    let number = LAST.get().checked_add(1).unwrap_or(1);
    let window = window.upgrade()?;
    request.x = from_the_left(window.window(), request.x, request.width);
    let menu = system::Menu::new(window.window(), &request, &page, number)?;
    LAST.set(number);
    let before = OPEN.replace(Some(Open {
        number,
        menu,
        choices,
        menus: menus.clone(),
    }));
    if let Some(before) = before {
        before.menu.close();
        before.answer(None);
    }
    super::once_over(move || {
        // It can be closed before it opens, or give way to another.
        let menu = OPEN.with_borrow(|open| {
            let open = open.as_ref().filter(|open| open.number == number)?;
            Some(open.menu.clone())
        });
        if let Some(menu) = menu {
            menu.open(number);
        }
    });
    Some(number)
}

/// The menu of that number closed, with the entry that someone chose or none.
fn closed(number: i32, chosen: Option<usize>) {
    if let Some(open) = take(number) {
        open.answer(chosen);
    }
}

impl Open {
    /// Tell the window what became of the menu.
    fn answer(self, chosen: Option<usize>) {
        let number = self.number;
        let chosen = chosen.and_then(|chosen| self.choices.into_iter().nth(chosen));
        let _ = self.menus.upgrade_in_event_loop(move |menus| {
            let (chosen, id, index) = match chosen {
                Some(Choice { id, index }) => (true, id, index),
                None => Default::default(),
            };
            menus.set_answer(MenuAnswer {
                menu: number,
                chosen,
                id,
                index,
            });
        });
    }
}

/// Close the menu of that number, or keep it from opening. Its window can be in
/// the middle of letting go of a part of itself, so an open one closes a moment
/// later.
fn close(number: i32) {
    if let Some(open) = take(number) {
        super::soon(move || open.menu.close());
    }
}

fn take(number: i32) -> Option<Open> {
    OPEN.try_with(|open| open.borrow_mut().take_if(|open| open.number == number))
        .ok()
        .flatten()
}
