//! A rule an AI agent wrote, open in the rule editor for the user to check
//! (#1020).

use super::*;
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use tokio::sync::oneshot::{self, error::TryRecvError};

/// The windows of the app, the main one first.
#[derive(Clone, Default)]
struct Headless(Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.0.borrow_mut().push(window.clone());
        Ok(window)
    }
}

/// The app with an account (1), its Inbox (10), Projects (11) and Receipts
/// (13), and the rule Receipts, which is off.
struct Opened {
    app: AppWindow,
    core: CoreMailSource,
    windows: Headless,
    window: Rc<MinimalSoftwareWindow>,
    saved: MailRule,
    runtime: tokio::runtime::Runtime,
    dir: tempfile::TempDir,
}

/// What the main window holds before the core gives it anything.
fn empty_inbox(
    app: &AppWindow,
    runtime: &tokio::runtime::Runtime,
    dir: &tempfile::TempDir,
) -> InboxState {
    let (favicons, _) = bounded_ui_channel();
    let (avatars, _) = bounded_ui_channel();
    InboxState::empty(
        None,
        UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
        None,
        UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
        false,
        false,
        WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
    )
}

fn rule(name: &str, action: RuleAction) -> MailRule {
    MailRule {
        id: 0,
        account_id: Some(1),
        name: name.into(),
        enabled: true,
        match_all: false,
        conditions: vec![
            RuleCondition {
                field: RuleField::From,
                header: String::new(),
                op: RuleOp::EndsWith,
                value: "@supplier.example".into(),
                negate: false,
            },
            RuleCondition {
                field: RuleField::Subject,
                header: String::new(),
                op: RuleOp::Contains,
                value: "newsletter".into(),
                negate: true,
            },
        ],
        actions: vec![RuleAction::MarkRead, action],
        stop: true,
    }
}

impl Opened {
    fn start() -> Self {
        let windows = Headless::default();
        slint::platform::set_platform(Box::new(windows.clone())).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let core = runtime
            .block_on(CoreMailSource::start(
                flectar_mail_core::config::Paths::for_tests(dir.path()),
                Arc::new(
                    flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore::new(
                        dir.path().join("credentials.json"),
                    ),
                ),
                Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
            ))
            .unwrap();
        runtime
            .block_on(core.file_core().db.write(|conn| {
                conn.execute_batch(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                        incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                        mail_protocol, settings_json)
                     VALUES (1, 'alex@example.com', 'generic', 'password', 'alex',
                        'imap.example.com', 993, 'smtp.example.com', 465, 0, 'imap',
                        '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');
                     INSERT INTO folders (id, account_id, path, role, delimiter) VALUES
                        (10, 1, 'INBOX', 'inbox', '/'), (11, 1, 'Projects', NULL, '/'),
                        (13, 1, 'Receipts', NULL, '/');
                     INSERT INTO server_rules
                        (account_id, state_json, on_server_json, here_json, checked_at)
                     VALUES (1, '{\"kind\":\"unavailable\"}', '[]', '[]', 0);",
                )?;
                Ok(())
            }))
            .unwrap();
        let saved = runtime
            .block_on(core.save_mail_rule(MailRule {
                enabled: false,
                ..rule("Receipts", RuleAction::Move { folder: 13 })
            }))
            .unwrap();
        let app = AppWindow::new().unwrap();
        let window = windows.0.borrow()[0].clone();
        app.window().set_size(slint::PhysicalSize::new(1320, 1000));
        app.global::<crate::MotionSettings>().set_enabled(false);
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![crate::AccountRow {
            id: 1,
            email: "alex@example.com".into(),
            ..Default::default()
        }])));
        let mut state = empty_inbox(&app, &runtime, &dir);
        state.core = Some(core.clone());
        install(
            &app,
            &Rc::new(RefCell::new(state)),
            runtime.handle(),
            ExternalUrlOpener::new(|_| Ok(())),
        );
        app.show().unwrap();
        // What the page's refresh shows, which needs an event loop.
        with_controller(|controller| {
            *controller.rules.borrow_mut() = vec![saved.clone()];
        });
        Self {
            app,
            core,
            windows,
            window,
            saved,
            runtime,
            dir,
        }
    }

    fn ui(&self) -> MailRules<'_> {
        self.app.global::<MailRules>()
    }

    fn choices(&self) -> Choices {
        let (accounts, folders, labels) = self.runtime.block_on(self.core.rule_choices()).unwrap();
        choices_of(accounts, folders, labels)
    }

    /// An agent's `rule` arrives, as the app gets it once the choices are
    /// there: its answer, or None when the agent got none.
    fn arrives(&self, rule: MailRule) -> Option<RuleReviewAnswer> {
        let (answer, mut opened) = oneshot::channel();
        let review = RuleReview {
            rule,
            agent: "Claude".into(),
            answer,
        };
        // The views tell of their dialogs as they draw.
        self.draw();
        with_controller(|controller| controller.show_review(&self.app, self.choices(), review));
        opened.try_recv().ok()
    }

    fn written(&self) -> MailRule {
        let mut written = None;
        with_controller(|controller| written = controller.written(&self.app).ok());
        written.unwrap()
    }

    fn stored(&self) -> Vec<MailRule> {
        self.runtime.block_on(self.core.mail_rules()).unwrap()
    }

    fn draw(&self) -> Vec<slint::Rgb8Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let size = self.app.window().size();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    /// For a look at the editor: FLECTAR_SCREENSHOT_DIR=<folder>.
    fn picture(&self, name: &str) {
        let Some(folder) = std::env::var_os("FLECTAR_SCREENSHOT_DIR") else {
            return;
        };
        for (place, width, height) in [("desktop", 1320, 1000), ("phone", 390, 844)] {
            self.app
                .window()
                .set_size(slint::PhysicalSize::new(width, height));
            for theme in ["light", "dark"] {
                self.app.set_theme_mode(theme.into());
                self.draw();
                let bytes = self
                    .draw()
                    .iter()
                    .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
                    .collect::<Vec<_>>();
                image::RgbImage::from_raw(width, height, bytes)
                    .unwrap()
                    .save(std::path::Path::new(&folder).join(format!("{name}-{place}-{theme}.png")))
                    .unwrap();
            }
        }
        self.app
            .window()
            .set_size(slint::PhysicalSize::new(1320, 1000));
        self.draw();
    }

    /// Whether something on screen carries exactly this label.
    fn shows(&self, label: &str) -> bool {
        self.labelled(label).is_some()
    }

    /// Presses what has this label, as a screen reader does.
    fn press(&self, label: &str) {
        self.labelled(label)
            .unwrap_or_else(|| panic!("nothing says {label}"))
            .accessible_action(&AccessibilityAction::Default);
        self.draw();
    }

    fn labelled(&self, label: &str) -> Option<i_slint_core::item_tree::ItemRc> {
        let window = i_slint_core::window::WindowInner::from_pub(self.app.window());
        i_slint_core::item_tree::ItemRc::new_root(window.component()).visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                std::ops::ControlFlow::Break(item.clone())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
    }
}

#[test]
fn an_agents_rule_opens_filled_in_with_a_note_and_waits_for_the_user() {
    let opened = Opened::start();
    let ui = opened.ui();
    let new = rule("Bills", RuleAction::Move { folder: 13 });
    assert_eq!(opened.app.get_active_view(), "mail");
    assert_eq!(opened.arrives(new.clone()), Some(RuleReviewAnswer::Opened));
    assert_eq!(opened.app.get_active_view(), "settings");
    assert_eq!(opened.app.get_settings_tab(), "Rules");
    assert!(ui.get_editing());
    assert_eq!(ui.get_editing_id(), 0);
    let note = "Claude wrote this rule. Check it, and save it only if it's right.";
    assert_eq!(ui.get_review_note(), note);
    opened.draw();
    assert!(opened.shows(note));
    opened.picture("rule-new");
    // The editor holds the rule as the agent wrote it.
    assert_eq!(opened.written(), new);
    assert_eq!(opened.stored(), std::slice::from_ref(&opened.saved));

    // If the user closes it, the rule and the note go.
    ui.invoke_close();
    assert!(!ui.get_editing());
    assert_eq!(opened.stored(), std::slice::from_ref(&opened.saved));
    with_controller(|controller| controller.show(&opened.app, opened.choices(), None));
    assert_eq!(ui.get_review_note(), "");
    ui.invoke_close();

    // A change shows the rule as it would be, and one that is off stays off.
    let changed = MailRule {
        name: "Projects".into(),
        actions: vec![RuleAction::Move { folder: 11 }],
        ..opened.saved.clone()
    };
    assert_eq!(
        opened.arrives(changed.clone()),
        Some(RuleReviewAnswer::Opened)
    );
    assert_eq!(i64::from(ui.get_editing_id()), opened.saved.id);
    assert!(
        ui.get_review_note()
            .starts_with("Claude wrote changes to this rule.")
    );
    assert_eq!(opened.written(), changed);
    opened.picture("rule-changed");
    assert_eq!(opened.stored(), std::slice::from_ref(&opened.saved));
    // Once the core stores what the editor holds, it is the rule.
    opened
        .runtime
        .block_on(opened.core.save_mail_rule(opened.written()))
        .unwrap();
    assert_eq!(opened.stored(), [changed]);
}

/// Which accounts keep old mail can change without a word, so the page asks
/// each time it opens.
#[test]
fn the_rules_page_reads_its_state_each_time_it_opens() {
    let opened = Opened::start();
    let shown = Rc::new(std::cell::Cell::new(0));
    let count = shown.clone();
    opened
        .ui()
        .on_page_shown(move || count.set(count.get() + 1));
    let goes_to = |view: &str, tab: &str| {
        opened.app.set_active_view(view.into());
        opened.app.set_settings_tab(tab.into());
        opened.draw();
        shown.get()
    };
    assert_eq!(goes_to("mail", "Rules"), 0);
    assert_eq!(goes_to("settings", "Rules"), 1);
    assert_eq!(goes_to("settings", "General"), 1);
    assert_eq!(goes_to("settings", "Rules"), 2);
}

#[test]
fn a_rule_the_user_is_editing_stays_as_it_is() {
    let opened = Opened::start();
    let ui = opened.ui();
    let first = rule("Bills", RuleAction::Archive);
    let second = rule("Orders", RuleAction::Trash);

    // The user's own rule, with edits they have not saved.
    with_controller(|controller| {
        controller.show(&opened.app, opened.choices(), Some(opened.saved.clone()));
    });
    ui.set_name("My receipts".into());
    assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
    assert_eq!(ui.get_name(), "My receipts");
    assert_eq!(ui.get_review_note(), "");
    assert_eq!(i64::from(ui.get_editing_id()), opened.saved.id);
    ui.invoke_close();

    // An agent's rule, which the user changes before they save it. Asked
    // again, it comes forward with what they wrote, and another one waits.
    assert_eq!(
        opened.arrives(first.clone()),
        Some(RuleReviewAnswer::Opened)
    );
    ui.set_name("Bills to pay".into());
    opened.app.invoke_close_settings();
    assert_eq!(opened.app.get_active_view(), "mail");
    assert_eq!(opened.arrives(second.clone()), Some(RuleReviewAnswer::Busy));
    assert_eq!(opened.app.get_active_view(), "mail");
    assert_eq!(opened.arrives(first), Some(RuleReviewAnswer::Opened));
    assert_eq!(opened.app.get_active_view(), "settings");
    assert_eq!(ui.get_name(), "Bills to pay");
    ui.invoke_close();
    assert_eq!(opened.arrives(second), Some(RuleReviewAnswer::Opened));
    assert_eq!(ui.get_name(), "Orders");
    assert_eq!(opened.stored(), std::slice::from_ref(&opened.saved));
}

#[test]
fn an_agents_rule_goes_only_once_the_user_discards_it() {
    let opened = Opened::start();
    let ui = opened.ui();
    let first = rule("Bills", RuleAction::Archive);
    let second = rule("Orders", RuleAction::Trash);
    let question = "Discard changes to this rule?";
    let kept = || {
        opened.draw();
        assert!(opened.shows(question));
        assert!(opened.shows("The rule has not been saved."));
        // Neither the same rule nor another one takes the question away.
        for rule in [&first, &second] {
            assert_eq!(opened.arrives(rule.clone()), Some(RuleReviewAnswer::Busy));
        }
        opened.press("Keep editing");
        assert!(!opened.shows(question));
        assert!(ui.get_editing());
        assert_eq!(opened.written(), first);
    };
    assert_eq!(
        opened.arrives(first.clone()),
        Some(RuleReviewAnswer::Opened)
    );
    // The user changed nothing in it, but it is stored nowhere else.
    ui.invoke_leave();
    kept();
    crate::window_controller::ask_to_quit(&opened.app);
    kept();
    with_controller(|controller| controller.create_from_message(ReaderKey::Main));
    kept();
    // A rule of the user's own that was still on its way does not replace it.
    with_controller(|controller| controller.show(&opened.app, opened.choices(), None));
    assert_eq!(opened.written(), first);
    assert_eq!(
        opened.arrives(first.clone()),
        Some(RuleReviewAnswer::Opened)
    );

    ui.invoke_leave();
    opened.draw();
    opened.press("Discard changes");
    let gone = || {
        assert!(!ui.get_editing() && !ui.invoke_unsaved());
        assert_eq!(ui.get_review_note(), "");
        with_controller(|controller| {
            let editor = controller.editor.borrow();
            assert!(editor.reviewing.is_none() && editor.opened.is_none());
        });
    };
    gone();
    assert_eq!(opened.stored(), std::slice::from_ref(&opened.saved));

    // Asked again, it opens as a new one. Saved, it leaves the editor the
    // same way.
    assert_eq!(opened.arrives(first), Some(RuleReviewAnswer::Opened));
    with_controller(|controller| controller.finish(&opened.app));
    gone();

    // The user's own rule, as it opened, closes without a question.
    with_controller(|controller| {
        controller.show(&opened.app, opened.choices(), Some(opened.saved.clone()));
    });
    assert!(ui.get_editing() && !ui.invoke_unsaved());
    ui.invoke_leave();
    gone();
    // With changes, the question is about those.
    with_controller(|controller| {
        controller.show(&opened.app, opened.choices(), Some(opened.saved.clone()));
    });
    ui.set_name("My receipts".into());
    ui.invoke_leave();
    opened.draw();
    assert!(opened.shows("What you changed since it was last saved won't be kept."));
}

#[test]
fn a_settings_page_the_user_types_on_stays_under_an_agents_rule() {
    let opened = Opened::start();
    let ui = opened.ui();
    let network = opened.app.global::<crate::Network>();
    // As the page does each time it is made: it shows what is stored.
    let shown = Rc::new(std::cell::Cell::new(0));
    let count = Rc::clone(&shown);
    network.on_refresh(move || count.set(count.get() + 1));
    opened.app.set_settings_tab("Network".into());
    opened.app.invoke_open_settings();
    opened.draw();
    assert_eq!(shown.get(), 1);
    let first = rule("Bills", RuleAction::Archive);
    // The first time, and again while the editor shows it.
    for _ in 0..2 {
        assert_eq!(
            opened.arrives(first.clone()),
            Some(RuleReviewAnswer::Opened)
        );
        opened.draw();
        assert_eq!(opened.app.get_settings_tab(), "Network");
        assert!(opened.shows("Claude wrote this rule. Check it, and save it only if it's right."));
    }
    ui.invoke_close();
    opened.draw();
    assert_eq!(opened.app.get_settings_tab(), "Network");
    assert_eq!(shown.get(), 1, "the page was made again");

    // A form over the page keeps the user too.
    opened.app.set_account_form_open(true);
    assert_eq!(opened.arrives(first), Some(RuleReviewAnswer::Busy));
    assert!(!ui.get_editing());
}

#[test]
fn a_dialog_the_user_is_in_stays_open_when_an_agents_rule_arrives() {
    let opened = Opened::start();
    let files = opened.app.global::<crate::FilesUi>();
    let first = rule("Bills", RuleAction::Archive);
    let in_files = || {
        opened.app.set_active_view("files".into());
        opened.draw();
        files.set_dialog("folder".into());
        opened.draw();
    };
    let stays = || {
        assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
        assert_eq!(opened.app.get_active_view(), "files");
        assert_eq!(files.get_dialog(), "folder");
    };
    in_files();
    stays();
    assert!(!opened.ui().get_editing());
    files.set_dialog("".into());
    opened.draw();
    assert_eq!(
        opened.arrives(first.clone()),
        Some(RuleReviewAnswer::Opened)
    );
    assert_eq!(opened.app.get_active_view(), "settings");

    // The rule the editor holds waits too, as it is, when asked for again.
    opened.ui().set_name("Bills to pay".into());
    in_files();
    stays();
    assert_eq!(opened.ui().get_name(), "Bills to pay");
}

#[test]
fn a_message_or_an_event_being_written_stays_in_front_at_any_width() {
    let opened = Opened::start();
    let app = &opened.app;
    let composer = app.global::<crate::ComposerUi>();
    let first = rule("Bills", RuleAction::Archive);
    // The second width shows them as full pages, not as dialogs.
    for width in [1320, 800] {
        app.window().set_size(slint::PhysicalSize::new(width, 1000));
        app.set_active_view("calendar".into());
        app.set_calendar_editor_open(true);
        assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
        assert!(app.get_calendar_editor_shown(), "{width}");
        app.set_calendar_editor_open(false);

        app.set_active_view("mail".into());
        composer.set_open(true);
        assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
        assert_eq!(app.get_active_view(), "mail", "{width}");
        composer.set_open(false);
        assert!(!opened.ui().get_editing());

        // Over Settings too, also for the rule the editor holds.
        assert_eq!(
            opened.arrives(first.clone()),
            Some(RuleReviewAnswer::Opened)
        );
        composer.set_open(true);
        assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
        composer.set_open(false);
        opened.ui().invoke_close();
    }
}

#[test]
fn a_page_over_the_view_stays_in_front_at_any_width() {
    let opened = Opened::start();
    let app = &opened.app;
    let import = app.global::<crate::AccountImport>();
    let mail = app.global::<crate::AccountMailPreferences>();
    let first = rule("Bills", RuleAction::Archive);
    let waits = |what: &str, width: u32| {
        assert_eq!(
            opened.arrives(first.clone()),
            Some(RuleReviewAnswer::Busy),
            "{what} at {width}"
        );
        assert_eq!(app.get_active_view(), "mail", "{what} at {width}");
        assert!(!opened.ui().get_editing(), "{what} at {width}");
    };
    // The import is a dialog in the first width and a full page in the second.
    for width in [1320, 800] {
        app.window().set_size(slint::PhysicalSize::new(width, 1000));
        import.set_open(true);
        waits("the import", width);
        import.set_open(false);
        mail.set_reader_open(true);
        waits("the OpenPGP reader", width);
        mail.set_reader_open(false);
    }
    assert_eq!(opened.arrives(first), Some(RuleReviewAnswer::Opened));
}

#[test]
fn a_message_in_a_window_of_its_own_keeps_the_user() {
    let opened = Opened::start();
    let app = &opened.app;
    let first = rule("Bills", RuleAction::Archive);
    let mut state = empty_inbox(app, &opened.runtime, &opened.dir);
    state.connected_accounts = opened.choices().accounts;
    crate::composer::install(
        app,
        &Rc::new(RefCell::new(state)),
        opened.runtime.handle(),
        crate::documents::default_provider(),
        opened.dir.path().into(),
        true,
    );
    crate::composer::open_new_window(app);
    let message = opened.windows.0.borrow()[1].clone();
    let has_focus = |focus| {
        message.dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(focus));
    };
    has_focus(true);
    assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
    assert_eq!(app.get_active_view(), "mail");
    assert!(!opened.ui().get_editing());

    // The user went on to something else, and the message only stands there.
    has_focus(false);
    assert_eq!(
        opened.arrives(first.clone()),
        Some(RuleReviewAnswer::Opened)
    );
    // Back at the message, not even the rule the editor holds comes forward.
    has_focus(true);
    assert_eq!(opened.arrives(first), Some(RuleReviewAnswer::Busy));
}

#[test]
fn a_contact_with_unsaved_changes_stays_in_front() {
    let opened = Opened::start();
    let app = &opened.app;
    let first = rule("Bills", RuleAction::Archive);
    let unsaved = Rc::new(std::cell::Cell::new(true));
    let changed = Rc::clone(&unsaved);
    app.global::<crate::ContactEditor>()
        .on_unsaved(move || changed.get());
    app.set_active_view("contacts".into());
    assert_eq!(opened.arrives(first.clone()), Some(RuleReviewAnswer::Busy));
    assert_eq!(app.get_active_view(), "contacts");
    assert!(!opened.ui().get_editing());
    unsaved.set(false);
    assert_eq!(opened.arrives(first), Some(RuleReviewAnswer::Opened));
}

#[test]
fn an_agents_rule_takes_no_key_before_the_user_chooses_a_field() {
    use slint::platform::{Key, WindowEvent};

    let opened = Opened::start();
    let ui = opened.ui();
    let press = |text: slint::SharedString| {
        opened.draw();
        let window = &opened.window;
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        opened.draw();
    };
    opened
        .window
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    assert_eq!(
        opened.arrives(rule("Bills", RuleAction::Archive)),
        Some(RuleReviewAnswer::Opened)
    );
    press("x".into());
    assert_eq!(ui.get_name(), "Bills");
    // The editor has the focus itself, so Escape asks about its rule.
    press(Key::Escape.into());
    assert!(opened.shows("Discard changes to this rule?"));
    opened.press("Discard changes");
    assert!(!ui.get_editing());

    // The user's own starts in its name.
    with_controller(|controller| controller.show(&opened.app, opened.choices(), None));
    press("x".into());
    assert_eq!(ui.get_name(), "x");
}

#[test]
fn a_rule_nobody_waits_for_any_more_does_not_open() {
    let opened = Opened::start();
    let (answer, gone) = oneshot::channel();
    drop(gone);
    let review = RuleReview {
        rule: rule("Bills", RuleAction::Archive),
        agent: "Claude".into(),
        answer,
    };
    with_controller(|controller| {
        controller.show_review(&opened.app, opened.choices(), review);
    });
    assert!(!opened.ui().get_editing());
    assert_eq!(opened.app.get_active_view(), "mail");
    // The start of the app: there is no core to ask yet.
    let (answer, mut opened_review) = oneshot::channel();
    with_controller(|controller| {
        controller.state.borrow_mut().core = None;
        controller.review(RuleReview {
            rule: rule("Bills", RuleAction::Archive),
            agent: "Claude".into(),
            answer,
        });
    });
    assert_eq!(opened_review.try_recv(), Err(TryRecvError::Closed));
}
