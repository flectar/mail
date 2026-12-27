//! The menu bar in AppKit.
//!
//! One bar serves the whole app, whichever window is in front, and stays the
//! main menu from the first window's first picture on. AppKit adds its own items
//! each time a menu becomes the main one, which grows a bar that is put back
//! again and again (<https://bugzilla.mozilla.org/show_bug.cgi?id=1808223>).
//! For those items it loads what checks spelling and writing, about 40 ms that
//! the window would wait for if the bar came first.

use super::*;
use crate::input_method::finish_word;
use crate::menu_bar_ui::{MenuBarItem, MenuBarWords};
use crate::menu_titles::title;
use crate::platform::app_delegate;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventModifierFlags,
    NSEventType, NSMenu, NSMenuDelegate, NSMenuItem, NSMenuItemValidation, NSWindow,
};
use objc2_foundation::{NSCopying, NSString, ns_string};
use std::cell::Cell;

thread_local! {
    static BAR: RefCell<Option<Rc<Bar>>> = const { RefCell::new(None) };
}

fn bar() -> Option<Rc<Bar>> {
    BAR.with_borrow(Clone::clone)
}

/// Make the app's menu bar, before it has a window, and the menu of its icon
/// in the Dock. The bar shows once the window does, or at once if that stays
/// hidden.
pub(crate) fn install(app: &AppWindow, start_hidden: bool) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    // The app has tabs of its own.
    NSWindow::setAllowsAutomaticWindowTabbing(false, main_thread);
    let menu = MainMenu::new(main_thread);
    BAR.set(Some(Rc::new(Bar::new(app, &menu, main_thread))));
    let show = move || NSApplication::sharedApplication(main_thread).setMainMenu(Some(&menu));
    if start_hidden {
        show();
    } else {
        // Without a main menu Slint would bring its own.
        let empty = NSMenu::new(main_thread);
        NSApplication::sharedApplication(main_thread).setMainMenu(Some(&empty));
        crate::next_frame::after_first_frame(show);
    }
    // SAFETY: AppKit takes a menu, or none, for its question.
    unsafe { app_delegate::answer(main_thread, sel!(applicationDockMenu:), dock_menu) };
}

/// The items AppKit puts into the Dock's menu, above the open windows.
extern "C-unwind" fn dock_menu(
    _delegate: *mut AnyObject,
    _selector: Sel,
    _app: *mut AnyObject,
) -> *mut NSMenu {
    let menu = bar().map(|bar| bar.dock_menu());
    menu.map_or(std::ptr::null_mut(), Retained::autorelease_ptr)
}

/// Let the menus act on mail, once the app has read it.
pub(crate) fn connect(mail: &Rc<RefCell<InboxState>>) {
    if let Some(bar) = bar() {
        bar.menus.mail.replace(Rc::downgrade(mail));
    }
}

/// Show the titles in the language the app has now.
pub(crate) fn reload() {
    if let Some(bar) = bar() {
        for (item, word) in bar.items.iter().zip(words().filter(has_item)) {
            item.rename(&word);
        }
    }
}

/// The menus and their items, in order.
fn words() -> impl Iterator<Item = MenuBarItem> {
    // Slint would put what these words are in, a tray icon, in the menu bar if
    // it stayed for another turn of the event loop.
    let words = MenuBarWords::new().map(|words| words.get_items());
    let words: Vec<_> = words.iter().flat_map(|words| words.iter()).collect();
    words.into_iter()
}

fn has_item(word: &MenuBarItem) -> bool {
    !matches!(word.id.as_str(), "line" | "end")
}

define_class!(
    /// The menu bar itself, which leaves a key to the window in front first.
    #[unsafe(super(NSMenu))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailMainMenu"]
    struct MainMenu;

    impl MainMenu {
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // SAFETY: NSMenu has the method, and the event is the one it was
            // called with.
            let menus = || unsafe { msg_send![super(self), performKeyEquivalent: event] };
            match bar() {
                Some(bar) if event.r#type() == NSEventType::KeyDown => bar.key_pressed(event, &menus),
                _ => menus(),
            }
        }
    }
);

impl MainMenu {
    fn new(main_thread: MainThreadMarker) -> Retained<Self> {
        // SAFETY: `initWithTitle:` is NSMenu's designated initializer.
        unsafe { msg_send![Self::alloc(main_thread), initWithTitle: ns_string!("")] }
    }
}

define_class!(
    /// What the app's own items tell that they were chosen, and what AppKit
    /// asks how they are.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailMenuCommands"]
    struct Commands;

    impl Commands {
        #[unsafe(method(run:))]
        fn run(&self, item: &NSMenuItem) {
            chosen(item);
        }

        // Edit's items have the actions of every Mac app (`edit_action`).
        #[unsafe(method(undo:))]
        fn undo(&self, item: &NSMenuItem) {
            chosen(item);
        }

        #[unsafe(method(redo:))]
        fn redo(&self, item: &NSMenuItem) {
            chosen(item);
        }

        #[unsafe(method(cut:))]
        fn cut(&self, item: &NSMenuItem) {
            chosen(item);
        }

        #[unsafe(method(copy:))]
        fn copy(&self, item: &NSMenuItem) {
            chosen(item);
        }

        #[unsafe(method(paste:))]
        fn paste(&self, item: &NSMenuItem) {
            chosen(item);
        }

        #[unsafe(method(pasteAsPlainText:))]
        fn paste_as_plain_text(&self, item: &NSMenuItem) {
            chosen(item);
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, item: &NSMenuItem) {
            chosen(item);
        }
    }

    unsafe impl NSObjectProtocol for Commands {}

    unsafe impl NSMenuItemValidation for Commands {
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            bar().is_some_and(|bar| bar.validate(item))
        }
    }

    unsafe impl NSMenuDelegate for Commands {
        #[unsafe(method(menuNeedsUpdate:))]
        fn needs_update(&self, _menu: &NSMenu) {
            if let Some(bar) = bar() {
                bar.refresh(&bar.place());
            }
        }
    }
);

/// Run the command of an item that was chosen, once AppKit is done with the
/// menu.
fn chosen(item: &NSMenuItem) {
    let index = item.tag();
    if bar().is_some_and(|bar| bar.done.get()) {
        return;
    }
    let _ = slint::invoke_from_event_loop(move || {
        let Some(bar) = bar() else {
            return;
        };
        let place = bar.place();
        // Opening a menu leaves the cursor, and the word it is at, as they are.
        if let Some(front) = &place.front {
            finish_word(front.window());
        }
        if let Some(item) = bar.item(index)
            && let Some(command) = bar.command(&place, item)
        {
            if item.id == "compose" {
                bar.come_to_the_front();
            }
            (command.run)();
        }
    });
}

/// A menu, or an item in one.
struct Item {
    id: slint::SharedString,
    native: Retained<NSMenuItem>,
    /// The title, and the one while the item takes back what it did.
    titles: RefCell<[Retained<NSString>; 2]>,
    /// The key the item was given here. AppKit itself says the one people
    /// gave it in System Settings, where they did.
    key: RefCell<Option<Chord>>,
}

impl Item {
    fn rename(&self, word: &MenuBarItem) {
        let titles =
            [&word.title, &word.opposite].map(|text| NSString::from_str(&title(text.as_str())));
        self.native.setTitle(&titles[0]);
        if let Some(menu) = self.native.submenu() {
            menu.setTitle(&titles[0]);
        }
        self.titles.replace(titles);
    }

    fn show(&self, checked: bool, opposite: bool, named: Option<&str>) {
        self.native.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        let titles = self.titles.borrow();
        let named = named.map(|named| NSString::from_str(&title(named)));
        let title = named
            .as_ref()
            .unwrap_or(&titles[usize::from(opposite && titles[1].length() > 0)]);
        if !self.native.title().isEqualToString(title) {
            self.native.setTitle(title);
        }
    }

    fn show_key(&self, key: Option<&Chord>) {
        if self.key.borrow().as_ref() == key {
            return;
        }
        let text = key.map_or("", |key| item_key(&key.key));
        self.native.setKeyEquivalent(&NSString::from_str(text));
        let mut mask = NSEventModifierFlags::empty();
        if let Some(key) = key {
            mask.set(NSEventModifierFlags::Command, key.control);
            mask.set(NSEventModifierFlags::Option, key.alt);
            mask.set(NSEventModifierFlags::Shift, key.shift);
            mask.set(NSEventModifierFlags::Control, key.meta);
        }
        self.native.setKeyEquivalentModifierMask(mask);
        self.key.replace(key.cloned());
    }

    /// The key people gave the item in System Settings, under Keyboard and
    /// App Shortcuts.
    fn given_key(&self) -> Option<Chord> {
        if self.native.userKeyEquivalent().length() == 0 {
            return None;
        }
        let text = self.native.keyEquivalent().to_string();
        let held = modifiers(self.native.keyEquivalentModifierMask());
        // AppKit reads a capital letter as one with Shift, and a sign as it is
        // typed, with or without it.
        let letter = text.chars().all(char::is_alphabetic);
        Some(Chord {
            shift: held.shift || (letter && text.chars().any(char::is_uppercase)),
            any_shift: !letter,
            any_alt: false,
            control: held.control,
            alt: held.alt,
            meta: held.meta,
            key: shown_key(&text).to_lowercase(),
        })
    }

    /// Have AppKit choose the item, which lights up the title of its menu and
    /// tells a screen reader, as for its key.
    fn choose(&self) {
        // SAFETY: a menu outlives its items' answer to which menu they are in.
        if let Some(menu) = unsafe { self.native.menu() } {
            menu.performActionForItemAtIndex(menu.indexOfItem(&self.native));
        }
    }
}

/// Where a command goes.
struct Place {
    front: Option<Rc<Front>>,
    /// The window in front has the keys, and not a panel of the system.
    has_keys: bool,
    /// A panel of the system waits for an answer, such as a file dialog.
    waits: bool,
}

struct Bar {
    menus: Menus,
    commands: Retained<Commands>,
    items: Vec<Item>,
    /// The window already did what the item that is chosen now stands for.
    done: Cell<bool>,
}

impl Bar {
    fn new(app: &AppWindow, bar: &NSMenu, main_thread: MainThreadMarker) -> Self {
        // SAFETY: `init` is NSObject's designated initializer.
        let commands: Retained<Commands> = unsafe { msg_send![Commands::alloc(main_thread), init] };
        let native_app = NSApplication::sharedApplication(main_thread);
        let mut items: Vec<Item> = Vec::new();
        let mut open: Vec<Retained<NSMenu>> = vec![bar.retain()];
        for word in words() {
            let Some(menu) = open.last().cloned() else {
                break;
            };
            match word.id.as_str() {
                "line" => {
                    menu.addItem(&NSMenuItem::separatorItem(main_thread));
                    continue;
                }
                "end" => {
                    open.pop();
                    continue;
                }
                _ => {}
            }
            let native = NSMenuItem::new(main_thread);
            native.setTag(items.len() as isize);
            if word.id.starts_with("menu") || word.id.starts_with("submenu") {
                let submenu = NSMenu::new(main_thread);
                match word.id.as_str() {
                    // AppKit fills this one.
                    "submenu:services" => native_app.setServicesMenu(Some(&submenu)),
                    "menu:window" => native_app.setWindowsMenu(Some(&submenu)),
                    "menu:help" => native_app.setHelpMenu(Some(&submenu)),
                    _ => {}
                }
                if word.id != "submenu:services" {
                    submenu.setDelegate(Some(ProtocolObject::from_ref(&*commands)));
                }
                native.setSubmenu(Some(&submenu));
                open.push(submenu);
            } else {
                let action = system_action(&word.id).or_else(|| edit_action(&word.id));
                let action = action.map_or(sel!(run:), |name| {
                    let name = std::ffi::CString::new(name).unwrap_or_default();
                    Sel::register(&name)
                });
                // SAFETY: AppKit has the first kind of action and `Commands`
                // the others, each with the item as its only argument.
                unsafe {
                    native.setAction(Some(action));
                    if system_action(&word.id).is_none() {
                        native.setTarget(Some(&commands));
                    }
                }
            }
            menu.addItem(&native);
            let item = Item {
                id: word.id.clone(),
                native,
                titles: RefCell::new([NSString::new(), NSString::new()]),
                key: RefCell::default(),
            };
            item.rename(&word);
            items.push(item);
        }
        let bar = Self {
            menus: Menus::new(app),
            commands,
            items,
            done: Cell::default(),
        };
        bar.refresh(&bar.place());
        bar
    }

    fn item(&self, index: isize) -> Option<&Item> {
        self.items.get(usize::try_from(index).ok()?)
    }

    /// Copies of what is useful while another app is in front. They have
    /// their items' numbers, so they do and say the same.
    fn dock_menu(&self) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.commands.mtm());
        for id in DOCK_ITEMS {
            if let Some(item) = self.items.iter().find(|item| item.id == *id) {
                menu.addItem(&item.native.copy());
            }
        }
        menu
    }

    /// The Dock has the item for a new message too, while another app is in
    /// front.
    fn come_to_the_front(&self) {
        let app = NSApplication::sharedApplication(self.commands.mtm());
        if !app.isActive() {
            // What took its place on macOS 14 may leave the other app there.
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }

    fn place(&self) -> Place {
        let app = NSApplication::sharedApplication(self.commands.mtm());
        let key = app.keyWindow();
        let front = key.as_deref().and_then(|window| self.window(window));
        if front.is_some() {
            return Place {
                front: front.map(Rc::new),
                has_keys: true,
                waits: false,
            };
        }
        let waits =
            app.modalWindow().is_some() || key.is_some_and(|window| window.sheetParent().is_some());
        let main = app.mainWindow().filter(|_| !waits);
        Place {
            front: main.and_then(|window| self.window(&window)).map(Rc::new),
            has_keys: false,
            waits,
        }
    }

    /// The app's window that draws in `native`.
    fn window(&self, native: &NSWindow) -> Option<Front> {
        let is_in = |window: &slint::Window| crate::window_chrome::draws_in(window, native);
        let app = self.menus.app.upgrade()?;
        if is_in(app.window()) {
            return Some(Front::Main(app));
        }
        let mut messages = composer::message_windows().into_iter();
        if let Some(message) = messages.find(|message| is_in(message.window())) {
            return Some(Front::Message(message));
        }
        let conversation = Cell::new(None);
        crate::reader_window::for_each(&|reader: &ReaderRef| {
            if is_in(reader.window()) {
                conversation.set(Some(reader.host()));
            }
        });
        conversation.take()?.upgrade().map(Front::Conversation)
    }

    fn command(&self, place: &Place, item: &Item) -> Option<Command> {
        if place.waits {
            return None;
        }
        self.menus.command(place.front.as_ref(), &item.id)
    }

    fn validate(&self, item: &NSMenuItem) -> bool {
        let Some(item) = self.item(item.tag()) else {
            return false;
        };
        if self.done.get() {
            return true;
        }
        let command = self.command(&self.place(), item);
        item.show(
            command.as_ref().is_some_and(|command| command.checked),
            command.as_ref().is_some_and(|command| command.opposite),
            command
                .as_ref()
                .and_then(|command| command.title.as_deref()),
        );
        command.is_some()
    }

    /// Give every item the key it has now, and Edit's items who they are for:
    /// a panel of the system has these commands too, and AppKit finds it
    /// when they are for nobody in particular.
    fn refresh(&self, place: &Place) -> Vec<(&'static str, Chord)> {
        let front = place.front.as_deref();
        let writing = front.is_some_and(Front::writes);
        let tabs = matches!(front, Some(Front::Main(app)) if app.global::<TabsUi>().get_enabled());
        let keys = keys(writing, tabs);
        for item in &self.items {
            let key = keys.iter().find(|(id, _)| item.id == *id);
            item.show_key(key.map(|(_, key)| key));
            if edit_action(&item.id).is_some() {
                let commands: &AnyObject = &self.commands;
                // SAFETY: `Commands` has Edit's actions, and lives as long as
                // the bar.
                unsafe { item.native.setTarget(place.has_keys.then_some(commands)) };
            }
        }
        keys
    }

    /// What a key does in the window in front comes before the menus: its
    /// list, its reader and its text have their own use for some of the
    /// menus' keys. `menus` asks AppKit for the item that has the key, and
    /// without one the key goes on to the window as every other does. Answers
    /// whether the key is done.
    fn key_pressed(&self, event: &NSEvent, menus: &dyn Fn() -> bool) -> bool {
        let place = self.place();
        let keys = self.refresh(&place);
        let Some(front) = place.front.as_ref().filter(|_| place.has_keys) else {
            return menus();
        };
        let (press, other_letter) = press_of(event);
        let id = keys.iter().find(|(_, key)| key.matches(&press));
        let item = id.and_then(|(id, _)| self.items.iter().find(|item| item.id == *id));
        if crate::shortcuts::recording() {
            // Settings waits for a key to give an action.
            let leaves = |item: &Item| matches!(&*item.id, "quit" | "hide" | "hide-others");
            return item.is_some_and(leaves) && menus();
        }
        // The keys people gave items themselves are the menus'.
        let mut given = self.items.iter().filter_map(Item::given_key);
        if given.any(|key| key.matches(&press)) {
            return menus();
        }
        hold(front.window(), &press);
        let done = match item {
            None => menus(),
            Some(item) if system_action(&item.id).is_some() => menus() || choose_if_enabled(item),
            Some(item) if self.command(&place, item).is_none() => false,
            // In order with what is typed, and through the input method.
            Some(item) if front.typing() && works_on_text(&item.id) && !other_letter => {
                self.show_done(item);
                false
            }
            Some(item) => {
                if finish_word(front.window()) {
                    // Slint forgot which modifiers are held.
                    hold(front.window(), &press);
                }
                front.key_pressed();
                if send(front.window(), &press.text, event.isARepeat()) {
                    self.show_done(item);
                } else {
                    item.choose();
                }
                true
            }
        };
        if done {
            release(front.window(), &modifiers(NSEvent::modifierFlags_class()));
        }
        done
    }

    /// Light up the menu of an item whose command the window ran itself.
    fn show_done(&self, item: &Item) {
        self.done.set(true);
        item.choose();
        self.done.set(false);
    }
}

/// Choose one of AppKit's own items, by a key it doesn't show.
fn choose_if_enabled(item: &Item) -> bool {
    // SAFETY: as in `Item::choose`.
    if let Some(menu) = unsafe { item.native.menu() } {
        menu.update();
    }
    let enabled = item.native.isEnabled();
    if enabled {
        item.choose();
    }
    enabled
}

/// A key press as Slint gives it to key bindings, and whether the key types
/// another letter than the one it stands for in a menu.
fn press_of(event: &NSEvent) -> (Press, bool) {
    let text = |text: Option<Retained<NSString>>| text.map(|text| text.to_string());
    let plain = text(event.charactersIgnoringModifiers()).unwrap_or_default();
    let typed = text(event.characters()).unwrap_or_default();
    let held = modifiers(event.modifierFlags());
    let key = command_text(&plain, &typed, held.alt);
    let press = Press {
        text: pressed_key(key).to_owned(),
        ..held
    };
    (press, key != plain)
}

fn modifiers(flags: NSEventModifierFlags) -> Press {
    Press {
        text: String::new(),
        control: flags.contains(NSEventModifierFlags::Command),
        alt: flags.contains(NSEventModifierFlags::Option),
        shift: flags.contains(NSEventModifierFlags::Shift),
        meta: flags.contains(NSEventModifierFlags::Control),
    }
}
