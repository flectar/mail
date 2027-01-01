//! The lists of what an account has keep their switches apart and show the heading of each column
//! whole over it, in each look and also on a phone, where a look can have wider switches. On phones
//! and tablets what marks a calendar or an address book takes no room from its name
//! (ui/components/account-list-card.slint, ui/components/account-calendars.slint).

use i_slint_core::OPERATING_SYSTEM_OVERRIDE;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{AccessibleRole, ComplexText, OperatingSystemType, SimpleText};
use i_slint_core::layout::Orientation;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{ops::ControlFlow, rc::Rc};

macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                // The font that is built in, as the looks' own are only on their systems.
                import { Typeface } from "../ui/looks/flectar/font.slint";
                import { AddressBooksDialog, AddressBooksUi } from "../ui/address-books.slint";
                import { CalendarsDialog, CalendarsUi } from "../ui/calendars.slint";
                import { AccountCalendars } from "../ui/components/account-calendars.slint";
                import { AccountListCard, AccountListName } from "../ui/components/account-list-card.slint";
                import { Switch } from "../ui/components/controls.slint";
                import { FolderVisibility, FoldersDialog } from "../ui/folder-visibility.slint";
                export { AddressBooksUi, CalendarsUi, FolderVisibility }

                export component Lists inherits Window {
                    in property <string> list;
                    in property <bool> phone;
                    in property <[string]> headings;
                    in property <length> text-size;
                    default-font-family: Typeface.family;
                    default-font-size: root.text-size;

                    if root.list == "folders" : FoldersDialog {
                        x: 0px;
                        y: 0px;
                        width: root.width;
                        height: root.height;
                        compact: root.phone;
                        // Gmail's folders have no switch for what syncs.
                        account: { id: 1, mail_protocol: root.headings.length > 1 ? "imap" : "gmail" };
                        columns: root.headings;
                    }
                    if root.list == "calendars" : CalendarsDialog {
                        x: 0px;
                        y: 0px;
                        width: root.width;
                        height: root.height;
                        compact: root.phone;
                        account: { id: 1 };
                    }
                    if root.list == "address books" : AddressBooksDialog {
                        x: 0px;
                        y: 0px;
                        width: root.width;
                        height: root.height;
                        compact: root.phone;
                        account: { id: 1 };
                    }
                    // Words as long as those in Spanish.
                    if root.list == "long marks" : card := AccountListCard {
                        property <[{ name: string, first: string, second: string }]> entries: [
                            { name: "Trabajo", first: "Predeterminado", second: "Uso compartido" },
                            { name: "Vacaciones y festivos de la familia", first: "", second: "" },
                            { name: "Equipo", first: "", second: "Solo lectura" },
                        ];
                        x: 0px;
                        y: 0px;
                        width: root.width;
                        height: root.height;
                        compact: root.phone;
                        loaded: true;
                        columns: root.headings;
                        menu-width: 44px;
                        marked: true;
                        row-count: card.entries.length;
                        for entry[index] in card.entries : Rectangle {
                            x: 0px;
                            y: index * card.row-height;
                            width: card.row-width;
                            height: card.row-height;
                            AccountListName {
                                x: 20px;
                                width: card.columns-x - 28px;
                                height: parent.height;
                                stacked: card.stacked;
                                name: entry.name;
                                default-mark: entry.first;
                                shared-mark: entry.second;
                            }
                            Switch { x: card.columns-x + (card.column-width - self.width) / 2; }
                        }
                    }
                    if root.list == "servers" : AccountCalendars {
                        x: 0px;
                        y: 0px;
                        width: root.width;
                        compact: root.phone;
                        account: {
                            id: 1,
                            calendar_connections: [{ kind: "generic", host: "calendars-of-the-whole-company.example.com", enabled: true }],
                        };
                    }
                }
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");
look!(apple, "ui/looks/apple");
look!(material, "ui/looks/material");

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// Where a text or a switch is, and whether a text has room for all of it on one line.
#[derive(Clone, Copy, Debug)]
struct Place {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    whole: bool,
}

impl Place {
    fn middle(&self) -> f32 {
        (self.left + self.right) / 2.
    }

    fn height(&self) -> f32 {
        self.bottom - self.top
    }
}

/// The texts in sight, and the switches from left to right.
struct Shown {
    texts: Vec<(String, Place)>,
    switches: Vec<Place>,
}

impl Shown {
    fn text(&self, text: &str) -> Place {
        let found = self.texts.iter().find(|(shown, _)| shown == text);
        found.unwrap_or_else(|| panic!("no {text:?}")).1
    }
}

fn shown(window: &slint::Window) -> Shown {
    let adapter = WindowInner::from_pub(window).window_adapter();
    let (mut texts, mut switches) = (Vec::new(), Vec::new());
    ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
        if !item.is_visible() {
            return ControlFlow::<()>::Continue(());
        }
        let size = item.geometry().size;
        let corner = item.map_to_window(item.geometry().origin);
        let mut place = Place {
            left: corner.x,
            right: corner.x + size.width,
            top: corner.y,
            bottom: corner.y + size.height,
            whole: true,
        };
        let text = if let Some(text) = item.downcast::<SimpleText>() {
            text.as_pin_ref().text().to_string()
        } else if let Some(text) = item.downcast::<ComplexText>() {
            text.as_pin_ref().text().to_string()
        } else {
            String::new()
        };
        if !text.is_empty() {
            let tree = item.borrow();
            let needs = tree
                .as_ref()
                .layout_info(Orientation::Horizontal, -1., &adapter, item);
            place.whole = size.width + 0.5 >= needs.preferred;
            texts.push((text, place));
        }
        if item.accessible_role() == AccessibleRole::Switch {
            switches.push(place);
        }
        ControlFlow::Continue(())
    });
    switches.sort_by(|one, other| one.left.total_cmp(&other.left));
    Shown { texts, switches }
}

/// What shows of a list on a card of this width.
macro_rules! show {
    ($look:ident, $list:expr, $width:expr, $text_size:expr, $phone:expr, $headings:expr) => {{
        let ui = $look::Lists::new().unwrap();
        let folders = ui.global::<$look::FolderVisibility>();
        folders.set_account_id(1);
        folders.set_rows(ModelRc::new(VecModel::from(vec![$look::FolderShownRow {
            name: "Projects".into(),
            syncable: true,
            ..Default::default()
        }])));
        let calendars = ui.global::<$look::CalendarsUi>();
        calendars.set_account_id(1);
        calendars.set_rows(ModelRc::new(VecModel::from(vec![$look::CalendarRow {
            name: "Holidays at work".into(),
            is_default: true,
            shared: true,
            writable: true,
            ..Default::default()
        }])));
        let books = ui.global::<$look::AddressBooksUi>();
        books.set_account_id(1);
        books.set_rows(ModelRc::new(VecModel::from(vec![$look::AddressBookRow {
            name: "Holidays at work".into(),
            is_default: true,
            shared: true,
            writable: true,
            ..Default::default()
        }])));
        let headings: Vec<SharedString> = $headings.iter().copied().map(Into::into).collect();
        ui.set_headings(ModelRc::new(VecModel::from(headings)));
        ui.set_list($list.into());
        ui.set_phone($phone);
        ui.set_text_size($text_size);
        ui.window()
            .set_size(slint::LogicalSize::new($width as f32, 600.));
        ui.show().unwrap();
        shown(ui.window())
    }};
}

/// What `show` finds as on a phone's or a tablet's system.
fn on(system: OperatingSystemType, show: impl FnOnce() -> Shown) -> Shown {
    OPERATING_SYSTEM_OVERRIDE.set(Some(system));
    let shown = show();
    OPERATING_SYSTEM_OVERRIDE.set(None);
    shown
}

const NO_HEADINGS: [&str; 0] = [];

#[test]
fn switches_stay_apart_under_whole_headings() {
    use OperatingSystemType::{Android, Ios};
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for headings in [
        ["Mostrar", "Sincronizar"],
        ["Mostra", "Sincronizzazione"],
        ["Anzeigen", "Synchronisieren"],
    ] {
        for (place, width, shown) in [
            (
                "an iPhone",
                351.,
                on(Ios, || show!(apple, "folders", 351, 17., true, headings)),
            ),
            (
                "an iPhone with large text",
                351.,
                on(Ios, || show!(apple, "folders", 351, 23., true, headings)),
            ),
            (
                "an iPad",
                480.,
                on(Ios, || show!(apple, "folders", 480, 17., false, headings)),
            ),
            (
                "an Android phone",
                336.,
                on(Android, || {
                    show!(material, "folders", 336, 14., true, headings)
                }),
            ),
            (
                "an Android phone with large text",
                336.,
                on(Android, || {
                    show!(material, "folders", 336, 28., true, headings)
                }),
            ),
            (
                "the default look",
                480.,
                show!(flectar, "folders", 480, 12., false, headings),
            ),
            (
                "the default look with large text",
                480.,
                show!(flectar, "folders", 480, 18., false, headings),
            ),
            (
                "Windows",
                480.,
                show!(windows, "folders", 480, 12., false, headings),
            ),
            (
                "a Mac",
                480.,
                show!(apple, "folders", 480, 13., false, headings),
            ),
            (
                "a narrow window",
                351.,
                show!(flectar, "folders", 351, 12., true, headings),
            ),
        ] {
            let headings = headings.map(|heading| shown.text(heading));
            let [first, second] = shown.switches[..] else {
                panic!("{} switches on {place}", shown.switches.len());
            };
            for [left, right] in [headings, [first, second]] {
                assert!(
                    right.left - left.right > 7.5,
                    "on {place} {left:?} {right:?}"
                );
                assert!(right.right < width - 17.5, "on {place} {right:?}");
            }
            for (heading, switch) in headings.iter().zip([first, second]) {
                assert!(heading.whole, "on {place} {heading:?}");
                assert!(
                    switch.left < heading.middle() && heading.middle() < switch.right,
                    "on {place} {heading:?} isn't over {switch:?}"
                );
            }
        }
    }
    // Short headings need no more room than the switches.
    let short = ["Show", "Sync"];
    for shown in [
        show!(flectar, "folders", 480, 12., false, short),
        show!(windows, "folders", 480, 12., false, short),
        show!(apple, "folders", 480, 13., false, short),
    ] {
        assert_eq!(shown.switches[1].left - shown.switches[0].left, 52.);
    }
}

#[test]
fn a_long_heading_over_one_column_takes_no_room_from_the_names() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for text_size in [12., 18.] {
        let [short, long] = ["Sync", "Synchronisieren"]
            .map(|heading| show!(flectar, "folders", 480, text_size, false, [heading]));
        assert!(long.text("Synchronisieren").whole, "at {text_size}");
        assert_eq!(
            short.switches[0].left, long.switches[0].left,
            "at {text_size}"
        );
    }
}

#[test]
fn what_marks_a_row_leaves_room_for_its_name() {
    use OperatingSystemType::{Android, Ios};
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let none = NO_HEADINGS;
    for list in ["calendars", "address books"] {
        for (place, shown) in [
            (
                "an iPhone",
                on(Ios, || show!(apple, list, 351, 17., true, none)),
            ),
            (
                "an iPad",
                on(Ios, || show!(apple, list, 480, 17., false, none)),
            ),
            (
                "an Android phone",
                on(Android, || show!(material, list, 336, 14., true, none)),
            ),
        ] {
            let name = shown.text("Holidays at work");
            let marks = shown.text("Default · Shared");
            assert!(name.whole && marks.whole, "{list} on {place}: {marks:?}");
            assert!(
                marks.top >= name.bottom && marks.left == name.left,
                "{list} on {place}: {name:?} {marks:?}"
            );
            assert!(
                name.right < shown.switches[0].left,
                "{list} on {place}: {name:?}"
            );
        }
        // A computer's card has room for them beside it.
        let shown = show!(flectar, list, 480, 12., false, none);
        let [name, default, shared] =
            ["Holidays at work", "Default", "Shared"].map(|text| shown.text(text));
        assert!(name.whole && default.whole && shared.whole, "{list}");
        assert!(
            name.right < default.left && default.right < shared.left,
            "{list}: {name:?} {default:?} {shared:?}"
        );
    }
}

#[test]
fn long_names_and_marks_take_a_second_line() {
    use OperatingSystemType::{Android, Ios};
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    for (place, shown) in [
        (
            "an iPhone",
            on(Ios, || {
                show!(apple, "long marks", 351, 17., true, ["Sincronizar"])
            }),
        ),
        (
            "an iPhone with large text",
            on(Ios, || {
                show!(apple, "long marks", 351, 23., true, ["Sincronizar"])
            }),
        ),
        (
            "an Android phone",
            on(Android, || {
                show!(material, "long marks", 336, 14., true, ["Sincronizar"])
            }),
        ),
    ] {
        let [name, marks, long_name, last_name, mark] = [
            "Trabajo",
            "Predeterminado · Uso compartido",
            "Vacaciones y festivos de la familia",
            "Equipo",
            "Solo lectura",
        ]
        .map(|text| shown.text(text));
        assert!(
            marks.height() > 1.5 * mark.height(),
            "on {place} {marks:?} {mark:?}"
        );
        assert!(
            long_name.height() > 1.5 * name.height(),
            "on {place} {long_name:?} {name:?}"
        );
        // Each row ends before the next one begins.
        for (above, below) in [(marks, long_name), (long_name, last_name)] {
            assert!(
                below.top - above.bottom > 2.,
                "on {place} {above:?} {below:?}"
            );
        }
        assert!(name.whole && last_name.whole && mark.whole, "on {place}");
    }
}

#[test]
fn a_calendar_servers_name_ends_before_its_switch() {
    use OperatingSystemType::{Android, Ios};
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let none = NO_HEADINGS;
    for (place, shown) in [
        (
            "an iPhone",
            on(Ios, || show!(apple, "servers", 320, 17., true, none)),
        ),
        (
            "an Android phone",
            on(Android, || show!(material, "servers", 320, 14., true, none)),
        ),
        (
            "a computer",
            show!(flectar, "servers", 320, 12., false, none),
        ),
    ] {
        let name = shown.text("calendars-of-the-whole-company.example.com");
        let switch = shown.switches[0];
        assert!(
            !name.whole,
            "on {place} the name is too short for this test"
        );
        assert!(
            switch.left - name.right > 7.5,
            "on {place} {name:?} {switch:?}"
        );
    }
}
