//! The rows of a settings card start and end in line with what stands above
//! them, in a look whose rows bring room at their sides and in one whose rows
//! leave it to the card. The buttons under a card's text stay inside it.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalLength;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{ops::ControlFlow, rc::Rc};

/// Settings as one look has it.
macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                import { AccountMailPreferences } from "../ui/components/account-mail-preferences.slint";
                import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
                import { LocalMailUi } from "../ui/local-mail.slint";
                import { MotionSettings } from "../ui/design-system.slint";
                import { AccountRow } from "../ui/models.slint";
                export { AccountMailPreferences, LocalMailUi, MotionSettings }

                export component Page inherits Window {
                    in property <bool> compact;
                    in property <string> tab;
                    in property <[AccountRow]> accounts;

                    SettingsDialog {
                        width: parent.width;
                        height: parent.height;
                        compact: root.compact;
                        settings_tab: root.tab;
                        connected_accounts: root.accounts;
                    }
                }
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");

/// A desktop and a phone.
const SIZES: [(u32, u32, bool); 2] = [(1320, 1000, false), (390, 1400, true)];

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn headless() -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window
}

fn draw(window: &Rc<MinimalSoftwareWindow>, width: u32, height: u32) {
    window.set_size(slint::PhysicalSize::new(width, height));
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        renderer.render(&mut pixels, width as usize);
    });
}

/// The element of `role` that shows with the accessible label `label`.
fn shown(ui: &impl ComponentHandle, role: AccessibleRole, label: &str) -> ItemRc {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let named = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.accessible_role() == role
                && item.is_visible()
                && named.as_deref() == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("{label} shows"))
}

/// Its left and right side in the window.
fn sides(ui: &impl ComponentHandle, role: AccessibleRole, label: &str) -> (f32, f32) {
    let item = shown(ui, role, label);
    let geometry = item.geometry();
    let left = item.map_to_window(geometry.origin).x;
    (left, left + geometry.width())
}

fn assert_in_line(row: (f32, f32), with: (f32, f32), case: &str) {
    assert!(
        (row.0 - with.0).abs() < 0.5 && (row.1 - with.1).abs() < 0.5,
        "{case} is at {row:?}, in line with {with:?}"
    );
}

#[test]
fn clean_up_rows_are_in_line_with_the_card_above() {
    let window = headless();
    macro_rules! check {
        ($look:ident) => {
            let ui = $look::Page::new().unwrap();
            ui.set_tab("Rules".into());
            ui.show().unwrap();
            for (width, height, compact) in SIZES {
                ui.set_compact(compact);
                draw(&window, width, height);
                // The text of the card above fills it but for the room at
                // its sides.
                let above = sides(
                    &ui,
                    AccessibleRole::Text,
                    "No rules yet. New mail stays where it arrives.",
                );
                for label in ["Empty Trash", "Empty Junk"] {
                    let row = (
                        sides(&ui, AccessibleRole::Text, label).0,
                        sides(&ui, AccessibleRole::Combobox, label).1,
                    );
                    let look = stringify!($look);
                    assert_in_line(row, above, &format!("{label}, {look}, {width}x{height},"));
                }
            }
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
}

#[test]
fn account_rows_are_in_line_with_the_account_and_its_buttons() {
    let window = headless();
    macro_rules! check {
        ($look:ident) => {
            let ui = $look::Page::new().unwrap();
            ui.set_tab("Accounts".into());
            ui.set_accounts(ModelRc::new(VecModel::from(vec![$look::AccountRow {
                id: 1,
                name: "Ana".into(),
                email: "ana@example.com".into(),
                mail_protocol: "imap".into(),
                ..Default::default()
            }])));
            // Else a card still grows to the height of the tab that opens.
            ui.global::<$look::MotionSettings>().set_enabled(false);
            // The other tabs show their settings once they are loaded.
            ui.global::<$look::AccountMailPreferences>()
                .set_account_id(1);
            ui.show().unwrap();
            for (width, height, compact) in [(1320, 1700, false), (390, 3000, true)] {
                ui.set_compact(compact);
                let open = |tab: &str| {
                    draw(&window, width, height);
                    shown(&ui, AccessibleRole::Tab, tab)
                        .accessible_action(&AccessibilityAction::Default);
                    draw(&window, width, height);
                };
                let row = |title: &str, control: AccessibleRole| {
                    (
                        sides(&ui, AccessibleRole::Text, title).0,
                        sides(&ui, control, title).1,
                    )
                };
                let case = |title: &str| {
                    let look = stringify!($look);
                    format!("{title}, {look}, {width}x{height},")
                };
                open("General");
                // The tabs start where the account's picture does, and this
                // row, which places its text and button itself, ends where
                // the line under the account does.
                let start = sides(&ui, AccessibleRole::TabList, "Ana").0;
                let end = sides(&ui, AccessibleRole::Button, "Choose…").1;
                for (title, control) in [
                    ("Mail history", AccessibleRole::Combobox),
                    ("Instant updates", AccessibleRole::Switch),
                ] {
                    assert_in_line(row(title, control), (start, end), &case(title));
                }
                open("Composing");
                for (title, control) in [
                    ("Message format", AccessibleRole::Combobox),
                    ("Request read receipts", AccessibleRole::Switch),
                ] {
                    assert_in_line(row(title, control), (start, end), &case(title));
                }
                open("Signatures");
                let title = "Automatic Cc and Bcc";
                let text = sides(&ui, AccessibleRole::Text, title);
                assert_in_line(text, (start, end), &case(title));
            }
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
}

/// On a phone the buttons of the Storage page stand beside each other where
/// both labels have room, and else one under the other.
#[test]
fn storage_buttons_stay_inside_their_cards_on_a_phone() {
    let window = headless();
    macro_rules! check {
        ($look:ident) => {
            let ui = $look::Page::new().unwrap();
            ui.set_tab("Data".into());
            ui.set_compact(true);
            ui.global::<$look::LocalMailUi>().set_account_id(1);
            ui.show().unwrap();
            // The normal text and the largest one. A label is wider than half
            // a card at the second, the longer pair on any phone.
            for (font, width, beside) in [
                (14.0, 390, [true, true]),
                (21.0, 390, [false, true]),
                (21.0, 280, [false, false]),
            ] {
                WindowInner::from_pub(ui.window())
                    .context()
                    .set_platform_default_font_size(Some(LogicalLength::new(font)));
                draw(&window, width, 3000);
                for (card, labels, beside) in [
                    (
                        "Mail on this device",
                        ["Export mail…", "Delete…"],
                        beside[0],
                    ),
                    ("Transfer account setup", ["Import", "Export"], beside[1]),
                ] {
                    let look = stringify!($look);
                    let case = format!("{card}, {look}, {font} px text, {width} wide");
                    // The card's title starts where its buttons may, and the
                    // page has as much room on its other side.
                    let start = sides(&ui, AccessibleRole::Text, card).0;
                    let end = width as f32 - start;
                    let [first, second] =
                        labels.map(|label| sides(&ui, AccessibleRole::Button, label));
                    for (left, right) in [first, second] {
                        assert!(
                            left > start - 0.5 && right < end + 0.5,
                            "{case}, a button from {left} to {right} in {start} to {end}"
                        );
                    }
                    assert_eq!(first.1 <= second.0, beside, "{case}, {first:?} {second:?}");
                }
            }
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
}
