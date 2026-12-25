//! The composer's From row picks the account and its address from one menu,
//! and the signature from a menu at the row's end.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::{ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { FromRowHarness, PopupMenuSpace } from "composer_from_row.slint";
    export { MotionSettings } from "../ui/design-system.slint";
}

/// The row where the system shows the lists itself, as a Mac and an iPhone do in
/// their look.
mod shown_by_the_system {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/apple"]
        export { FromRowHarness } from "composer_from_row.slint";
        export { MenuAnswer, SystemMenus } from "../ui/looks/apple/system-menu.slint";
    }
}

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

struct Harness<T> {
    ui: T,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Harness<FromRowHarness> {
    fn new() -> Self {
        let harness = Self::show(FromRowHarness::new);
        harness.ui.global::<MotionSettings>().set_enabled(false);
        harness.settle();
        harness
    }
}

impl<T: ComponentHandle> Harness<T> {
    fn show(new: fn() -> Result<T, slint::PlatformError>) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(720, 360));
        ui.show().unwrap();
        let harness = Self { ui, window, clock };
        harness.settle();
        harness
    }

    fn settle(&self) {
        self.clock.set(self.clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        self.ui.window().request_redraw();
        self.window.draw_if_needed(|_| {});
    }

    /// Activates the shown element labelled `label`, as a click or a screen
    /// reader does.
    fn press(&self, label: &str) {
        find(self.ui.window(), label)
            .unwrap_or_else(|| panic!("no shown {label:?}"))
            .accessible_action(&AccessibilityAction::Default);
        self.settle();
    }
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

/// Whether the open popup shows an element labelled `label`.
fn popup_shows(window: &slint::Window, label: &str) -> bool {
    WindowInner::from_pub(window)
        .active_popups()
        .iter()
        .any(|popup| {
            ItemRc::new_root(popup.component.clone())
                .visit_descendants(|item| {
                    if item.is_visible()
                        && item
                            .accessible_string_property(AccessibleStringProperty::Label)
                            .as_deref()
                            == Some(label)
                    {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })
                .is_some()
        })
}

fn popup_open(window: &slint::Window) -> bool {
    !WindowInner::from_pub(window).active_popups().is_empty()
}

#[test]
fn the_from_menu_picks_an_account_or_one_of_its_addresses() {
    let harness = Harness::new();
    harness.press("From");
    assert!(popup_open(harness.ui.window()));
    harness.press("Alex Rivera <billing@flectar.com>");
    assert_eq!(harness.ui.get_chosen_sender(), 1);
    assert_eq!(harness.ui.get_account_id(), 1, "the account stayed");
    assert!(!popup_open(harness.ui.window()));

    harness.press("From");
    harness.press("Flectar Support, support@flectar.com");
    assert_eq!(harness.ui.get_account_id(), 2);
}

#[test]
fn many_addresses_are_searched_for_instead_of_listed() {
    let harness = Harness::new();
    harness.ui.set_senders(addresses(11));
    harness.settle();
    harness.press("From");
    assert!(
        !popup_shows(harness.ui.window(), "Alex <alex2@flectar.com>"),
        "eleven addresses were listed"
    );
    harness.press("Choose another address…");
    assert!(harness.ui.get_asked_for_more());
}

/// A phone held sideways has room for a few rows between its own bars. The
/// accounts scroll there, and addresses that don't fit under one are searched
/// for.
#[test]
fn a_low_screen_shows_the_last_address() {
    let harness = Harness::new();
    let window = harness.ui.window();
    let space = harness.ui.global::<PopupMenuSpace>();
    space.set_window_height(360.0);
    space.set_covered_top(24.0);
    space.set_covered_bottom(24.0);
    space.set_touch(true);
    harness.ui.set_senders(addresses(5));
    harness.settle();
    harness.press("From");
    let last = find(window, "Alex <alex5@flectar.com>").unwrap();
    let end = last.map_to_native_window(last.geometry().max()).y;
    assert!(
        end <= 336.0,
        "the last address ends at {end}, under the bar"
    );
    harness.press("Alex <alex5@flectar.com>");
    assert_eq!(harness.ui.get_chosen_sender(), 4);

    harness.ui.set_senders(addresses(6));
    harness.settle();
    harness.press("From");
    assert!(!popup_shows(window, "Alex <alex1@flectar.com>"));
    harness.press("Choose another address…");
    assert!(harness.ui.get_asked_for_more());
}

#[test]
fn the_signature_menu_picks_a_signature_or_none() {
    let harness = Harness::new();
    harness.press("Signature");
    harness.press("Short");
    assert_eq!(harness.ui.get_chosen_signature(), 2);
    harness.press("Signature");
    harness.press("No signature");
    assert_eq!(harness.ui.get_chosen_signature(), 0);
}

#[test]
fn an_account_with_one_address_lists_only_the_accounts() {
    let harness = Harness::new();
    harness
        .ui
        .set_senders(ModelRc::new(VecModel::from(vec![SharedString::from(
            "Alex Rivera <alex@flectar.com>",
        )])));
    harness.settle();
    harness.press("From");
    assert!(popup_shows(
        harness.ui.window(),
        "Alex Rivera, alex@flectar.com"
    ));
    assert!(!popup_shows(
        harness.ui.window(),
        "Alex Rivera <alex@flectar.com>"
    ));
}

/// More than ten are too many for a list.
fn addresses(count: i32) -> ModelRc<SharedString> {
    let addresses = (1..=count).map(|n| format!("Alex <alex{n}@flectar.com>").into());
    ModelRc::new(addresses.collect::<VecModel<_>>())
}

/// The lists open on the press, so that the pointer can go on to an entry, and
/// what the system answers does what the app's own lists do. The cursor stays in
/// the text meanwhile, and with it a phone's keyboard.
#[test]
fn the_system_shows_the_lists_where_it_has_its_own() {
    use shown_by_the_system::{MenuAnswer, SystemMenus};

    let harness = Harness::show(shown_by_the_system::FromRowHarness::new);
    let ui = &harness.ui;
    let asked = Rc::new(RefCell::new(Vec::new()));
    let menus = ui.global::<SystemMenus>();
    menus.on_show({
        let asked = Rc::clone(&asked);
        move |request| {
            asked.borrow_mut().push(request);
            let number = asked.borrow().len() as i32;
            ModelRc::new(VecModel::from(vec![number]))
        }
    });
    menus.set_live(true);
    let answer = |id: &str, index| {
        menus.set_answer(MenuAnswer {
            menu: asked.borrow().len() as i32,
            chosen: true,
            id: id.into(),
            index,
        });
        harness.settle();
    };

    let click = |label: &str, opened: usize| {
        let field = find(ui.window(), label).unwrap_or_else(|| panic!("no shown {label:?}"));
        let position = field.map_to_window(field.geometry().center());
        let position = slint::LogicalPosition::new(position.x, position.y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        assert_eq!(asked.borrow().len(), opened, "{label} opens on the press");
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(asked.borrow().len(), opened);
        assert!(ui.get_writing(), "{label} leaves the cursor where it is");
    };
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    assert!(ui.get_writing());
    click("From", 1);
    {
        let asked = asked.borrow();
        assert_eq!((asked[0].accounts.row_count(), asked[0].account), (2, 1));
        assert_eq!(
            (asked[0].model_titles.row_count(), asked[0].current),
            (2, 0)
        );
        assert!(asked[0].trailing.iter().all(|entry| entry.hidden));
    }
    answer("", 1);
    assert_eq!(ui.get_account_id(), 2);
    harness.press("From");
    answer("", 3);
    assert_eq!((ui.get_account_id(), ui.get_chosen_sender()), (2, 1));

    ui.set_senders(addresses(11));
    harness.press("From");
    {
        let asked = asked.borrow();
        assert_eq!(asked[2].model_titles.row_count(), 0);
        assert!(asked[2].trailing.iter().all(|entry| !entry.hidden));
    }
    answer("more", -1);
    assert!(ui.get_asked_for_more());

    click("Signature", 4);
    assert_eq!(asked.borrow()[3].first_title, "No signature");
    assert_eq!(asked.borrow()[3].current, 1);
    answer("", 2);
    assert_eq!(ui.get_chosen_signature(), 2);
    assert_eq!(asked.borrow().len(), 4);
    assert!(!popup_open(ui.window()), "the app shows none of its own");
}
