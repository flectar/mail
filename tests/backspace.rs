//! Backspace in a field takes back the character typed last, but an emoji as a whole, as the fields of
//! phones and computers and the text of a message do.

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, SharedString};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    export component Page inherits Window {
        in-out property <string> text <=> input.text;
        forward-focus: input;
        input := TextInput { single-line: false; }
        public function to-the-end() {
            input.set-selection-offsets(10000, 10000);
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn backspace_takes_an_emoji_whole_and_an_accent_alone() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let page = Page::new().unwrap();
    page.show().unwrap();
    for (text, left) in [
        ("ab", "a"),
        ("a\u{1f600}", "a"),
        ("a\u{1f1e9}\u{1f1ea}", "a"),
        ("\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}", "\u{1f1e9}\u{1f1ea}"),
        (
            "a\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}",
            "a",
        ),
        ("a\u{1f44d}\u{1f3fd}", "a"),
        ("a\u{2764}\u{fe0f}", "a"),
        ("a\u{1f170}\u{fe0f}", "a"),
        ("a1\u{fe0f}\u{20e3}", "a"),
        (
            "a\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
            "a",
        ),
        ("ab\r\n", "ab"),
        // An accent, a vowel sign and a letter joined to the one before are typed on their own.
        ("e\u{301}", "e"),
        ("1\u{301}", "1"),
        ("\u{e01}\u{e34}", "\u{e01}"),
        ("\u{915}\u{94d}\u{937}", "\u{915}\u{94d}"),
        ("12", "1"),
    ] {
        page.set_text(text.into());
        page.invoke_to_the_end();
        let key = SharedString::from(Key::Backspace);
        page.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        page.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key });
        assert_eq!(page.get_text(), left, "after {text:?}");
    }
}
