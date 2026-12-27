use flectar_mail_core::mime::without_bidi_controls;
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CopyableDiagnostic } from "../ui/components/copyable-diagnostic.slint";
    import { SelectableText } from "../ui/components/selectable-text.slint";
    export { UiDirection } from "../ui/design-system.slint";

    export component SelectableTextHarness inherits Window {
        preferred-width: 240px;
        preferred-height: 200px;
        in property <string> text;
        in property <string> display-text;

        public function copy() { subject.copy(); }

        subject := SelectableText {
            x: 0px;
            y: 0px;
            width: 240px;
            height: self.preferred-height;
            text: root.text;
            display-text: root.display-text == "" ? root.text : root.display-text;
            color: black;
            font-size: 20px;
            max-lines: 3;
        }
    }

    export component DiagnosticHarness inherits Window {
        preferred-width: 240px;
        preferred-height: 200px;
        in property <string> text;

        CopyableDiagnostic {
            x: 0px;
            y: 0px;
            width: 240px;
            text: root.text;
            text-color: black;
            font-size: 14px;
        }
    }
}

/// A headless desktop that keeps what is copied.
struct Desktop(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);

impl Platform for Desktop {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn set_clipboard_text(&self, text: &str, _: slint::platform::Clipboard) {
        *self.1.borrow_mut() = text.to_owned();
    }
}

/// The elements that a screen reader calls by this name.
fn labelled(window: &slint::Window, name: &str) -> Vec<ItemRc> {
    let mut found = Vec::new();
    ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if label.as_deref() == Some(name) {
            found.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

const SUBJECT: &str = "Your weekly traffic report for flectar.com and 14 more zones, \
                       with cache hit ratios, threats blocked and the top countries";

/// The marks that keep the parts of an address in order are only shown.
#[test]
fn a_copy_has_no_direction_marks() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Desktop(window, clipboard.clone()))).unwrap();
    let ui = SelectableTextHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    let address = "https://مثال.مصر/a%2Fb?b=1#c";
    ui.set_text(address.into());
    ui.set_display_text(format!("\u{2066}{address}\u{2069}").into());
    ui.show().unwrap();
    ui.invoke_copy();
    assert_eq!(clipboard.borrow().as_str(), address);
}

/// Neither has the copy of an error, which shows a name in it with its marks
/// until some of the text is selected.
#[test]
fn a_copied_error_has_no_direction_marks() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Desktop(window, clipboard.clone()))).unwrap();
    let ui = DiagnosticHarness::new().unwrap();
    ui.global::<UiDirection>()
        .on_unmarked(|text| without_bidi_controls(&text).as_ref().into());
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    for (shown, copied) in [
        (
            "Couldn't open \u{2068}עבודה (2)\u{2069}.",
            "Couldn't open עבודה (2).",
        ),
        ("Couldn't open Work.", "Couldn't open Work."),
    ] {
        ui.set_text(shown.into());
        ui.show().unwrap();
        let texts = labelled(ui.window(), shown);
        assert_eq!(texts.len(), 1, "what a screen reader says");
        labelled(ui.window(), "Copy diagnostics")[0]
            .accessible_action(&AccessibilityAction::Default);
        assert_eq!(clipboard.borrow().as_str(), copied);
    }
}

/// A cut subject stands on the side the interface starts from. One in English
/// goes on to the right on either side.
#[test]
fn copy_takes_the_selection_or_all_of_a_cut_subject() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Desktop(window.clone(), clipboard.clone()))).unwrap();
    let ui = SelectableTextHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    ui.set_text(SUBJECT.into());
    ui.show().unwrap();
    let at = |x: f32| slint::LogicalPosition::new(x, 10.0);
    let drag = |from: f32, to: f32| {
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: at(from),
            button: PointerEventButton::Left,
        });
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position: at(to) });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: at(to),
            button: PointerEventButton::Left,
        });
    };
    for right_to_left in [false, true] {
        i_slint_core::mirroring::set_right_to_left(right_to_left);
        ui.global::<UiDirection>().set_right_to_left(right_to_left);

        // Nothing selected: Copy takes the whole subject, the lines past the
        // third included. The click is away from the drag's start, where it
        // would make that a double click.
        drag(200.0, 200.0);
        ui.invoke_copy();
        assert_eq!(clipboard.borrow().as_str(), SUBJECT);

        // A drag along the first line selects part of it, and Copy takes only
        // that part.
        clipboard.borrow_mut().clear();
        drag(1.0, 120.0);
        ui.invoke_copy();
        let copied = clipboard.borrow().clone();
        assert!(
            !copied.is_empty() && copied.len() < 20 && SUBJECT.starts_with(&copied),
            "the selection is the start of the first line, got {copied:?}"
        );
    }
}
