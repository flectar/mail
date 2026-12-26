//! An input method that replaces text gives a deletion and then the new text.
//! The field gets both as one edit (patches/slint-winit, 0029).

use i_slint_core::SharedString;
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use std::cell::RefCell;
use std::rc::Rc;

#[path = "../crates/i-slint-backend-winit/surrounding_deletion.rs"]
mod surrounding_deletion;

use surrounding_deletion::SurroundingDeletion;

slint::slint! {
    #[edition = "1.19"]
    export component FieldsHarness inherits Window {
        in-out property <string> text <=> field.text;
        out property <string> preedit: field.preedit-text;
        in-out property <string> other-text <=> other.text;
        callback edited(string);
        public function focus-field(anchor: int, cursor: int) {
            field.focus();
            field.set-selection-offsets(anchor, cursor);
        }
        public function focus-other() { other.focus(); }

        VerticalLayout {
            field := TextInput { edited => { root.edited(self.text); } }
            other := TextInput { }
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The fields, what the first one said it holds after each edit, and the backend's part.
struct Harness {
    ui: FieldsHarness,
    edits: Rc<RefCell<Vec<SharedString>>>,
    deletion: SurroundingDeletion,
}

impl Harness {
    fn new(text: &str, anchor: usize, cursor: usize) -> Self {
        // A test's thread keeps the first one it gets.
        let _ = slint::platform::set_platform(Box::new(Headless));
        let ui = FieldsHarness::new().unwrap();
        ui.set_text(text.into());
        ui.show().unwrap();
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        ui.invoke_focus_field(anchor as i32, cursor as i32);
        let edits = Rc::new(RefCell::new(Vec::new()));
        let seen = edits.clone();
        ui.on_edited(move |text| seen.borrow_mut().push(text));
        Self {
            ui,
            edits,
            deletion: SurroundingDeletion::default(),
        }
    }

    fn dispatch(&self, event: InternalKeyEvent) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(event));
    }

    fn delete(&self, before: usize, after: usize) {
        let window = WindowInner::from_pub(self.ui.window());
        self.deletion.keep(window, before, after);
    }

    fn commit(&self, text: &str) {
        let window = WindowInner::from_pub(self.ui.window());
        if let Some(event) = self.deletion.commit(window, text.into()) {
            self.dispatch(event);
        }
    }

    /// Any other event, or the end of the events at hand.
    fn finish(&self) {
        let window = WindowInner::from_pub(self.ui.window());
        if let Some(event) = self.deletion.delete(window) {
            self.dispatch(event);
        }
        assert!(!self.deletion.is_kept());
    }

    fn edits(&self) -> Vec<SharedString> {
        self.edits.take()
    }
}

#[test]
fn a_deletion_and_the_commit_after_it_are_one_edit() {
    let fields = Harness::new("a ㅎ b", 5, 5);
    fields.delete("ㅎ".len(), 0);
    assert!(fields.edits().is_empty());
    fields.commit("하");
    assert_eq!(fields.edits(), ["a 하 b"]);
    fields.finish();
    assert!(fields.edits().is_empty());
    // The cursor is behind the syllable, which grows once more.
    fields.delete("하".len(), 0);
    fields.commit("한");
    fields.commit(".");
    assert_eq!(fields.edits(), ["a 한 b", "a 한. b"]);
}

#[test]
fn the_same_text_once_more_is_no_edit() {
    let fields = Harness::new("a 한 b", 5, 5);
    fields.delete("한".len(), 0);
    fields.commit("한");
    fields.finish();
    assert!(fields.edits().is_empty());
    fields.commit(".");
    assert_eq!(fields.edits(), ["a 한. b"]);
    // With a letter selected, or one more taken, something changes.
    for (anchor, cursor, before) in [(2, 5, 0), (5, 5, 4)] {
        fields.ui.set_text("a 한 b".into());
        fields.ui.invoke_focus_field(anchor, cursor);
        fields.delete(before, 0);
        fields.commit("한");
        assert_eq!(fields.edits().len(), 1);
    }
}

#[test]
fn the_selection_goes_with_the_text_around_it() {
    for (anchor, cursor) in [(3, 5), (5, 3)] {
        let fields = Harness::new("0123456789", anchor, cursor);
        fields.delete(1, 2);
        fields.commit("x");
        assert_eq!(fields.edits(), ["01x789"]);
    }
}

#[test]
fn a_deletion_alone_still_happens() {
    let fields = Harness::new("a ㅎ b", 5, 5);
    fields.delete("ㅎ".len(), 0);
    fields.finish();
    assert_eq!(fields.edits(), ["a  b"]);
    fields.delete(1, 1);
    fields.commit("");
    assert_eq!(fields.edits(), ["ab"]);
}

#[test]
fn a_preedit_comes_after_the_deletion_as_an_edit_of_its_own() {
    let fields = Harness::new("a u", 3, 3);
    fields.delete(1, 0);
    fields.finish();
    fields.dispatch(InternalKeyEvent {
        event_type: KeyEventType::UpdateComposition,
        preedit_text: "ü".into(),
        ..Default::default()
    });
    assert_eq!(fields.edits(), ["a "]);
    assert_eq!(fields.ui.get_preedit(), "ü");
    fields.commit("ü");
    assert_eq!(fields.edits(), ["a ü"]);
}

#[test]
fn a_deletion_is_not_used_once_something_else_changed() {
    // Another cursor, another text, another field.
    let changes: [fn(&FieldsHarness); 3] = [
        |ui| ui.invoke_focus_field(1, 1),
        |ui| ui.set_text("uvwxyz".into()),
        |ui| ui.invoke_focus_other(),
    ];
    let fields = Harness::new("", 0, 0);
    for change in changes {
        for commits in [false, true] {
            fields.ui.set_text("abcdef".into());
            fields.ui.set_other_text("abcdef".into());
            fields.ui.invoke_focus_field(4, 4);
            fields.delete(2, 0);
            change(&fields.ui);
            let (text, other) = (fields.ui.get_text(), fields.ui.get_other_text());
            if commits {
                fields.commit("-");
            } else {
                fields.finish();
            }
            let now = [fields.ui.get_text(), fields.ui.get_other_text()];
            let added = usize::from(commits);
            let now = now[0].to_string() + &now[1];
            assert_eq!(now.len(), text.len() + other.len() + added);
            assert_eq!(now.replace('-', ""), format!("{text}{other}"));
        }
    }
}
