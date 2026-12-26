//! The reader's plain text, HTML source and reader mode views stay empty
//! until they are shown. A hidden editor or list still lays out everything it
//! holds, so every opened message used to be laid out three more times for
//! views nobody looked at.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader, ReaderItem } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component ReaderHiddenViewsHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;

        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            emails: [{ id: 1, sender: "Sender", subject: "Hello", selected: true }];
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
    }
}

const PLAIN: &str = "The message as plain text";
const SOURCE: &str = "<p>The message as HTML</p>";
const PARAGRAPH: &str = "The message as a paragraph to read";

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

/// Whether any element, shown or not, has `text` as its accessible `property`.
fn held(window: &slint::Window, property: AccessibleStringProperty, text: &str) -> bool {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            if item.accessible_string_property(property).as_deref() == Some(text) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
}

#[test]
fn views_of_a_message_hold_its_text_only_while_shown() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = ReaderHiddenViewsHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Sender".into());
    reader.set_selected_subject("Hello".into());
    reader.set_has_plain_text(true);
    reader.on_text_view(|_| PLAIN.into());
    reader.on_html_source(|| SOURCE.into());
    let email = ui.global::<EmailReader>();
    email.set_items(ModelRc::new(VecModel::from(vec![ReaderItem {
        name: PARAGRAPH.into(),
        kind: "text".into(),
        ..Default::default()
    }])));
    ui.show().unwrap();
    let settle = || {
        clock.set(clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
    };

    // The editors hold their text as a value. The message's own label names
    // its plain text for screen readers, which costs no layout.
    let plain = || held(ui.window(), AccessibleStringProperty::Value, PLAIN);
    let source = || held(ui.window(), AccessibleStringProperty::Value, SOURCE);
    let paragraph = || held(ui.window(), AccessibleStringProperty::Label, PARAGRAPH);

    settle();
    assert!(!plain(), "the rendered message keeps no plain text copy");
    assert!(!source(), "the rendered message keeps no source copy");
    assert!(!paragraph(), "the rendered message builds no reader rows");

    reader.set_text_mode(true);
    settle();
    assert!(plain(), "the plain text view shows it");
    assert!(!source() && !paragraph());
    assert_eq!(reader.get_selected_source(), "");

    reader.set_text_mode(false);
    reader.set_source_mode(true);
    settle();
    assert!(source(), "the source view shows it");
    assert!(!plain() && !paragraph());

    reader.set_source_mode(false);
    email.set_reader_mode(true);
    settle();
    assert!(paragraph(), "reader mode lists it");
    assert!(!plain() && !source());
    assert_eq!(reader.get_selected_source(), "");

    email.set_reader_mode(false);
    settle();
    assert!(!plain() && !source() && !paragraph());
}
