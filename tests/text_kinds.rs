//! A text field tells a phone's keyboard what it takes.

use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{CapitalizationMode, InputType, TextInput};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, SharedString};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AddressField, LineEdit, TextEdit, TextKind } from "../ui/components/controls.slint";
    import { FormField } from "../ui/components/settings-components.slint";
    export { PopupMenuSpace } from "../ui/components/popup-menu.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";
    export { TextKind }

    export component Fields inherits Window {
        width: 400px;
        height: 400px;
        in property <TextKind> kind;
        in-out property <string> text;
        in-out property <int> accepted;
        public function type-in-field() { field.focus(); }
        VerticalLayout {
            field := LineEdit {
                text <=> root.text;
                text-kind: root.kind;
                accepted => { root.accepted += 1; }
            }
            FormField { text-kind: root.kind; }
            TextEdit { text-kind: root.kind; }
            AddressField { }
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn fields() -> Fields {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = Fields::new().unwrap();
    ui.show().unwrap();
    ui
}

/// What each field asks for, from the top to the bottom.
fn asked(ui: &Fields) -> Vec<(InputType, CapitalizationMode, bool, bool)> {
    let mut asked = Vec::new();
    ItemRc::new_root(WindowInner::from_pub(ui.window()).component()).visit_descendants(|item| {
        if let Some(input) = item.downcast::<TextInput>() {
            let input = input.as_pin_ref();
            let hints = input.input_method_hints();
            asked.push((
                input.input_type(),
                hints.capitalization,
                hints.auto_correct,
                hints.auto_complete,
            ));
        }
        ControlFlow::<()>::Continue(())
    });
    asked
}

#[test]
fn a_field_asks_for_the_keyboard_of_what_it_takes() {
    use CapitalizationMode::{None as Lower, Sentences, Words};
    let ui = fields();
    for touch in [false, true] {
        ui.global::<PopupMenuSpace>().set_touch(touch);
        let digits = if touch {
            InputType::Number
        } else {
            InputType::Text
        };
        for (kind, input, capitals, corrects, suggests) in [
            (TextKind::Prose, InputType::Text, Sentences, true, true),
            (TextKind::Title, InputType::Text, Sentences, false, true),
            (TextKind::Name, InputType::Text, Words, false, true),
            (TextKind::Verbatim, InputType::Text, Lower, false, false),
            (TextKind::Number, digits, Lower, false, false),
            (TextKind::Search, InputType::Search, Lower, false, false),
        ] {
            ui.set_kind(kind);
            // A Mac keeps its input methods out of a line that asks for neither,
            // which is how it knows a password that is shown.
            let line = (input, capitals, corrects, suggests || !touch);
            assert_eq!(
                asked(&ui),
                [
                    line,
                    line,
                    // A text area has no other keys.
                    (InputType::Text, capitals, corrects, suggests),
                    (InputType::Text, Lower, false, false),
                ],
                "{kind:?} touch {touch}"
            );
        }
    }
}

/// With a keyboard of its own a phone goes on in the field, as a computer does.
#[test]
fn the_search_key_puts_the_keyboard_on_the_screen_away() {
    let ui = fields();
    let keyboard = || {
        WindowInner::from_pub(ui.window())
            .focus_item
            .borrow()
            .upgrade()
            .is_some_and(|item| item.downcast::<TextInput>().is_some())
    };
    let return_key = || {
        let text: SharedString = Key::Return.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    let chrome = ui.global::<WindowChrome>();
    chrome.set_end_inset(24.);
    for (keyboard_inset, kind, stays) in [
        (300., TextKind::Search, false),
        (300., TextKind::Verbatim, true),
        (24., TextKind::Search, true),
    ] {
        chrome.set_keyboard_inset(keyboard_inset);
        ui.set_kind(kind);
        ui.set_accepted(0);
        ui.invoke_type_in_field();
        assert!(keyboard());
        return_key();
        assert_eq!(ui.get_accepted(), 1);
        assert_eq!(keyboard(), stays, "{kind:?} at {keyboard_inset} px");
    }
}
