//! Four parts of the window are built as they open and go as they close: the
//! OpenPGP reader, the attachment preview, the dialog about email rendering,
//! and a message's plain text and HTML source. The keyboard focus goes into
//! each and back out of it, and each opens as if for the first time.

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{Clip, TextInput};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel, SharedString};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

#[path = "../src/form_focus.rs"]
#[allow(dead_code)]
mod form_focus;

mod input_method {
    /// No input method is at a word here.
    pub fn finish_word(_: &slint::Window) -> bool {
        false
    }
}

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { FormFocus } from "../ui/form-focus.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { AttachmentPreviewDialog } from "../ui/dialogs/attachment-preview-dialog.slint";
    import { OpenPgpReader } from "../ui/components/account-mail-preferences.slint";
    export { AccountMailPreferences } from "../ui/components/account-mail-preferences.slint";
    export { EmailReader, MailAttachments } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component BuiltAsTheyOpenHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;
        in-out property <bool> phone: false;
        public function focus-opener() { opener.focus(); }


        mail := MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            email_count: 1;
            list_entries: [
                { email_index: 0, email: { id: 1, sender: "Sender", subject: "Hello", selected: true } },
            ];
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            avatar-bg: AppTheme.avatar-bg;
            avatar-selected-bg: AppTheme.avatar-selected-bg;
            body-text: AppTheme.body;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            control-bg: AppTheme.control-bg;
            faint-text: AppTheme.faint;
            heading: AppTheme.heading;
            muted-control-bg: AppTheme.muted-control-bg;
            muted-text: AppTheme.muted;
            secondary-text: AppTheme.secondary;
            selected-row: AppTheme.selected-row;
            surface: AppTheme.surface;
            surface-raised: AppTheme.surface-raised;
            title-color: AppTheme.title;
        }
        // The control that opens the dialogs.
        opener := FocusScope {
            x: 0px;
            y: 0px;
            width: 1px;
            height: 1px;
            accessible-role: button;
            accessible-label: "Opener";
        }
        AttachmentPreviewDialog {
            width: parent.width;
            height: parent.height;
            compact: root.phone;
        }
        OpenPgpReader {
            width: parent.width;
            height: parent.height;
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

struct App {
    ui: BuiltAsTheyOpenHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

fn long_text(what: &str) -> SharedString {
    (1..=200)
        .map(|line| format!("{what}, line {line}\n"))
        .collect::<String>()
        .into()
}

fn hidden(item: &ItemRc) -> bool {
    let mut around = Some(item.clone());
    while let Some(item) = around {
        if item.downcast::<Clip>().is_some_and(|clip| {
            let clip = clip.as_pin_ref();
            clip.is_visibility_clip() && clip.clip()
        }) {
            return true;
        }
        around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

impl App {
    fn new(width: u32, height: u32, scale: f32) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let _ = slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }));
        let ui = BuiltAsTheyOpenHarness::new().unwrap();
        form_focus::connect(&ui);
        ui.global::<MotionSettings>().set_enabled(false);
        ui.window().dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        ui.window()
            .set_size(slint::PhysicalSize::new(width, height));
        let weak = ui.as_weak();
        ui.global::<MailAttachments>()
            .on_command(move |command, _| {
                if command == "close" {
                    let ui = weak.unwrap();
                    let attachments = ui.global::<MailAttachments>();
                    // As the app does it (`attachment_controller::close`).
                    attachments.set_open(false);
                    attachments.set_text("".into());
                    attachments.set_is_image(false);
                }
            });
        let reader = ui.global::<ReaderUi>();
        reader.set_selected_sender("Sender".into());
        reader.set_selected_subject("Hello".into());
        reader.on_plain_text(|_| long_text("Plain text"));
        reader.on_text_view(|_| long_text("Plain text"));
        reader.set_has_plain_text(true);
        reader.on_html_source(|| long_text("<p>Source</p>"));
        ui.show().unwrap();
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        let app = Self { ui, window, clock };
        app.settle();
        app
    }

    /// Draws the window until nothing changes any more.
    fn settle(&self) -> Vec<Rgb8Pixel> {
        let size = self.window.size();
        let width = size.width as usize;
        let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
        for _ in 0..4 {
            self.clock.set(self.clock.get() + Duration::from_secs(1));
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, width);
            });
        }
        pixels
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        for event in [
            WindowEvent::KeyPressed { text: text.clone() },
            WindowEvent::KeyReleased { text },
        ] {
            self.ui.window().dispatch_event(event);
        }
    }

    fn focused(&self) -> Option<ItemRc> {
        WindowInner::from_pub(self.ui.window())
            .focus_item
            .borrow()
            .upgrade()
            .filter(|item| !hidden(item))
    }

    /// The names around the control with the focus, as screen readers say
    /// them, the closest first.
    fn focus(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut around = self.focused();
        while let Some(item) = around {
            if let Some(name) = item
                .accessible_string_property(AccessibleStringProperty::Label)
                .filter(|name| !name.is_empty())
            {
                names.push(name.into());
            }
            around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        names
    }

    fn focus_text(&self) -> String {
        self.focused()
            .and_then(|item| {
                item.downcast::<TextInput>()
                    .map(|input| input.as_pin_ref().text().to_string())
            })
            .unwrap_or_default()
    }

    /// Everything that shows and has a role, for a screen reader.
    fn heard(&self) -> Vec<String> {
        let mut heard = Vec::new();
        ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component()).visit_descendants(
            |item| {
                let role = item.accessible_role();
                if !hidden(item) && role != i_slint_core::items::AccessibleRole::None {
                    let label = item.accessible_string_property(AccessibleStringProperty::Label);
                    let value = item.accessible_string_property(AccessibleStringProperty::Value);
                    let short = |text: Option<SharedString>| {
                        text.unwrap_or_default()
                            .chars()
                            .take(60)
                            .collect::<String>()
                    };
                    heard.push(format!("{role:?} {:?} {:?}", short(label), short(value)));
                }
                ControlFlow::<()>::Continue(())
            },
        );
        heard
    }
}

/// Opens a dialog twice from the control that opens it.
fn goes_in_and_back(name: &str, open: impl Fn(&App), close_with: Key) {
    let app = App::new(1200, 800, 1.0);
    app.ui.invoke_focus_opener();
    let before = app.settle();
    assert_eq!(app.focus(), ["Opener"]);
    let mut first = None;
    for _ in 0..2 {
        open(&app);
        let drawn = app.settle();
        assert!(app.focus().iter().any(|label| label == name), "in {name}");
        assert!(
            app.heard().iter().any(|line| line.contains(name)),
            "a screen reader finds {name}"
        );
        // It opens as it did the first time.
        let first = first.get_or_insert_with(|| drawn.clone());
        assert!(*first == drawn, "{name} looks the same again");
        // Down a page, which the next opening must not show.
        app.key(Key::Tab);
        app.key(Key::PageDown);
        app.settle();
        app.key(close_with);
        assert!(app.settle() == before, "{name} is gone");
        assert_eq!(app.focus(), ["Opener"], "back from {name}");
        assert!(!app.heard().iter().any(|line| line.contains(name)));
    }
}

#[test]
fn the_openpgp_reader() {
    goes_in_and_back(
        "OpenPGP message",
        |app| {
            let reader = app.ui.global::<AccountMailPreferences>();
            reader.set_reader_text(long_text("Decrypted"));
            reader.set_reader_open(true);
        },
        Key::Escape,
    );
}

#[test]
fn the_attachment_preview() {
    goes_in_and_back(
        "Quarterly plan.txt",
        |app| {
            let attachments = app.ui.global::<MailAttachments>();
            attachments.set_name("Quarterly plan.txt".into());
            attachments.set_text(long_text("Preview"));
            attachments.set_open(true);
        },
        Key::Escape,
    );
}

/// This one leaves the focus to the message, whichever way that shows.
#[test]
fn the_dialog_about_rendering_and_the_views_of_a_message() {
    let app = App::new(1200, 800, 1.0);
    let reader = app.ui.global::<ReaderUi>();
    let dialog = "About email rendering";
    let views: [(bool, bool, &str); 3] = [
        (true, false, "Plain text, line 1\n"),
        (false, true, "<p>Source</p>, line 1\n"),
        (false, false, ""),
    ];
    for (text, source, starts) in views {
        reader.set_text_mode(text);
        reader.set_source_mode(source);
        for turn in ["first", "again"] {
            app.settle();
            reader.set_rendering_info_open(true);
            app.settle();
            assert_eq!(app.focus().first().map(String::as_str), Some(dialog));
            app.key(Key::Escape);
            assert!(!reader.get_rendering_info_open());
            assert!(app.focused().is_some(), "the message has it, {turn}");
            assert!(app.focus_text().starts_with(starts), "{starts} {turn}");
            assert!(!app.focus().iter().any(|label| label == dialog));
        }
    }

    // Asked for as the view shows, before it is built.
    reader.set_rendering_info_open(true);
    app.settle();
    reader.set_source_mode(true);
    reader.set_rendering_info_open(false);
    app.settle();
    assert!(app.focus_text().starts_with("<p>Source</p>"));

    // A view that shows by itself leaves the focus where it is.
    reader.set_source_mode(false);
    app.ui.invoke_focus_opener();
    reader.set_text_mode(true);
    app.settle();
    assert_eq!(app.focus(), ["Opener"]);
}
