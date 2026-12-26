//! The Move to picker: arrows steer the list past its headings while the
//! search field keeps the typing, and a choice or a dismissal closes it.
use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MoveDialog, MovePickerUi } from "../ui/dialogs/move-dialog.slint";
    import { WhenDialog, WhenUi } from "../ui/dialogs/when-dialog.slint";
    export { MovePickerUi, MoveTargetRow } from "../ui/dialogs/move-dialog.slint";
    export { WhenChoice, WhenUi } from "../ui/dialogs/when-dialog.slint";
    export { PopupMenuSpace } from "../ui/components/popup-menu.slint";
    export { Shortcuts } from "../ui/shortcuts.slint";

    export component MoveDialogHarness inherits Window {
        width: 600px;
        height: 560px;
        // A text field has the cursor, and a phone shows its keyboard.
        out property <bool> typing: TextInputInterface.text-input-focused;
        // A menu that opens the picker.
        if !MovePickerUi.open : TouchArea {
            clicked => { MovePickerUi.open = true; }
        }
        if MovePickerUi.open : MoveDialog {
            width: parent.width;
            height: parent.height;
        }
        if WhenUi.open : WhenDialog {
            width: parent.width;
            height: parent.height;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn row(key: i32, kind: &str, label: &str) -> MoveTargetRow {
    MoveTargetRow {
        key,
        kind: kind.into(),
        label: label.into(),
        ..Default::default()
    }
}

/// Recent folders, then every folder, as Rust lists them.
fn rows() -> Vec<MoveTargetRow> {
    vec![
        row(-1, "recent", ""),
        row(4, "folder", "Receipts"),
        row(-1, "folders", ""),
        row(0, "archive", "Archive"),
        row(1, "spam", "Spam"),
        row(4, "folder", "Receipts"),
        row(5, "folder", "Travel"),
    ]
}

struct Picker {
    ui: MoveDialogHarness,
    window: Rc<MinimalSoftwareWindow>,
    chosen: Rc<RefCell<Vec<i32>>>,
    searches: Rc<RefCell<Vec<String>>>,
}

impl Picker {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = MoveDialogHarness::new().unwrap();
        let chosen = Rc::new(RefCell::new(Vec::new()));
        let searches = Rc::new(RefCell::new(Vec::new()));
        let picker = ui.global::<MovePickerUi>();
        let record = chosen.clone();
        picker.on_choose(move |key| record.borrow_mut().push(key));
        let record = searches.clone();
        picker.on_search(move |query| record.borrow_mut().push(query.into()));
        picker.set_rows(ModelRc::new(VecModel::from(rows())));
        ui.show().unwrap();
        Self {
            ui,
            window,
            chosen,
            searches,
        }
    }

    /// Opens the picker and lets it build, as a frame would.
    fn open(&self) {
        self.ui.global::<MovePickerUi>().set_open(true);
        self.draw();
    }

    fn draw(&self) {
        self.window.request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); 600 * 560];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 600);
        });
    }

    fn is_open(&self) -> bool {
        self.ui.global::<MovePickerUi>().get_open()
    }

    fn press(&self, key: impl Into<slint::SharedString>) {
        let text = key.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn click(&self, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn touch(&self, x: f32, y: f32, phase: TouchPhase) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
    }

    fn chosen(&self) -> Vec<i32> {
        std::mem::take(&mut *self.chosen.borrow_mut())
    }
}

/// The card is 440px wide and centered; seven rows of 34px under 124px of
/// title, search field and padding make it 362px tall. Its list starts
/// 108px down, after the 12px padding, the 40px title row, the 36px field
/// and two 10px gaps, and the rows 4px further.
const CARD_TOP: f32 = (560.0 - 362.0) / 2.0;
fn row_center(index: usize) -> f32 {
    CARD_TOP + 108.0 + 4.0 + 34.0 * index as f32 + 17.0
}

#[test]
fn arrows_skip_headings_and_return_moves_to_the_highlighted_folder() {
    let picker = Picker::new();

    picker.open();
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [4], "the first folder starts highlighted");
    assert!(!picker.is_open(), "a choice closes the picker");

    picker.open();
    picker.press(Key::DownArrow);
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [0], "down passes the All folders heading");

    picker.open();
    let (down, up) = (Key::DownArrow, Key::UpArrow);
    for key in [down, down, up, up, up] {
        picker.press(key);
    }
    picker.press(Key::Return);
    assert_eq!(
        picker.chosen(),
        [4],
        "up passes the heading back and stops at the first folder"
    );

    picker.open();
    picker.press(Key::PageDown);
    picker.press(Key::PageDown);
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [5], "page down stops at the last folder");

    picker.open();
    picker.press("t");
    assert_eq!(
        *picker.searches.borrow(),
        ["t"],
        "letters reach the search field"
    );
    assert!(picker.is_open());
    assert!(picker.chosen().is_empty());
}

#[test]
fn escape_close_and_clicks_outside_dismiss_without_moving() {
    let picker = Picker::new();

    picker.open();
    picker.press(Key::Escape);
    assert!(!picker.is_open(), "escape closes the picker");

    picker.open();
    picker.click(100.0, CARD_TOP + 30.0);
    assert!(picker.is_open(), "a click on the card itself keeps it open");
    picker.click(20.0, 20.0);
    assert!(!picker.is_open(), "a click outside the card closes it");

    picker.open();
    // The close button ends the title row, inside the card's 12px padding.
    picker.click(300.0 + 220.0 - 12.0 - 20.0, CARD_TOP + 12.0 + 20.0);
    assert!(!picker.is_open(), "the close button closes the picker");
    assert!(picker.chosen().is_empty(), "dismissing moves nothing");

    picker.open();
    picker.press(Key::Backtab);
    picker.press(Key::Return);
    assert!(!picker.is_open(), "Return presses the close button");
    assert!(picker.chosen().is_empty(), "and chooses no folder");

    picker.open();
    picker.click(300.0, row_center(4));
    assert_eq!(picker.chosen(), [1], "a click moves to the folder clicked");
    assert!(!picker.is_open());
    picker.open();
    picker.click(300.0, row_center(2));
    assert!(picker.is_open(), "a heading is not a folder to move to");
    assert!(picker.chosen().is_empty());
}

#[test]
fn a_finger_marks_no_folder() {
    let picker = Picker::new();
    let (x, y) = (300.0, row_center(4));
    picker.touch(x, y, TouchPhase::Started);
    picker.touch(x, y, TouchPhase::Ended);
    assert!(picker.is_open());
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [4], "the first folder keeps the mark");

    picker.open();
    picker.touch(x, y, TouchPhase::Started);
    picker.touch(x, y, TouchPhase::Cancelled);
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [4], "also when a finger scrolls");

    let point = |x, y| {
        let position = slint::LogicalPosition::new(x, y);
        let window = picker.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        slint::platform::update_timers_and_animations();
    };
    picker.open();
    point(x, y);
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [1], "a mouse marks the one it points at");

    picker.open();
    point(x, y);
    picker.press(Key::UpArrow);
    point(x + 1.0, y);
    picker.press(Key::Return);
    assert_eq!(
        picker.chosen(),
        [0],
        "while it rests there the keys move on"
    );

    picker.open();
    point(x, y);
    picker.press(Key::UpArrow);
    point(x, row_center(2));
    point(x, y);
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [1], "until it comes to the folder again");
}

/// The keyboard on the screen of a phone or a tablet would cover the folders, so there
/// the search field waits for a tap. With a keyboard attached, its keys still move
/// through the folders and search right away.
#[test]
fn on_a_touch_screen_the_search_field_waits_for_a_tap() {
    let picker = Picker::new();
    picker.ui.global::<PopupMenuSpace>().set_touch(true);
    picker
        .ui
        .global::<Shortcuts>()
        .on_types(|text| text.chars().all(char::is_alphanumeric));

    picker.open();
    assert!(!picker.ui.get_typing(), "the list has the focus");
    picker.press(Key::Return);
    assert!(picker.is_open(), "no folder is marked for fingers");
    assert!(picker.chosen().is_empty());
    picker.press(Key::DownArrow);
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [4], "an arrow marks the first one");

    let folders = picker.ui.global::<MovePickerUi>();
    let list = |rows| folders.set_rows(ModelRc::new(VecModel::from(rows)));
    picker.open();
    picker.press("t");
    picker.press("r");
    assert_eq!(*picker.searches.borrow(), ["t", "tr"], "letters search");
    assert!(picker.ui.get_typing(), "and go on in the search field");
    list(vec![row(5, "folder", "Travel")]);
    slint::platform::update_timers_and_animations();
    picker.press(Key::Return);
    assert_eq!(picker.chosen(), [5], "Return takes the first match");
    assert!(!picker.is_open());

    folders.set_query("".into());
    list(rows());
    picker.open();
    // The search field follows the title row.
    picker.click(300.0, CARD_TOP + 12.0 + 40.0 + 10.0 + 18.0);
    assert!(picker.ui.get_typing(), "a tap puts the cursor in it");
    picker.press(Key::Escape);

    list(vec![row(0, "new-folder", "")]);
    picker.open();
    picker.press(Key::DownArrow);
    picker.press(Key::Return);
    picker.open();
    assert!(picker.ui.get_typing(), "a new folder needs its name");
    picker.press(Key::Escape);
    assert!(
        picker.is_open() && !picker.ui.get_typing(),
        "Cancel leads back to the list"
    );
}

/// Snooze marks its times as this picker marks its folders.
#[test]
fn on_a_touch_screen_snooze_marks_no_time() {
    let picker = Picker::new();
    let chosen = Rc::new(Cell::new(None));
    let record = chosen.clone();
    let times = picker.ui.global::<WhenUi>();
    times.on_choose(move |index| record.set(Some(index)));
    times.set_choices(ModelRc::new(VecModel::from(vec![WhenChoice::default(); 2])));

    times.set_open(true);
    picker.draw();
    picker.press(Key::Return);
    assert_eq!(chosen.take(), Some(0), "the first time starts highlighted");

    picker.ui.global::<PopupMenuSpace>().set_touch(true);
    times.set_open(true);
    picker.draw();
    picker.press(Key::Return);
    assert!(times.get_open(), "no time is marked for fingers");
    assert_eq!(chosen.take(), None);
    picker.press(Key::DownArrow);
    picker.press(Key::Return);
    assert_eq!(chosen.take(), Some(0), "an arrow marks the first one");
}
