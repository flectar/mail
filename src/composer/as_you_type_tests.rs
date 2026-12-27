//! What typing turns into in a message's window, through its text field.
use super::cursor_tests::Writing;
use slint::platform::Key;

impl Writing {
    fn type_keys(&self, text: &str) {
        for key in text.chars() {
            self.key(key);
        }
    }
}

#[test]
fn a_dash_before_a_sentence_makes_it_a_list_item() {
    let writing = Writing::new("Buy milk");
    writing.key(Key::Home);
    writing.type_keys("- ");
    assert_eq!(writing.body(), "• Buy milk");
    writing.type_keys("Now ");
    assert_eq!(writing.body(), "• Now Buy milk");
}

#[test]
fn backspace_and_undo_give_the_dash_back() {
    let writing = Writing::new("Buy milk");
    writing.key(Key::Home);
    writing.type_keys("- ");
    writing.key(Key::Backspace);
    assert_eq!(writing.body(), "- Buy milk");
    assert_eq!(writing.cursor(), (2, 2));
    writing.key(Key::Backspace);
    assert_eq!(writing.body(), "-Buy milk");

    writing.key(Key::Backspace);
    writing.type_keys("* ");
    assert_eq!(writing.body(), "• Buy milk");
    writing.control("z");
    assert_eq!(writing.body(), "* Buy milk");
    assert_eq!(writing.cursor(), (2, 2));
}

#[test]
fn plain_text_and_pasted_text_stay_as_they_are() {
    let writing = Writing::new("Buy milk");
    writing.key(Key::Home);
    writing.type_keys("-");
    let ui = writing.host.ui();
    ui.set_pasting(true);
    ui.invoke_edit_body("- Buy milk".into(), 2, 2, "".into());
    ui.set_pasting(false);
    assert_eq!(ui.get_body(), "- Buy milk");

    writing.session.set_plain_text(true);
    writing.settle();
    writing.key(Key::End);
    writing.key(Key::Return);
    writing.type_keys("- eggs");
    assert_eq!(writing.body(), "- Buy milk\n- eggs");
}
