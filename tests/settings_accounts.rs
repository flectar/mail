//! Settings builds its Accounts and Rules pages as they show, and what an
//! account's card holds as the card opens. What people left on a page is
//! there when they come back to it.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ItemWeak};
use i_slint_core::items::{AccessibleRole, DropArea};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MotionSettings } from "../ui/design-system.slint";
    import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
    import { AccountRow } from "../ui/models.slint";
    export { AccountRow }

    export component SettingsAccountsHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;
        in-out property <string> tab: "General";
        in property <[AccountRow]> accounts;
        in property <bool> signing-in;
        callback save-name(int, string);
        callback choose-contacts(int, bool);

        SettingsDialog {
            width: parent.width;
            height: parent.height;
            settings_tab <=> root.tab;
            connected_accounts: root.accounts;
            oauth_in_progress: root.signing-in;
            oauth_authorization_url: root.signing-in ? "https://example.com/sign-in" : "";
            set_account_jmap_contacts_enabled(account, enabled) => { root.choose-contacts(account, enabled); }
            save_account_name(account, name) => { root.save-name(account, name); }
        }
    }
}

const NAME: &str = "Account name";
const OPEN: &str = "Show account settings";
const CLOSE: &str = "Hide account settings";
const HELP: &str = "Having trouble with browser sign-in?";
const ADDRESS: &str = "Final browser address";

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct App {
    ui: SettingsAccountsHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    saved: Rc<RefCell<Vec<(i32, String)>>>,
}

fn account(id: i32) -> AccountRow {
    let email = SharedString::from(format!("account-{id}@example.com"));
    AccountRow {
        id,
        name: email.clone(),
        default_name: email.clone(),
        email,
        provider: "generic".into(),
        mail_protocol: "imap".into(),
        incoming_security: "tls".into(),
        smtp_security: "tls".into(),
        // A line that joins the card's header as it is built.
        checked_day: 0,
        checked_at: "12:00".into(),
        ..Default::default()
    }
}

impl App {
    fn new(accounts: i32) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let _ = slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }));
        let ui = SettingsAccountsHarness::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(true);
        ui.set_accounts(ModelRc::new(VecModel::from_iter(
            (1..=accounts).map(account),
        )));
        let saved = Rc::new(RefCell::new(Vec::new()));
        let names = saved.clone();
        ui.on_save_name(move |id, name| names.borrow_mut().push((id, name.into())));
        ui.window().set_size(slint::PhysicalSize::new(1200, 800));
        ui.show().unwrap();
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        let app = Self {
            ui,
            window,
            clock,
            saved,
        };
        app.settle();
        app
    }

    fn frame(&self, after: u64) -> Vec<Rgb8Pixel> {
        let size = self.window.size();
        let width = size.width as usize;
        let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
        self.clock
            .set(self.clock.get() + Duration::from_millis(after));
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width);
        });
        pixels
    }

    /// Draws the window until nothing moves any more.
    fn settle(&self) -> Vec<Rgb8Pixel> {
        for _ in 0..3 {
            self.frame(1000);
        }
        self.frame(1000)
    }

    fn show(&self, tab: &str) -> Vec<Rgb8Pixel> {
        self.ui.set_tab(tab.into());
        self.settle()
    }

    /// The elements that were built and `wanted` picks, whether or not they
    /// show.
    fn built(&self, wanted: impl Fn(&ItemRc) -> bool) -> Vec<ItemRc> {
        let mut built = Vec::new();
        ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component()).visit_descendants(
            |item| {
                if wanted(item) {
                    built.push(item.clone());
                }
                ControlFlow::<()>::Continue(())
            },
        );
        built
    }

    fn named(&self, name: &str) -> Vec<ItemRc> {
        self.built(|item| {
            item.accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(name)
        })
    }

    /// The one control called `name`. A text or a page of Settings can have
    /// the same name.
    fn control(&self, role: AccessibleRole, name: &str) -> ItemRc {
        let mut found = self.named(name);
        found.retain(|item| item.accessible_role() == role);
        assert_eq!(found.len(), 1, "{role:?} {name}");
        found.remove(0)
    }

    fn cards(&self) -> Vec<ItemWeak> {
        self.built(|item| item.downcast::<DropArea>().is_some())
            .iter()
            .map(ItemRc::downgrade)
            .collect()
    }

    fn press(&self, name: &str, which: usize) {
        self.named(name)[which].accessible_action(&AccessibilityAction::Default);
    }

    /// The shown field called `name`.
    fn field(&self, name: &str) -> ItemRc {
        self.built(|item| {
            item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(name)
                && item
                    .accessible_string_property(AccessibleStringProperty::Value)
                    .is_some()
        })
        .remove(0)
    }

    fn text(&self, name: &str) -> String {
        self.field(name)
            .accessible_string_property(AccessibleStringProperty::Value)
            .unwrap()
            .into()
    }

    /// Clicks into the field and types.
    fn write(&self, name: &str, text: &str) {
        let field = self.field(name);
        let area = field.geometry();
        let middle = field.map_to_window(area.center());
        let position = LogicalPosition::new(middle.x, middle.y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        for letter in text.chars() {
            self.key(letter);
        }
        self.settle();
        assert_eq!(self.text(name), text, "the field has the focus");
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        for event in [
            WindowEvent::KeyPressed { text: text.clone() },
            WindowEvent::KeyReleased { text },
        ] {
            self.ui.window().dispatch_event(event);
        }
    }
}

#[test]
fn cards_are_built_as_the_page_shows_and_stay() {
    let app = App::new(3);
    assert!(app.cards().is_empty(), "General shows");
    app.show("Rules");
    assert!(app.cards().is_empty(), "Rules shows");
    app.show("Accounts");
    let cards = app.cards();
    assert_eq!(cards.len(), 3);
    assert!(app.named(NAME).is_empty(), "every card is closed");

    // A changed account changes its card.
    let accounts = app.ui.get_accounts();
    let mut changed = accounts.row_data(1).unwrap();
    changed.name = "Renamed".into();
    accounts.set_row_data(1, changed);
    app.settle();
    assert!(app.cards() == cards, "no card is built again");
    assert_eq!(app.named("Renamed").len(), 1);

    app.show("General");
    assert!(app.cards().is_empty());
    assert!(cards.iter().all(|card| card.upgrade().is_none()));
}

#[test]
fn an_account_shows_its_settings_only_while_its_card_is_open() {
    let app = App::new(3);
    let closed = app.show("Accounts");
    app.press(OPEN, 1);
    // It opens from its own height, not at once.
    let first = app.frame(0);
    assert!(first != closed, "the button turns");
    assert!(!app.named(NAME).is_empty());
    let moving = app.frame(60);
    let open = app.settle();
    assert!(moving != first && moving != open);

    app.press(CLOSE, 0);
    app.frame(0);
    app.frame(60);
    assert!(!app.named(NAME).is_empty(), "there until the card closed");
    assert!(app.settle() == closed);
    assert!(app.named(NAME).is_empty());

    app.press(OPEN, 1);
    assert!(app.settle() == open, "as it opened the first time");
    // Another card takes over.
    app.press(OPEN, 0);
    app.settle();
    assert_eq!(app.named(CLOSE).len(), 1);
    let names = app.named(NAME).len();
    app.press(CLOSE, 0);
    app.settle();
    app.press(OPEN, 0);
    app.settle();
    assert_eq!(app.named(NAME).len(), names, "one account's settings");
}

#[test]
fn an_only_account_shows_its_settings_without_moving() {
    let app = App::new(1);
    app.ui.set_tab("Accounts".into());
    let first = app.frame(0);
    assert!(!app.named(NAME).is_empty());
    assert!(first == app.settle(), "whole from the first picture on");
}

#[test]
fn closed_cards_have_their_height_from_the_first_picture_on() {
    let app = App::new(3);
    app.ui.set_tab("Accounts".into());
    let first = app.frame(0);
    assert!(first == app.settle());
}

#[test]
fn a_typed_name_is_saved_when_its_field_goes_away() {
    let app = App::new(2);
    app.show("Accounts");
    app.press(OPEN, 0);
    app.settle();
    app.write(NAME, "Work");
    assert!(app.saved.borrow().is_empty());
    app.show("General");
    assert_eq!(app.saved.take(), [(1, "Work".to_string())]);

    app.show("Accounts");
    app.write(NAME, "Home");
    app.press(CLOSE, 0);
    app.settle();
    assert_eq!(app.saved.take(), [(1, "Home".to_string())]);

    // Return saves it, once.
    app.press(OPEN, 1);
    app.settle();
    app.write(NAME, "Club");
    app.key(Key::Return);
    assert_eq!(app.saved.take(), [(2, "Club".to_string())]);
    app.show("General");
    assert!(app.saved.borrow().is_empty());
}

#[test]
fn a_refused_choice_shows_the_accounts_state_again() {
    let app = App::new(1);
    let mut row = account(1);
    row.mail_protocol = "jmap".into();
    row.jmap_contacts = true;
    row.jmap_contacts_enabled = true;
    app.ui
        .set_accounts(ModelRc::new(VecModel::from(vec![row.clone()])));
    app.show("Accounts");
    let switch = || app.control(AccessibleRole::Switch, "Contacts");
    let checked = || {
        switch()
            .accessible_string_property(AccessibleStringProperty::Checked)
            .unwrap()
    };
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let choices = chosen.clone();
    app.ui
        .on_choose_contacts(move |id, enabled| choices.borrow_mut().push((id, enabled)));
    assert_eq!(checked(), "true");
    switch().accessible_action(&AccessibilityAction::Default);
    app.settle();
    assert_eq!(*chosen.borrow(), [(1, false)]);
    assert_eq!(checked(), "false");

    // The app answers a choice with a new model (`renew_account_rows`), as
    // an account that stayed the same changes nothing on its own.
    app.ui.set_accounts(ModelRc::new(VecModel::from(vec![row])));
    app.settle();
    assert_eq!(checked(), "true");
}

#[test]
fn a_page_stays_where_it_was_scrolled_to() {
    let app = App::new(9);
    let top = app.show("Accounts");
    app.ui
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(800.0, 500.0),
            delta_x: 0.0,
            delta_y: -300.0,
        });
    let scrolled = app.settle();
    assert!(scrolled != top);
    app.show("General");
    assert!(app.show("Accounts") == scrolled);
}

#[test]
fn the_sign_in_help_keeps_its_address_while_the_sign_in_runs() {
    let app = App::new(1);
    app.ui.set_signing_in(true);
    app.show("Accounts");
    let open_help = || {
        app.control(AccessibleRole::Button, HELP)
            .accessible_action(&AccessibilityAction::Default);
    };
    assert!(app.named(ADDRESS).is_empty());
    open_help();
    app.settle();
    app.write(ADDRESS, "http://localhost/?code=1");
    app.show("General");
    app.show("Accounts");
    assert_eq!(app.text(ADDRESS), "http://localhost/?code=1");

    // Another sign-in starts with the help closed.
    app.ui.set_signing_in(false);
    app.settle();
    app.ui.set_signing_in(true);
    app.settle();
    assert!(app.named(ADDRESS).is_empty());
    open_help();
    app.settle();
    assert_eq!(app.text(ADDRESS), "");
}
