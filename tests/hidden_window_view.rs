//! A window hidden to the tray lets go of its mail view, and shows the same
//! picture when it comes back.
use flectar_mail::{
    AccountMailPreferences, AccountRow, AppWindow, ComposerUi, EmailReader, MailAttachments,
    MenuCommands, Notice, QuickReply, ReaderUi, SidebarRow, TextEncoding, Translation,
};
use i_slint_core::{item_tree::ItemRc, window::WindowInner};
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType, clear_rendering_caches},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::rc::Rc;

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// How many elements the window holds.
fn elements(app: &AppWindow) -> usize {
    fn count(item: &ItemRc) -> usize {
        let mut total = 1;
        let mut child = item.first_child();
        while let Some(item) = child {
            total += count(&item);
            child = item.next_sibling();
        }
        total
    }
    let window = WindowInner::from_pub(app.window());
    count(&ItemRc::new_root(window.component()))
}

#[test]
fn a_hidden_window_drops_its_mail_view_and_brings_it_back() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(1320, 800));
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "hidden@example.invalid".into(),
        ..Default::default()
    }])));
    app.set_sidebar_rows(ModelRc::new(VecModel::from(vec![SidebarRow::default(); 4])));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_active_view("mail".into());
    app.show().unwrap();
    let render = || {
        slint::platform::update_timers_and_animations();
        app.window().request_redraw();
        let mut pixels = vec![Rgb8Pixel::default(); 1320 * 800];
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 1320);
        });
        slint::platform::update_timers_and_animations();
        pixels
    };
    let settled = || {
        for _ in 0..40 {
            render();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        render()
    };
    let shown = settled();
    let whole = elements(&app);
    assert!(app.get_view_releasable());

    // Hidden, the view goes without a frame being drawn.
    app.hide().unwrap();
    app.invoke_release_view();
    WindowInner::from_pub(app.window()).ensure_tree_instantiated();
    clear_rendering_caches();
    let released = elements(&app);
    assert!(
        released * 2 < whole,
        "{released} of {whole} elements are left"
    );

    app.invoke_restore_view();
    WindowInner::from_pub(app.window()).ensure_tree_instantiated();
    app.show().unwrap();
    assert!(settled() == shown, "the window shows something else");

    // What only this view knows keeps it: the find bar, a message being
    // written, and another view, which has its own state.
    let reader = app.global::<EmailReader>();
    reader.set_find_open(true);
    render();
    assert!(!app.get_view_releasable());
    reader.set_find_open(false);
    render();
    assert!(app.get_view_releasable());
    // A section opened in the message, and one that opens in reader mode.
    reader.set_sections_changed(true);
    render();
    assert!(!app.get_view_releasable());
    reader.set_sections_changed(false);
    reader.set_opens_in_reader_mode(true);
    render();
    assert!(!app.get_view_releasable());
    reader.set_opens_in_reader_mode(false);
    render();
    assert!(app.get_view_releasable());
    let shown = app.global::<ReaderUi>();
    shown.set_remote_images_shown(true);
    assert!(!app.get_view_releasable());
    shown.set_remote_images_shown(false);
    // A reply written under the message, or one that goes to everyone.
    let reply = app.global::<QuickReply>();
    for (written, recipients) in [("Yes", 0), ("", 1)] {
        reply.set_written(written.into());
        reply.set_recipients(recipients);
        render();
        assert!(!app.get_view_releasable(), "{written:?}, {recipients}");
        reply.set_written("".into());
        reply.set_recipients(0);
        render();
        assert!(app.get_view_releasable());
    }
    let encoding = app.global::<TextEncoding>();
    encoding.set_working(true);
    render();
    assert!(!app.get_view_releasable());
    encoding.set_working(false);
    let translation = app.global::<Translation>();
    translation.set_state("translating".into());
    render();
    assert!(!app.get_view_releasable());
    // It is told when what kept the view ends.
    let at_rest = Rc::new(std::cell::Cell::new(0));
    let told = Rc::clone(&at_rest);
    app.on_view_at_rest(move || told.set(told.get() + 1));
    translation.set_state("shown".into());
    render();
    assert!(app.get_view_releasable());
    assert_eq!(at_rest.get(), 1);
    // Large pictures keep it on a Mac. When their message goes while the window
    // is hidden, the wait for letting go of the view starts again.
    shown.set_large_pictures(true);
    render();
    app.hide().unwrap();
    slint::platform::update_timers_and_animations();
    assert!(!app.get_view_releasable());
    assert_eq!(at_rest.get(), 1);
    shown.set_large_pictures(false);
    slint::platform::update_timers_and_animations();
    assert!(app.get_view_releasable());
    assert_eq!(at_rest.get(), 2);
    app.show().unwrap();
    render();
    // Back to the original of a language that is always translated.
    translation.set_always(true);
    translation.set_state("offer".into());
    render();
    assert!(!app.get_view_releasable());
    translation.set_state("".into());
    render();
    assert!(app.get_view_releasable());
    app.global::<Notice>().set_shown(true);
    assert!(!app.get_view_releasable());
    app.global::<Notice>().set_shown(false);
    app.global::<ComposerUi>().set_open(true);
    render();
    assert!(!app.get_view_releasable());
    app.global::<ComposerUi>().set_open(false);
    render();
    assert!(app.get_view_releasable());
    // The keys in the folders, whose cursor a new view would not know.
    // Without a message they come right after the list.
    app.set_has_selected(false);
    let switch_pane = || {
        let text = slint::SharedString::from(slint::platform::Key::F6);
        app.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        app.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        render();
    };
    app.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    switch_pane();
    assert!(app.global::<MenuCommands>().get_folders_have_keys());
    assert!(!app.get_view_releasable());
    // They stay there while the window has no focus.
    app.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(false));
    render();
    assert!(!app.get_view_releasable());
    app.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    render();
    assert!(!app.get_view_releasable());
    switch_pane();
    assert!(!app.global::<MenuCommands>().get_folders_have_keys());
    assert!(app.get_view_releasable());
    // Another view took their place, and mail came back with them in its list.
    switch_pane();
    assert!(!app.get_view_releasable());
    app.set_active_view("calendar".into());
    render();
    app.set_active_view("mail".into());
    render();
    assert!(!app.global::<MenuCommands>().get_folders_have_keys());
    assert!(app.get_view_releasable());
    app.set_has_selected(true);
    // An OpenPGP message that was opened lies over the view, and so does an
    // attachment's preview, also in a narrow window.
    let preferences = app.global::<AccountMailPreferences>();
    preferences.set_reader_open(true);
    assert!(!app.get_view_releasable());
    preferences.set_reader_open(false);
    app.window().set_size(slint::PhysicalSize::new(900, 800));
    render();
    assert!(app.get_view_releasable());
    let attachments = app.global::<MailAttachments>();
    attachments.set_open(true);
    assert!(!app.get_view_releasable());
    attachments.set_open(false);
    assert!(app.get_view_releasable());
    app.set_active_view("calendar".into());
    render();
    assert!(!app.get_view_releasable());
}
