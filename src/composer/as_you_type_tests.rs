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

#[test]
fn markdown_follows_the_switch_while_a_message_is_open() {
    let writing = Writing::new("Hi");
    writing.type_keys(" **a** ");
    assert_eq!(writing.body(), "Hi **a** ");
    let app = writing.session.composers().unwrap().app.upgrade().unwrap();
    app.set_compose_markdown(true);
    writing.type_keys("**b** _c_ ");
    assert_eq!(writing.body(), "Hi **a** b c ");
    writing.type_keys("`d`");
    writing.key(Key::Backspace);
    assert_eq!(writing.body(), "Hi **a** b c `d`");
    // An input method still at a word has not put it in yet.
    writing.type_keys(" *");
    writing.compose("안");
    assert_eq!(writing.body(), "Hi **a** b c `d` *");
    app.set_compose_markdown(false);
    writing.compose("");
    writing.type_keys("e*");
    assert_eq!(writing.body(), "Hi **a** b c `d` *e*");
}

#[test]
fn a_pasted_mark_ends_nothing() {
    let writing = Writing::new("Hi");
    let app = writing.session.composers().unwrap().app.upgrade().unwrap();
    app.set_compose_markdown(true);
    writing.type_keys(" *a");
    let ui = writing.host.ui();
    ui.set_pasting(true);
    ui.invoke_edit_body("Hi *a*".into(), 6, 6, "".into());
    ui.set_pasting(false);
    assert_eq!(writing.body(), "Hi *a*");

    writing.session.set_plain_text(true);
    writing.settle();
    writing.key(Key::End);
    writing.key(Key::Return);
    writing.type_keys("*b* # c");
    assert_eq!(writing.body(), "Hi *a*\n*b* # c");
}

#[test]
fn keys_a_menu_sends_do_not_go_by_the_digit_typed_before() {
    use crate::{label_keys::note_printed, menu_bar::press};
    let writing = Writing::new("See you in");
    writing.type_keys(" 2027");
    let typed = writing.body();
    let window = writing.host.window();
    note_printed('7');
    press(window, "Control z");
    writing.settle();
    let undone = writing.body();
    assert_ne!(undone, typed);

    // A list made and taken off again would leave nothing to redo.
    note_printed('7');
    press(window, "Control Shift v");
    writing.settle();
    assert_eq!(writing.body(), undone);
    note_printed('7');
    press(window, "Control Shift z");
    writing.settle();
    assert_eq!(writing.body(), typed);
}
