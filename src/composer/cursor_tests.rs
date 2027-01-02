//! Where the cursor and the view are after a change that doesn't come from the text field.
use super::tests::{Setup, click_button, find_item, press_key, setup};
use super::*;
use i_slint_core::{
    animations::current_tick,
    input::{FocusReason, InternalKeyEvent, KeyEventType, TouchPhase},
    item_tree::ItemRc,
    items::TextInput,
    lengths::LogicalPoint,
    platform::InternalEvent,
    window::WindowInner,
};
use slint::platform::{Key, WindowEvent};

/// A message in a window of its own, with the cursor at the end of its text.
pub(super) struct Writing {
    pub(super) session: Rc<ComposeSession>,
    pub(super) host: HostRef,
    field: ItemRc,
    _setup: Setup,
}

impl Writing {
    pub(super) fn new(text: &str) -> Self {
        let setup = setup();
        setup.app.set_compose_in_window(true);
        setup.app.invoke_open_compose("first@example.com".into());
        let session = setup.composers.sessions.borrow()[0].clone();
        let host = session.host().unwrap();
        // Wide enough for every button to be in the toolbar itself.
        host.window().set_size(slint::PhysicalSize::new(1400, 900));
        host.window().take_snapshot().unwrap();
        let end = text.len() as i32;
        host.ui().invoke_edit_body(text.into(), end, end, "".into());
        let field = find_item(host.window(), |item| {
            item.downcast::<TextInput>()
                .is_some_and(|input| input.as_pin_ref().text() == text)
        })
        .expect("the message's text input");
        let writing = Self {
            session,
            host,
            field,
            _setup: setup,
        };
        writing.focus_text();
        writing.control(Key::End);
        assert_eq!(writing.cursor(), (end, end));
        writing
    }

    pub(super) fn focus_text(&self) {
        WindowInner::from_pub(self.host.window()).set_focus_item(
            &self.field,
            true,
            FocusReason::PointerClick,
        );
    }

    pub(super) fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.host.window().take_snapshot().unwrap();
        }
    }

    pub(super) fn key(&self, key: impl Into<slint::SharedString>) {
        press_key(self.host.window(), key);
        self.settle();
    }

    pub(super) fn held(&self, modifier: Key, key: impl Into<slint::SharedString>) {
        let window = self.host.window();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
        press_key(window, key);
        window.dispatch_event(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
        self.settle();
    }

    pub(super) fn control(&self, key: impl Into<slint::SharedString>) {
        self.held(Key::Control, key);
    }

    pub(super) fn body(&self) -> String {
        let body = self.host.ui().get_body().to_string();
        assert_eq!(self.session.document.borrow().text(), body);
        body
    }

    /// The field's own selection, which the document has too.
    pub(super) fn cursor(&self) -> (i32, i32) {
        let input = self.field.downcast::<TextInput>().unwrap();
        let input = input.as_pin_ref();
        let cursor = (
            input.anchor_position_byte_offset(),
            input.cursor_position_byte_offset(),
        );
        let selection = self.session.document.borrow().selection();
        assert_eq!((selection.start, selection.end), cursor);
        cursor
    }

    /// Where the text starts in the message's view. The field itself is moved about, for its
    /// cursor to be where the one that shows is.
    fn top(&self) -> f32 {
        -self.host.ui().get_editor_scroll_y()
    }

    /// Where the line with the cursor is in the view.
    fn caret(&self) -> f32 {
        self.top() + self.host.ui().get_editor_caret_y()
    }

    /// A finger taps the line with the cursor, `x` from where its text starts. It did so `ago`.
    fn tap(&self, x: f32, ago: Duration) {
        let ui = self.host.ui();
        let middle = ui.get_editor_caret_y() + ui.get_editor_caret_height() / 2.0;
        // The page has a margin of 18 at the side of the text and of 14 above it.
        let place = LogicalPoint::new(18.0 + x, 14.0 + middle);
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            self.host
                .window()
                .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                    id: 0,
                    position: self.field.map_to_window(place),
                    phase,
                    event_time: Some(current_tick() - ago),
                    history: Default::default(),
                }));
        }
    }

    /// Drops as many pictures on the message as `count` says.
    fn drop_pictures(&self, count: usize) {
        let folder = self._setup._dir.path();
        let files = (0..count)
            .map(|index| {
                let path = folder.join(format!("{index}.png"));
                image::RgbaImage::from_pixel(40, 20, image::Rgba([220, 40, 30, 255]))
                    .save(&path)
                    .unwrap();
                documents::ImportedDocument::source(path)
            })
            .collect::<Vec<_>>();
        self.session
            .after_unfinished_word(move |session| session.place_files(files));
        self.settle();
    }

    /// An input method is at `word`, which isn't in the text yet.
    pub(super) fn compose(&self, word: &str) {
        self.host
            .window()
            .dispatch_event(WindowEvent::internal(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                preedit_text: word.into(),
                ..InternalKeyEvent::default()
            }));
        self.settle();
    }

    /// `translation` arrives for `range` of the text as it was at `revision`.
    fn translated(&self, revision: u64, range: std::ops::Range<usize>, translation: &str) {
        let result = Ok(Ok(translation.to_owned()));
        let id = self.awaits_translation();
        self.session.after_unfinished_word(move |session| {
            session.translated(id, revision, range, true, result);
        });
        self.settle();
    }

    /// The Translate dialog waits for this task.
    fn awaits_translation(&self) -> tokio::task::Id {
        let task = self._setup._runtime.spawn(std::future::pending::<()>());
        self.session.translation.replace(Some(task.abort_handle()));
        task.id()
    }

    fn revision(&self) -> u64 {
        self.session.document.borrow().revision()
    }
}

/// The text counts a finger's taps by when they were made, which its window tells.
#[test]
fn two_taps_select_a_word() {
    let writing = Writing::new("one two three");
    let last_letter = writing.host.ui().get_editor_caret_x() - 4.0;
    for ago in [200, 100] {
        writing.tap(last_letter, Duration::from_millis(ago));
    }
    writing.settle();
    assert_eq!(writing.cursor(), (8, 13));
}

#[test]
fn typing_goes_on_after_a_picture() {
    let writing = Writing::new("See  it");
    for _ in " it".chars() {
        writing.key(Key::LeftArrow);
    }
    writing.drop_pictures(1);
    assert_eq!(writing.cursor(), (7, 7));
    writing.key('!');
    assert_eq!(writing.body(), "See \u{fffc}! it");

    // Undo and Redo leave the cursor after what they brought back.
    writing.control('z');
    writing.control('z');
    assert_eq!(writing.body(), "See  it");
    writing.key('a');
    assert_eq!(writing.body(), "See a it");
    writing.control('z');
    assert_eq!(writing.body(), "See  it");
    writing.drop_pictures(1);
    writing.control('z');
    writing.held(Key::Shift, Key::LeftArrow);
    writing.key(Key::RightArrow);
    writing.drop_pictures(2);
    writing.key('?');
    assert_eq!(writing.body(), "See \u{fffc}\u{fffc}? it");
}

#[test]
fn redo_leaves_the_cursor_after_the_picture() {
    let writing = Writing::new("See ");
    writing.drop_pictures(1);
    writing.control('z');
    assert_eq!(writing.body(), "See ");
    assert_eq!(writing.cursor(), (4, 4));
    click_button(writing.host.window(), "Redo");
    writing.settle();
    assert_eq!(writing.body(), "See \u{fffc}");
    assert_eq!(writing.cursor(), (7, 7));
    writing.key('!');
    assert_eq!(writing.body(), "See \u{fffc}!");
}

#[test]
fn a_picture_takes_the_place_of_the_selection() {
    let writing = Writing::new("See this now");
    for _ in " now".chars() {
        writing.key(Key::LeftArrow);
    }
    for _ in "this".chars() {
        writing.held(Key::Shift, Key::LeftArrow);
    }
    assert_eq!(writing.cursor(), (8, 4));
    writing.drop_pictures(1);
    assert_eq!(writing.cursor(), (7, 7));
    writing.key('!');
    assert_eq!(writing.body(), "See \u{fffc}! now");
}

#[test]
fn typing_goes_on_after_a_picture_in_a_right_to_left_line() {
    let writing = Writing::new("مرحبا بك");
    let word = "مرحبا ".len();
    let input = writing.field.downcast::<TextInput>().unwrap();
    input.as_pin_ref().set_selection_offsets(
        &WindowInner::from_pub(writing.host.window()).window_adapter(),
        &writing.field,
        word as i32,
        word as i32,
    );
    writing.settle();
    assert_eq!(writing.cursor(), (word as i32, word as i32));
    writing.drop_pictures(1);
    let after = word as i32 + 3;
    assert_eq!(writing.cursor(), (after, after));
    writing.key('و');
    assert_eq!(writing.body(), "مرحبا \u{fffc}وبك");
}

#[test]
fn a_picture_waits_for_an_unfinished_word() {
    let writing = Writing::new("안");
    writing.compose("녕");
    writing.drop_pictures(1);
    assert_eq!(writing.body(), "안");
    assert!(crate::input_method::finish_word(writing.host.window()));
    writing.settle();
    assert_eq!(writing.body(), "안녕\u{fffc}");
    writing.key('!');
    assert_eq!(writing.body(), "안녕\u{fffc}!");
}

#[test]
fn a_picture_that_waited_is_saved() {
    let writing = Writing::new("안");
    writing.compose("녕");
    writing.drop_pictures(1);
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    assert_eq!(writing.body(), "안녕\u{fffc}");
}

#[test]
fn a_late_translation_leaves_the_cursor_where_it_was_moved() {
    let writing = Writing::new("Good morning\nand more");
    let revision = writing.revision();
    // The person has gone on while the service worked.
    writing.key(Key::LeftArrow);
    writing.key(Key::LeftArrow);
    writing.translated(revision, 0.."Good morning".len(), "Buenos días a todos");
    assert_eq!(writing.body(), "Buenos días a todos\nand more");
    writing.key('!');
    assert_eq!(writing.body(), "Buenos días a todos\nand mo!re");
}

#[test]
fn a_late_translation_waits_for_an_unfinished_word() {
    let writing = Writing::new("Good morning\n안");
    let revision = writing.revision();
    writing.compose("녕");
    writing.translated(revision, 0.."Good morning".len(), "좋은 아침");
    assert_eq!(writing.body(), "Good morning\n안");
    // The word can still grow.
    writing.compose("녕하");
    assert!(crate::input_method::finish_word(writing.host.window()));
    writing.settle();
    assert_eq!(writing.body(), "좋은 아침\n안녕하");
    writing.key('!');
    assert_eq!(writing.body(), "좋은 아침\n안녕하!");
}

/// Nobody has read what the text became while Send was pressed.
#[test]
fn a_translation_that_waited_shows_before_the_message_goes() {
    let writing = Writing::new("Good morning\n안");
    let ui = writing.host.ui();
    let preferences = writing.host.preferences();
    preferences.set_composer_preferences_ready(true);
    let revision = writing.revision();
    writing.compose("녕");
    writing.translated(revision, 0.."Good morning".len(), "좋은 아침");
    // Without an account it can only be asked for one.
    let send = || {
        let body = ui.get_body();
        writing
            .session
            .save(0, "ana@example.test", "", "", "Plans", &body, true);
        ui.get_message().key.to_string()
    };
    assert_eq!(
        send(),
        "Translated into {}. Check it before you send it. Undo restores your text."
    );
    assert!(writing.body().starts_with("좋은 아침\n"));
    assert_eq!(
        send(),
        "Choose the account this message should be sent from."
    );
}

/// A picture that waited is one the person put there.
#[test]
fn a_picture_that_waited_does_not_hold_the_message() {
    let writing = Writing::new("안");
    let ui = writing.host.ui();
    let preferences = writing.host.preferences();
    preferences.set_composer_preferences_ready(true);
    writing.compose("녕");
    writing.drop_pictures(1);
    let body = ui.get_body();
    writing
        .session
        .save(0, "ana@example.test", "", "", "Plans", &body, true);
    assert!(writing.body().contains('\u{fffc}'));
    assert_eq!(
        ui.get_message().key,
        "Choose the account this message should be sent from."
    );
}

#[test]
fn a_translation_that_does_not_go_in_says_so() {
    let writing = Writing::new("Good morning");
    let ui = writing.host.ui();
    ui.set_translate_open(true);
    let result = Ok(Ok("<script></script>".to_owned()));
    let id = writing.awaits_translation();
    writing
        .session
        .translated(id, writing.revision(), 0..12, false, result);
    assert_eq!(writing.body(), "Good morning");
    assert_eq!(ui.get_translate_failure(), "service");
    assert!(ui.get_translate_open());
}

#[test]
fn a_late_formatted_translation_goes_where_its_text_is() {
    let writing = Writing::new("Good morning\nand more");
    let revision = writing.revision();
    let result = Ok(Ok("<b>Buenos días</b>".to_owned()));
    let id = writing.awaits_translation();
    writing
        .session
        .translated(id, revision, 0.."Good morning".len(), false, result);
    writing.settle();
    assert_eq!(writing.body(), "Buenos días\nand more");
    writing.key('!');
    assert_eq!(writing.body(), "Buenos días\nand more!");
}

#[test]
fn a_late_change_elsewhere_leaves_the_view() {
    let lines = (0..120).map(|line| format!("Line {line}\n"));
    let writing = Writing::new(&lines.collect::<String>());
    let translation = "One\nTwo\nThree\nFour\nFive\nSix\nSeven";
    let (top, caret) = (writing.top(), writing.caret());
    assert!(top < -500.0, "the view is at the end, {top}");

    // The first line grows by six. What is on the screen stays there.
    writing.translated(writing.revision(), 0.."Line 0".len(), translation);
    assert!(writing.body().starts_with("One\nTwo"));
    assert!(
        (writing.caret() - caret).abs() < 1.0,
        "{} {caret}",
        writing.caret()
    );
    assert!(writing.top() < top - 60.0);

    // The person looks at the start, away from the cursor.
    let window = writing.host.window();
    for _ in 0..80 {
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(700.0, 500.0),
            delta_x: 0.0,
            delta_y: 120.0,
        });
    }
    writing.settle();
    let top = writing.top();
    assert_eq!(top, 0.0, "the view is at the start");
    let body = writing.body();
    let place = body.find("Line 60").unwrap();
    writing.translated(writing.revision(), place..place + 7, translation);
    assert!((writing.top() - top).abs() < 1.0, "{} {top}", writing.top());

    // What the person types shows.
    writing.key('!');
    assert!(writing.top() < top - 500.0);
    assert!(writing.body().ends_with("\n!"));
}
