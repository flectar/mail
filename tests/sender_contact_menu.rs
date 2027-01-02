//! The sender of the open message can be saved to contacts from the More
//! menu and from the menu of their name, which a click on the name or the
//! picture opens. Once saved, both menus open their contact instead. A click
//! on the line under the name still shows the message's details, where
//! anyone the message is from or to has the same menu.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Clip;
use i_slint_core::lengths::LogicalLength;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Clipboard, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

#[path = "../src/popup_place.rs"]
mod popup_place;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export * from "sender_contact_menu.slint";
}

mod windows {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/windows"]
        export * from "sender_contact_menu.slint";
    }
}

struct Headless;

thread_local! {
    /// What the app last copied.
    static COPIED: RefCell<String> = const { RefCell::new(String::new()) };
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            COPIED.with(|copied| *copied.borrow_mut() = text.to_owned());
        }
    }
}

fn copied() -> String {
    COPIED.with(|copied| copied.borrow().clone())
}

/// The shown element labelled `label` in the window, or in its open popup.
fn find(window: &slint::Window, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    let mut roots = vec![ItemRc::new_root(inner.component())];
    roots.extend(
        inner
            .active_popups()
            .iter()
            .map(|popup| ItemRc::new_root(popup.component.clone())),
    );
    roots.into_iter().find_map(|root| {
        root.visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    })
}

/// Click `item` with the left button, `dx` points from its start.
fn click_at(window: &slint::Window, item: &ItemRc, dx: f32) {
    let geometry = item.geometry();
    let start = item.map_to_native_window(geometry.origin);
    let position = slint::LogicalPosition::new(start.x + dx, start.y + geometry.height() / 2.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
}

/// Click the middle of `item`. Menu items in Slint 1.19 take clicks; they
/// have no default accessibility action.
fn click(window: &slint::Window, item: &ItemRc) {
    click_at(window, item, item.geometry().width() / 2.0);
}

fn close_popups(window: &slint::Window) {
    WindowInner::from_pub(window).close_all_popups();
    slint::platform::update_timers_and_animations();
}

fn open_more_menu(window: &slint::Window) {
    close_popups(window);
    let more = find(window, "More message actions").expect("the reader's More button");
    click(window, &more);
}

/// The header shows an international domain in its own letters, and both
/// menus save and open the address the message has.
#[test]
fn a_sender_with_an_international_domain_is_saved_by_the_address_of_the_message() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@bücher.example".into());
    reader.set_selected_details(MessageDetails {
        from: MessagePerson {
            name: "Ada Lovelace".into(),
            address: "ada@xn--bcher-kva.example".into(),
            text: "Ada Lovelace <ada@bücher.example>".into(),
            offered: true,
            saved: false,
        },
        ..Default::default()
    });
    let sender = ui.global::<SenderContact>();
    sender.set_available(true);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let list = Rc::clone(&asked);
    sender.on_add(move |_, address| list.borrow_mut().push(address.to_string()));
    let list = Rc::clone(&asked);
    sender.on_open(move |address| list.borrow_mut().push(address.to_string()));
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();

    let name = find(window, "Actions for Ada Lovelace").unwrap();
    click_at(window, &name, 4.0);
    click(window, &find(window, "Copy email address").unwrap());
    assert_eq!(copied(), "ada@xn--bcher-kva.example");

    for (more, entry) in [
        ("Add sender to contacts", "Add to contacts"),
        ("Open sender in contacts", "Open in contacts"),
    ] {
        open_more_menu(window);
        click(window, &find(window, more).expect(more));
        close_popups(window);
        let name = find(window, "Actions for Ada Lovelace").unwrap();
        click_at(window, &name, 4.0);
        click(window, &find(window, entry).expect(entry));
        assert_eq!(*asked.borrow(), ["ada@xn--bcher-kva.example"; 2], "{more}");
        asked.borrow_mut().clear();
        sender.set_saved(true);
    }
}

#[test]
fn the_sender_is_saved_and_then_opened_from_either_menu() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_subject("Notes on the engine".into());
    reader.set_selected_to("me@home.example".into());
    reader.set_selected_details(details());
    let sender = ui.global::<SenderContact>();
    sender.set_available(true);
    let added = Rc::new(Cell::new(0));
    let opened = Rc::new(Cell::new(0));
    let count = Rc::clone(&added);
    sender.on_add(move |name, address| {
        assert_eq!(
            (name.as_str(), address.as_str()),
            ("Ada Lovelace", "ada@lovelace.example")
        );
        count.set(count.get() + 1);
    });
    let count = Rc::clone(&opened);
    sender.on_open(move |address| {
        assert_eq!(address, "ada@lovelace.example");
        count.set(count.get() + 1);
    });
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();

    // The More menu offers it beside blocking the sender.
    open_more_menu(window);
    let entry = find(window, "Add sender to contacts").expect("the More menu offers it");
    assert!(find(window, "Block sender…").is_some());
    click(window, &entry);
    assert_eq!(added.get(), 1);

    // A click on the sender's name opens their menu, with it first.
    close_popups(window);
    let name = find(window, "Actions for Ada Lovelace").expect("the sender's name");
    click_at(window, &name, 4.0);
    assert!(find(window, "Copy email address").is_some());
    assert!(find(window, "From").is_none(), "not the message's details");
    let entry = find(window, "Add to contacts").expect("the sender menu offers it");
    click(window, &entry);
    assert_eq!(added.get(), 2);

    // Once they are saved, both menus open their contact instead.
    sender.set_saved(true);
    open_more_menu(window);
    assert!(find(window, "Add sender to contacts").is_none());
    let entry = find(window, "Open sender in contacts").expect("the More menu opens it");
    click(window, &entry);
    close_popups(window);
    let name = find(window, "Actions for Ada Lovelace").unwrap();
    click_at(window, &name, 4.0);
    assert!(find(window, "Add to contacts").is_none());
    let entry = find(window, "Open in contacts").expect("the sender menu opens it");
    click(window, &entry);
    assert_eq!((added.get(), opened.get()), (2, 2));

    // The line under the name still shows who the message went to.
    close_popups(window);
    let details = find(window, "ada@lovelace.example · to me@home.example")
        .expect("the line under the sender's name");
    click_at(window, &details, 4.0);
    assert!(find(window, "From").is_some(), "the message's details");
    assert!(find(window, "Copy email address").is_none());
}

#[test]
fn a_draft_or_a_sender_who_cant_be_saved_offers_nothing() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_subject("Notes on the engine".into());
    ui.global::<SenderContact>().set_available(true);
    reader.set_selected_is_draft(true);
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();

    open_more_menu(window);
    assert!(find(window, "Continue editing").is_some());
    assert!(find(window, "Add sender to contacts").is_none());

    // One's own message, or a sender with no address to keep.
    reader.set_selected_is_draft(false);
    ui.global::<SenderContact>().set_available(false);
    open_more_menu(window);
    assert!(find(window, "Block sender…").is_some());
    assert!(find(window, "Add sender to contacts").is_none());
    close_popups(window);
    let name = find(window, "Actions for Ada Lovelace").unwrap();
    click_at(window, &name, 4.0);
    assert!(find(window, "Copy email address").is_some());
    assert!(find(window, "Add to contacts").is_none());
}

/// The details, from Ada to the user, with Grace and Alan in copy. Everyone
/// but the user can be saved.
fn details() -> MessageDetails {
    let person = |name: &str, address: &str, offered: bool| MessagePerson {
        name: name.into(),
        address: address.into(),
        text: if name.is_empty() {
            address.into()
        } else {
            format!("{name} <{address}>").into()
        },
        offered,
        saved: false,
    };
    MessageDetails {
        from: person("Ada Lovelace", "ada@lovelace.example", true),
        to: ModelRc::new(VecModel::from(vec![person("Me", "me@home.example", false)])),
        cc: ModelRc::new(VecModel::from(vec![
            person("Grace Hopper", "grace@hopper.example", true),
            person("", "alan@turing.example", true),
        ])),
        date: "Friday, 18 December 2026, 09:30".into(),
        ..Default::default()
    }
}

fn open_details(window: &slint::Window) {
    close_popups(window);
    let line = find(window, "ada@lovelace.example · to me@home.example")
        .expect("the line under the sender's name");
    click_at(window, &line, 4.0);
}

/// Right-click `item`, `dx` points from its start.
fn right_click_at(window: &slint::Window, item: &ItemRc, dx: f32) {
    let geometry = item.geometry();
    let start = item.map_to_native_window(geometry.origin);
    let position = slint::LogicalPosition::new(start.x + dx, start.y + geometry.height() / 2.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Right,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Right,
    });
    slint::platform::update_timers_and_animations();
}

/// Their name's menu and the details find a sender's mail by the address the
/// message has. Nobody the message went to has the entry.
#[test]
fn a_senders_menu_finds_their_mail() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_to("me@home.example".into());
    let mut details = details();
    details.from.address = "ada@raw.example".into();
    reader.set_selected_details(details);
    let found = Rc::new(RefCell::new(Vec::new()));
    let list = Rc::clone(&found);
    ui.global::<SenderSearch>()
        .on_find(move |address| list.borrow_mut().push(address.to_string()));
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();
    const ENTRY: &str = "Find mail from this sender";

    let name = find(window, "Actions for Ada Lovelace").unwrap();
    click_at(window, &name, 4.0);
    click(
        window,
        &find(window, ENTRY).expect("the name's menu has it"),
    );
    assert_eq!(found.take(), ["ada@raw.example"]);

    open_details(window);
    for other in [
        "Actions for Me <me@home.example>",
        "Actions for Grace Hopper <grace@hopper.example>",
    ] {
        click_at(window, &find(window, other).expect(other), 4.0);
        assert!(find(window, "Copy email address").is_some(), "{other}");
        assert!(find(window, ENTRY).is_none(), "{other}");
        open_details(window);
    }
    let ada = "Actions for Ada Lovelace <ada@lovelace.example>";
    click_at(window, &find(window, ada).expect(ada), 4.0);
    click(window, &find(window, ENTRY).expect("the details have it"));
    assert_eq!(found.take(), ["ada@raw.example"]);
    assert!(find(window, "Cc").is_none(), "the details closed");
}

#[test]
fn anyone_in_the_details_is_saved_and_then_opened_from_their_menu() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<EmailReader>()
        .on_mailbox_text(|name, address| format!("{name} <{address}>").into());
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_subject("Notes on the engine".into());
    reader.set_selected_to("me@home.example".into());
    let details = details();
    reader.set_selected_details(details.clone());
    let sender = ui.global::<SenderContact>();
    sender.set_available(true);
    let added = Rc::new(RefCell::new(Vec::new()));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let list = Rc::clone(&added);
    sender.on_add(move |name, address| {
        list.borrow_mut()
            .push((name.to_string(), address.to_string()));
    });
    let list = Rc::clone(&opened);
    sender.on_open(move |address| list.borrow_mut().push(address.to_string()));
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();

    // A click on someone in copy opens their menu over the details.
    open_details(window);
    let grace = find(window, "Actions for Grace Hopper <grace@hopper.example>")
        .expect("Grace in the details");
    click_at(window, &grace, 4.0);
    assert!(find(window, "Copy email address").is_some());
    assert!(find(window, "Open in contacts").is_none());
    let entry = find(window, "Add to contacts").expect("their menu offers it");
    click(window, &entry);
    assert_eq!(
        *added.borrow(),
        [("Grace Hopper".to_owned(), "grace@hopper.example".to_owned())]
    );
    assert!(find(window, "Cc").is_some(), "the details stay open");

    // Once she is saved, her menu opens her contact, which closes the
    // details.
    details.cc.set_row_data(
        0,
        MessagePerson {
            saved: true,
            ..details.cc.row_data(0).unwrap()
        },
    );
    let grace = find(window, "Actions for Grace Hopper <grace@hopper.example>").unwrap();
    click_at(window, &grace, 4.0);
    assert!(find(window, "Add to contacts").is_none());
    let entry = find(window, "Open in contacts").expect("her menu opens her contact");
    click(window, &entry);
    assert_eq!(*opened.borrow(), ["grace@hopper.example"]);
    assert!(find(window, "Cc").is_none(), "the details closed");

    // The user's own address can only be copied, from a right-click too.
    open_details(window);
    let me = find(window, "Actions for Me <me@home.example>").expect("the user in the details");
    right_click_at(window, &me, 4.0);
    assert!(find(window, "Add to contacts").is_none());
    assert!(find(window, "Open in contacts").is_none());
    let entry = find(window, "Copy name and email address").expect("their menu copies");
    click(window, &entry);
    assert_eq!(copied(), "Me <me@home.example>");

    // Someone known by address alone, from a screen reader, as the
    // keyboard opens it too.
    let alan = find(window, "Actions for alan@turing.example").expect("Alan in the details");
    alan.accessible_action(&AccessibilityAction::Default);
    slint::platform::update_timers_and_animations();
    let entry = find(window, "Copy email address").expect("his menu copies");
    click(window, &entry);
    assert_eq!(copied(), "alan@turing.example");
    assert_eq!(added.borrow().len(), 1);

    // A menu open while its person is saved opens their contact from then
    // on.
    open_details(window);
    let alan = find(window, "Actions for alan@turing.example").unwrap();
    click_at(window, &alan, 4.0);
    assert!(find(window, "Add to contacts").is_some());
    details.cc.set_row_data(
        1,
        MessagePerson {
            saved: true,
            ..details.cc.row_data(1).unwrap()
        },
    );
    slint::platform::update_timers_and_animations();
    assert!(find(window, "Add to contacts").is_none());
    let entry = find(window, "Open in contacts").expect("his menu opens his contact");
    click(window, &entry);
    assert_eq!(
        *opened.borrow(),
        ["grace@hopper.example", "alan@turing.example"]
    );
    assert_eq!(added.borrow().len(), 1);
}

#[test]
fn on_a_phone_everyone_in_the_details_takes_a_fingers_height() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.set_compact(true);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_subject("Notes on the engine".into());
    reader.set_selected_to("me@home.example".into());
    reader.set_selected_details(details());
    ui.global::<SenderContact>().set_available(true);
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();

    open_details(window);
    for label in [
        "Actions for Ada Lovelace <ada@lovelace.example>",
        "Actions for Grace Hopper <grace@hopper.example>",
        "Actions for alan@turing.example",
    ] {
        let person = find(window, label).expect(label);
        assert!(person.geometry().height() >= 44.0, "{label}");
    }
    // So do the entries of their menu.
    let grace = find(window, "Actions for Grace Hopper <grace@hopper.example>").unwrap();
    click_at(window, &grace, 4.0);
    let entry = find(window, "Add to contacts").expect("her menu");
    assert!(entry.geometry().height() >= 44.0);
}

/// A word too long for the card breaks, so that nothing runs out of it on the right.
#[test]
fn long_addresses_stay_in_the_details() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let long = "newsletter.updates.for.every.customer@accounting.example.com";
    let person = |text: &str| MessagePerson {
        address: long.into(),
        text: text.into(),
        ..Default::default()
    };
    let (named, answers) = (format!("Ada <{long}>"), format!("Answers <{long}>"));
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_to("me@home.example".into());
    reader.set_selected_details(MessageDetails {
        from: person(&named),
        to: ModelRc::new(VecModel::from(vec![person(long)])),
        reply_to: ModelRc::new(VecModel::from(vec![answers.as_str().into()])),
        date: "Donnerstag,18.Dezember2026,09:30:00,MitteleuropäischeZeit".into(),
        ..details()
    });
    ui.show().unwrap();
    let window = ui.window();
    let context = WindowInner::from_pub(window).context().clone();
    for (width, compact) in [(320, true), (390, true), (360, false)] {
        for size in [12.0, 16.0, 24.0] {
            context.set_platform_default_font_size(Some(LogicalLength::new(size)));
            ui.set_compact(compact);
            // High enough for every line, as what is scrolled away counts as hidden.
            window.set_size(slint::PhysicalSize::new(width, 6000));
            slint::platform::update_timers_and_animations();
            open_details(window);
            for label in [
                format!("Actions for {named}"),
                format!("Actions for {long}"),
                answers.clone(),
                reader.get_selected_details().date.into(),
            ] {
                let item = find(window, &label).expect(&label);
                let right = |item: &ItemRc| {
                    let place = item.geometry();
                    item.map_to_native_window(place.origin).x + place.width()
                };
                let mut card = item.parent_item(ParentItemTraversalMode::StopAtPopups);
                while let Some(part) = card {
                    assert!(
                        part.downcast::<Clip>().is_none() || right(&item) <= right(&part) + 0.5,
                        "{label} is cut at {width} px and a text size of {size}"
                    );
                    card = part.parent_item(ParentItemTraversalMode::StopAtPopups);
                }
            }
        }
    }
}

fn press(window: &slint::Window, key: slint::platform::Key) {
    let text = slint::SharedString::from(key);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

fn tab_to(window: &slint::Window, label: &str) {
    let item = find(window, label).unwrap_or_else(|| panic!("missing {label}"));
    for _ in 0..40 {
        if WindowInner::from_pub(window)
            .focus_item
            .borrow()
            .upgrade()
            .as_ref()
            == Some(&item)
        {
            return;
        }
        press(window, slint::platform::Key::Tab);
    }
    panic!("Tab did not reach {label}");
}

#[test]
fn keyboard_reaches_sender_and_recipient_menus() {
    use slint::platform::Key;
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_subject("Notes on the engine".into());
    reader.set_selected_to("me@home.example".into());
    reader.set_selected_details(details());
    ui.global::<SenderContact>().set_available(true);
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 1400));
    slint::platform::update_timers_and_animations();
    let window = ui.window();
    tab_to(window, "Actions for Ada Lovelace");
    press(window, Key::Space);
    assert!(find(window, "Add to contacts").is_some());
    press(window, Key::Escape);
    assert!(find(window, "Add to contacts").is_none());
    // Tab goes on from the name to the line under it.
    tab_to(window, "Actions for Ada Lovelace");
    press(window, Key::Tab);
    assert_eq!(
        WindowInner::from_pub(window).focus_item.borrow().upgrade(),
        find(window, "Show who it was sent to")
    );
    press(window, Key::Return);
    tab_to(window, "Actions for Grace Hopper <grace@hopper.example>");
    press(window, Key::Space);
    assert!(find(window, "Add to contacts").is_some());
    press(window, Key::Escape);
    assert!(find(window, "Add to contacts").is_none());
    press(window, Key::Escape);
    assert!(find(window, "Cc").is_none());
}

#[test]
fn recipient_menus_fit_reader_sizes_in_both_themes() {
    struct Preview(Rc<MinimalSoftwareWindow>);
    impl Platform for Preview {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Preview(window.clone()))).unwrap();
    let ui = SenderContactHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_subject("Notes on the engine".into());
    reader.set_selected_to("me@home.example".into());
    reader.set_selected_details(details());
    ui.global::<SenderContact>().set_available(true);
    ui.show().unwrap();
    for (width, height) in [(390, 844), (768, 1024), (1100, 800)] {
        for dark in [false, true] {
            close_popups(ui.window());
            ui.set_compact(width < 600);
            ui.invoke_theme(dark);
            window.set_size(slint::PhysicalSize::new(width, height));
            slint::platform::update_timers_and_animations();
            open_details(ui.window());
            let grace = find(
                ui.window(),
                "Actions for Grace Hopper <grace@hopper.example>",
            )
            .unwrap();
            click_at(ui.window(), &grace, 4.0);
            let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, width as usize);
                });
            }
            let entry = find(ui.window(), "Add to contacts").unwrap();
            let pos = entry.map_to_native_window(entry.geometry().origin);
            assert!(pos.x >= 0.0 && pos.y >= 0.0);
            assert!(pos.x + entry.geometry().width() <= width as f32);
            assert!(pos.y + entry.geometry().height() <= height as f32);
            if let Some(dir) = std::env::var_os("FLECTAR_CONTACT_SNAPSHOTS") {
                let bytes = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                image::RgbImage::from_raw(width, height, bytes)
                    .unwrap()
                    .save(std::path::Path::new(&dir).join(format!("contacts-{width}-{dark}.png")))
                    .unwrap();
            }
        }
    }
}

/// This look's menus cover the window, so they need to know where the details
/// they open in are.
#[test]
fn in_the_windows_look_a_menu_in_the_details_starts_under_the_person() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = windows::SenderContactHarness::new().unwrap();
    ui.global::<windows::MotionSettings>().set_enabled(false);
    ui.global::<windows::PopupMenuSpace>()
        .on_popup_place(popup_place::on_top(&ui));
    let reader = ui.global::<windows::ReaderUi>();
    reader.set_selected_sender("Ada Lovelace".into());
    reader.set_selected_address("ada@lovelace.example".into());
    reader.set_selected_to("me@home.example".into());
    reader.set_selected_details(windows::MessageDetails {
        from: windows::MessagePerson {
            name: "Ada Lovelace".into(),
            address: "ada@lovelace.example".into(),
            text: "Ada Lovelace <ada@lovelace.example>".into(),
            offered: true,
            saved: false,
        },
        ..Default::default()
    });
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 700));
    slint::platform::update_timers_and_animations();
    let window = ui.window();

    open_details(window);
    let person = find(window, "Actions for Ada Lovelace <ada@lovelace.example>").unwrap();
    click_at(window, &person, 4.0);
    let entry = find(window, "Add to contacts").expect("their menu");
    let corner = |item: &ItemRc| item.map_to_native_window(item.geometry().origin);
    let (person_at, entry_at) = (corner(&person), corner(&entry));
    let across = entry_at.x - person_at.x;
    let under = entry_at.y - person_at.y - person.geometry().height();
    assert!((0.0..=16.0).contains(&across), "{across} px across");
    assert!((0.0..=16.0).contains(&under), "{under} px under");
}
