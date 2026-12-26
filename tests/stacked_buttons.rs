//! On a phone a dialog's buttons stack with the main action on top and Cancel
//! at the bottom, and screen readers meet them from top to bottom, as Tab
//! does, which follows the same item tree (#1115).

use flectar_mail::{
    AccountRow, AppWindow, BlockSender, ContactImport, ExchangeSetup, LinkWarning, MotionSettings,
    SharedMailboxes, Shortcuts, StoreDamage, Unsubscribe,
};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalLength;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The app's window at phone size on the mail of one account, and a function
/// that draws a frame of it, which creates a dialog that has just opened.
fn phone() -> (AppWindow, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = AppWindow::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(390, 844));
    app.set_startup_ready(true);
    app.set_startup_hydrated(true);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        email: "person@example.com".into(),
        ..Default::default()
    }])));
    app.set_active_view("mail".into());
    app.show().unwrap();
    let size = app.window().size();
    let draw = move || {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
    };
    draw();
    (app, draw)
}

/// The shown group whose accessible label is `title`: a dialog, or the scrim
/// that holds one.
fn group(app: &AppWindow, title: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Groupbox
            && item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(title)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The shown element whose accessible label starts with `start`.
fn shown_starting(app: &AppWindow, start: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(app.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .is_some_and(|label| label.starts_with(start))
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Checks that the dialog titled `title` shows `buttons` in a stack, in that
/// order from the top, and that screen readers read them in that order.
fn assert_stack(app: &AppWindow, title: &str, buttons: &[&str]) {
    let dialog = group(app, title).unwrap_or_else(|| panic!("{title} is open"));
    let mut found: Vec<(String, f32)> = Vec::new();
    dialog.visit_descendants(|item| {
        if let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
            && buttons.contains(&label.as_str())
            && item.is_visible()
            && found.last().is_none_or(|(last, _)| last != label.as_str())
        {
            let top = item.map_to_window(item.geometry().origin).y;
            found.push((label.to_string(), top));
        }
        ControlFlow::<()>::Continue(())
    });
    let read: Vec<&str> = found.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(read, buttons, "{title}: the buttons in reading order");
    assert!(
        found.is_sorted_by(|above, below| above.1 < below.1),
        "{title}: the buttons stack in that order from the top: {found:?}",
    );
}

#[test]
fn phone_dialogs_stack_the_main_action_first_and_cancel_last() {
    let (app, draw) = phone();

    let unsubscribe = app.global::<Unsubscribe>();
    unsubscribe.set_sender("News".into());
    unsubscribe.set_kind("mailto".into());
    unsubscribe.set_stage("confirm".into());
    draw();
    assert_stack(
        &app,
        "Unsubscribe from News?",
        &["Unsubscribe", "Review email", "Cancel"],
    );
    unsubscribe.set_kind("one-click".into());
    unsubscribe.set_inbox_count(3);
    unsubscribe.set_stage("done".into());
    draw();
    assert_stack(
        &app,
        "Unsubscribed from News",
        &["Archive", "Move to trash", "Keep them"],
    );
    unsubscribe.set_stage("".into());
    draw();

    let block = app.global::<BlockSender>();
    block.set_name("News".into());
    block.set_stage("confirm".into());
    draw();
    assert_stack(&app, "Block News?", &["Block", "Cancel"]);
    block.set_stage("".into());
    draw();

    let import = app.global::<ContactImport>();
    import.set_stage("review".into());
    draw();
    assert_stack(&app, "Import contacts", &["Import", "Cancel"]);
    import.set_stage("".into());
    draw();

    let warning = app.global::<LinkWarning>();
    warning.set_kind("mismatch".into());
    warning.set_text_site("bank.example".into());
    warning.set_link_site("other.example".into());
    warning.set_open(true);
    draw();
    assert_stack(
        &app,
        "This link goes to another site",
        &["Go to bank.example", "Go to other.example anyway", "Cancel"],
    );
    warning.set_open(false);
    draw();

    // A damaged mail database that a repair could not read offers to start
    // over, and asks before it does, where starting over is what the person
    // chose and so goes on top.
    let damage = app.global::<StoreDamage>();
    damage.set_store("mail".into());
    damage.set_repair("unreadable".into());
    damage.set_open(true);
    draw();
    assert_stack(
        &app,
        "The mail database could not be repaired",
        &["Start over", "Close"],
    );
    damage.set_start_over("asking".into());
    draw();
    assert_stack(
        &app,
        "Start over with a new mail database?",
        &["Start over", "Cancel"],
    );
    damage.set_open(false);
    damage.set_start_over("".into());
    draw();

    // Over Settings, the form that adds a shared mailbox and the editor of
    // a shortcut whose keys were changed.
    app.invoke_open_settings();
    draw();
    app.global::<SharedMailboxes>().set_account_id(1);
    draw();
    assert_stack(&app, "Add a shared mailbox", &["Add", "Cancel"]);
    app.global::<SharedMailboxes>().set_account_id(-1);
    draw();

    // The account form keeps its two buttons in a row on a phone while
    // both labels fit in half of it. Large text, as a long translation
    // does, stacks them.
    WindowInner::from_pub(app.window())
        .context()
        .set_platform_default_font_size(Some(LogicalLength::new(24.0)));
    app.set_account_form_open(true);
    draw();
    assert_stack(
        &app,
        "Connect a mail account",
        &["Connect account", "Cancel"],
    );
    app.set_account_form_open(false);
    draw();
    // A new Exchange account can also sign in through its organization,
    // which goes between the main action and Cancel.
    app.set_account_protocol("exchange".into());
    app.set_account_form_open(true);
    draw();
    assert_stack(
        &app,
        "Connect a mail account",
        &[
            "Connect account",
            "Sign in through your organization",
            "Cancel",
        ],
    );
    app.set_account_form_open(false);
    draw();
    // A computer signed in to a domain can also sign in as its account, the
    // easier of the two other ways, so it comes first between them.
    app.global::<ExchangeSetup>()
        .set_device_account("ana@CORP.EXAMPLE.COM".into());
    app.set_account_form_open(true);
    draw();
    assert_stack(
        &app,
        "Connect a mail account",
        &[
            "Connect account",
            "Sign in as ana@CORP.EXAMPLE.COM",
            "Sign in through your organization",
            "Cancel",
        ],
    );
    app.set_account_form_open(false);
    app.global::<ExchangeSetup>().set_device_account("".into());
    app.set_account_protocol("imap".into());
    WindowInner::from_pub(app.window())
        .context()
        .set_platform_default_font_size(None);
    draw();

    app.global::<Shortcuts>().on_changed(|_, _| true);
    app.set_settings_tab("Shortcuts".into());
    draw();
    shown_starting(&app, "Reply, ")
        .expect("Shortcuts lists Reply")
        .accessible_action(&AccessibilityAction::Default);
    draw();
    assert_stack(&app, "Shortcut for Reply", &["Done", "Reset to default"]);
    app.hide().unwrap();
}
