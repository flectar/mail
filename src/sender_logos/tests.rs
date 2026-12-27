use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

fn picture(shade: u8) -> FaviconImages {
    let image = favicon::FaviconImage {
        width: 1,
        height: 1,
        pixels: vec![shade; 4].into(),
    };
    FaviconImages {
        small: image.clone(),
        regular: image,
        valid_until: None,
    }
}

fn mail(domain: &str, logo_domain: Option<&str>) -> MailMessage {
    MailMessage {
        domain: domain.into(),
        logo_domain: logo_domain.map(str::to_owned),
        ..Default::default()
    }
}

/// Someone who writes under a company's address without passing its checks
/// gets no logo, also while the company's own mail shows it. Nor the icon of
/// the company's website, which looks much the same.
#[test]
fn only_a_verified_message_shows_the_logo() {
    let screen = Screen::new();
    let mut state = screen.state.borrow_mut();
    let shade = |state: &InboxState, message: &MailMessage| {
        sender_icon(&state.favicon_icons, message).map(|images| images.regular.pixels[0])
    };
    let verified = mail("news.brand.example", Some("news.brand.example"));
    let forged = [
        "news.brand.example",
        "brand.example",
        "billing.brand.example",
    ];
    let other = mail("other.example", None);
    let keep_icons = |state: &mut InboxState| {
        for domain in forged.into_iter().chain(["other.example"]) {
            state.keep_icon(domain.into(), Some(picture(2)), false);
        }
    };
    keep_icons(&mut state);
    for domain in forged {
        assert_eq!(shade(&state, &mail(domain, None)), Some(2), "{domain}");
    }
    state.keep_icon(key("news.brand.example"), Some(picture(1)), true);
    // Icons that were still on their way change nothing.
    for _ in 0..2 {
        assert_eq!(shade(&state, &verified), Some(1));
        for domain in forged {
            assert_eq!(shade(&state, &mail(domain, None)), None, "{domain}");
        }
        assert_eq!(shade(&state, &other), Some(2));
        keep_icons(&mut state);
    }
}

/// A certificate can expire or be revoked while the app runs.
#[test]
fn a_logo_shows_only_until_it_has_to_be_checked_again() {
    let from_now = |seconds: i64| {
        let now = std::time::SystemTime::now();
        let by = Duration::from_secs(seconds.unsigned_abs());
        Some(if seconds < 0 { now - by } else { now + by })
    };
    let verified = mail("brand.example", Some("brand.example"));
    let logo = |valid_until| {
        let logo = FaviconImages {
            valid_until,
            ..picture(1)
        };
        HashMap::from([(key("brand.example"), logo)])
    };
    assert!(sender_icon(&logo(from_now(60)), &verified).is_some());
    let mut passed = logo(from_now(-60));
    assert!(sender_icon(&passed, &verified).is_none());
    passed.insert("brand.example".into(), picture(2));
    let icon = sender_icon(&passed, &verified).unwrap();
    assert_eq!(icon.regular.pixels[0], 2);
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl slint::platform::Platform for Headless {
    fn create_window_adapter(
        &self,
    ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Screen {
    app: AppWindow,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _updates) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let state = Rc::new(RefCell::new(InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        )));
        Self {
            app,
            state,
            runtime,
            _dir: dir,
        }
    }
}

/// Only the sender of a message that is on screen is asked about.
#[test]
fn a_logo_is_asked_for_once_its_message_is_on_screen() {
    let screen = Screen::new();
    let (app, state, runtime) = (&screen.app, &screen.state, screen.runtime.handle());
    install(app, state, runtime);
    let open = |id: i32, domain: &str| MailMessage {
        id,
        ..mail(domain, Some(domain))
    };
    {
        let mut state = state.borrow_mut();
        state.sender_logos_enabled = true;
        state.set_icon_pixels((24, 40));
        state.selected_id = Some(1);
        state.conversation_owner_id = Some(1);
        state.conversation_messages = vec![open(1, "closed.example"), open(2, "open.example")];
        state.conversation_selected_index = 1;
    }
    let take_pending = || {
        let mut pending: Vec<_> = state.borrow_mut().favicon_pending.drain().collect();
        pending.sort();
        pending
    };
    let resize = |width| {
        app.window().set_size(slint::PhysicalSize::new(width, 800));
        slint::platform::update_timers_and_animations();
    };
    let look_up = || {
        look_up_opened(app, state, runtime);
        take_pending()
    };

    // A single pane shows the list, with its first message selected and
    // loaded. Tapping it changes nothing but the page.
    resize(400);
    app.set_startup_ready(true);
    app.set_has_selected(true);
    slint::platform::update_timers_and_animations();
    assert_eq!(take_pending(), Vec::<String>::new());
    assert_eq!(look_up(), Vec::<String>::new());
    let show_page = |conversation, shown| {
        app.global::<TabsUi>().set_shown_conversation(conversation);
        app.global::<TabsUi>().set_shown(shown);
        slint::platform::update_timers_and_animations();
    };
    show_page(true, 1);
    assert_eq!(app.get_mail_compact_page(), "message");
    assert_eq!(take_pending(), [key("open.example")]);
    show_page(false, 2);
    assert_eq!(take_pending(), Vec::<String>::new());

    // Beside the list it is on screen at once.
    resize(1400);
    assert_eq!(take_pending(), [key("open.example")]);
    // With messages kept open, each of them counts.
    state.borrow_mut().kept.open.open(1, true);
    assert_eq!(look_up(), [key("closed.example"), key("open.example")]);
    // The conversation of another message is still loading.
    state.borrow_mut().selected_id = Some(3);
    assert_eq!(look_up(), Vec::<String>::new());
}

#[test]
fn logos_and_icons_are_asked_for_by_their_own_settings() {
    let screen = Screen::new();
    let (app, state, runtime) = (&screen.app, &screen.state, &screen.runtime);
    let sender = IconSender::from(&mail("brand.example", Some("brand.example")));
    let unverified = IconSender::from(&mail("mail.brand.example", None));
    let logo = || Some(key("brand.example"));
    let next = |sender: &IconSender| state.borrow().icon_to_fetch(sender);
    let to_ask = |sender: &IconSender| state.borrow().logo_to_ask_for(sender);

    // Nothing is looked for until the user turns something on.
    assert_eq!((next(&sender), to_ask(&sender)), (None, None));
    state.borrow_mut().remote_images_enabled = true;
    assert_eq!(next(&sender).as_deref(), Some("brand.example"));
    assert_eq!(next(&unverified).as_deref(), Some("mail.brand.example"));
    state.borrow_mut().remote_images_enabled = false;

    let apply = |enabled| settings_applied(app, state, runtime.handle(), enabled, true);
    apply(true);
    let shown = app.global::<RemoteImages>().get_sender_logos();
    assert_eq!(shown, cfg!(feature = "remote-content"));
    if !cfg!(feature = "remote-content") {
        assert_eq!((next(&sender), to_ask(&sender)), (None, None));
        return;
    }
    assert_eq!((next(&sender), to_ask(&sender)), (logo(), logo()));
    assert_eq!(to_ask(&unverified), None);
    assert!(state.borrow().wants_icon(&key("brand.example")));
    assert!(!state.borrow().wants_icon("brand.example"));

    // The icon service is asked only about a sender without a known logo.
    state.borrow_mut().remote_images_enabled = true;
    assert_eq!(next(&sender), logo());
    assert_eq!(next(&unverified).as_deref(), Some("mail.brand.example"));
    state
        .borrow_mut()
        .favicon_pending
        .insert(key("brand.example"));
    assert_eq!((next(&sender), to_ask(&sender)), (None, None));
    state.borrow_mut().favicon_pending.clear();
    state
        .borrow_mut()
        .keep_icon(key("brand.example"), None, false);
    assert_eq!(next(&sender).as_deref(), Some("brand.example"));

    // That this device has no logo doesn't mean that there is none. Asked
    // once, it isn't asked again the same day.
    assert_eq!(to_ask(&sender), logo());
    state
        .borrow_mut()
        .keep_icon(key("brand.example"), None, true);
    assert_eq!(to_ask(&sender), None);

    // A logo whose time passed is looked for again, before any icon.
    let logo_until = |valid_until| {
        let logo = FaviconImages {
            valid_until: Some(valid_until),
            ..picture(1)
        };
        state
            .borrow_mut()
            .keep_icon(key("brand.example"), Some(logo), true);
        (next(&sender), to_ask(&sender))
    };
    let now = std::time::SystemTime::now();
    let minute = Duration::from_secs(60);
    assert_eq!(logo_until(now + minute), (None, None));
    assert_eq!(logo_until(now - minute), (logo(), logo()));

    // A failed attempt is made again later, and not on and on.
    let retry_at = Instant::now() + minute;
    let retry = FaviconRetry {
        attempts: 1,
        retry_at,
    };
    state
        .borrow_mut()
        .favicon_retry
        .insert(key("brand.example"), retry);
    assert_eq!(to_ask(&sender), None);
    assert_eq!(retry_delay(&key("brand.example"), 1), minute);
    assert_eq!(
        retry_delay(&key("brand.example"), 4),
        favicon_retry_delay(4)
    );
    assert_eq!(retry_delay(&key("brand.example"), 5), ASK_EVERY);
    assert_eq!(retry_delay("brand.example", 6), favicon_retry_delay(6));

    // Senders without a logo don't push each other's icons out, which would
    // be looked for again without end.
    state.borrow_mut().forget_sender_icons();
    let many = (0..MAX_FAVICON_CACHE_ENTRIES)
        .map(|index| {
            let domain = format!("brand{index}.example");
            IconSender::from(&mail(&domain, Some(&domain)))
        })
        .collect::<Vec<_>>();
    let mut looked_for = 0;
    while let Some(key) = many.iter().find_map(next) {
        state.borrow_mut().keep_icon(key, None, false);
        looked_for += 1;
        assert!(looked_for <= 2 * many.len());
    }
    assert_eq!(looked_for, 2 * many.len());
    // Pictures of another size are drawn anew, those of logos too.
    assert!(state.borrow_mut().set_icon_pixels((24, 40)));
    assert_eq!(next(&many[0]), Some(key("brand0.example")));
    assert!(!state.borrow_mut().set_icon_pixels((24, 40)));

    // Turned off, logos go at once, and one still on its way isn't taken.
    let generation = {
        let mut state = state.borrow_mut();
        state.favicon_icons.insert(key("brand.example"), picture(1));
        state.favicon_generation
    };
    apply(true);
    assert_eq!(state.borrow().favicon_icons.len(), 1);
    apply(false);
    assert!(state.borrow().favicon_icons.is_empty());
    assert_ne!(state.borrow().favicon_generation, generation);
    assert!(!app.global::<RemoteImages>().get_sender_logos());
    assert_eq!(next(&sender).as_deref(), Some("brand.example"));
    assert_eq!(to_ask(&sender), None);
}
