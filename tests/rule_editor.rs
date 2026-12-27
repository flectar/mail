//! The rule editor opens over Settings for a rule wherever it runs, and its
//! buttons stay inside it at desktop and phone sizes, and on a desktop whose
//! labels don't fit side by side, where they stack in one order.

use i_slint_core::accessibility::AccessibleStringProperty;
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

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
    import { MailRules, RuleActionRow, RuleConditionRow } from "../ui/rules.slint";
    export { MailRules, RuleActionRow, RuleConditionRow }

    export component RuleEditorHarness inherits Window {
        in property <bool> compact;

        SettingsDialog {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            settings_tab: "Rules";
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The element whose accessible label is exactly `label`, scrolled into
/// view or not.
fn labelled(ui: &RuleEditorHarness, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The element inside `root` whose accessible label is exactly `label`,
/// scrolled into view or not. Settings behind the editor has buttons of the
/// same names.
fn labelled_in(root: &ItemRc, label: &str) -> Option<ItemRc> {
    root.visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The open editor, the group Settings labels with its title.
fn open_editor(ui: &RuleEditorHarness) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let title = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() == AccessibleRole::Groupbox
            && matches!(title.as_deref(), Some("New rule" | "Edit rule"))
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Where the rule runs, as MailRules gives it, with why when it runs in the
/// app: the longest reason, on a phone, makes the tallest editor.
const PLACES: [(&str, &str); 6] = [
    ("", ""),
    ("server", ""),
    ("some", ""),
    ("app", ""),
    ("app", "pattern"),
    ("app", "name"),
];

#[test]
fn editor_opens_for_every_place_with_its_buttons_inside() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = RuleEditorHarness::new().unwrap();
    ui.show().unwrap();
    let draw = || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            let size = window.size();
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
    };
    let rules = ui.global::<MailRules>();
    rules.set_conditions(ModelRc::new(VecModel::from(vec![RuleConditionRow {
        field: 0,
        header: "".into(),
        op: 0,
        value: "news@example.com".into(),
    }])));
    rules.set_actions(ModelRc::new(VecModel::from(vec![RuleActionRow {
        kind: 2,
        target: 0,
    }])));
    rules.set_name("Newsletters".into());

    for (width, height, compact) in [
        (1320, 800, false),
        (1000, 640, false),
        (390, 844, true),
        (320, 568, true),
    ] {
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        ui.set_compact(compact);
        // The editor is centered, as wide as it can be up to 640 px.
        let editor_width = 640.0_f32.min(width as f32 - 24.0);
        let left = (width as f32 - editor_width) / 2.0;
        let right = left + editor_width;
        for (editing_id, buttons) in [
            (0, &["Run on Inbox…", "Cancel", "Save rule"][..]),
            (
                6,
                &["Run on Inbox…", "Delete rule", "Cancel", "Save rule"][..],
            ),
        ] {
            for (place, why) in PLACES {
                let case = format!("{width}x{height}, rule {editing_id}, place {place:?} {why:?}");
                rules.set_editing_id(editing_id);
                rules.set_place(place.into());
                rules.set_place_why(why.into());
                rules.set_editing(true);
                draw();
                // Its first condition's heading, near its top, is drawn
                // only when the editor has the room to show it.
                let heading = labelled(&ui, "When new mail meets")
                    .unwrap_or_else(|| panic!("the editor opens at {case}"));
                assert!(heading.is_visible(), "the editor shows at {case}");
                let editor =
                    open_editor(&ui).unwrap_or_else(|| panic!("the editor opens at {case}"));
                for label in buttons {
                    let button = labelled_in(&editor, label)
                        .unwrap_or_else(|| panic!("{label} is in the editor at {case}"));
                    let geometry = button.geometry();
                    let origin = button.map_to_window(geometry.origin);
                    assert!(
                        origin.x >= left - 0.5 && origin.x + geometry.width() <= right + 0.5,
                        "{label} at {}..{} stays inside the editor's {left}..{right} at {case}",
                        origin.x,
                        origin.x + geometry.width(),
                    );
                }
                rules.set_editing(false);
                draw();
            }
        }
    }

    // The note on a rule that an AI agent wrote wraps inside the editor,
    // above the rule, and goes with the agent's rule.
    let note = "A desktop assistant with a long name of its own wrote this rule. Check it, and \
                save it only if it's right.";
    rules.set_editing_id(0);
    for (width, height, compact) in [(1320, 800, false), (390, 844, true), (320, 568, true)] {
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        ui.set_compact(compact);
        rules.set_review_note(note.into());
        rules.set_editing(true);
        draw();
        let editor = open_editor(&ui).expect("the editor opens with a note");
        let shown = labelled_in(&editor, note).expect("the note is in the editor");
        assert!(shown.is_visible(), "the note shows at {width}x{height}");
        // Screen readers say it as it comes.
        assert_eq!(
            shown
                .accessible_string_property(AccessibleStringProperty::LiveRegion)
                .as_deref(),
            Some("polite")
        );
        let bottom = shown.map_to_window(shown.geometry().origin).y + shown.geometry().height();
        let heading = labelled_in(&editor, "When new mail meets").unwrap();
        let conditions = heading.map_to_window(heading.geometry().origin).y;
        assert!(
            shown.geometry().height() >= 34.0 && bottom < conditions,
            "the note ends at {bottom}, over the conditions at {conditions}, at {width}x{height}"
        );
        rules.set_review_note("".into());
        draw();
        assert!(labelled_in(&editor, note).is_none());
        rules.set_editing(false);
        draw();
    }

    // Large text on a desktop makes the four labels wider than the editor,
    // as a long translation does, so the buttons stack in the editor's full
    // 640 px, Save rule on top and Cancel at the bottom, with Delete rule just
    // above Cancel.
    ui.window().set_size(slint::PhysicalSize::new(1320, 800));
    ui.set_compact(false);
    WindowInner::from_pub(ui.window())
        .context()
        .set_platform_default_font_size(Some(LogicalLength::new(24.0)));
    let (left, right) = (340.0, 980.0);
    rules.set_editing_id(6);
    rules.set_place("".into());
    rules.set_place_why("".into());
    rules.set_editing(true);
    draw();
    let editor = open_editor(&ui).expect("the editor opens with large text");
    let stack = ["Save rule", "Run on Inbox…", "Delete rule", "Cancel"];
    let mut tops = Vec::new();
    for label in stack {
        let button = labelled_in(&editor, label)
            .unwrap_or_else(|| panic!("{label} is in the editor with large text"));
        let geometry = button.geometry();
        let origin = button.map_to_window(geometry.origin);
        assert!(
            origin.x >= left - 0.5 && origin.x + geometry.width() <= right + 0.5,
            "{label} at {}..{} stays inside the editor's {left}..{right} with large text",
            origin.x,
            origin.x + geometry.width(),
        );
        tops.push(origin.y);
    }
    assert!(
        tops.is_sorted_by(|above, below| above < below),
        "the buttons stack, Save rule first, with large text: {tops:?}",
    );
    // Tab and screen readers meet them in the same order. Each label's first
    // element in the tree is the stack's: the hidden row that measures the
    // labels comes after it. The bottom of the stack can be scrolled out of
    // view, so this doesn't ask for it to be shown.
    let mut read = Vec::new();
    editor.visit_descendants(|item| {
        if let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && stack.contains(&label.as_str())
            && !read.contains(&label)
        {
            read.push(label);
        }
        ControlFlow::<()>::Continue(())
    });
    assert_eq!(read, stack, "the stack in reading order with large text");
}

/// Of a rule that an AI agent wrote, the user sees every condition to its last
/// letter, also where a field is too narrow for it (#1020).
#[test]
fn an_agents_rule_shows_long_texts_whole_under_their_fields() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = RuleEditorHarness::new().unwrap();
    ui.show().unwrap();
    let rules = ui.global::<MailRules>();
    rules.set_name("Bills".into());
    rules.set_actions(ModelRc::new(VecModel::from(vec![RuleActionRow {
        kind: 2,
        target: 0,
    }])));
    rules.set_editing(true);
    // The editor draws a condition on `field` with this header and value, for
    // the user to check.
    let draw = |field: i32, header: &str, value: &str| {
        rules.set_conditions(ModelRc::new(VecModel::from(vec![RuleConditionRow {
            field,
            header: header.into(),
            op: if field == 7 { 2 } else { 0 },
            value: value.into(),
        }])));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let size = window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    };
    // Where a text that is on the screen whole starts and ends.
    let whole = |text: &str| {
        let shown = open_editor(&ui)?.visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.is_visible() && label.as_deref() == Some(text) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })?;
        let size = shown.geometry().size;
        let start = shown.map_to_window(shown.geometry().origin);
        Some((start, start + size.to_vector()))
    };
    let note = "Claude wrote this rule. Check it, and save it only if it's right.";
    let unbroken = "abcdefghij".repeat(100);
    let spaced = format!("invoice{}and more", " ".repeat(600));
    let hebrew = "חשבונית חודשית ".repeat(20);
    let header = "X-Department-Of-Invoices-And-Receipts-For-The-Whole-Of-The-Year-";

    // Tall enough for all of the editor.
    for (width, height, compact) in [(1320, 1400, false), (390, 2400, true)] {
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        ui.set_compact(compact);
        for (field, text) in [
            (4, unbroken.as_str()),
            (4, &spaced),
            (4, &hebrew),
            (7, header),
        ] {
            let case = format!("{text:.20} at {width}x{height}");
            // Two texts of the most characters there may be, which differ
            // only in the last one.
            let most = if field == 7 { 63 } else { 999 };
            let cut = text.chars().take(most).collect::<String>();
            let ends = [format!("{cut}1"), format!("{cut}8")];
            let [first, second] = ends.each_ref().map(|text| {
                let conditions = if field == 7 {
                    (text.as_str(), "yes")
                } else {
                    ("", text.as_str())
                };
                rules.set_review_note("".into());
                draw(field, conditions.0, conditions.1);
                assert!(whole(text).is_none(), "the user wrote {case}");
                rules.set_review_note(note.into());
                let pixels = draw(field, conditions.0, conditions.1);
                let place = whole(text).unwrap_or_else(|| panic!("{case} shows whole"));
                (pixels, place)
            });
            let (start, end) = first.1;
            assert_eq!(second.1, (start, end), "{case}");
            assert!(
                start.x >= 0.0 && end.x <= width as f32 && end.y <= height as f32,
                "{case} is at {start:?} to {end:?}"
            );
            // So the last character is on the screen.
            let differs = (start.y as usize..end.y as usize).any(|y| {
                let row = y * width as usize;
                let line = row + start.x as usize..row + end.x as usize;
                first.0[line.clone()] != second.0[line]
            });
            assert!(differs, "{case} shows its last character");
        }
        // One that its field shows is there once.
        draw(4, "", "invoice");
        assert!(whole("invoice").is_none());
    }
}
