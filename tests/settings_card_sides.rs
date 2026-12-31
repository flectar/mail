//! The rows of a settings card start and end in line with what stands above
//! them, in a look whose rows bring room at their sides and in one whose rows
//! leave it to the card. Two buttons stay inside their card.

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
                import { SyncUi } from "../ui/device-sync.slint";
                import { Diagnostics } from "../ui/diagnostics.slint";
                import { AccountRow } from "../ui/models.slint";
                import { AccountProxyRow, Network } from "../ui/network.slint";
                import { WhatsNew } from "../ui/whats-new.slint";
                export {
                    AccountMailPreferences, AccountProxyRow, Diagnostics, LocalMailUi, MotionSettings,
                    Network, SyncUi, WhatsNew
                }

                export component Page inherits Window {
                    in property <bool> compact;
                    in property <string> tab;
                    in property <[AccountRow]> accounts;
                    in property <int> general-tab;

                    SettingsDialog {
                        width: parent.width;
                        height: parent.height;
                        compact: root.compact;
                        settings_tab: root.tab;
                        connected_accounts: root.accounts;
                        general-tab: root.general-tab;
                        download_directory_available: true;
                        download_directory: "/home/ana/Downloads";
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

/// The least a finger needs on a phone.
const TOUCH_TARGET: f32 = 44.0;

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
    find(ui, role, label).unwrap_or_else(|| panic!("{label} shows"))
}

/// The same, or nothing where it is out of sight.
fn find(ui: &impl ComponentHandle, role: AccessibleRole, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let named = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() == role && item.is_visible() && named.as_deref() == Some(label) {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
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
                // One button or two, they are equally tall, unless the screen
                // is so narrow that a label needs a second line.
                let heights = [
                    "Export mail…",
                    "Delete…",
                    "Export snapshot",
                    "Import",
                    "Export",
                    "Delete everything",
                ]
                .map(|label| {
                    shown(&ui, AccessibleRole::Button, label)
                        .geometry()
                        .height()
                });
                assert!(
                    heights.iter().all(|height| *height >= TOUCH_TARGET)
                        && (width < 390 || heights.iter().all(|height| *height == heights[0])),
                    "{}, {font} px text, {width} wide, {heights:?}",
                    stringify!($look)
                );
            }
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
}

/// Draws the page at the normal text size, where two buttons fit beside each
/// other, and at the largest one on a small phone, where the first goes above
/// the second. Tells which of them don't, or leave the sides of `around`, which
/// fills their card's width, or are too low for a finger.
fn misplaced_pair(
    window: &Rc<MinimalSoftwareWindow>,
    ui: &impl ComponentHandle,
    look: &str,
    around: (AccessibleRole, &str),
    labels: [&str; 2],
) -> Vec<String> {
    let mut wrong = Vec::new();
    for (font, width, beside) in [(14.0, 390, true), (21.0, 280, false)] {
        WindowInner::from_pub(ui.window())
            .context()
            .set_platform_default_font_size(Some(LogicalLength::new(font)));
        draw(window, width, 4000);
        let case = format!("{labels:?}, {look}, {font} px text, {width} wide");
        let (start, end) = sides(ui, around.0, around.1);
        let [first, second] = labels.map(|label| {
            let Some(button) = find(ui, AccessibleRole::Button, label) else {
                wrong.push(format!("{case}, {label} is out of sight"));
                return None;
            };
            let geometry = button.geometry();
            let at = button.map_to_window(geometry.origin);
            let right = at.x + geometry.width();
            if at.x < start - 0.5 || right > end + 0.5 {
                wrong.push(format!(
                    "{case}, {label} from {} to {right} in {start} to {end}",
                    at.x
                ));
            }
            if geometry.height() < TOUCH_TARGET {
                wrong.push(format!("{case}, {label} is {} tall", geometry.height()));
            }
            Some((at, geometry.size))
        });
        let (Some(first), Some(second)) = (first, second) else {
            continue;
        };
        let in_place = if beside {
            first.0.x + first.1.width <= second.0.x && first.0.y == second.0.y
        } else {
            first.0.y + first.1.height <= second.0.y
        };
        if !in_place {
            wrong.push(format!("{case}, at {first:?} and {second:?}"));
        }
    }
    wrong
}

#[test]
fn two_buttons_go_one_under_the_other_where_a_phone_has_no_room() {
    let window = headless();
    let mut wrong = Vec::new();
    macro_rules! check {
        ($look:ident) => {
            let look = stringify!($look);
            let ui = $look::Page::new().unwrap();
            ui.global::<$look::MotionSettings>().set_enabled(false);
            ui.set_compact(true);
            ui.show().unwrap();

            ui.set_tab("General".into());
            ui.set_general_tab(3);
            wrong.extend(misplaced_pair(
                &window,
                &ui,
                look,
                (AccessibleRole::Text, "/home/ana/Downloads"),
                ["Choose folder…", "Reset"],
            ));

            let network = ui.global::<$look::Network>();
            network.set_accounts(ModelRc::new(VecModel::from(vec![$look::AccountProxyRow {
                id: 1,
                email: "ana@example.com".into(),
                mode_index: 2,
                ..Default::default()
            }])));
            network.set_editing_account(1);
            ui.set_tab("Network".into());
            wrong.extend(misplaced_pair(
                &window,
                &ui,
                look,
                (
                    AccessibleRole::Text,
                    "An account can connect without a proxy, or through one of its own, \
                     along with its calendars, contacts and files.",
                ),
                ["Save", "Cancel"],
            ));

            let sender = ui.global::<$look::AccountMailPreferences>();
            sender.set_account_id(1);
            sender.set_sender_identity_policy("manual".into());
            sender.set_sender_form_editing(true);
            ui.set_accounts(ModelRc::new(VecModel::from(vec![$look::AccountRow {
                id: 1,
                name: "Ana".into(),
                email: "ana@example.com".into(),
                mail_protocol: "imap".into(),
                ..Default::default()
            }])));
            ui.set_tab("Accounts".into());
            draw(&window, 390, 4000);
            shown(&ui, AccessibleRole::Tab, "Signatures")
                .accessible_action(&AccessibilityAction::Default);
            wrong.extend(misplaced_pair(
                &window,
                &ui,
                look,
                (AccessibleRole::Button, "Save sender default"),
                ["Save sender address", "Cancel"],
            ));

            let sync = ui.global::<$look::SyncUi>();
            ui.set_tab("Sync".into());
            // While it's off, the page behind the dialog scans a code too.
            sync.set_state("idle".into());
            sync.set_can_scan(true);
            sync.set_pairing_stage("code".into());
            sync.set_dialog("invite".into());
            wrong.extend(misplaced_pair(
                &window,
                &ui,
                look,
                (
                    AccessibleRole::Text,
                    "On your phone or other device, open Flectar Mail, go to Settings → Sync → \
                     Connect this device, and scan this code.",
                ),
                ["Scan QR code", "Use a code"],
            ));

            sync.set_dialog("".into());
            sync.set_recovery_words(ModelRc::new(VecModel::from(vec!["apple".into(); 24])));
            wrong.extend(misplaced_pair(
                &window,
                &ui,
                look,
                (AccessibleRole::Text, "Save your recovery code"),
                ["Copy", "Save as file"],
            ));
            // Stacked, they stay so when their labels get shorter.
            draw(&window, 390, 4000);
            for (label, saved) in [("Save as file", false), ("Saved", true)] {
                sync.set_recovery_saved(saved);
                draw(&window, 390, 4000);
                let [copy, save] = ["Copy", label].map(|label| {
                    let button = shown(&ui, AccessibleRole::Button, label);
                    button.map_to_window(button.geometry().origin).y
                });
                if copy >= save {
                    wrong.push(format!("{label}, {look}, at {save}, Copy at {copy}"));
                }
            }
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_buttons_on_about_stay_inside_their_card_on_a_phone() {
    let window = headless();
    let mut wrong = Vec::new();
    macro_rules! check {
        ($look:ident) => {
            for (font, width) in [(14.0, 390), (21.0, 390), (21.0, 280)] {
                let ui = $look::Page::new().unwrap();
                ui.global::<$look::Diagnostics>().set_offered(true);
                ui.global::<$look::WhatsNew>().set_offered(true);
                ui.set_tab("About".into());
                ui.set_compact(true);
                ui.show().unwrap();
                WindowInner::from_pub(ui.window())
                    .context()
                    .set_platform_default_font_size(Some(LogicalLength::new(font)));
                draw(&window, width, 3000);
                let case = format!("{}, {font} px text, {width} wide", stringify!($look));
                // The card's own text starts where its buttons may.
                let start = sides(&ui, AccessibleRole::Text, "Credits").0;
                let end = width as f32 - start;
                let top = |label| {
                    let button = shown(&ui, AccessibleRole::Button, label);
                    button.map_to_window(button.geometry().origin).y
                };
                for label in ["What's new", "Copy diagnostics"] {
                    let (left, right) = sides(&ui, AccessibleRole::Button, label);
                    let height = shown(&ui, AccessibleRole::Button, label)
                        .geometry()
                        .height();
                    if left < start - 0.5 || right > end + 0.5 || height < TOUCH_TARGET {
                        wrong.push(format!(
                            "{case}, {label} from {left} to {right}, {height} tall"
                        ));
                    }
                }
                let before = top("Copy diagnostics");
                shown(&ui, AccessibleRole::Button, "Copy diagnostics")
                    .accessible_action(&AccessibilityAction::Default);
                draw(&window, width, 3000);
                let after = top("Copied");
                if before != after {
                    wrong.push(format!("{case}, Copied moved from {before} to {after}"));
                }
                ui.hide().unwrap();
            }
        };
    }
    check!(windows);
    check!(flectar);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
