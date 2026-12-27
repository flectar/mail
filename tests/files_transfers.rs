//! The list of transfers over the Files view: what its entries say and offer,
//! and where the keyboard is after something was chosen.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, SharedString, VecModel};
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
    import { FilesView, FilesUi } from "../ui/views/files-view.slint";
    import { OperationRow } from "../ui/views/transfers-page.slint";
    export { FilesUi, OperationRow }

    export component TransfersHarness inherits Window {
        in property <bool> phone: false;
        FilesView {
            width: root.phone ? 390px : 1200px;
            height: root.phone ? 780px : 800px;
            available-width: root.phone ? 390px : 1200px;
            compact: root.phone;
        }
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

struct Stage {
    app: TransfersHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Stage {
    fn draw(&self) -> Vec<Rgb8Pixel> {
        self.clock.set(self.clock.get() + Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let size = self.app.window().size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    /// The visible labels, in the order of the view.
    fn labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && let Some(label) =
                    item.accessible_string_property(AccessibleStringProperty::Label)
                && !label.is_empty()
            {
                labels.push(label.to_string());
            }
            ControlFlow::<()>::Continue(())
        });
        labels
    }

    fn says(&self, text: &str) -> bool {
        self.labels().iter().any(|label| label.contains(text))
    }

    /// The visible buttons whose label `fits`. A text inside one has a label
    /// of its own, so labels alone count twice.
    fn buttons(&self, fits: impl Fn(&str) -> bool) -> Vec<ItemRc> {
        let mut found = Vec::new();
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|text| fits(&text))
                && item.accessible_role() == i_slint_core::items::AccessibleRole::Button
            {
                found.push(item.clone());
            }
            ControlFlow::<()>::Continue(())
        });
        found
    }

    /// The last visible button with this label, which is the one on top.
    fn item(&self, label: &str) -> Option<ItemRc> {
        self.buttons(|text| text == label).pop()
    }

    fn press(&self, label: &str) {
        self.item(label)
            .unwrap_or_else(|| panic!("no “{label}” in {:?}", self.labels()))
            .accessible_action(&AccessibilityAction::Default);
        self.draw();
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.app.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }

    fn click(&self, label: &str) {
        let button = self.item(label).unwrap();
        let place = button.geometry();
        let corner = button.map_to_window(place.origin);
        let position = slint::LogicalPosition::new(
            corner.x + place.width() / 2.,
            corner.y + place.height() / 2.,
        );
        let window = self.app.window();
        let button = slint::platform::PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        window.dispatch_event(WindowEvent::PointerExited);
        self.draw();
    }

    /// Whether what has the focus shows it. Any key makes it do so.
    fn shows_focus(&self) -> bool {
        let before = self.draw();
        self.key(Key::Shift);
        self.draw() == before
    }

    /// The label of what has the focus.
    fn focused(&self) -> String {
        let window = WindowInner::from_pub(self.app.window());
        let mut item = window.focus_item.borrow().upgrade();
        while let Some(at) = item {
            let label = at.accessible_string_property(AccessibleStringProperty::Label);
            if let Some(label) = label.filter(|label| !label.is_empty()) {
                return label.to_string();
            }
            item = at.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        String::new()
    }
}

fn change(id: i32, action: &str, name: &str, state: &str, error: &str) -> OperationRow {
    let (stem, extension) = name.split_at(name.rfind('.').unwrap());
    OperationRow {
        id: id.to_string().into(),
        action: action.into(),
        folder: "/Garden".into(),
        name: name.into(),
        stem: stem.into(),
        extension: extension.into(),
        state: state.into(),
        error: error.into(),
        ..Default::default()
    }
}

const REFUSED: &str = "The storage has changed in the meantime.";

#[test]
fn transfers_keep_the_keyboard_and_say_what_waits() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let app = TransfersHarness::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(1200, 800));
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = sent.clone();
    let files = app.global::<FilesUi>();
    files.on_command(move |action, a, _| {
        if !matches!(action.as_str(), "worker" | "progress") {
            log.borrow_mut().push(format!("{action} {a}"));
        }
    });
    app.show().unwrap();
    app.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let stage = Stage {
        app: app.clone_strong(),
        window,
        clock,
    };
    let show = |rows: Vec<OperationRow>| {
        files.set_review_needed(rows.iter().any(|row| row.state == "uncertain"));
        files.set_operations(ModelRc::new(VecModel::from(rows)));
    };
    // What src/files_controller.rs does while a change is worked on, and when
    // it is back.
    let work = || {
        files.set_busy(true);
        stage.draw();
    };
    let back = |rows: Vec<OperationRow>, focus: &str| {
        files.set_transfer_focus(focus.into());
        files.set_transfer_focus_revision(files.get_transfer_focus_revision() + 1);
        show(rows);
        files.set_busy(false);
        stage.draw();
    };
    let review = "A change that needs review may have gone through.";
    let first = |state, error| change(3, "rename", "plan.ods", state, error);
    let second = |state| change(2, "upload", "bill.pdf", state, "");
    let done = || change(1, "delete", "old.txt", "completed", "");

    // With nothing in it the page says so.
    files.set_transfers_open(true);
    stage.draw();
    assert!(stage.says("No transfers yet"));
    stage.key(Key::Escape);
    assert!(!files.get_transfers_open());

    for phone in [false, true] {
        app.set_phone(phone);
        let (width, height) = if phone { (390, 780) } else { (1200, 800) };
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        show(vec![first("queued", ""), second("uncertain"), done()]);
        files.set_transfers_open(true);
        stage.draw();
        assert!(!stage.says("No transfers yet"));
        assert!(stage.says("Rename · /Garden · Queued"));
        assert!(stage.says(review));
        // Each button names its file, and what is done has none.
        let buttons = |of: &str| stage.buttons(|label| label.ends_with(of)).len();
        assert_eq!((buttons("plan.ods"), buttons("bill.pdf")), (2, 2));
        assert_eq!(buttons("old.txt"), 0);

        // Refused, the change says why, and Return tries it again.
        stage.press("Resume, plan.ods");
        assert_eq!(sent.take(), ["retry-operation 3"]);
        work();
        back(
            vec![first("queued", REFUSED), second("uncertain"), done()],
            "3",
        );
        assert!(stage.says(REFUSED));
        assert_eq!(stage.focused(), "Resume, plan.ods");
        stage.key(Key::Return);
        assert_eq!(sent.take(), ["retry-operation 3"]);
        // What was cut off doesn't offer that any more.
        work();
        back(
            vec![first("uncertain", ""), second("uncertain"), done()],
            "3",
        );
        let first_button = if phone {
            "Reviewed as completed, plan.ods"
        } else {
            "Dismiss, plan.ods"
        };
        assert_eq!(stage.focused(), first_button);

        // While it is sent it says how far it has come, and can be cancelled.
        show(vec![first("running", ""), second("uncertain"), done()]);
        files.set_transfer_status("Uploading · 1 MB of 4 MB".into());
        work();
        assert!(stage.says("In progress · Uploading · 1 MB of 4 MB"));
        stage.press("Dismiss, bill.pdf");
        assert_eq!(sent.take(), Vec::<String>::new());
        assert_eq!(buttons("plan.ods"), 1);
        stage.press("Cancel, plan.ods");
        assert_eq!(sent.take(), ["cancel 3", "transfers 3"]);

        // Its buttons go away with it, so the focus goes on to the next.
        back(vec![first("queued", ""), second("uncertain"), done()], "3");
        stage.key(Key::Return);
        assert_eq!(sent.take(), ["cancel-operation 3"]);
        work();
        back(
            vec![first("cancelled", ""), second("uncertain"), done()],
            "2",
        );
        let next = if phone {
            "Reviewed as completed, bill.pdf"
        } else {
            "Dismiss, bill.pdf"
        };
        assert_eq!(stage.focused(), next);
        assert!(stage.shows_focus());

        // After a click nothing is outlined until a key is pressed.
        show(vec![first("queued", ""), second("uncertain"), done()]);
        stage.draw();
        stage.click("Dismiss, plan.ods");
        assert_eq!(sent.take(), ["cancel-operation 3"]);
        work();
        back(
            vec![first("cancelled", ""), second("uncertain"), done()],
            "2",
        );
        assert_eq!(stage.focused(), next);
        assert!(!stage.shows_focus());

        // After the last one the page has it, and Escape closes the page.
        stage.press("Dismiss, bill.pdf");
        assert_eq!(sent.take(), ["cancel-operation 2"]);
        work();
        back(
            vec![first("cancelled", ""), second("cancelled"), done()],
            "",
        );
        assert!(!stage.says(review));
        assert!(files.get_transfers_open());
        stage.key(Key::Escape);
        assert!(!files.get_transfers_open());
        stage.draw();
    }
    app.hide().unwrap();
}
