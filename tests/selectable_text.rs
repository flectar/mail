use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::TextInput;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::ops::ControlFlow;
use std::{cell::RefCell, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { SelectableText } from "../ui/components/selectable-text.slint";
    export { UiDirection } from "../ui/design-system.slint";

    export component SelectableTextHarness inherits Window {
        preferred-width: 240px;
        preferred-height: 200px;
        in property <string> text;
        in property <string> label;

        public function copy() { subject.copy(); }

        subject := SelectableText {
            x: 0px;
            y: 0px;
            width: 240px;
            height: self.preferred-height;
            text: root.text;
            display-text: root.label == "" ? root.text : root.label;
            color: black;
            font-size: 20px;
            max-lines: 3;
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

const SUBJECT: &str = "Your weekly traffic report for flectar.com and 14 more zones, \
                       with cache hit ratios, threats blocked and the top countries";

#[test]
fn a_wrapped_selection_and_an_isolated_label_copy_only_the_original_text() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Desktop(window, clipboard.clone()))).unwrap();
    let ui = SelectableTextHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    ui.show().unwrap();
    for rtl in [false, true] {
        ui.global::<UiDirection>().set_rtl(rtl);
        let text = "مرحباً (Ada) 42 — ada@team.example — https://team.example/a?b=1 — סוף";
        ui.set_label("".into());
        ui.set_text(text.into());
        ui.invoke_copy();
        assert_eq!(&*clipboard.borrow(), text);

        let window = WindowInner::from_pub(ui.window());
        let field = ItemRc::new_root(window.component())
            .visit_descendants(|item| {
                if let Some(input) = item.downcast::<TextInput>()
                    && input.as_pin_ref().text() == text
                {
                    return ControlFlow::Break(item.clone());
                }
                ControlFlow::Continue(())
            })
            .expect("selectable subject");
        let input = field.downcast::<TextInput>().unwrap();
        let input = input.as_pin_ref();
        let start = text.find("(Ada)").unwrap();
        let end = text.find(" — סוף").unwrap();
        input.set_selection_offsets(&window.window_adapter(), &field, end as i32, start as i32);
        ui.invoke_copy();
        assert_eq!(
            &*clipboard.borrow(),
            "(Ada) 42 — ada@team.example — https://team.example/a?b=1"
        );
        input.clear_selection();

        let url = "https://مثال.مصر/a%2Fb?b=1#c";
        let label = flectar_mail_core::link_safety::shown_address(url);
        assert_ne!(label, url);
        ui.set_text(url.into());
        ui.set_label(label.into());
        ui.invoke_copy();
        assert_eq!(&*clipboard.borrow(), url);
    }
}

#[test]
fn copy_takes_the_selection_or_all_of_a_cut_subject() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Desktop(window.clone(), clipboard.clone()))).unwrap();
    let ui = SelectableTextHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    ui.set_text(SUBJECT.into());
    ui.show().unwrap();

    // Nothing selected: Copy takes the whole subject, the lines past the
    // third included.
    ui.invoke_copy();
    assert_eq!(clipboard.borrow().as_str(), SUBJECT);

    // A drag along the first line selects part of it, and Copy takes only
    // that part.
    clipboard.borrow_mut().clear();
    let at = |x: f32| slint::LogicalPosition::new(x, 10.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: at(1.0),
        button: PointerEventButton::Left,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: at(60.0) });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: at(60.0),
        button: PointerEventButton::Left,
    });
    ui.invoke_copy();
    let copied = clipboard.borrow().clone();
    assert!(
        !copied.is_empty() && copied.len() < 20 && SUBJECT.starts_with(&copied),
        "the selection is the start of the first line, got {copied:?}"
    );
}
