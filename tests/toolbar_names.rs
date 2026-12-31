//! The toolbar over a message shows its buttons' names where Settings asks
//! for them and there is room (#1931): all of them, or else the main ones, or
//! else none. A name takes no button's place and is never cut, at every width,
//! text size and choice. A screen reader hears each button as before, but for
//! Delete, which says the name it shows.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ParentItemTraversalMode;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;
use toolbar_buttons::{Button, ICON};

mod toolbar_buttons;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader } from "../ui/models.slint";
    export { MailLimitsUi } from "../ui/mail-limits.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";
    export { ToolbarNames } from "../ui/components/toolbar-names.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";

    export component ToolbarHarness inherits Window {
        in property <bool> compact;
        in property <length> text-size: 12px;
        default-font-size: root.text-size;
        preferred-width: 1200px;
        preferred-height: 600px;

        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail-sidebar-collapsed: true;
            has-selected: true;
            compact: root.compact;
            compact-page: "message";
        }
    }
}

const CLOSE: &str = "Close conversation";
const MORE: &str = "More message actions";
/// What a screen reader hears with the icon alone, and the name that can stand beside the icon.
const BUTTONS: [(&str, &str); 13] = [
    (CLOSE, ""),
    ("Previous conversation", ""),
    ("Next conversation", ""),
    ("Reply", "Reply"),
    ("Reply all", "Reply all"),
    ("Forward", "Forward"),
    ("Archive message", "Archive"),
    ("Star message", ""),
    ("Mark as unread", ""),
    ("Move to spam", "Spam"),
    ("Move to trash", "Delete"),
    ("Manage labels", "Labels"),
    (MORE, ""),
];
const MAIN: [&str; 3] = ["Reply", "Archive", "Delete"];
const ALL: [&str; 7] = [
    "Reply",
    "Reply all",
    "Forward",
    "Archive",
    "Spam",
    "Delete",
    "Labels",
];
/// A button with its icon alone, and the gap after it.
const SLOT: f32 = ICON + 6.0;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Harness(ToolbarHarness);

impl Harness {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let ui = ToolbarHarness::new().unwrap();
        ui.global::<EmailReader>().set_message_id(1);
        ui.show().unwrap();
        let harness = Self(ui);
        harness.resize(1600);
        harness
    }

    fn choose(&self, names: &str) {
        self.0.global::<ToolbarNames>().set_shown(names.into());
        self.settle();
    }

    fn settle(&self) {
        for _ in 0..4 {
            slint::platform::update_timers_and_animations();
        }
    }

    fn resize(&self, width: u32) {
        self.0
            .window()
            .set_size(slint::PhysicalSize::new(width, 600));
        self.settle();
    }

    /// The toolbar's buttons in the order a screen reader and Tab meet them.
    fn toolbar(&self) -> Vec<Button> {
        let mut toolbar = toolbar_buttons::at_the_top(self.0.window());
        toolbar.retain(|button| {
            BUTTONS
                .iter()
                .any(|(spoken, _)| *spoken == button.full_words())
        });
        toolbar
    }

    /// The toolbar, with every button inside it and beside the one before.
    #[track_caller]
    fn sound_toolbar(&self, about: &str) -> Vec<Button> {
        let toolbar = self.toolbar();
        for pair in toolbar.windows(2) {
            assert!(pair[0].end <= pair[1].start + 0.5, "{pair:?} {about}");
        }
        let end = self.0.window().size().width as f32;
        assert!(toolbar.last().unwrap().end <= end - 13.5, "{about}");
        toolbar
    }
}

fn full_words(toolbar: &[Button]) -> Vec<&str> {
    toolbar.iter().map(Button::full_words).collect()
}

fn named(toolbar: &[Button]) -> Vec<&str> {
    let names = toolbar.iter().map(|button| &*button.name);
    names.filter(|name| !name.is_empty()).collect()
}

/// From wide to narrow and back in steps smaller than a name, the buttons are
/// those the icons alone leave room for, and each choice shows its names,
/// then fewer, then none, and the same at a width however it was reached.
#[test]
fn names_never_take_a_buttons_place() {
    let h = Harness::new();
    for text_size in [12.0, 16.0] {
        h.0.set_text_size(text_size);
        let widths = (900..=1700).rev().step_by(16).collect::<Vec<_>>();
        h.choose("icons");
        let icons = widths.iter().map(|width| {
            h.resize(*width);
            h.sound_toolbar("with icons")
        });
        let icons = icons.collect::<Vec<_>>();
        assert!(icons.iter().all(|toolbar| named(toolbar).is_empty()));
        assert_eq!(full_words(&icons[0]), BUTTONS.map(|(spoken, _)| spoken));
        assert!(icons.last().unwrap().len() < BUTTONS.len());

        for (choice, steps) in [
            ("main", [&MAIN[..], &[]].as_slice()),
            ("all", &[&ALL, &MAIN, &[]]),
        ] {
            h.choose(choice);
            let mut seen = Vec::new();
            let mut narrowing = Vec::new();
            for (width, icons) in widths.iter().zip(&icons) {
                h.resize(*width);
                let about = format!("at {width} with {choice} and {text_size}");
                let toolbar = h.sound_toolbar(&about);
                assert_eq!(full_words(&toolbar), full_words(icons), "{about}");
                for button in &toolbar {
                    let (_, name) = BUTTONS
                        .iter()
                        .find(|(spoken, _)| *spoken == button.full_words())
                        .unwrap();
                    assert!(button.name.is_empty() || button.name == *name, "{button:?}");
                }
                let names = named(&toolbar).join(", ");
                if seen.last() != Some(&names) {
                    seen.push(names);
                }
                narrowing.push(toolbar);
            }
            let steps = steps.iter().map(|names| names.join(", "));
            assert_eq!(seen, steps.collect::<Vec<_>>(), "{choice} at {text_size}");
            for (width, before) in widths.iter().zip(&narrowing).rev() {
                h.resize(*width);
                assert_eq!(h.toolbar(), *before, "back at {width} with {choice}");
            }
        }
    }
}

/// Names show from the very width at which every button and they fit, and one
/// change of the width settles at once.
#[test]
fn names_show_from_the_width_they_fit() {
    let h = Harness::new();
    for text_size in [12.0, 16.0] {
        h.0.set_text_size(text_size);
        h.choose("all");
        h.resize(2000);
        let wide = h.toolbar();
        let outside = 2000.0 - (wide.last().unwrap().end - wide[0].start);
        let extra = |names: &[&str]| {
            wide.iter()
                .filter(|button| names.contains(&&*button.name))
                .map(|button| button.end - button.start - ICON)
                .sum::<f32>()
        };
        for (choice, names, fewer) in [
            ("all", &ALL[..], &MAIN[..]),
            ("all", &MAIN, &[]),
            ("main", &MAIN, &[]),
        ] {
            h.choose(choice);
            let least = outside + BUTTONS.len() as f32 * SLOT + extra(names);
            let least = least.ceil() as u32;
            for (width, expected) in [(least, names), (least - 2, fewer), (least, names)] {
                h.0.window().set_size(slint::PhysicalSize::new(width, 600));
                slint::platform::update_timers_and_animations();
                assert_eq!(
                    named(&h.toolbar()),
                    expected,
                    "{choice} at {width} and {text_size}"
                );
            }
        }
    }
}

/// A title bar of the window's own takes room from the names, not from the
/// buttons beside them.
#[test]
fn window_buttons_leave_the_names_less_room() {
    let h = Harness::new();
    h.choose("all");
    let names_at = |width| {
        h.resize(width);
        h.0.global::<WindowChrome>().set_window_width(width as f32);
        h.settle();
        named(&h.toolbar()).len()
    };
    let least = |from: u32| {
        (from..2000)
            .find(|width| names_at(*width) == ALL.len())
            .unwrap()
    };
    let without = least(1100);
    let chrome = h.0.global::<WindowChrome>();
    chrome.set_platform("windows".into());
    chrome.set_integrated(true);
    let with = least(without);
    // Three buttons of 46 px and 8 px, but for the toolbar's own 14 px.
    assert_eq!(with - without, 3 * 46 + 8 - 14);
}

/// A draft has Delete alone, and what it hides takes no room for a name.
#[test]
fn a_draft_shows_the_name_of_delete() {
    let h = Harness::new();
    h.0.global::<ReaderUi>().set_selected_is_draft(true);
    h.choose("icons");
    let icons = h.toolbar();
    for choice in ["main", "all"] {
        h.choose(choice);
        let toolbar = h.sound_toolbar(choice);
        assert_eq!(named(&toolbar), ["Delete"]);
        let delete = |toolbar: &[Button]| {
            let is_delete = |button: &&Button| button.full_words() == "Move to trash";
            toolbar.iter().find(is_delete).unwrap().end
        };
        assert_eq!(delete(&toolbar), delete(&icons), "{choice}");
    }
}

/// Who controls the app by voice reads a name aloud to press its button, so
/// the name that shows is in the one that is spoken (WCAG 2.5.3). Only Delete
/// needs another than with its icon alone, and says its full words after it.
#[test]
fn a_name_that_shows_is_in_the_spoken_one() {
    let h = Harness::new();
    for for_good in [false, true] {
        let limits = h.0.global::<MailLimitsUi>();
        let mut selected = limits.get_selected();
        selected.deletes_for_good = for_good;
        limits.set_selected(selected);
        let words = if for_good {
            "Delete permanently"
        } else {
            "Move to trash"
        };
        h.choose("icons");
        let icons = toolbar_buttons::at_the_top(h.0.window());
        let delete = icons.iter().position(|button| button.spoken == words);
        let delete = delete.expect(words);
        assert!(icons.iter().all(|button| button.description.is_empty()));

        h.choose("all");
        let toolbar = toolbar_buttons::at_the_top(h.0.window());
        assert_eq!(named(&toolbar), ALL);
        for (index, (button, icon)) in toolbar.iter().zip(&icons).enumerate() {
            let (spoken, name) = (button.spoken.to_lowercase(), button.name.to_lowercase());
            assert!(spoken.contains(&name), "{button:?}");
            if index == delete {
                assert_eq!((&*button.spoken, &*button.description), ("Delete", words));
            } else {
                assert_eq!(button.spoken, icon.spoken);
                assert_eq!(button.description, "");
            }
        }
    }
}

/// A phone's layout has icons alone, however wide it is.
#[test]
fn phones_show_no_names() {
    let h = Harness::new();
    h.0.set_compact(true);
    h.choose("all");
    for width in [390, 700, 1600] {
        h.resize(width);
        assert_eq!(named(&h.toolbar()), [""; 0], "at {width}");
    }
}

/// Tab goes through the buttons in the same order with names as without.
#[test]
fn tab_visits_the_buttons_in_the_same_order() {
    let h = Harness::new();
    let round = || {
        let window = WindowInner::from_pub(h.0.window());
        let focus = || {
            let item = window.focus_item.borrow().upgrade()?;
            let mut item = Some(item);
            while let Some(current) = item {
                if current.accessible_role() == AccessibleRole::Button {
                    // The message has a Reply of its own below its text.
                    let top = current.map_to_window(current.geometry().origin).y;
                    if top > 60.0 {
                        return None;
                    }
                    let says = |what| current.accessible_string_property(what);
                    return says(AccessibleStringProperty::Description)
                        .filter(|description| !description.is_empty())
                        .or_else(|| says(AccessibleStringProperty::Label))
                        .map(|words| words.to_string());
                }
                item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
            }
            None
        };
        let mut visited = Vec::new();
        for _ in 0..60 {
            let text = slint::SharedString::from(Key::Tab);
            for event in [
                WindowEvent::KeyPressed { text: text.clone() },
                WindowEvent::KeyReleased { text },
            ] {
                h.0.window().dispatch_event(event);
            }
            slint::platform::update_timers_and_animations();
            if let Some(label) = focus()
                && !visited.contains(&label)
                && BUTTONS.iter().any(|(spoken, _)| *spoken == label)
            {
                visited.push(label);
            }
        }
        // Each round starts where the last one ended.
        let close = visited.iter().position(|label| label == CLOSE);
        visited.rotate_left(close.expect("Tab reaches Close"));
        visited
    };
    let icons = round();
    assert!(icons.len() > 8, "{icons:?}");
    h.choose("all");
    assert_eq!(round(), icons);
}
