//! The text shows larger while it is written, and the message stays as it is (#1932).

use super::cursor_tests::Writing;
use super::reader_reply_tests::{Keys, Reading, reading};
use super::tests::{
    Setup, click_button, current_thread, find_item, press, press_key, settle, setup, setup_with,
};
use super::*;
use crate::rich_compose::OBJECT_PLACEHOLDER;
use i_slint_core::{
    InternalToken,
    item_tree::ItemRc,
    items::{TextInput, TouchArea},
    window::{InputMethodRequest, WindowAdapterInternal, WindowInner},
};
use slint::platform::{
    Key, Platform, PointerEventButton, Renderer, WindowAdapter, WindowEvent,
    software_renderer::SoftwareRenderer,
};

const LETTER: &str = "Dear Ben,\nthe plan for the second week is ready, and the pictures of \
                      the old harbour are in it as well. Iltis and Lilli will bring theirs.\nBye";

fn writing(text: &str) -> Writing {
    writing_on(setup(), text)
}

fn writing_on(setup: Setup, text: &str) -> Writing {
    let writing = Writing::on(setup, text);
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

/// It goes no wider than the text, however large it is.
#[test]
fn a_picture_wider_than_the_text_gets_the_width_it_is_dropped_at() {
    let writing = writing("See ");
    let window = writing.host.window();
    window.set_size(slint::PhysicalSize::new(700, 900));
    writing.settle();
    let ui = writing.host.ui();
    writing.drop_pictures_of(1, (2000, 400));
    let room = ui.get_editor_width();
    for zoomed in [false, true] {
        if zoomed {
            zoom_in(&writing);
        }
        select_last_picture(&writing);
        assert_eq!(ui.get_editor_object_width(), room, "it fills the text");
        let width = drag_corner(&writing, -room / 2.0) as f32;
        let shown = ui.get_editor_object_width();
        assert!((shown - room / 2.0).abs() <= 2.0, "{shown} of {room}");
        assert!((width * factor(&writing) - shown).abs() <= 2.0, "{width}");
        writing.control('z');
    }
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

/// One that is wider than the text is painted as fine as before, and no finer.
#[test]
fn a_wide_original_below_takes_as_many_pixels_as_before() {
    let writing = writing("Yes.");
    writing
        .host
        .window()
        .set_size(slint::PhysicalSize::new(700, 600));
    writing.settle();
    let ui = writing.host.ui();
    let html = "<div style=\"width:2000px;height:900px;background:#ddd\">Hello</div>";
    let quote = ComposeQuote::reply("Ben wrote:", "Hello", Some(html));
    writing.session.set_quote(&ui, Some(quote));
    ui.set_quote_expanded(true);
    writing.settle();
    let width = || {
        let tiles = ui.get_quote_tiles();
        let tile = tiles.iter().find(|tile| tile.height > 0.0).expect("a tile");
        tile.image.size().width
    };
    let before = width();
    assert!(before > 900, "{before}");
    zoom_in(&writing);
    assert_eq!(width(), before);
}

/// Paragraphs that take more lines the larger they show.
fn paragraphs() -> String {
    let words = "the plan for the second week is ready with the pictures of the harbour ";
    let paragraphs = (0..60).map(|number| format!("{number} {}\n", words.repeat(1 + number % 5)));
    paragraphs.collect()
}

fn scroll(window: &slint::Window, by: f32) {
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(300.0, 500.0),
        delta_x: 0.0,
        delta_y: by,
    });
}

/// The paragraph at the top of the view.
fn paragraph_at_top(session: &ComposeSession) -> usize {
    let host = session.host().unwrap();
    let ui = host.ui();
    let place = i_slint_core::lengths::LogicalPoint::new(
        -ui.get_editor_caret_x(),
        ui.get_editor_scroll_y() - 13.0 - ui.get_editor_caret_y(),
    );
    let text = LazyComposeEditor::drawn_text(&session.editor);
    let offset = text.byte_offset_for_position(place).unwrap();
    session.document.borrow().text()[..offset]
        .matches('\n')
        .count()
}

#[test]
fn a_cursor_in_view_stays_there_and_one_out_of_view_leaves_the_view() {
    let writing = writing(&paragraphs());
    let window = writing.host.window();
    window.set_size(slint::PhysicalSize::new(700, 700));
    writing.settle();
    let ui = writing.host.ui();
    let shows_cursor = || {
        let top = writing.caret() + 14.0;
        let bottom = top + ui.get_editor_caret_height();
        top >= 0.0 && bottom <= ui.get_editor_viewport_height() + 28.0
    };
    let steps = ['+', '+', '+', '+', '-', '-', '-', '-'];
    assert!(shows_cursor());
    for key in steps {
        writing.control(key);
        assert!(
            shows_cursor(),
            "{} at {}",
            writing.caret(),
            factor(&writing)
        );
    }

    // The person reads elsewhere in the message.
    let end = writing.top();
    while writing.top() < end / 2.0 {
        scroll(window, 60.0);
        writing.settle();
    }
    assert!(!shows_cursor());
    let read = paragraph_at_top(&writing.session);
    assert!((5..55).contains(&read), "{read}");
    for key in steps {
        writing.control(key);
        let shown = paragraph_at_top(&writing.session);
        assert_eq!(shown, read, "at {}", factor(&writing));
        assert!(!shows_cursor());
    }
    // Two at once end where one after the other does.
    let change = |action: &str| {
        writing
            .host
            .global::<ComposeZoom>()
            .invoke_change(action.into())
    };
    change("zoom-in");
    change("zoom-in");
    writing.settle();
    assert_eq!(factor(&writing), 1.44);
    assert_eq!(paragraph_at_top(&writing.session), read);
    // What the person types shows.
    writing.key('!');
    assert!(shows_cursor());
}

#[test]
fn another_message_keeps_its_view_as_this_one_zooms() {
    let writing = writing("Hello");
    let app = &writing._setup.app;
    app.invoke_open_compose("second@example.com".into());
    let second = writing._setup.composers.sessions.borrow()[1].clone();
    let host = second.host().unwrap();
    let window = host.window();
    window.set_size(slint::PhysicalSize::new(700, 700));
    let settle = || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.take_snapshot().unwrap();
        }
    };
    settle();
    let ui = host.ui();
    ui.invoke_edit_body(paragraphs().into(), 0, 0, "".into());
    settle();
    for _ in 0..20 {
        scroll(window, -60.0);
        settle();
    }
    let read = paragraph_at_top(&second);
    assert!(read > 5, "{read}");
    for key in ['+', '+', '+', '+', '0'] {
        writing.control(key);
        settle();
        assert_eq!(paragraph_at_top(&second), read);
    }
}

#[test]
fn the_view_stays_in_the_original_below() {
    let html: String = paragraphs()
        .lines()
        .enumerate()
        .map(|(number, text)| match number % 3 {
            0 => format!("<div style=\"height:90px;width:50px\"></div><p>{text}</p>"),
            _ => format!("<p>{text}</p>"),
        })
        .collect();
    the_view_stays_in(&html, zoom_in);
}

/// Text right beside a block, as an answer above its quote often is, has boxes
/// that are made anew at each zoom.
#[test]
fn the_view_stays_in_text_beside_a_block_of_the_original() {
    let text: String = paragraphs()
        .lines()
        .map(|text| format!("{text}<p style=\"margin:0\"></p>"))
        .collect();
    the_view_stays_in(&format!("<div>{text}</div>"), |writing| writing.control('+'));
}

fn the_view_stays_in(html: &str, zoom: fn(&Writing)) {
    let writing = writing("Yes.");
    let window = writing.host.window();
    window.set_size(slint::PhysicalSize::new(700, 700));
    writing.settle();
    let ui = writing.host.ui();
    let quote = ComposeQuote::reply("Ben wrote:", "Hello", Some(html));
    writing.session.set_quote(&ui, Some(quote));
    ui.set_quote_expanded(true);
    writing.settle();
    let place = || {
        let zoom = factor(&writing);
        let top = (ui.get_editor_scroll_y() - ui.get_quote_top()) / zoom;
        (top, ui.get_editor_width() / zoom)
    };
    while place().0 < ui.get_quote_height() / 2.0 {
        scroll(window, -60.0);
        writing.settle();
    }
    let (top, width) = place();
    let session = &writing.session;
    let read = {
        let original = session.quote_renderer.borrow();
        original.as_ref().unwrap().place_at(top, width).unwrap()
    };
    zoom(&writing);
    let (top, width) = place();
    let now = session.quote_renderer.borrow();
    let now = now.as_ref().unwrap().top_of(read, width).unwrap();
    assert!((now - top).abs() < 2.0, "{now} is at {top}");
}

/// A window that notes where the system hears that the cursor is.
struct Telling {
    window: slint::Window,
    renderer: SoftwareRenderer,
    size: std::cell::Cell<slint::PhysicalSize>,
}

thread_local! {
    static CURSOR_TOLD: std::cell::Cell<Option<slint::LogicalPosition>> =
        const { std::cell::Cell::new(None) };
}

impl WindowAdapter for Telling {
    fn window(&self) -> &slint::Window {
        &self.window
    }
    fn size(&self) -> slint::PhysicalSize {
        self.size.get()
    }
    fn set_size(&self, size: slint::WindowSize) {
        let scale_factor = self.window.scale_factor();
        self.size.set(size.to_physical(scale_factor));
        let size = size.to_logical(scale_factor);
        self.window.dispatch_event(WindowEvent::Resized { size });
    }
    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }
    fn internal(&self, _: InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

impl WindowAdapterInternal for Telling {
    fn input_method_request(&self, request: InputMethodRequest) {
        if let InputMethodRequest::Enable(field) | InputMethodRequest::Update(field) = request {
            CURSOR_TOLD.set(Some(field.cursor_rect_origin));
        }
    }
}

struct TellingWindows;

impl Platform for TellingWindows {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(Rc::new_cyclic(|this: &std::rc::Weak<Telling>| Telling {
            window: slint::Window::new(this.clone()),
            renderer: SoftwareRenderer::new(),
            size: Default::default(),
        }))
    }
}

#[test]
fn the_system_hears_where_the_cursor_is_after_a_zoom() {
    let documents = documents::default_provider();
    let setup = setup_with(TellingWindows, documents, current_thread());
    let writing = writing_on(setup, &paragraphs());
    let window = writing.host.window();
    window.set_size(slint::PhysicalSize::new(700, 700));
    writing.settle();
    let ui = writing.host.ui();
    // Where the text starts in the window, going by what the system hears.
    let start = || {
        let told = CURSOR_TOLD.take().expect("the system hears of it");
        (told.x - ui.get_editor_caret_x(), told.y - writing.caret())
    };
    let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1.0 && (a.1 - b.1).abs() < 1.0;
    writing.key(Key::LeftArrow);
    let before = start();
    for key in ['+', '+', '+', '+', '0'] {
        writing.control(key);
        let now = start();
        assert!(near(now, before), "{now:?} {before:?}");
    }
    // Also while the cursor is out of view.
    for _ in 0..30 {
        scroll(window, 60.0);
        writing.settle();
    }
    for key in ['+', '+', '0'] {
        CURSOR_TOLD.take();
        writing.control(key);
        let now = start();
        assert!(near(now, before), "{now:?} {before:?}");
    }
    // Another window zooms while this one is minimized.
    writing.session.window_minimized(true);
    let zoom = writing._setup.app.global::<ComposeZoom>();
    zoom.invoke_change("zoom-in".into());
    zoom.invoke_change("zoom-in".into());
    CURSOR_TOLD.take();
    writing.session.window_minimized(false);
    writing.settle();
    let now = start();
    assert!(near(now, before), "{now:?} {before:?}");
    assert!(writing.caret() >= 0.0 && writing.caret() < 700.0);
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
    let saves = reading.inbox.runtime.metrics().num_alive_tasks();
    zoom('+');
    assert_eq!(zooms(), (vec![], 1.2));
    assert_eq!(reading.field().get_written(), "");

    press_key(app.window(), Key::Escape);
    settle(app.window());
    zoom('+');
    assert_eq!(zooms(), (vec!["zoom-in".to_owned()], 1.2));

    // It is kept for the next start.
    wait_for_saves(&reading, saves);
    assert_eq!(saved(&reading), 120);
    // The composer that goes on with the reply has it from the start.
    reading.type_in("Yes.");
    reading.field().invoke_go_on(4, 4);
    settle(app.window());
    assert!(reading.composers.in_app().is_some());
    zoom('-');
    assert_eq!(zooms(), (vec![], 1.0));
    wait_for_saves(&reading, saves);
    assert_eq!(saved(&reading), 100);
}

/// Neither key waits for the disk.
#[test]
fn two_quick_keys_keep_the_last_choice() {
    let reading = reading();
    let app = &reading.inbox.app;
    let runtime = reading.inbox.runtime.handle();
    crate::compose_zoom::install(app, &reading.inbox.state, runtime);
    assert_eq!(saved(&reading), 100);
    // Both of the runtime's threads are busy until the saves are counted, as
    // they could be done before.
    let (busy, both) = std::sync::mpsc::channel();
    let threads = [(); 2].map(|()| {
        let (free, wait) = std::sync::mpsc::channel::<()>();
        let busy = busy.clone();
        runtime.spawn(async move {
            busy.send(()).unwrap();
            let _ = wait.recv();
        });
        free
    });
    for _ in &threads {
        both.recv().unwrap();
    }
    let tasks = runtime.metrics().num_alive_tasks();
    for _ in 0..2 {
        app.global::<ComposeZoom>().invoke_change("zoom-in".into());
    }
    let waiting = runtime.metrics().num_alive_tasks() - tasks;
    assert_eq!(waiting, 2, "saved while the key waited");
    let others = tasks - threads.len();
    drop(threads);
    wait_for_saves(&reading, others);
    assert_eq!(saved(&reading), 144);
}

fn wait_for_saves(reading: &Reading, tasks: usize) {
    let runtime = &reading.inbox.runtime;
    let metrics = runtime.handle().metrics();
    let started = std::time::Instant::now();
    while metrics.num_alive_tasks() > tasks {
        assert!(started.elapsed() < Duration::from_secs(30));
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
    }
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
