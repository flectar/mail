//! What the composer's Send button needs: someone to send to, not text. And
//! the bar's buttons stay apart at any window width, with Save draft under
//! More options when the bar has no room for it (#1175). Beside the paperclip
//! the bar counts the attached files, and each file's chip gives its format
//! and size, in words the UI's language has (#1255).
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";
    import { ComposeAttachment } from "../ui/models.slint";
    export { MotionSettings, UiDirection } from "../ui/design-system.slint";
    export { AccountMailPreferences } from "../ui/components/account-mail-preferences.slint";
    export { ComposeAttachment }

    export component SendingHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 640px;
        in-out property <string> to;
        in-out property <string> cc;
        in-out property <string> bcc;
        in-out property <string> subject: "Photos";
        in-out property <string> body;
        in-out property <int> sent;
        in-out property <int> saved;
        in-out property <[ComposeAttachment]> attachments;
        in-out property <int> attachment-count;
        in-out property <string> attachment-size;

        EmailComposer {
            width: parent.width;
            height: parent.height;
            open: true;
            selected-account-id: 1;
            to <=> root.to;
            cc <=> root.cc;
            bcc <=> root.bcc;
            subject <=> root.subject;
            body <=> root.body;
            attachments: root.attachments;
            attachment-count: root.attachment-count;
            attachment-size: root.attachment-size;
            submit(send-now) => {
                if send-now {
                    root.sent += 1;
                } else {
                    root.saved += 1;
                }
            }
        }
    }
}

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

struct Harness {
    ui: SendingHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Harness {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = SendingHarness::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(900, 640));
        ui.global::<MotionSettings>().set_enabled(false);
        ui.global::<AccountMailPreferences>()
            .set_composer_preferences_ready(true);
        ui.show().unwrap();
        let harness = Self { ui, window, clock };
        harness.settle();
        harness
    }

    fn settle(&self) {
        self.clock.set(self.clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
        self.ui.window().request_redraw();
        self.window.draw_if_needed(|_| {});
    }

    /// Clicks Send, and tells whether the message went.
    fn send(&self) -> bool {
        let before = self.ui.get_sent();
        self.click("Send");
        self.ui.get_sent() > before
    }

    /// Gives the window this width, as narrowing or widening it does.
    fn resize(&self, width: u32) {
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, 640));
        self.settle();
    }

    /// Clicks the shown element labelled `label`.
    fn click(&self, label: &str) {
        let button = find(self.ui.window(), label).unwrap_or_else(|| panic!("no {label} shown"));
        let geometry = button.geometry();
        let middle = button.map_to_window(geometry.origin) + geometry.size.to_vector() / 2.0;
        let position = slint::LogicalPosition::new(middle.x, middle.y);
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        self.settle();
    }
}

/// The shown element labelled `label` in the window.
fn find(window: &slint::Window, label: &str) -> Option<ItemRc> {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref()
                == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The entry labelled `label` in the open menu, if it shows.
fn menu_entry(window: &slint::Window, label: &str) -> Option<ItemRc> {
    WindowInner::from_pub(window)
        .active_popups()
        .iter()
        .find_map(|popup| {
            ItemRc::new_root(popup.component.clone()).visit_descendants(|item| {
                if item.is_visible()
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .as_deref()
                        == Some(label)
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
        })
}

/// The buttons the bar below the message shows, each with where it starts
/// and ends across the window.
fn bar_buttons(window: &slint::Window) -> Vec<(String, f32, f32)> {
    const BAR: [&str; 8] = [
        "Send",
        "Schedule send",
        "Remind me if no reply",
        "Attach files",
        "Share files by link",
        "Save draft",
        "More options",
        "Discard",
    ];
    let mut buttons = Vec::new();
    ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.is_visible()
            && item.accessible_role() == AccessibleRole::Button
            && let Some(label) = label.filter(|label| BAR.contains(&label.as_str()))
        {
            let geometry = item.geometry();
            let start = item.map_to_window(geometry.origin).x;
            buttons.push((label.to_string(), start, start + geometry.size.width));
        }
        ControlFlow::<()>::Continue(())
    });
    buttons
}

#[test]
fn a_message_without_text_can_be_sent() {
    let harness = Harness::new();
    harness.ui.set_to("ada@example.com".into());
    harness.settle();
    assert!(
        harness.send(),
        "a subject alone, or files alone, are a message"
    );
}

#[test]
fn a_message_goes_to_cc_or_bcc_alone() {
    let harness = Harness::new();
    harness.ui.set_body("See you there".into());
    harness.settle();
    assert!(
        !harness.send(),
        "a message with no one to go to can't be sent"
    );
    harness.ui.set_bcc("ada@example.com".into());
    harness.settle();
    assert!(harness.send(), "Bcc alone");
    harness.ui.set_bcc("".into());
    harness.ui.set_cc("grace@example.com".into());
    harness.settle();
    assert!(harness.send(), "Cc alone");
}

#[test]
fn text_alone_can_be_saved_as_a_draft() {
    let harness = Harness::new();
    harness.ui.set_subject("".into());
    harness.settle();
    harness.click("Save draft");
    assert_eq!(harness.ui.get_saved(), 0, "there is nothing to save");

    harness.ui.set_body("Hello".into());
    harness.settle();
    harness.click("Save draft");
    assert_eq!(harness.ui.get_saved(), 1);
}

#[test]
fn the_bar_keeps_its_buttons_apart_at_any_width() {
    let harness = Harness::new();
    // From the composer window's narrowest to wider than its usual 760 px.
    for rtl in [false, true] {
        harness.ui.global::<UiDirection>().set_rtl(rtl);
        for width in (420..=900).step_by(20) {
            harness.resize(width);
            let buttons = bar_buttons(harness.ui.window());
            assert!(buttons.len() >= 5, "at {width} px: {buttons:?}");
            for (index, (label, start, end)) in buttons.iter().enumerate() {
                assert!(
                    *start >= 0.0 && *end <= width as f32,
                    "at {width} px {label} is in the window"
                );
                for (other, other_start, other_end) in &buttons[index + 1..] {
                    assert!(
                        end <= other_start || other_end <= start,
                        "at {width} px (rtl={rtl}) {label} and {other} overlap: {buttons:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn save_draft_goes_under_more_options_when_the_bar_has_no_room() {
    let harness = Harness::new();
    harness.resize(420);
    assert!(
        find(harness.ui.window(), "Save draft").is_none(),
        "the bar has no room for it at the composer window's narrowest"
    );
    harness.click("More options");
    let entry =
        menu_entry(harness.ui.window(), "Save draft").expect("Save draft under More options");
    entry.accessible_action(&AccessibilityAction::Default);
    harness.settle();
    assert_eq!(harness.ui.get_saved(), 1, "choosing it saves the draft");
    assert_eq!(harness.ui.get_sent(), 0);
}

#[test]
fn save_draft_stays_in_the_bar_while_it_fits() {
    let harness = Harness::new();
    harness.resize(760);
    assert!(find(harness.ui.window(), "Save draft").is_some());
    harness.click("More options");
    assert!(
        menu_entry(harness.ui.window(), "More options").is_some(),
        "the menu is open"
    );
    assert!(
        menu_entry(harness.ui.window(), "Save draft").is_none(),
        "More options doesn't list it twice"
    );
}

#[test]
fn the_bar_and_each_chip_word_the_attached_files() {
    let harness = Harness::new();
    let ui = &harness.ui;
    let file = |stem: &str, extension: &str, format: &str, size: &str| ComposeAttachment {
        stem: stem.into(),
        extension: extension.into(),
        format: format.into(),
        size: size.into(),
    };
    let attach = |files: Vec<ComposeAttachment>, size: &str| {
        ui.set_attachment_count(i32::try_from(files.len()).unwrap());
        ui.set_attachment_size(size.into());
        ui.set_attachments(ModelRc::new(VecModel::from(files)));
        harness.settle();
    };

    attach(
        vec![file("report", ".pdf", "PDF", "1.5\u{a0}MB")],
        "1.5\u{a0}MB",
    );
    assert!(find(ui.window(), "1 file · 1.5\u{a0}MB").is_some());
    assert!(find(ui.window(), "PDF · 1.5\u{a0}MB").is_some());

    attach(
        vec![
            file("report", ".pdf", "PDF", "1.5\u{a0}MB"),
            file("README", "", "", "900\u{a0}B"),
        ],
        "1.5\u{a0}MB",
    );
    assert!(find(ui.window(), "2 files · 1.5\u{a0}MB").is_some());
    // A name without an extension has no format to give, so the chip words the file.
    assert!(find(ui.window(), "FILE · 900\u{a0}B").is_some());

    attach(Vec::new(), "0\u{a0}B");
    assert!(find(ui.window(), "2 files · 1.5\u{a0}MB").is_none());
}
