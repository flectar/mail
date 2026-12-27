//! Headless integration regression: real Slint projection and retained renderer.
use super::*;
use slint::Rgb8Pixel;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
struct Headless(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn set_clipboard_text(&self, text: &str, _: slint::platform::Clipboard) {
        *self.1.borrow_mut() = text.to_owned();
    }
}

#[test]
fn automatic_selection_hydrates_and_reader_controls_are_responsive_and_keyboard_accessible() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Headless(window.clone(), clipboard.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<ZoomApi>()
        .on_resolve(|action, current, min, max| {
            crate::preview_controls::zoom_or_invalid(&action, current, min, max)
        });
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        ..Default::default()
    }])));
    app.set_active_view("mail".into());
    app.window().set_size(slint::PhysicalSize::new(1280, 900));
    app.show().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (fav, _) = bounded_ui_channel();
    let (avatars, _) = bounded_ui_channel();
    let mut state = InboxState::empty(
        None,
        UiSender::new(fav, UiWake::new(app.as_weak(), |_| {})),
        None,
        UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
        false,
        false,
        WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
    );
    state.messages = mail::fixture_messages();
    state.messages.truncate(2);
    for (i, message) in state.messages.iter_mut().enumerate() {
        message.folder = "Inbox".into();
        message.body_pending = true;
        message.thread_id = Some(i as i64 + 1);
        message.html = Some(format!(
            "<body style='margin:0;padding:20px'><h2>Reader verification {i}</h2><p>Selectable <b>bold text</b> and <a href='https://example.com'>a working link</a>.</p><p><a style='display:inline-block;padding:16px;background:#e8ecff' href='https://example.com/shop'>Open details</a></p><img src='https://example.com/image.png' width='220' height='75' alt='A blocked image with an alternative'><p>Use Find, zoom, or the accessible Reader view.</p></body>"
        ).into());
    }
    state.mailboxes = fixture_mailboxes(&state.messages);
    let ids: Vec<_> = state.messages.iter().map(|m| m.id).collect();
    let renderer = state.email_renderer.clone();
    renderer
        .borrow_mut()
        .configure_resources(runtime.handle().clone(), false)
        .unwrap();
    let opened_urls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_urls = opened_urls.clone();
    register_renderer_input_callbacks(
        &ReaderRef::main(&app),
        &renderer,
        false,
        ExternalUrlOpener::new(move |url| {
            recorded_urls.lock().unwrap().push(url.to_owned());
            Err("test host unavailable".into())
        }),
    );
    app.invoke_open_email_link("https://example.com/external".into());
    assert_eq!(
        *opened_urls.lock().unwrap(),
        ["https://example.com/external"]
    );
    assert_eq!(app.get_render_message().key, "Could not open link: {}");
    assert_eq!(app.get_render_message().argument, "test host unavailable");
    app.invoke_open_email_link("javascript:alert(1)".into());
    app.invoke_open_email_link("#fragment".into());
    // Mail links never go to the browser. This one waits for the composer,
    // which is connected at the end of the test.
    app.invoke_open_email_link(
        "mailto:person+list@example.com?subject=Hello+there%21&bcc=hidden@example.com".into(),
    );
    assert_eq!(opened_urls.lock().unwrap().len(), 1);
    assert!(!app.global::<ComposerUi>().get_open());
    // A link whose text names another site asks first, and then opens the
    // address chosen; so does one whose site could pass for another (#257).
    let reader = app.global::<EmailReader>();
    let question = app.global::<LinkWarning>();
    reader.invoke_open_link(
        "https://evil.example/login".into(),
        "https://www.paypal.com".into(),
    );
    assert!(question.get_open());
    assert_eq!(question.get_kind(), "mismatch");
    assert_eq!(question.get_text_site(), "www.paypal.com");
    assert_eq!(question.get_link_site(), "evil.example");
    assert_eq!(opened_urls.lock().unwrap().len(), 1);
    question.set_open(false);
    question.invoke_go(true);
    assert_eq!(
        opened_urls.lock().unwrap().last().map(String::as_str),
        Some("https://www.paypal.com/")
    );
    reader.invoke_open_link("https://xn--80ak6aa92e.com/".into(), "".into());
    assert!(question.get_open());
    assert_eq!(question.get_kind(), "lookalike");
    assert_eq!(question.get_link_site(), "xn--80ak6aa92e.com");
    question.set_open(false);
    question.invoke_go(false);
    assert_eq!(
        opened_urls.lock().unwrap().last().map(String::as_str),
        Some("https://xn--80ak6aa92e.com/")
    );
    // Text that names the link's own site opens it straight away.
    reader.invoke_open_link(
        "https://www.example.com/a".into(),
        "https://example.com".into(),
    );
    assert!(!question.get_open());
    assert_eq!(opened_urls.lock().unwrap().len(), 4);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let requests2 = requests.clone();
    app.global::<EmailReader>()
        .on_ensure_body(move |id| requests2.borrow_mut().push(id));
    app.set_sidebar_rows(Rc::clone(&state.sidebar_rows).into());
    let state = Rc::new(RefCell::new(state));
    register_settings_preference_callbacks(&app, &state, runtime.handle());
    reader_host::offer_texts(&ReaderRef::main(&app), &state, runtime.handle());
    render_current(&app, &state, runtime.handle()).unwrap();
    assert_eq!(requests.borrow().last(), Some(&ids[0]));
    let sidebar = app.get_sidebar_rows();
    assert!(sidebar.row_count() > 0);
    render_current(&app, &state, runtime.handle()).unwrap();
    assert_eq!(
        sidebar,
        app.get_sidebar_rows(),
        "selecting a message must not rebuild unchanged folders"
    );
    // Archive removes the current row, and render_current chooses the next.
    app.global::<MessageColors>().set_original(true);
    state.borrow_mut().messages.remove(0);
    render_current(&app, &state, runtime.handle()).unwrap();
    assert!(
        !app.global::<MessageColors>().get_original(),
        "original colors apply only to the current message"
    );
    assert_eq!(requests.borrow().last(), Some(&ids[1]));
    assert_eq!(app.global::<EmailReader>().get_message_id(), ids[1]);
    assert!(
        app.global::<ReaderUi>()
            .invoke_plain_text(0)
            .contains("Reader verification 1")
    );
    let draw = |name: &str, width: u32, height: u32| {
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        slint::platform::update_timers_and_animations();
        // Visual regression frames capture the settled finite transitions.
        // Loading shimmers use animation-tick and intentionally remain active.
        std::thread::sleep(std::time::Duration::from_millis(280));
        slint::platform::update_timers_and_animations();
        app.window().request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        window.draw_if_needed(|r| {
            r.render(&mut pixels, width as usize);
        });
        let (w, h) = email_viewport_size(&ReaderRef::main(&app));
        if let Some(frame) = renderer
            .borrow_mut()
            .render_cpu(w, h, 1.0, renderer::PaintExtent::Everything)
            .unwrap()
        {
            apply_cpu_frame(&ReaderRef::main(&app), frame);
        }
        sync_reader_metadata(&ReaderRef::main(&app), &renderer);
        app.window().request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut pixels, width as usize);
        });
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        std::fs::create_dir_all("tmp/blitz-fixes").unwrap();
        image::save_buffer(
            format!("tmp/blitz-fixes/{name}.png"),
            &bytes,
            width,
            height,
            image::ColorType::Rgb8,
        )
        .unwrap();
    };
    app.set_theme_mode("light".into());
    draw("message-loading", 1280, 900);
    app.global::<EmailReader>().set_body_pending(false);
    let loaded_rows = app.get_email_count();
    app.set_email_count(0);
    app.set_mail_page_loading(true);
    draw("navigation-loading", 1280, 900);
    app.set_show_avatars(false);
    draw("navigation-loading-no-avatars", 1280, 900);
    app.set_workspace_layout("minimal".into());
    draw("navigation-loading-minimal-no-avatars", 1280, 900);
    app.set_workspace_layout("default".into());
    app.set_show_avatars(true);
    app.set_mail_page_loading(false);
    app.set_email_count(loaded_rows);
    draw("desktop", 1280, 900);
    let pointer = |x: f32, y: f32| {
        app.window()
            .dispatch_event(slint::platform::WindowEvent::PointerPressed {
                position: slint::LogicalPosition::new(x, y),
                button: slint::platform::PointerEventButton::Left,
            });
        app.window()
            .dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(x, y),
                button: slint::platform::PointerEventButton::Left,
            });
    };
    let key = |text: slint::SharedString, pressed: bool| {
        app.window().dispatch_event(if pressed {
            slint::platform::WindowEvent::KeyPressed { text }
        } else {
            slint::platform::WindowEvent::KeyReleased { text }
        });
    };
    // Icon controls must remain keyboard operable after replacing native buttons.
    pointer(721.0, 263.0);
    assert_eq!(
        app.global::<ReaderUi>().get_email_scroll_y(),
        0.0,
        "zoom must not hide the remote-image consent banner"
    );
    let zoom_after_click = renderer.borrow().zoom;
    assert!(zoom_after_click < 1.0);
    key(slint::platform::Key::Return.into(), true);
    key(slint::platform::Key::Return.into(), false);
    assert!(renderer.borrow().zoom < zoom_after_click);
    key(slint::platform::Key::Tab.into(), true);
    key(slint::platform::Key::Tab.into(), false);
    key(slint::platform::Key::Space.into(), true);
    key(slint::platform::Key::Space.into(), false);
    assert_eq!(
        renderer.borrow().zoom,
        1.0,
        "Tab and Space must reach reset zoom"
    );
    app.global::<EmailReader>()
        .invoke_command("zoom-set:125%".into());
    assert_eq!(renderer.borrow().zoom, 1.25);
    app.global::<EmailReader>()
        .invoke_command("zoom-set:NaN".into());
    assert_eq!(renderer.borrow().zoom, 1.25);
    app.global::<EmailReader>()
        .invoke_command("zoom-set:100%".into());
    // Edit the real percentage field, then exercise buttons after its initial
    // text binding has been overwritten. Clipboard observes the displayed value.
    let shortcut = |letter: &str| {
        key(slint::platform::Key::Control.into(), true);
        key(letter.into(), true);
        key(letter.into(), false);
        key(slint::platform::Key::Control.into(), false);
    };
    let copy_zoom = || {
        pointer(820.0, 263.0);
        shortcut("a");
        shortcut("c");
        clipboard.borrow().clone()
    };
    pointer(820.0, 263.0);
    shortcut("a");
    key("21%".into(), true);
    key("21%".into(), false);
    key(slint::platform::Key::Return.into(), true);
    key(slint::platform::Key::Return.into(), false);
    draw("zoom-clamped", 1280, 900);
    assert_eq!(renderer.borrow().zoom, 0.5);
    assert_eq!(
        copy_zoom(),
        "50%",
        "typed values must show the applied clamp"
    );
    pointer(874.0, 263.0);
    draw("zoom-in", 1280, 900);
    assert_eq!(copy_zoom(), "60%");
    pointer(721.0, 263.0);
    draw("zoom-out", 1280, 900);
    assert_eq!(copy_zoom(), "50%");
    // Fit may leave zoom unchanged; it must still discard an unsubmitted draft.
    shortcut("a");
    key("21%".into(), true);
    key("21%".into(), false);
    pointer(919.0, 263.0);
    draw("zoom-fit", 1280, 900);
    assert_eq!(
        copy_zoom(),
        format!(
            "{}%",
            (app.global::<EmailReader>().get_zoom() * 100.0).round()
        )
    );
    pointer(764.0, 263.0);
    draw("zoom-reset", 1280, 900);
    assert_eq!(copy_zoom(), "100%");
    shortcut("a");
    key("NaN".into(), true);
    key("NaN".into(), false);
    key(slint::platform::Key::Return.into(), true);
    key(slint::platform::Key::Return.into(), false);
    draw("zoom-invalid", 1280, 900);
    assert_eq!(copy_zoom(), "100%");
    draw("desktop-tooltip", 1280, 900);
    pointer(750.0, 431.0);
    key(slint::platform::Key::Control.into(), true);
    key("a".into(), true);
    key("a".into(), false);
    assert!(
        app.global::<ReaderUi>().get_has_selection(),
        "Ctrl+A must reach the rendered body"
    );
    key("c".into(), true);
    key("c".into(), false);
    key(slint::platform::Key::Control.into(), false);
    assert!(
        clipboard.borrow().contains("Reader verification"),
        "The hidden clipboard bridge must remain functional"
    );
    // The link opens as the message's links do, past the check of where it
    // leads.
    let opened = opened_urls.lock().unwrap().len();
    key(slint::platform::Key::Tab.into(), true);
    key(slint::platform::Key::Tab.into(), false);
    key(slint::platform::Key::Return.into(), true);
    key(slint::platform::Key::Return.into(), false);
    assert!(
        opened_urls.lock().unwrap()[opened..]
            .first()
            .is_some_and(|url| url.starts_with("https://example.com")),
        "Tab must leave the document for its first actionable link"
    );
    assert!(!app.global::<LinkWarning>().get_open());
    app.global::<EmailReader>()
        .invoke_find("selectable".into(), 0);
    assert_eq!(app.global::<EmailReader>().get_find_status(), "1 / 1");
    app.global::<EmailReader>().invoke_command("zoom-in".into());
    assert!(renderer.borrow().zoom > 1.0);
    app.set_theme_mode("dark".into());
    draw("desktop-dark", 1280, 900);
    assert!(app.global::<MessageColors>().get_dark());
    let source = reader_host::html_source(&state, ReaderKey::Main);
    assert!(source.is_some());
    let selection = renderer.borrow().selected_text();
    let loaded_key = renderer.borrow().loaded_key;
    let tile_count = renderer.borrow().tile_count;
    app.global::<MessageColors>().set_original(true);
    draw("message-original-colors", 1280, 900);
    assert_eq!(reader_host::html_source(&state, ReaderKey::Main), source);
    assert_eq!(renderer.borrow().selected_text(), selection);
    assert_eq!(renderer.borrow().loaded_key, loaded_key);
    assert!(renderer.borrow().tile_count > tile_count);
    app.global::<MessageColors>().set_original(false);
    draw("message-adapted-colors", 1280, 900);
    assert_eq!(renderer.borrow().selected_text(), selection);
    app.global::<MessageColors>().invoke_choose("light".into());
    draw("message-light-in-dark-app", 1280, 900);
    assert!(!app.global::<MessageColors>().get_dark());
    app.global::<MessageColors>()
        .invoke_choose("unsupported".into());
    assert_eq!(app.global::<MessageColors>().get_preference(), "light");
    app.set_theme_mode("light".into());
    app.global::<MessageColors>().invoke_choose("dark".into());
    draw("message-dark-in-light-app", 1280, 900);
    assert!(app.global::<MessageColors>().get_dark());
    app.global::<MessageColors>().invoke_choose("system".into());
    draw("phone-list", 390, 844);
    pointer(30.0, 30.0);
    draw("phone-folders", 390, 844);
    pointer(360.0, 220.0);
    draw("phone-list-closed", 390, 844);
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: slint::LogicalPosition::new(210.0, 180.0),
            button: slint::platform::PointerEventButton::Left,
        });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(210.0, 180.0),
            button: slint::platform::PointerEventButton::Left,
        });
    draw("phone", 390, 844);
    pointer(120.0, 100.0);
    draw("phone-message", 390, 844);
    draw("tablet", 768, 1024);
    draw("phone-landscape", 844, 390);
    let reader_mode = |on| {
        app.global::<EmailReader>().set_reader_mode(on);
        app.global::<EmailReader>()
            .invoke_command("reader-mode".into());
    };
    reader_mode(true);
    app.global::<MessageColors>().set_preference("dark".into());
    app.set_theme_mode("dark".into());
    draw("reader-dark", 390, 844);
    draw("reader-desktop", 1280, 900);
    let flush_reader_layout = || {
        app.window().request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); 1280 * 900];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 1280);
        });
        pixels
    };
    // A sparse HTML layout can be far taller than its extracted reader text.
    // Switching surfaces must not leave the HTML scroll range behind (#24).
    let original_html = state.borrow().messages[0].html.clone();
    {
        let mut state = state.borrow_mut();
        state.messages[0].html = Some(
            "<html><body style='margin:0;padding:20px'><h2>Reader verification 1</h2><div style='height:3600px'></div><p>Selectable text and a <a href='https://example.com'>working link</a>.</p></body></html>".into(),
        );
        state.messages[0].body_pending = false;
    }
    reader_mode(false);
    render_current(&app, &state, runtime.handle()).unwrap();
    draw("html-before-reader", 1280, 900);
    assert_eq!(app.global::<EmailReader>().get_items().row_count(), 0);
    let long_html_aspect = app.global::<ReaderUi>().get_email_content_aspect();
    assert!(
        long_html_aspect * app.global::<ReaderUi>().get_email_viewport_width()
            > 2.0 * app.global::<ReaderUi>().get_email_viewport_height(),
        "The HTML fixture must actually be taller than the viewport"
    );
    // The scroll keys go to the body once a click focuses it.
    pointer(1000.0, 550.0);
    key(slint::platform::Key::End.into(), true);
    key(slint::platform::Key::End.into(), false);
    assert!(
        -app.global::<ReaderUi>().get_email_scroll_y()
            > app.global::<ReaderUi>().get_email_viewport_height(),
        "The long HTML message should have a real outer scroll range"
    );
    // End stops where the scroll ends, so the wheel can't take it further,
    // and nothing past the message shows (#800).
    let end = app.global::<ReaderUi>().get_email_scroll_y();
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(1000.0, 550.0),
            delta_x: 0.0,
            delta_y: -320.0,
        });
    std::thread::sleep(std::time::Duration::from_millis(300));
    slint::platform::update_timers_and_animations();
    assert!(
        (app.global::<ReaderUi>().get_email_scroll_y() - end).abs() <= 1.0,
        "End must stop at the end of the message"
    );
    // A find match near the end scrolls only as far as End does, so Up moves
    // on from the same place (#828).
    key(slint::platform::Key::UpArrow.into(), true);
    key(slint::platform::Key::UpArrow.into(), false);
    let above_end = app.global::<ReaderUi>().get_email_scroll_y();
    key(slint::platform::Key::Home.into(), true);
    key(slint::platform::Key::Home.into(), false);
    app.global::<EmailReader>()
        .invoke_find("selectable".into(), 0);
    slint::platform::update_timers_and_animations();
    key(slint::platform::Key::UpArrow.into(), true);
    key(slint::platform::Key::UpArrow.into(), false);
    assert!(
        (app.global::<ReaderUi>().get_email_scroll_y() - above_end).abs() <= 1.0,
        "A find match near the end must not scroll past it"
    );
    reader_mode(true);
    draw("reader-long-html", 1280, 900);
    assert!(!app.global::<EmailReader>().get_body_pending());
    assert!(app.global::<EmailReader>().get_items().row_count() > 0);
    assert_eq!(app.global::<ReaderUi>().get_email_scroll_y(), 0.0);
    let header_pixels = |pixels: &[Rgb8Pixel]| {
        pixels
            .as_chunks::<1280>()
            .0
            .iter()
            .skip(140)
            .take(110)
            .flat_map(|row| row[850..1230].iter().map(|p| [p.r, p.g, p.b]))
            .collect::<Vec<_>>()
    };
    let header_before_wheel = header_pixels(&flush_reader_layout());
    for delta_y in [-320.0, 320.0] {
        app.window()
            .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(1000.0, 550.0),
                delta_x: 0.0,
                delta_y,
            });
        std::thread::sleep(std::time::Duration::from_millis(300));
        slint::platform::update_timers_and_animations();
        assert!(
            (app.global::<ReaderUi>().get_email_content_aspect() - long_html_aspect).abs() < 0.1
        );
        assert_eq!(
            header_pixels(&flush_reader_layout()),
            header_before_wheel,
            "Scrolling the reader body must leave its header in place"
        );
    }
    reader_mode(false);
    draw("html-after-reader", 1280, 900);
    pointer(1000.0, 550.0);
    key(slint::platform::Key::End.into(), true);
    key(slint::platform::Key::End.into(), false);
    assert!(
        -app.global::<ReaderUi>().get_email_scroll_y()
            > app.global::<ReaderUi>().get_email_viewport_height(),
        "Switching back must restore the HTML scroll range"
    );
    state.borrow_mut().messages[0].html = original_html;
    render_current(&app, &state, runtime.handle()).unwrap();
    reader_mode(true);
    app.global::<ReaderUi>().invoke_select_email_text();
    assert!(app.global::<ReaderUi>().get_has_selection());
    // Hydrated attachments must survive a body-rendering failure and remain
    // projected independently of the HTML/plain-text reader.
    state.borrow_mut().messages[0].attachments = vec![
        flectar_mail_core::models::AttachmentMeta {
            id: 42,
            filename: Some("Project overview.pdf".into()),
            mime_type: Some("application/pdf".into()),
            size: Some(1024),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        },
        flectar_mail_core::models::AttachmentMeta {
            id: 43,
            filename: Some("email-logo.png".into()),
            mime_type: Some("image/png".into()),
            size: Some(512),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        },
    ];
    render_current(&app, &state, runtime.handle()).unwrap();
    assert_eq!(app.global::<MailAttachments>().get_rows().row_count(), 2);
    // A structural rejection while the reader is open must never leave the
    // previous message's accessible content visible over the fallback.
    state.borrow_mut().messages[0].html = Some("<span>x</span>".repeat(16_000).into());
    render_current(&app, &state, runtime.handle()).unwrap();
    assert!(app.global::<ReaderUi>().get_text_mode());
    assert!(!app.global::<EmailReader>().get_available());
    assert!(!app.global::<ReaderUi>().get_has_selection());
    assert!(app.global::<ReaderUi>().get_selected_text().is_empty());
    assert!(!app.global::<EmailReader>().get_reader_mode());
    assert_eq!(app.global::<EmailReader>().get_items().row_count(), 0);
    assert!(
        !app.global::<ReaderUi>()
            .invoke_plain_text(0)
            .contains("Reader verification")
    );
    assert_eq!(app.global::<MailAttachments>().get_rows().row_count(), 2);
    let attachment_rows = app.global::<MailAttachments>().get_rows();
    let mut image_attachment = attachment_rows.row_data(1).unwrap();
    let mut thumbnail = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(96, 64);
    for (index, pixel) in thumbnail.make_mut_slice().iter_mut().enumerate() {
        *pixel = slint::Rgba8Pixel::new(24, 120 + (index % 96) as u8, 176, 255);
    }
    image_attachment.thumbnail = slint::Image::from_rgba8(thumbnail);
    image_attachment.has_thumbnail = true;
    attachment_rows.set_row_data(1, image_attachment);
    app.set_theme_mode("light".into());
    draw("mail-attachments-fallback", 1280, 900);
    draw("mail-attachments-landscape", 844, 390);
    assert!(
        app.global::<ReaderUi>().get_email_viewport_height() >= 40.0,
        "Short windows must retain room for the body while attachments remain available in the toolbar"
    );
    app.global::<ReaderUi>().set_text_mode(false);
    app.global::<ReaderUi>().set_email_content_aspect(8.0);
    app.global::<EmailReader>().invoke_command("end".into());
    draw("mail-long-message-actions", 1280, 900);

    // Exercise the same percentage editor in the attachment dialog. A wide
    // bitmap verifies fit on resize and manual zoom preservation without a
    // network dependency or loading a native PDF library in this UI test.
    let attachments = app.global::<MailAttachments>();
    attachments.set_name("Project overview.pdf".into());
    let mut page_pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(2400, 1600);
    for (index, pixel) in page_pixels.make_mut_slice().iter_mut().enumerate() {
        *pixel = slint::Rgba8Pixel::new(
            (index % 2400 / 10) as u8,
            (index / 2400 / 7) as u8,
            128,
            255,
        );
    }
    attachments.set_image(slint::Image::from_rgba8(page_pixels));
    attachments.set_pages(2);
    attachments.set_page_width(1200.0);
    attachments.set_page_height(800.0);
    attachments.set_is_image(true);
    attachments.set_open(true);
    draw("mail-preview-dialog", 1280, 900);
    let copy_preview_zoom = || {
        pointer(280.0, 176.0);
        shortcut("a");
        shortcut("c");
        clipboard.borrow().clone()
    };
    let fitted = copy_preview_zoom();
    assert_ne!(
        fitted, "100%",
        "Wide pages should fit the dialog on opening"
    );
    shortcut("a");
    key("150%".into(), true);
    key("150%".into(), false);
    key(slint::platform::Key::Return.into(), true);
    key(slint::platform::Key::Return.into(), false);
    draw("mail-preview-zoom", 1280, 900);
    assert_eq!(copy_preview_zoom(), "150%");
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: slint::LogicalPosition::new(900.0, 500.0),
            button: slint::platform::PointerEventButton::Left,
        });
    for (x, y) in [(700.0, 450.0), (600.0, 400.0)] {
        app.window()
            .dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(x, y),
            });
    }
    draw("mail-preview-pan", 1280, 900);
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(600.0, 400.0),
            button: slint::platform::PointerEventButton::Left,
        });
    let before = image::open("tmp/blitz-fixes/mail-preview-zoom.png")
        .unwrap()
        .to_rgb8();
    let after = image::open("tmp/blitz-fixes/mail-preview-pan.png")
        .unwrap()
        .to_rgb8();
    assert_ne!(
        before.get_pixel(700, 500),
        after.get_pixel(700, 500),
        "Dragging must pan an enlarged preview"
    );
    draw("mail-preview-resize", 1200, 800);
    draw("mail-preview-restored", 1280, 900);
    assert_eq!(
        copy_preview_zoom(),
        "150%",
        "Resizing must preserve manual zoom"
    );
    pointer(378.0, 176.0);
    draw("mail-preview-fit", 1280, 900);
    assert_eq!(copy_preview_zoom(), fitted);
    let weak = app.as_weak();
    attachments.on_command(move |action, _| {
        if action == "close" {
            weak.unwrap().global::<MailAttachments>().set_open(false);
        }
    });
    key(slint::platform::Key::Escape.into(), true);
    key(slint::platform::Key::Escape.into(), false);
    assert!(
        !attachments.get_open(),
        "Escape must close a preview while its zoom editor is focused"
    );
    // High-frequency scroll input updates the final position immediately.
    // The first scroll past what is painted paints what it shows, so that no
    // frame shows it blank, and the raster work of the jumps that follow is
    // deferred and coalesced into one timer callback.
    app.global::<ReaderUi>().set_remote_images_blocked(false);
    app.global::<ReaderUi>().set_text_mode(false);
    let html = format!(
        "<body>{}</body>",
        "<p style='height:110px'>Scroll integration</p>".repeat(100)
    );
    renderer.borrow_mut().set_zoom(1.0);
    renderer.borrow_mut().set_auto_fit(false);
    renderer
        .borrow_mut()
        .set_email(renderer::prepare_email_html(&html).unwrap());
    let (width, height) = email_viewport_size(&ReaderRef::main(&app));
    let frame = renderer
        .borrow_mut()
        .render_cpu(width, height, 1.0, renderer::PaintExtent::Everything)
        .unwrap()
        .unwrap();
    apply_cpu_frame(&ReaderRef::main(&app), frame);
    let rest = || {
        std::thread::sleep(Duration::from_millis(25));
        slint::platform::update_timers_and_animations();
    };
    // The pane takes in the message's size and tells what shows of it, which
    // mustn't come in between the scrolls below.
    sync_reader_metadata(&ReaderRef::main(&app), &renderer);
    slint::platform::update_timers_and_animations();
    rest();
    let tiles_model = app.global::<ReaderUi>().get_email_tiles();
    let tiles_before = renderer.borrow().tile_count;
    let layouts_before = renderer.borrow().layout_count;
    let scroll = |y: f32| {
        app.global::<ReaderUi>().invoke_email_scroll(y, height);
    };
    scroll(1500.0);
    let tiles_shown = renderer.borrow().tile_count;
    assert!(tiles_shown > tiles_before, "the scroll must not show blank");
    for y in [3000.0, 4500.0, 6000.0] {
        scroll(y);
    }
    assert_eq!(
        renderer.borrow().tile_count,
        tiles_shown,
        "the input after it must not rasterize synchronously"
    );
    rest();
    assert!(renderer.borrow().tile_count > tiles_shown);
    assert_eq!(
        renderer.borrow().tile_count - tiles_shown,
        renderer.borrow().retained_tiles().len() as u64,
        "nothing is painted for the places it passed"
    );
    // A flick brings another strip into view with every frame. It shows with
    // the scroll that brought it, even one that soon follows the last. More of
    // them wait for the app to draw.
    let mut y = 6000.0;
    for _ in 0..3 {
        rest();
        while renderer.borrow().needs_repaint() {
            rest();
        }
        let painted = (0..8)
            .take_while(|_| {
                y += 250.0;
                scroll(y);
                !renderer.borrow().needs_repaint()
            })
            .count();
        // The tiles around the view show some of them without painting.
        assert!((2..=5).contains(&painted), "{painted} scrolls in a row");
    }
    assert_eq!(renderer.borrow().layout_count, layouts_before);
    assert_eq!(
        app.global::<ReaderUi>().get_email_tiles(),
        tiles_model,
        "scroll must retain Slint's tile model"
    );

    state.borrow_mut().messages.clear();
    render_current(&app, &state, runtime.handle()).unwrap();
    assert_eq!(app.global::<MailAttachments>().get_rows().row_count(), 0);
    assert_eq!(app.global::<EmailReader>().get_message_id(), -1);
    assert!(app.global::<EmailReader>().get_notice().is_empty());
    assert!(!app.global::<EmailReader>().get_available());
    // Renderer preferences persist independently of database startup and take
    // effect only after restart. This test never initializes a GPU.
    let preferences = tempfile::tempdir().unwrap();
    let preference_path = preferences.path().join("renderer.json");
    crate::renderer_preferences::register(
        &app,
        preference_path.clone(),
        crate::renderer_preferences::RendererMode::Cpu,
        false,
        true,
        false,
    );
    let renderer_settings = app.global::<RendererSettings>();
    renderer_settings.invoke_choose("gpu".into());
    assert_eq!(
        crate::renderer_preferences::load(&preference_path),
        crate::renderer_preferences::RendererMode::Gpu
    );
    assert_eq!(renderer_settings.get_active(), "cpu");
    assert!(renderer_settings.get_restart_required());
    app.set_theme_mode("light".into());
    let view_before_settings = app.get_active_view();
    app.set_settings_tab("General".into());
    // The renderer is on the System tab.
    app.set_settings_general_tab(3);
    app.invoke_open_settings();
    draw("renderer-settings-desktop", 1280, 900);
    draw("renderer-settings-phone", 390, 844);
    renderer_settings.invoke_choose("cpu".into());
    assert!(!renderer_settings.get_restart_required());
    assert_eq!(
        crate::renderer_preferences::load(&preference_path),
        crate::renderer_preferences::RendererMode::Cpu
    );
    // A failed atomic write must retain the actual saved choice.
    crate::renderer_preferences::register(
        &app,
        preferences.path().to_owned(),
        crate::renderer_preferences::RendererMode::Cpu,
        false,
        true,
        false,
    );
    renderer_settings.invoke_choose("gpu".into());
    assert_eq!(renderer_settings.get_preferred(), "cpu");
    assert!(!renderer_settings.get_error().is_empty());
    // After a failed GPU startup the app restarts in CPU mode and says so.
    crate::renderer_preferences::register(
        &app,
        preference_path.clone(),
        crate::renderer_preferences::RendererMode::Gpu,
        false,
        true,
        true,
    );
    assert!(renderer_settings.get_gpu_failed());
    assert_eq!(renderer_settings.get_preferred(), "gpu");
    assert_eq!(renderer_settings.get_active(), "cpu");
    // A GPU start that never finished put the choice back to CPU. Choosing
    // GPU again answers that, and waits for a restart.
    crate::renderer_preferences::register(
        &app,
        preference_path.clone(),
        crate::renderer_preferences::RendererMode::Cpu,
        false,
        true,
        true,
    );
    assert!(renderer_settings.get_gpu_failed());
    assert_eq!(renderer_settings.get_preferred(), "cpu");
    renderer_settings.invoke_choose("gpu".into());
    assert!(!renderer_settings.get_gpu_failed());
    assert!(renderer_settings.get_restart_required());
    // Escape leaves Settings for the screen it was opened from.
    key(slint::platform::Key::Escape.into(), true);
    key(slint::platform::Key::Escape.into(), false);
    assert_eq!(
        app.get_active_view(),
        view_before_settings,
        "Escape must close Settings"
    );
    app.invoke_close_settings();
    app.set_active_view("contacts".into());
    app.set_contacts(ModelRc::default());
    app.set_contact_loading_more(true);
    draw("contacts-loading", 1280, 900);
    draw("contacts-loading-phone", 390, 844);
    app.set_theme_mode("dark".into());
    draw("contacts-loading-dark", 1280, 900);
    app.set_theme_mode("light".into());
    app.set_contact_loading_more(false);
    app.set_active_view("files".into());
    app.global::<FilesUi>().set_rows(ModelRc::default());
    app.global::<FilesUi>().set_list_loading(true);
    draw("files-loading", 1280, 900);
    draw("files-loading-phone", 390, 844);
    app.set_theme_mode("dark".into());
    draw("files-loading-dark", 1280, 900);
    app.set_theme_mode("light".into());
    app.global::<FilesUi>().set_list_loading(false);
    app.set_active_view("mail".into());
    for view in ["calendar", "contacts", "files", "mail", "calendar", "mail"] {
        app.set_active_view(view.into());
        draw(&format!("product-switch-{view}"), 1280, 900);
        if view == "mail" {
            assert!(app.global::<ReaderUi>().get_email_viewport_width() > 1.0);
            assert!(app.global::<ReaderUi>().get_email_viewport_height() > 1.0);
        }
    }
    // Releasing a product must retain the source record of an edited contact.
    let contact = ContactRecord {
        details: Default::default(),
        id: 1,
        name: "Original name".into(),
        email: "contact@example.com".into(),
        phone: String::new(),
        company: String::new(),
        job_title: String::new(),
        website: String::new(),
        birthday: String::new(),
        postal_address: String::new(),
        notes: String::new(),
        tags: String::new(),
        is_favorite: false,
        interactions: 0,
        last_interacted: None,
        account_ids: Vec::new(),
        // This assertion exercises the regular All contacts editor. Suggested
        // records are intentionally filtered into the Suggestions scope.
        is_managed: true,
    };
    let directory = Rc::new(RefCell::new(ContactDirectoryState::new(
        vec![contact],
        false,
    )));
    apply_contact_directory(&app, &directory);
    app.set_contact_name("Unsaved name".into());
    assert!(!contacts::release_directory(
        &app,
        &mut directory.borrow_mut()
    ));
    app.set_active_view("contacts".into());
    draw("contact-edit-before-switch", 1280, 900);
    app.set_active_view("mail".into());
    draw("contact-edit-away", 1280, 900);
    app.set_active_view("contacts".into());
    draw("contact-edit-after-switch", 1280, 900);
    assert_eq!(app.get_contact_name(), "Unsaved name");
    assert_eq!(directory.borrow().contacts.len(), 1);
    app.set_contact_name("Original name".into());
    assert!(contacts::release_directory(
        &app,
        &mut directory.borrow_mut()
    ));
    assert!(directory.borrow().contacts.is_empty());
    app.set_active_view("mail".into());
    mailto_links_open_without_losing_the_draft(&app, &state, runtime.handle());
    app.hide().unwrap();
}

fn mailto_links_open_without_losing_the_draft(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    state.borrow_mut().connected_accounts = vec![Account {
        id: 1,
        email: "me@example.test".into(),
        display_name: None,
        name: None,
        avatar_url: None,
        provider: Provider::Generic,
        auth_kind: flectar_mail_core::models::AuthKind::Password,
        mail_protocol: MailProtocol::Imap,
        sync_state: "idle".into(),
        sync_error: None,
        sync_retry_at: None,
        can_create_top_level_mailbox: true,
        server_keeps_mail_days: None,
        caught_up_at: None,
        shared: false,
        read_only: false,
    }];
    app.set_compose_account_id(1);
    let frame = || {
        slint::platform::update_timers_and_animations();
        let _ = app.window().size();
    };

    // A phone writes one message at a time inside the main window.
    let composers = composer::install(
        app,
        state,
        runtime,
        std::sync::Arc::new(crate::test_support::NoDocuments),
        std::env::temp_dir(),
        false,
    );
    mailto_links::install(app, composers);
    frame();
    let ui = app.global::<ComposerUi>();
    assert!(ui.get_open(), "the waiting link opens once it can");
    assert_eq!(ui.get_to(), "person+list@example.com");
    assert_eq!(ui.get_subject(), "Hello+there!");
    assert_eq!(ui.get_bcc(), "hidden@example.com");

    // The message's sender identity has loaded, so it can be saved.
    app.global::<AccountMailPreferences>()
        .set_composer_sender_email("me@example.test".into());
    ui.set_subject("My own subject".into());
    let saved = Rc::new(RefCell::new(Vec::new()));
    let weak = app.as_weak();
    let recorded = saved.clone();
    let record_saves = || {
        let (weak, recorded) = (weak.clone(), recorded.clone());
        ui.on_save(move |_, to, _, _, subject, _, send| {
            assert!(!send, "a link must never send");
            recorded
                .borrow_mut()
                .push((to.to_string(), subject.to_string()));
            weak.unwrap().global::<ComposerUi>().invoke_close();
        });
    };
    record_saves();
    assert_eq!(mailto_links::unopened(), [""; 0]);
    // While a GPU start has shown no window yet, a link waits, and a process
    // that replaces this one gets it.
    let guard = tempfile::tempdir().unwrap();
    let gpu_start = gpu_start::guard(gpu_start::guard_path(guard.path()));
    gpu_start::calling();
    gpu_start::returned();
    // The reader's link handler was replaced by a recorder above; open the
    // link the way it does.
    let second = "mailto:second@example.com?attach=/etc/passwd";
    mailto_links::open(app, "message", [second]);
    frame();
    assert_eq!(ui.get_to(), "person+list@example.com");
    assert_eq!(mailto_links::unopened(), [second]);
    // The window closes to the background before that frame, which ends the
    // start as well.
    window_controller::prepare_for_tray(app);
    drop(gpu_start);
    frame();
    assert_eq!(mailto_links::unopened(), [""; 0]);
    assert_eq!(
        *saved.borrow(),
        [(
            "person+list@example.com".to_owned(),
            "My own subject".to_owned()
        )],
        "what the user wrote is saved to Drafts before the next link opens"
    );
    assert!(ui.get_open());
    assert_eq!(ui.get_to(), "second@example.com");
    assert_eq!(ui.get_bcc(), "");
    assert_eq!(
        ui.get_message().key,
        "Files from links are never attached for you. Attach them yourself if you trust them: {}"
    );
    assert_eq!(ui.get_message().argument, "/etc/passwd");
    assert!(ui.get_attachments().row_count() == 0);

    // What another app shares opens as a link does, and is never sent.
    // The message that opened since connected its own way to save.
    record_saves();
    app.global::<AccountMailPreferences>()
        .set_composer_sender_email("me@example.test".into());
    mailto_links::open_from_share(
        app,
        mailto_links::Shared {
            extras: flectar_mail_core::mailto::Extras {
                subject: Some("Shared page".into()),
                text: Some("https://example.com/page".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    frame();
    assert_eq!(saved.borrow().len(), 2);
    assert!(ui.get_open());
    assert_eq!(ui.get_to(), "");
    assert_eq!(ui.get_subject(), "Shared page");
    assert!(ui.get_body().starts_with("https://example.com/page"));
}

/// The desktop mail view at scale 2, drawn by Slint's software renderer like
/// CPU mode. Before Slint 1.19, that renderer panicked when it painted a
/// rectangle reaching past ±32767 physical pixels (#35), and reader surfaces
/// are as tall as a long message.
struct SoftwareReader {
    window: Rc<MinimalSoftwareWindow>,
    app: AppWindow,
    runtime: tokio::runtime::Runtime,
    state: Rc<RefCell<InboxState>>,
    renderer: Rc<RefCell<GpuEmailRenderer>>,
    pixels: RefCell<Vec<Rgb8Pixel>>,
    /// The window's size in physical pixels.
    size: (u32, u32),
    _cache: tempfile::TempDir,
}

impl SoftwareReader {
    fn new(messages: Vec<MailMessage>) -> Self {
        Self::build(messages, (2560, 1800), 2.0, false)
    }

    /// A phone's window, 1080x2400 at 420 dpi, which has its final size
    /// before the mail view appears and never resizes it.
    fn phone(messages: Vec<MailMessage>) -> Self {
        Self::build(messages, (1080, 2400), 2.625, true)
    }

    fn build(
        messages: Vec<MailMessage>,
        (width, height): (u32, u32),
        scale_factor: f32,
        sized_first: bool,
    ) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone(), Rc::default()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.window()
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });
        if sized_first {
            app.window()
                .set_size(slint::PhysicalSize::new(width, height));
        }
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            ..Default::default()
        }])));
        app.set_active_view("mail".into());
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.show().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::new(runtime.handle(), cache.path().join("warm.json")),
        );
        state.messages = messages;
        state.mailboxes = fixture_mailboxes(&state.messages);
        app.global::<ReaderUi>()
            .set_thread_messages(state.conversation_rows.clone().into());
        let renderer = state.email_renderer.clone();
        register_renderer_input_callbacks(
            &ReaderRef::main(&app),
            &renderer,
            false,
            ExternalUrlOpener::new(|_| Err("test host unavailable".into())),
        );
        let state = Rc::new(RefCell::new(state));
        reader_host::offer_texts(&ReaderRef::main(&app), &state, runtime.handle());
        Self {
            window,
            app,
            runtime,
            state,
            renderer,
            pixels: RefCell::new(vec![Rgb8Pixel::default(); (width * height) as usize]),
            size: (width, height),
            _cache: cache,
        }
    }

    /// Project the selected conversation, then draw it.
    fn render(&self) {
        render_current(&self.app, &self.state, self.runtime.handle()).unwrap();
        self.paint();
    }

    /// Render any missing email tiles, then draw a frame.
    fn paint(&self) {
        slint::platform::update_timers_and_animations();
        let (width, height) = email_viewport_size(&ReaderRef::main(&self.app));
        if let Some(frame) = self
            .renderer
            .borrow_mut()
            .render_cpu(
                width,
                height,
                self.app.window().scale_factor(),
                renderer::PaintExtent::Everything,
            )
            .unwrap()
        {
            apply_cpu_frame(&ReaderRef::main(&self.app), frame);
        }
        self.app.window().request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut self.pixels.borrow_mut(), self.size.0 as usize);
        });
    }

    /// Height of the open message's rendered body in physical pixels.
    fn body_height(&self) -> f32 {
        self.app.global::<ReaderUi>().get_email_viewport_width()
            * self.app.global::<EmailReader>().get_width_ratio()
            * self.app.global::<ReaderUi>().get_email_content_aspect()
            * self.app.window().scale_factor()
    }

    /// Scroll the message as the app does for a link, a page down, to where
    /// its body ends, a page back up and to the top, drawing each stop.
    fn scroll_through(&self) {
        let ui = self.app.global::<ReaderUi>();
        let height = ui.get_email_viewport_height();
        let end = (ui.get_email_scroll_document_height() - height).max(0.0);
        for y in [height * 0.85, end, end - height * 0.85, 0.0] {
            ui.set_email_scroll_y(-y.clamp(0.0, end));
            self.paint();
        }
    }
}

/// A message a few tiles tall: a red block across half the width, on blue.
fn blocks_message() -> MailMessage {
    let mut message = mail::fixture_messages().remove(0);
    message.folder = "Inbox".into();
    message.body_pending = false;
    message.html = Some(
        "<body style='margin:0;background:#00f'>\
         <div style='width:50%;height:600px;background:#f00'></div>\
         <p style='height:1200px'>End of message</p></body>"
            .into(),
    );
    message
}

#[test]
fn showing_the_original_restores_its_direction_and_keeps_remote_images_blocked() {
    use flectar_mail_core::{mime::sanitize_html, translate::MessageTranslation};

    let body = |dir: &str, greeting: &str| {
        sanitize_html(&format!(
            "<body dir='{dir}'><p dir='auto'>{greeting} <code dir='ltr'>f(1)</code></p>\
         <img src='https://example.org/header.png' alt='Banner'></body>"
        ))
    };
    let original = body("ltr", "Hello");
    let mut message = blocks_message();
    let id = i64::from(message.id);
    message.html_part = true;
    message.html = Some(original.as_str().into());
    let view = SoftwareReader::new(vec![message]);
    crate::translation::install(&view.app, &view.state, view.runtime.handle());
    view.render();
    let ui = view.app.global::<ReaderUi>();
    let original_key = view.renderer.borrow().loaded_key.unwrap();
    // The reader holds the source only while it shows it.
    assert_eq!(ui.get_selected_source(), "");
    ui.set_source_mode(true);
    view.paint();
    assert_eq!(ui.get_selected_source(), original.as_str());
    assert!(ui.get_remote_images_blocked());

    crate::translation::shown(
        id,
        Ok(MessageTranslation {
            html: Some(body("rtl", "مرحباً")),
            text: None,
            source: Some("en".to_owned()),
            target: "ar".to_owned(),
            right_to_left: true,
            partial: false,
            service: "deepl".to_owned(),
        }),
    );
    assert_ne!(view.renderer.borrow().loaded_key, Some(original_key));
    assert!(ui.invoke_plain_text(0).contains("مرحباً"));
    assert_eq!(ui.get_selected_source(), original.as_str());
    assert!(ui.get_remote_images_blocked());

    view.app.global::<Translation>().invoke_show_original();
    assert_eq!(crate::translation::shown_html(id), None);
    assert_eq!(view.renderer.borrow().loaded_key, Some(original_key));
    assert!(ui.invoke_plain_text(0).contains("Hello"));
    assert_eq!(ui.get_selected_source(), original.as_str());
    ui.set_source_mode(false);
    view.paint();
    assert_eq!(ui.get_selected_source(), "");
    assert!(ui.get_remote_images_blocked());
    view.app.hide().unwrap();
}

/// Google's badge goes with the translations Google Translate made, whichever service is chosen
/// by then.
#[test]
fn the_badge_belongs_to_the_service_that_made_the_translation() {
    use flectar_mail_core::translate::{DEEPL, GOOGLE, MessageTranslation};

    let message = blocks_message();
    let id = i64::from(message.id);
    let view = SoftwareReader::new(vec![message]);
    crate::translation::install(&view.app, &view.state, view.runtime.handle());
    view.render();
    let ui = view.app.global::<Translation>();
    for (made_by, chosen) in [(GOOGLE, DEEPL), (DEEPL, GOOGLE)] {
        crate::translation::chosen_for_test(&view.app, chosen);
        crate::translation::shown(
            id,
            Ok(MessageTranslation {
                html: Some("<p>Hello</p>".into()),
                text: None,
                source: Some("de".to_owned()),
                target: "en".to_owned(),
                right_to_left: false,
                partial: false,
                service: made_by.to_owned(),
            }),
        );
        assert_eq!(ui.get_google_attribution(), made_by == GOOGLE);
        assert_eq!(crate::translation::by_google(id), made_by == GOOGLE);
        ui.invoke_show_original();
        assert!(!ui.get_google_attribution());
        assert!(!crate::translation::by_google(id));
    }
    view.app.hide().unwrap();
}

/// A long text would be in memory once for each view of it otherwise.
#[test]
fn the_texts_of_a_message_are_made_when_something_asks_for_them() {
    let text = "Hello <team>,\n\n> the log\nis below";
    let mut message = blocks_message();
    message.html = None;
    message.html_part = false;
    message.text = Some(text.to_owned());
    assert!(message.has_body());
    let view = SoftwareReader::new(vec![message]);
    let ui = view.app.global::<ReaderUi>();
    let asked = Rc::new(Cell::new(0));
    let count = Rc::clone(&asked);
    ui.on_plain_text(move |_| {
        count.set(count.get() + 1);
        "Hello".into()
    });
    view.render();
    assert_eq!(asked.get(), 0);
    assert!(ui.get_has_plain_text());
    assert_eq!(ui.get_selected_source(), "");

    reader_host::offer_texts(&ReaderRef::main(&view.app), &view.state, view.runtime.handle());
    let shown = ui.invoke_plain_text(0);
    assert!(shown.contains("Hello <team>,") && shown.contains("the log"));
    // The text view has it as it was written.
    assert_eq!(ui.invoke_text_view(0), text);
    assert!(ui.invoke_html_source().contains("Hello &lt;team&gt;,"));
    // With nothing laid out, the text comes from the message.
    view.renderer.borrow_mut().clear();
    assert!(ui.invoke_plain_text(0).contains("the log"));
    view.app.hide().unwrap();
}

/// A translation the service left out parts of stays, with both ways out of
/// it, whatever becomes of the next try.
#[test]
fn a_translation_with_parts_missing_can_be_tried_again_or_undone() {
    use flectar_mail_core::translate::{MessageTranslation, TranslationError};

    let message = blocks_message();
    let id = i64::from(message.id);
    let view = SoftwareReader::new(vec![message]);
    crate::translation::install(&view.app, &view.state, view.runtime.handle());
    view.render();
    let ui = view.app.global::<Translation>();
    let comes = |text: &str, partial| {
        crate::translation::shown(
            id,
            Ok(MessageTranslation {
                html: Some(format!("<p>{text}</p>")),
                text: None,
                source: Some("de".to_owned()),
                target: "en".to_owned(),
                right_to_left: false,
                partial,
                service: "deepl".to_owned(),
            }),
        );
    };
    let shows = |text: &str| {
        let shown = view.app.global::<ReaderUi>().invoke_plain_text(0);
        shown.contains(text)
    };
    let bar = || (ui.get_state().to_string(), ui.get_partial());
    let partial = ("partial".to_owned(), true);

    comes("Hello Anhang", true);
    assert_eq!(bar(), partial);
    assert!(shows("Hello Anhang"));

    // The next try brings nothing new, is cancelled or fails.
    ui.set_state("translating".into());
    comes("Hello Anhang", true);
    assert_eq!(bar(), partial);
    let try_again = || {
        let task = view.runtime.spawn(std::future::pending::<()>());
        crate::translation::runs(id, task.abort_handle());
        ui.set_state("translating".into());
        task
    };
    try_again();
    ui.invoke_cancel();
    assert_eq!(bar(), partial);
    ui.set_state("translating".into());
    let offline = TranslationError::Unreachable.into();
    crate::translation::shown(id, Err(offline));
    assert_eq!(bar(), ("failed".to_owned(), true));
    assert!(shows("Hello Anhang"));

    // The way back ends a try under way.
    let task = try_again();
    ui.invoke_show_original();
    let ended = view
        .runtime
        .block_on(async { tokio::time::timeout(std::time::Duration::from_secs(10), task).await });
    assert!(ended.unwrap().unwrap_err().is_cancelled());
    assert_eq!(bar(), ("offer".to_owned(), false));
    assert!(shows("End of message"));

    comes("Hello attachment", false);
    assert_eq!(bar(), ("shown".to_owned(), false));
    view.app.hide().unwrap();
}

/// The tiles around what shows can wait until the reader has been at rest, so
/// the pane saying where a message that has just opened stands paints none.
#[test]
fn an_opened_message_paints_what_shows_first() {
    let view = SoftwareReader::new(vec![blocks_message()]);
    render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    let after = |wait| {
        let ui = view.app.global::<ReaderUi>();
        ui.invoke_email_scroll(0.0, ui.get_email_viewport_height());
        std::thread::sleep(wait);
        slint::platform::update_timers_and_animations();
        let renderer = view.renderer.borrow();
        (renderer.needs_repaint(), renderer.needs_margin())
    };
    assert_eq!(after(Duration::from_millis(60)), (false, true));
    assert_eq!(after(Duration::from_millis(510)), (false, false));
    view.app.hide().unwrap();
}

/// The pane stops at the message's end, short of a match there. Found again,
/// where nothing scrolls any more, the match still shows with what is above.
#[test]
fn finding_a_match_near_the_end_leaves_nothing_blank() {
    let mut message = blocks_message();
    message.html = Some(
        format!(
            "<body style='margin:0;background:#00f'>{}<p style='margin:0'>Last</p></body>",
            "<p style='height:300px;margin:0'>Words</p>".repeat(8)
        )
        .into(),
    );
    let view = SoftwareReader::new(vec![message]);
    view.app
        .global::<MotionSettings>()
        .set_preference("none".into());
    view.render();
    let picture = |found: bool| {
        if found {
            view.app
                .global::<EmailReader>()
                .invoke_find("Last".into(), 1);
        }
        view.paint();
        view.pixels.borrow().clone()
    };
    let top = picture(false);
    let found = picture(true);
    assert!(found != top, "the message scrolls to the match");
    assert!(picture(true) == found, "the match shows as it did");
    view.app.hide().unwrap();
}

/// A message may have styles for a narrow reader that can't be laid out. Its
/// text shows there, and the message itself once the reader is wide enough.
#[test]
fn a_message_shows_as_text_only_while_its_reader_is_too_narrow() {
    let messages: Vec<_> = (0..3)
        .map(|n| {
            let mut message = blocks_message();
            message.id += n;
            message.thread_id = message.thread_id.map(|thread| thread + i64::from(n));
            message.message_id = message.message_id.map(|id| id + i64::from(n));
            message
        })
        .collect();
    let ids: Vec<_> = messages.iter().map(|message| message.id).collect();
    let view = SoftwareReader::new(messages);
    let open = |index: usize| {
        view.state.borrow_mut().selected_id = Some(ids[index]);
        view.render();
        assert_eq!(
            view.app.global::<EmailReader>().get_message_id(),
            ids[index]
        );
    };
    let (app, state) = (view.app.as_weak(), view.state.clone());
    let runtime = view.runtime.handle().clone();
    let asked = Rc::new(Cell::new(0));
    let counted = asked.clone();
    let reader = view.app.global::<EmailReader>();
    reader.on_show_again(move || {
        counted.set(counted.get() + 1);
        reader_host::show_again(&ReaderRef::main(&app.unwrap()), &state, &runtime);
    });
    let ui = view.app.global::<ReaderUi>();
    let resize = |width: u32, height: u32| {
        let size = slint::PhysicalSize::new(width, height);
        view.app.window().set_size(size);
        for _ in 0..3 {
            view.app.window().request_redraw();
            view.window.draw_if_needed(|r| {
                let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
                r.render(&mut pixels, width as usize);
            });
            std::thread::sleep(Duration::from_millis(100));
            slint::platform::update_timers_and_animations();
        }
    };
    let rendered = |when: &str| {
        assert!(reader.get_available(), "{when}: the message shows");
        assert!(!reader.get_unshown(), "{when}");
        assert!(!ui.get_text_mode(), "{when}: its text gives way");
        assert_eq!(reader.get_notice(), "", "{when}");
        assert!(
            ui.get_email_tiles().row_count() > 0,
            "{when}: it is painted"
        );
    };
    let as_text = |when: &str| {
        assert!(!reader.get_available(), "{when}: nothing is drawn");
        assert!(reader.get_unshown() && ui.get_text_mode(), "{when}");
        assert!(reader.get_notice().contains("plain text"), "{when}");
        assert!(
            ui.invoke_text_view(0).contains("End of message"),
            "{when}: its text is there"
        );
    };
    let (width, height) = view.size;
    open(0);
    resize(width, height);
    rendered("opened wide");
    let room = ui.get_email_viewport_width();
    renderer::needed_width::set(room - 50.0);

    resize(width - 400, height);
    assert!(ui.get_email_viewport_width() < room - 50.0);
    as_text("narrower while it is open");
    assert_eq!(asked.get(), 0, "it was laid out, and failed, once");
    resize(width - 440, height);
    as_text("narrower still");
    assert_eq!(asked.get(), 1, "another width is tried");
    resize(width - 440, height - 200);
    as_text("lower");
    assert_eq!(asked.get(), 1, "a lower reader is no other width");
    // While the window's edge is dragged, nothing is tried until it rests. A
    // step that took too long on a busy machine is a rest, so it drags again.
    let dragged = (0..20).any(|_| {
        let before = asked.get();
        let mut longest = Duration::ZERO;
        for step in 0..10 {
            let begun = Instant::now();
            let size = slint::PhysicalSize::new(width - 441 - step, height);
            view.app.window().set_size(size);
            slint::platform::update_timers_and_animations();
            std::thread::sleep(Duration::from_millis(20));
            longest = longest.max(begun.elapsed());
        }
        let tried = asked.get() - before;
        resize(width - 450, height);
        longest < Duration::from_millis(75) && {
            assert_eq!(tried, 0, "nothing is tried during a drag");
            assert_eq!(asked.get(), before + 1, "it is tried once it rests");
            true
        }
    });
    assert!(dragged, "no drag was quick enough");
    as_text("dragged");
    resize(width, height);
    rendered("wide again");

    // Opened while the reader is too narrow.
    resize(width - 400, height);
    open(1);
    as_text("opened narrow");
    resize(width, height);
    rendered("opened narrow, then wide");

    // Another message starts without the mark.
    resize(width - 400, height);
    as_text("narrow again");
    renderer::needed_width::set(0.0);
    open(2);
    rendered("the next message");
    view.app.hide().unwrap();
}

/// A message is loaded again when its remote images are allowed, say. It goes
/// on showing the same part, which the pane has no reason to tell again.
#[test]
fn a_message_loaded_again_shows_where_it_did() {
    let view = SoftwareReader::new(vec![blocks_message()]);
    view.render();
    view.app.global::<ReaderUi>().set_email_scroll_y(-500.0);
    view.paint();
    let shown = view.renderer.borrow().visible_region();
    assert!(shown.0 > 0.0, "the message is scrolled");
    let opened = view.renderer.borrow().loaded_key;
    {
        let html = &mut view.state.borrow_mut().messages[0].html;
        let longer = format!("{}<p>Another line</p>", html.as_ref().unwrap().short());
        *html = Some(longer.into());
    }
    render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    let renderer = view.renderer.borrow();
    assert!(renderer.loaded_key != opened, "the message is loaded again");
    let again = renderer.visible_region();
    assert_eq!(again.0, shown.0);
    assert!(again.1 >= shown.1);
    assert!(!renderer.needs_repaint());
    drop(renderer);
    view.app.hide().unwrap();
}

/// Mail that comes back shows all of its message that is in view, also when
/// the window grew meanwhile. The message can be there before its pane.
#[test]
fn a_message_comes_back_whole() {
    let view = SoftwareReader::new(vec![blocks_message()]);
    // A sidebar that arrives after the pane would change the pane's size.
    view.app.set_mail_sidebar_collapsed(true);
    let (width, height) = view.size;
    let open = || render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    let switch_to = |screen: &str, height: u32| {
        view.app.set_active_view(screen.into());
        let size = slint::PhysicalSize::new(width, height);
        view.app.window().set_size(size);
    };
    // The pane tells its size once it has kept it for 50 ms.
    let settle = || {
        view.paint();
        std::thread::sleep(Duration::from_millis(60));
        view.paint();
    };
    let rows_in_view = || {
        let (top, rows) = view.renderer.borrow().visible_region();
        assert_eq!(top, 0.0);
        rows
    };
    for message_first in [false, true] {
        switch_to("mail", height / 2);
        open();
        settle();
        let few = rows_in_view();

        // Another screen lets go of the message and its body. The window grows
        // only once the old pane is gone, which would tell its new size.
        switch_to("contacts", height / 2);
        open();
        view.paint();
        assert!(!view.renderer.borrow().has_document());
        view.state.borrow_mut().messages = vec![blocks_message()];

        switch_to("mail", height);
        if message_first {
            open();
            settle();
        } else {
            view.paint();
            open();
        }
        let rows = rows_in_view();
        assert!(
            rows > few + 400.0,
            "message first: {message_first}, {rows} rows after {few}"
        );
    }
    view.app.hide().unwrap();
}

/// A newly selected message waits for the frame that shows the list's new
/// highlight (#1066). Until then the reader keeps the previous message whole,
/// its label chips included, and then shows the new one whole.
#[test]
fn a_new_message_waits_whole_for_the_next_frame() {
    let label = |id: i64, name: &str| flectar_mail_core::models::Label {
        id,
        name: name.into(),
        color: "#6b7280".into(),
        keyword: format!("label{id}"),
        position: id,
        owner_account_id: None,
        is_auto: false,
        list_visibility: Default::default(),
    };
    let mut first = blocks_message();
    first.labels = vec![1];
    let mut second = first.clone();
    second.id = first.id + 1;
    second.thread_id = first.thread_id.map(|thread| thread + 1);
    second.message_id = first.message_id.map(|message| message + 1);
    second.labels = vec![2];
    let (first_id, second_id) = (first.id, second.id);
    let view = SoftwareReader::new(vec![first, second]);
    view.state.borrow_mut().labels = Rc::new(vec![label(1, "News"), label(2, "Work")]);
    view.state.borrow_mut().selected_id = Some(first_id);
    view.render();
    let shown = || {
        let chips = view
            .app
            .global::<ReaderUi>()
            .get_mail_labels()
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>();
        (view.app.global::<EmailReader>().get_message_id(), chips)
    };
    assert_eq!(shown(), (first_id, vec![1]));

    crate::next_frame::report_redraws();
    view.state.borrow_mut().selected_id = Some(second_id);
    render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    assert_eq!(shown(), (first_id, vec![1]), "until the frame is drawn");
    crate::next_frame::redraw();
    slint::platform::update_timers_and_animations();
    assert_eq!(shown(), (second_id, vec![2]));
}

/// The body of a message with only text is that text. A message that is here
/// is not read again each time it renders, which would render it once more.
#[test]
fn a_message_that_is_here_is_not_asked_for_again() {
    let html = blocks_message();
    let mut text = html.clone();
    text.html = None;
    text.html_part = false;
    text.text = Some("Only text".into());
    let mut without = text.clone();
    without.text = None;
    let view = SoftwareReader::new(vec![html.clone()]);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let asks = Rc::clone(&asked);
    let reader = view.app.global::<EmailReader>();
    reader.on_ensure_body(move |id| asks.borrow_mut().push(id));
    {
        let mut state = view.state.borrow_mut();
        state.using_core = true;
        state.selected_id = Some(html.id);
        state.preview_closed = false;
    }
    // The first render opens the message, which reads its conversation.
    render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    assert_eq!(*asked.borrow(), [html.id]);
    for (message, is_here) in [
        (&text, true),
        (&html, true),
        (&without, false),
    ] {
        {
            let mut state = view.state.borrow_mut();
            state.conversation_owner_id = Some(message.id);
            state.conversation_messages = vec![message.clone()];
            state.conversation_selected_index = 0;
        }
        asked.borrow_mut().clear();
        for _ in 0..2 {
            render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
        }
        assert_eq!(asked.borrow().is_empty(), is_here);
    }
    view.app.hide().unwrap();
}

/// A newly selected message waits for its body as well, which is read while
/// its row is highlighted. So it shows whole at once, not its snippet first.
#[test]
fn a_new_message_waits_for_its_body() {
    let first = blocks_message();
    let mut second = first.clone();
    second.id = first.id + 1;
    second.thread_id = first.thread_id.map(|thread| thread + 1);
    second.message_id = first.message_id.map(|message| message + 1);
    let (first_id, second_id) = (first.id, second.id);
    let view = SoftwareReader::new(vec![first.clone(), second.clone()]);
    let reader = view.app.global::<EmailReader>();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let asks = Rc::clone(&asked);
    reader.on_ensure_body(move |id| asks.borrow_mut().push(id));
    let select = |id: Option<i32>| {
        {
            let mut state = view.state.borrow_mut();
            state.selected_id = id;
            state.preview_closed = id.is_none();
        }
        asked.borrow_mut().clear();
        render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    };
    // The mail store answers with the conversation of the selected row.
    let arrives = |message: &MailMessage| {
        {
            let mut state = view.state.borrow_mut();
            state.conversation_owner_id = Some(message.id);
            state.conversation_messages = vec![message.clone()];
            state.conversation_selected_index = 0;
        }
        render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    };
    let frame = || {
        crate::next_frame::redraw();
        slint::platform::update_timers_and_animations();
    };
    let wait = || {
        std::thread::sleep(Duration::from_millis(60));
        slint::platform::update_timers_and_animations();
    };
    // The message the reader shows, and whether it shows its snippet.
    let shown = || {
        view.app
            .get_has_selected()
            .then(|| (reader.get_message_id(), reader.get_body_pending()))
    };
    view.state.borrow_mut().using_core = true;
    crate::next_frame::report_redraws();

    // The body is there before the row's highlight is drawn. An empty reader
    // stays empty until then, any other keeps the message before.
    select(None);
    let mut before = None;
    for message in [&first, &second] {
        select(Some(message.id));
        assert_eq!(*asked.borrow(), [message.id], "read at once");
        arrives(message);
        assert_eq!(shown(), before, "until the frame is drawn");
        frame();
        before = Some((message.id, false));
        assert_eq!(shown(), before);
    }

    // It comes after that frame.
    select(Some(first_id));
    frame();
    assert_eq!(shown(), Some((second_id, false)), "until the body is read");
    arrives(&first);
    assert_eq!(shown(), Some((first_id, false)));
    wait();
    assert_eq!(shown(), Some((first_id, false)));

    // It takes long, so the message shows its snippet until it comes.
    select(Some(second_id));
    frame();
    assert_eq!(shown(), Some((first_id, false)));
    wait();
    assert_eq!(shown(), Some((second_id, true)));
    arrives(&second);
    assert_eq!(shown(), Some((second_id, false)));

    // On a page of its own the message shows at once: the page slides in,
    // and must not hold the one before.
    view.app.set_workspace_layout("minimal".into());
    select(Some(first_id));
    assert_eq!(shown(), Some((first_id, true)));
    view.app.hide().unwrap();
}

/// At a start the list shows before its message is read. The empty reader waits
/// a moment for it, so it doesn't show a placeholder that fades right away.
#[test]
fn a_start_shows_no_placeholder_before_its_message() {
    let message = blocks_message();
    let id = message.id;
    let view = SoftwareReader::new(vec![message.clone()]);
    let reader = view.app.global::<EmailReader>();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let asks = Rc::clone(&asked);
    reader.on_ensure_body(move |id| asks.borrow_mut().push(id));
    let render = || render_current(&view.app, &view.state, view.runtime.handle()).unwrap();
    let shown = || {
        view.app
            .get_has_selected()
            .then(|| (reader.get_message_id(), reader.get_body_pending()))
    };
    let starts = |empty: bool| {
        {
            let mut state = view.state.borrow_mut();
            state.using_core = true;
            state.selected_id = None;
            state.preview_closed = true;
        }
        if empty {
            render();
            assert_eq!(shown(), None);
        }
        {
            let mut state = view.state.borrow_mut();
            state.selected_id = Some(id);
            state.rendered_id = None;
            state.preview_closed = false;
            state.new_list = true;
        }
        crate::mail_view_model::saved_list_shows();
        asked.borrow_mut().clear();
        render();
        assert_eq!(*asked.borrow(), [id], "read at once");
    };
    let arrives = || {
        {
            let mut state = view.state.borrow_mut();
            state.conversation_owner_id = Some(id);
            state.conversation_messages = vec![message.clone()];
            state.conversation_selected_index = 0;
        }
        render();
        assert_eq!(shown(), Some((id, false)));
    };
    crate::next_frame::report_redraws();

    starts(true);
    crate::next_frame::redraw();
    slint::platform::update_timers_and_animations();
    assert_eq!(shown(), None, "until the body is read");
    arrives();

    // One that takes long shows its snippet until it comes.
    starts(true);
    std::thread::sleep(Duration::from_millis(60));
    slint::platform::update_timers_and_animations();
    assert_eq!(shown(), Some((id, true)));
    arrives();

    // Beside a new list no message of the list before stays.
    starts(false);
    assert_eq!(shown(), Some((id, true)));
    view.app.hide().unwrap();
}

/// Until the window reports the reading pane's width, tiles are painted for
/// the fallback width, and the ratio they're drawn at must follow it: against
/// a width of 0 it scaled them up hundreds of times.
#[test]
fn an_unreported_reader_width_keeps_the_fallback_ratio() {
    let view = SoftwareReader::new(vec![blocks_message()]);
    let app = &view.app;
    app.global::<ReaderUi>().set_email_viewport_width(0.0);
    view.render();
    sync_reader_metadata(&ReaderRef::main(app), &view.renderer);
    let (fallback, _) = email_viewport_size(&ReaderRef::main(app));
    let expected = (view.renderer.borrow().layout_width / fallback).max(1.0);
    let ratio = app.global::<EmailReader>().get_width_ratio();
    assert!(
        (ratio - expected).abs() < 0.01,
        "width ratio {ratio}, expected {expected}"
    );
    app.hide().unwrap();
}

/// A phone's window has its final size before the mail view appears and never
/// resizes it. The reader must still learn the reading pane's width: without
/// it each tile was drawn hundreds of times too large, and the body showed
/// only the color of its first pixel.
#[test]
fn readers_that_never_resize_draw_tiles_at_their_painted_size() {
    let view = SoftwareReader::phone(vec![blocks_message()]);
    view.render();
    sync_reader_metadata(&ReaderRef::main(&view.app), &view.renderer);
    view.paint();
    let app = &view.app;
    let width = app.global::<ReaderUi>().get_email_viewport_width();
    assert!(width > 0.0, "the reader never learned the pane's width");
    let ratio = app.global::<EmailReader>().get_width_ratio();
    let scale = app.window().scale_factor();
    let tiles = app.global::<ReaderUi>().get_email_tiles();
    assert!(tiles.row_count() > 1, "the message spans several tiles");
    for tile in tiles.iter() {
        let drawn = tile.height * width * ratio * scale;
        let painted = tile.image.size().height as f32;
        assert!(
            (drawn - painted).abs() <= 2.0,
            "a tile painted {painted} px tall is drawn {drawn} px tall"
        );
    }
    app.hide().unwrap();
}

#[test]
fn tall_messages_paint_with_the_software_renderer() {
    let mut message = mail::fixture_messages().remove(0);
    message.folder = "Inbox".into();
    // The loading skeleton covers the whole body until it arrives.
    message.body_pending = true;
    // Templates often wrap the whole message in one link. The blocked remote
    // image leaves a placeholder taller than the coordinate range by itself.
    message.html = Some(
        "<body style='margin:0'><a href='https://example.com/'>\
         <img src='https://example.com/banner.png' width='320' height='18000' alt='Banner'>\
         <p style='height:2000px'>End of message</p></a></body>"
            .into(),
    );
    let view = SoftwareReader::new(vec![message]);
    let app = &view.app;
    view.render();
    let reader = app.global::<EmailReader>();
    let physical_height = view.body_height();
    assert!(
        physical_height > f32::from(i16::MAX),
        "the message must exceed the software renderer's range, got {physical_height}"
    );
    assert!(reader.get_body_pending());
    assert!(!app.global::<ReaderUi>().get_text_mode());
    assert!(reader.get_images().row_count() > 0);
    // The skeleton fades out over the loaded body.
    reader.set_body_pending(false);
    view.paint();
    view.scroll_through();
    // Keyboard focus outlines a link as tall as the message.
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: slint::LogicalPosition::new(750.0, 431.0),
            button: slint::platform::PointerEventButton::Left,
        });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(750.0, 431.0),
            button: slint::platform::PointerEventButton::Left,
        });
    for pressed in [true, false] {
        let text = slint::platform::Key::Tab.into();
        app.window().dispatch_event(if pressed {
            slint::platform::WindowEvent::KeyPressed { text }
        } else {
            slint::platform::WindowEvent::KeyReleased { text }
        });
    }
    assert_eq!(reader.get_destination(), "https://example.com/");
    view.paint();
    view.scroll_through();
    assert!(!app.global::<ReaderUi>().get_text_mode());
    app.hide().unwrap();
}

/// Replies quote the conversation before them, so the newest message of a
/// long thread holds every earlier one, nested as Zoho Mail does (#117).
#[test]
fn long_quoted_conversations_paint_with_the_software_renderer() {
    let mut thread = mail::fixture_messages().remove(0);
    thread.folder = "Inbox".into();
    thread.thread_id = Some(1);
    thread.message_count = 46;
    let mut quoted = String::new();
    let conversation = (0..46)
        .map(|index| {
            let quote = if quoted.is_empty() {
                String::new()
            } else {
                format!(
                    "<div style='border-top:1px solid #ccc;margin:10px 0'></div>\
                     <div class='zmail_extra'>\
                     <div>---- On Thu, 23 Oct 2026 Annie &lt;annie@example.com&gt; wrote ----</div>\
                     <blockquote style='border-left:1px solid #ccc;padding-left:6px;margin:0 0 0 5px'>\
                     <div>{quoted}</div></blockquote></div>"
                )
            };
            quoted = format!(
                "<div style='font-family:Verdana,sans-serif;font-size:10pt'>\
                 <p>Hi all,</p>\
                 <p>Reply {index}: thanks for the update. The schedule matches our records now. \
                 Please confirm the delivery window so we can book the loading dock.</p>\
                 <p>We moved the pickup to Thursday morning because the carrier could not make \
                 Wednesday. If that does not work for your team, tell us which day does and we \
                 will rebook it.</p>\
                 <p>The driver will call the front desk about an hour before arrival. Please keep \
                 the side gate open and make sure someone can sign for the pallets, since the \
                 carrier will not leave them without a signature.</p>\
                 <p>Regards,<br>Annie Example<br>Operations Lead<br>Example Logistics<br>\
                 +49 30 1234567<br>Example Street 1, 10115 Berlin</p>\
                 <p style='color:#777'>This message and its attachments are confidential and \
                 meant only for the people it is addressed to. If you received it by mistake, \
                 please tell the sender and delete it. Do not copy, forward or disclose it.</p>\
                 {quote}</div>"
            );
            MailMessage::from(MailContent {
                id: 100 + index,
                html: Some(quoted.as_str().into()),
                html_part: true,
                ..(*thread).clone()
            })
        })
        .collect();
    let view = SoftwareReader::new(vec![thread.clone()]);
    // Selecting the thread loads its conversation, which opens at the newest
    // message.
    view.render();
    {
        let mut state = view.state.borrow_mut();
        state.conversation_owner_id = Some(thread.id);
        state.conversation_messages = conversation;
        state.conversation_selected_index = 45;
    }
    view.render();
    assert_eq!(
        view.app
            .global::<ReaderUi>()
            .get_thread_messages()
            .row_count(),
        46
    );
    let physical_height = view.body_height();
    assert!(
        physical_height > f32::from(i16::MAX),
        "the newest reply must exceed the software renderer's range, got {physical_height}"
    );
    view.scroll_through();
    // An earlier reply is tall as well, and the newer headers follow it.
    select_thread_message(&view.app, &view.state, view.runtime.handle(), 40).unwrap();
    view.paint();
    assert!(view.body_height() > f32::from(i16::MAX));
    view.scroll_through();
    assert!(!view.app.global::<ReaderUi>().get_text_mode());
    view.app.hide().unwrap();
}

/// Newsletters often leave image heights to the images, so the message grows
/// past the renderer's range only once they load after the first paint (#120).
#[test]
fn messages_growing_as_images_load_paint_with_the_software_renderer() {
    use base64::Engine;
    // The column scales each small image to about 600×3000px. Tiny sources
    // decode at once, leaving the image queue all documents share to other
    // tests.
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(4, 20, image::Rgba([32, 96, 192, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let image = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    );
    let products: String = (0..10)
        .map(|index| {
            format!(
                "<tr><td style='padding-bottom:24px'><a href='https://example.com/product/{index}'>\
                 <img src='{image}#{index}' width='600' alt='Product {index}' \
                 style='display:block;width:100%;height:auto'></a>\
                 <p>Product {index}</p></td></tr>"
            )
        })
        .collect();
    let mut message = mail::fixture_messages().remove(0);
    message.folder = "Inbox".into();
    message.html = Some(
        format!(
            "<body style='margin:0'><table width='600' align='center'>{products}</table></body>"
        )
        .into(),
    );
    let view = SoftwareReader::new(vec![message]);
    view.renderer
        .borrow_mut()
        .configure_resources(view.runtime.handle().clone(), false)
        .unwrap();
    view.render();
    assert!(
        view.body_height() < f32::from(i16::MAX),
        "the message must start within the renderer's range"
    );
    // Each completed image relays out the message, as CPU mode does when Blitz
    // reports finished resources.
    for _ in 0..3_000 {
        if view.body_height() > f32::from(i16::MAX)
            && view.app.global::<EmailReader>().get_images().row_count() == 0
        {
            break;
        }
        view.runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(10)).await });
        if view.renderer.borrow_mut().poll_resources() {
            view.paint();
            sync_reader_metadata(&ReaderRef::main(&view.app), &view.renderer);
            view.paint();
        }
    }
    let physical_height = view.body_height();
    assert!(
        physical_height > f32::from(i16::MAX),
        "loaded images must grow the message past the renderer's range, got {physical_height}"
    );
    view.scroll_through();
    assert!(!view.app.global::<ReaderUi>().get_text_mode());
    view.app.hide().unwrap();
}
