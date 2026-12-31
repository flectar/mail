//! The text shows larger while it is written, and the message stays as it is (#1932).

use super::cursor_tests::Writing;
use super::reader_reply_tests::{Keys, Reading, reading};
use super::tests::{click_button, find_item, press, press_key, settle, setup};
use super::*;
use crate::rich_compose::OBJECT_PLACEHOLDER;
use i_slint_core::{
    item_tree::ItemRc,
    items::{TextInput, TouchArea},
    window::WindowInner,
};
use slint::platform::{Key, PointerEventButton, WindowEvent};

const LETTER: &str = "Dear Ben,\nthe plan for the second week is ready, and the pictures of \
                      the old harbour are in it as well. Iltis and Lilli will bring theirs.\nBye";

fn writing(text: &str) -> Writing {
    let writing = Writing::new(text);
    let app = &writing._setup.app;
    crate::shortcuts::apply(app, &Default::default());
    let state = Rc::clone(&writing._setup.composers.state);
    crate::compose_zoom::install(app, &state, writing._setup._runtime.handle());
    writing
}

/// Zooms in as far as it goes.
fn zoom_in(writing: &Writing) {
    for shown in [1.2, 1.44, 1.73, 2.0, 2.0] {
        writing.control('+');
        assert_eq!(factor(writing), shown);
    }
}

fn factor(writing: &Writing) -> f32 {
    writing.host.global::<ComposeZoom>().get_factor()
}

fn select(writing: &Writing, anchor: usize, cursor: usize) {
    let window = writing.host.window();
    let field = find_item(window, |item| {
        item.downcast::<TextInput>().is_some_and(|input| {
            input.as_pin_ref().text() == writing.host.ui().get_body()
                && input.as_pin_ref().text() != ""
        })
    })
    .expect("the message's text");
    field
        .downcast::<TextInput>()
        .unwrap()
        .as_pin_ref()
        .set_selection_offsets(
            &WindowInner::from_pub(window).window_adapter(),
            &field,
            anchor as i32,
            cursor as i32,
        );
    writing.settle();
}

#[test]
fn a_message_goes_out_and_is_kept_as_without_the_zoom() {
    let writing = writing(LETTER);
    select(&writing, 0, 4);
    writing.control('b');
    select(&writing, 9, 9);
    writing.drop_pictures(1);
    let session = &writing.session;
    let parts = || {
        let body = writing.body();
        [
            session.saved_parts(&body, false),
            session.saved_parts(&body, true),
        ]
    };
    let before = (parts(), session.document.borrow().revision());
    let (text, html) = &before.0[1];
    assert!(text.contains("the plan"));
    assert!(html.as_ref().unwrap().contains("<img"));

    zoom_in(&writing);
    assert_eq!((parts(), session.document.borrow().revision()), before);

    // The keys are no text, and 0 brings back what was there.
    writing.control('-');
    assert_eq!(factor(&writing), 1.67);
    writing.control('0');
    assert_eq!(factor(&writing), 1.0);
    writing.control('-');
    assert_eq!(factor(&writing), 1.0);
    assert_eq!((parts(), session.document.borrow().revision()), before);
}

#[test]
fn a_click_finds_the_letter_under_it() {
    let writing = writing(LETTER);
    writing
        .host
        .window()
        .set_size(slint::PhysicalSize::new(700, 900));
    writing.settle();
    let ui = writing.host.ui();
    let click = |x: f32, y: f32| {
        for kind in ["down", "up"] {
            writing.session.pointer(x, y, kind, false, false, (x, y));
        }
    };
    let mut rows = Vec::new();
    for zoomed in [false, true] {
        if zoomed {
            zoom_in(&writing);
        }
        for offset in (0..=LETTER.len()).step_by(7) {
            select(&writing, offset, offset);
            let (x, y) = (ui.get_editor_caret_x(), ui.get_editor_caret_y());
            let middle = y + ui.get_editor_caret_height() / 2.0;
            // Not the second click of a double one.
            click(x + 200.0, middle + 200.0);
            click(x, middle);
            let selection = writing.session.document.borrow().selection();
            let place = (selection.start, selection.end);
            assert_eq!(place, (offset as i32, offset as i32), "zoomed {zoomed}");
        }
        rows.push(ui.get_editor_content_height() / ui.get_editor_caret_height());
    }
    assert!(rows[1] > rows[0], "it wraps earlier: {rows:?}");
}

/// Drags the picture's lower right corner by `by`, and returns how wide the picture goes out.
fn drag_corner(writing: &Writing, by: f32) -> u32 {
    let window = writing.host.window();
    let handles = RefCell::new(Vec::<ItemRc>::new());
    find_item(window, |item| {
        let size = item.geometry().size;
        if item.downcast::<TouchArea>().is_some() && (size.width, size.height) == (28.0, 28.0) {
            handles.borrow_mut().push(item.clone());
        }
        false
    });
    let handles = handles.into_inner();
    assert_eq!(handles.len(), 4, "a handle at every corner");
    let rect = handles[3].geometry();
    let middle = handles[3].map_to_native_window(rect.origin) + rect.size.to_vector() / 2.0;
    let from = slint::LogicalPosition::new(middle.x, middle.y);
    let to = slint::LogicalPosition::new(middle.x + by, middle.y);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position: from });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button,
    });
    window.dispatch_event(WindowEvent::PointerMoved { position: to });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button,
    });
    writing.settle();
    shown_width(writing)
}

fn select_last_picture(writing: &Writing) {
    let body = writing.body();
    let start = body.rfind(OBJECT_PLACEHOLDER).expect("a picture");
    select(writing, start, start + OBJECT_PLACEHOLDER.len_utf8());
}

fn shown_width(writing: &Writing) -> u32 {
    let document = writing.session.document.borrow();
    document.selected_image().expect("a picture").shown_size().0
}

#[test]
fn pictures_keep_their_size() {
    let writing = writing("See ");
    let ui = writing.host.ui();
    writing.drop_pictures(1);
    select_last_picture(&writing);
    assert_eq!(shown_width(&writing), 40);
    assert_eq!(ui.get_editor_object_width(), 40.0);
    assert_eq!(drag_corner(&writing, -20.0), 20);
    writing.control('z');

    // Twice as large on the screen, it takes twice the way.
    zoom_in(&writing);
    select_last_picture(&writing);
    assert_eq!(shown_width(&writing), 40);
    assert_eq!(ui.get_editor_object_width(), 80.0);
    assert_eq!(drag_corner(&writing, -40.0), 20);

    // One that comes in now is as large as before too.
    writing.key(Key::RightArrow);
    writing.drop_pictures(1);
    select_last_picture(&writing);
    assert_eq!(shown_width(&writing), 40);
}

#[test]
fn a_narrow_window_wraps_earlier_and_shows_the_cursor() {
    let text = LETTER.repeat(3);
    let writing = writing(&text);
    let window = writing.host.window();
    window.set_size(slint::PhysicalSize::new(480, 560));
    writing.settle();
    let ui = writing.host.ui();
    let height = ui.get_editor_content_height();
    zoom_in(&writing);
    assert!(
        ui.get_editor_content_height() > 2.5 * height,
        "{} after {height}",
        ui.get_editor_content_height()
    );
    // The text starts 14 px under the top of its view, which is 28 px higher than
    // `editor-viewport-height`.
    let top = 14.0 + ui.get_editor_caret_y() - ui.get_editor_scroll_y();
    let bottom = top + ui.get_editor_caret_height();
    let view = ui.get_editor_viewport_height() + 28.0;
    assert!(top >= 0.0 && bottom <= view, "{top} to {bottom} in {view}");
}

/// As on a phone, whose display has three pixels for each.
#[test]
fn the_original_below_grows_with_the_text_and_stays_sharp() {
    let writing = writing("Yes.");
    let window = writing.host.window();
    let scale_factor = 3.0;
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
    window.set_size(slint::LogicalSize::new(700.0, 600.0));
    writing.settle();
    let ui = writing.host.ui();
    let quote = ComposeQuote::reply("Ben wrote:", "Hello", Some("<p>Hello</p>"));
    writing.session.set_quote(&ui, Some(quote));
    ui.set_quote_expanded(true);
    writing.settle();
    let shown = || {
        let tiles = ui.get_quote_tiles();
        let tile = tiles.iter().find(|tile| tile.height > 0.0).expect("a tile");
        assert_eq!(
            tile.image.size().width as f32,
            (ui.get_editor_width() * scale_factor).ceil()
        );
        ui.get_quote_height()
    };
    let before = shown();
    zoom_in(&writing);
    let after = shown();
    assert!(
        (after / before - 2.0).abs() < 0.05,
        "{after} after {before}"
    );
}

/// The keyboard is in one of the two, and that one zooms.
#[test]
fn the_message_and_the_reply_below_it_zoom_by_themselves() {
    let reading = reading();
    let app = &reading.inbox.app;
    crate::shortcuts::apply(app, &Default::default());
    crate::compose_zoom::install(app, &reading.inbox.state, reading.inbox.runtime.handle());
    let read = Rc::new(RefCell::new(Vec::<String>::new()));
    let commands = Rc::clone(&read);
    app.global::<EmailReader>()
        .on_command(move |command| commands.borrow_mut().push(command.into()));
    let keys = Keys::main(app);
    let zoom = |key: char| {
        let control: SharedString = Key::Control.into();
        let window = app.window();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        press_key(window, key);
        window.dispatch_event(WindowEvent::KeyReleased { text: control });
        settle(window);
    };
    let zooms = || {
        let read = std::mem::take(&mut *read.borrow_mut());
        let read: Vec<_> = read
            .into_iter()
            .filter(|command| command.starts_with("zoom"))
            .collect();
        (read, app.global::<ComposeZoom>().get_factor())
    };

    keys.focus();
    zoom('+');
    assert_eq!(zooms(), (vec![], 1.2));
    assert_eq!(reading.field().get_written(), "");

    press_key(app.window(), Key::Escape);
    settle(app.window());
    zoom('+');
    assert_eq!(zooms(), (vec!["zoom-in".to_owned()], 1.2));

    // It is kept for the next start.
    assert_eq!(saved(&reading), 120);
    // The composer that goes on with the reply has it from the start.
    reading.type_in("Yes.");
    reading.field().invoke_go_on(4, 4);
    settle(app.window());
    assert!(reading.composers.in_app().is_some());
    zoom('-');
    assert_eq!(zooms(), (vec![], 1.0));
    assert_eq!(saved(&reading), 100);
}

fn saved(reading: &Reading) -> u16 {
    let settings = reading.inbox.core.file_core();
    let settings = reading.inbox.runtime.block_on(settings.get_settings());
    settings.unwrap().compose_zoom
}

#[test]
fn the_zoom_is_in_more_options_and_the_same_in_every_window() {
    let writing = writing("Hello");
    let window = writing.host.window();
    click_button(window, "More options");
    writing.settle();
    press(window, "Zoom in");
    assert_eq!(factor(&writing), 1.2);
    let app = &writing._setup.app;
    assert_eq!(app.global::<ComposeZoom>().get_factor(), 1.2);
    let line = writing.host.ui().get_editor_caret_height();
    assert!((line - 21.6).abs() < 0.01, "{line}");

    app.invoke_open_compose("second@example.com".into());
    let second = writing._setup.composers.sessions.borrow()[1].clone();
    let second = second.host().unwrap();
    assert_eq!(second.global::<ComposeZoom>().get_factor(), 1.2);
    second
        .global::<ComposeZoom>()
        .invoke_change("zoom-in".into());
    assert_eq!(factor(&writing), 1.44);
    click_button(window, "More options");
    writing.settle();
    press(window, "Reset zoom (144%)");
    assert_eq!(second.global::<ComposeZoom>().get_factor(), 1.0);
}

/// From the subject as from the text, and not while a question lies over the message.
#[test]
fn the_keys_work_from_every_field_but_not_under_a_question() {
    let setup = setup();
    super::tests::on_screen(&setup.app);
    let app = &setup.app;
    crate::shortcuts::apply(app, &Default::default());
    crate::compose_zoom::install(app, &setup.composers.state, setup._runtime.handle());
    app.invoke_open_compose("".into());
    settle(app.window());
    let host = setup.composers.in_app().unwrap().host().unwrap();
    let zoom = |key: char| {
        let control: SharedString = Key::Control.into();
        let window = app.window();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        press_key(window, key);
        window.dispatch_event(WindowEvent::KeyReleased { text: control });
        settle(window);
        app.global::<ComposeZoom>().get_factor()
    };
    // The recipients have the cursor as an empty message opens.
    assert_eq!(zoom('+'), 1.2);
    assert_eq!(host.ui().get_to(), "");
    host.ui().set_send_check("subject".into());
    host.ui().set_send_check_open(true);
    settle(app.window());
    assert_eq!(zoom('+'), 1.2);
    host.ui().set_send_check_open(false);
    settle(app.window());
    app.global::<ComposeZoom>()
        .invoke_change("zoom-reset".into());
    assert_eq!(app.global::<ComposeZoom>().get_factor(), 1.0);
}
