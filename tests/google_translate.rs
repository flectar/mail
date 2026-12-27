//! Google's badge stands whole beside each translation Google Translate made,
//! clear of the text and the buttons at any width, and what starts such a
//! translation names Google.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalLength;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailComposer } from "../ui/components/email-composer.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { Translation, TranslationBar } from "../ui/translation.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { ThreadMessageRow } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";
    export { Translation }

    export component TranslateHarness inherits Window {
        in property <string> page: "bar";
        in property <bool> compact: false;
        in property <bool> translated-by-google: false;
        in property <bool> with-google: false;
        in-out property <bool> asking: false;
        in-out property <string> body: "See you soon";
        in property <[string]> languages: ["English"];

        if root.page == "bar" : TranslationBar {
            x: 12px;
            width: parent.width - 24px;
            compact: root.compact;
        }
        if root.page == "composer" : EmailComposer {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            open: true;
            selected-account-id: 1;
            body <=> root.body;
            translated-by-google: root.translated-by-google;
            translate-with-google: root.with-google;
            translate-open <=> root.asking;
            translate-choices: root.languages;
        }
        if root.page == "mail" : MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail-sidebar-collapsed: true;
            has-selected: true;
            compact: root.compact;
            compact-page: "message";
        }
    }
}

const BADGE: &str = "Powered by Google Translate";
/// A window on a computer and one as narrow as a phone.
const SIZES: [(u32, u32, bool); 2] = [(1100, 700, false), (320, 700, true)];

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Where an element is in the window.
#[derive(Clone, Copy, Debug)]
struct Place {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Place {
    /// The room between the two, in the direction they are apart.
    fn apart(self, other: Self) -> f32 {
        (self.left - other.right)
            .max(other.left - self.right)
            .max(self.top - other.bottom)
            .max(other.top - self.bottom)
    }
}

struct Harness {
    ui: TranslateHarness,
    window: Rc<MinimalSoftwareWindow>,
}

impl Harness {
    fn new(page: &str) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = TranslateHarness::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        ui.set_page(page.into());
        ui.show().unwrap();
        Self { ui, window }
    }

    fn resize(&self, (width, height, compact): (u32, u32, bool)) {
        self.ui.set_compact(compact);
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        self.settle();
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.ui.window().request_redraw();
            self.window.draw_if_needed(|_| {});
        }
    }

    /// Where the shown element labelled `label` is.
    fn find(&self, label: &str) -> Option<Place> {
        let root = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component());
        let item: Option<ItemRc> = root.visit_descendants(|item| {
            let name = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.is_visible() && name.as_deref() == Some(label) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        });
        item.map(|item| {
            let geometry = item.geometry();
            let from = item.map_to_window(geometry.origin);
            Place {
                left: from.x,
                top: from.y,
                right: from.x + geometry.size.width,
                bottom: from.y + geometry.size.height,
            }
        })
    }

    /// The badge, which is as large as Google made it and whole in the window.
    #[track_caller]
    fn badge(&self) -> Place {
        let badge = self.find(BADGE).expect("the badge shows");
        assert_eq!(
            (badge.right - badge.left, badge.bottom - badge.top),
            (176.0, 16.0)
        );
        let size = self.ui.window().size();
        assert!(
            badge.left >= 0.0
                && badge.top >= 0.0
                && badge.right <= size.width as f32
                && badge.bottom <= size.height as f32,
            "{badge:?} in {size:?}"
        );
        badge
    }
}

#[test]
fn the_badge_stands_clear_of_the_bar_s_buttons() {
    let harness = Harness::new("bar");
    let bar = harness.ui.global::<Translation>();
    bar.set_language_name("Portuguese (Brazil)".into());
    bar.set_state("shown".into());
    for size in SIZES {
        harness.resize(size);
        assert!(harness.find(BADGE).is_none(), "another service made it");
        bar.set_google_attribution(true);
        harness.settle();
        let badge = harness.badge();
        for button in ["Show original", "Translation options"] {
            let button = harness.find(button).expect(button);
            assert!(badge.apart(button) >= 8.0, "{badge:?} beside {button:?}");
        }
        bar.set_google_attribution(false);
    }
}

/// In the message, where the page gives the bar its width.
#[test]
fn a_long_text_in_the_bar_wraps_inside_a_narrow_window() {
    let harness = Harness::new("mail");
    let bar = harness.ui.global::<Translation>();
    bar.set_state("failed".into());
    bar.set_failure("offline".into());
    harness.resize(SIZES[1]);
    let text = "The translation service can't be reached. Check the connection and try again.";
    let bar = harness.find(text).expect("the bar");
    assert!(bar.left >= 0.0 && bar.right <= 320.0, "{bar:?}");
}

#[test]
fn the_bar_s_button_names_google_wherever_it_translates() {
    let harness = Harness::new("bar");
    let bar = harness.ui.global::<Translation>();
    bar.set_language_name("German".into());
    harness.resize(SIZES[1]);
    for (state, failure, usual) in [
        ("offer", "", "Translate"),
        ("partial", "", "Try again"),
        ("failed", "offline", "Try again"),
    ] {
        bar.set_state(state.into());
        bar.set_failure(failure.into());
        bar.set_with_google(false);
        harness.settle();
        assert!(harness.find(usual).is_some(), "{state}");
        bar.set_with_google(true);
        harness.settle();
        assert!(harness.find(usual).is_none(), "{state}");
        let button = harness.find("Translate with Google").expect(state);
        assert!(button.right <= 320.0, "{button:?}");
    }
    // These don't translate.
    for (state, failure, label) in [
        ("shown", "", "Show original"),
        ("translating", "", "Cancel"),
        ("failed", "key", "Settings"),
    ] {
        bar.set_state(state.into());
        bar.set_failure(failure.into());
        harness.settle();
        assert!(harness.find(label).is_some(), "{state}");
    }
}

/// "Never translate" is only in the menu, so that stays in reach as well. The larger of the two
/// text sizes makes the button's label as wide as the longest translation of it.
#[test]
fn the_bar_s_buttons_stay_in_it_with_large_text_on_a_phone() {
    let harness = Harness::new("bar");
    let bar = harness.ui.global::<Translation>();
    bar.set_with_google(true);
    bar.set_language_name("German".into());
    bar.set_failure("offline".into());
    for (state, text) in [
        ("offer", "This message is in German."),
        ("partial", "Parts of this message weren't translated."),
        (
            "failed",
            "The translation service can't be reached. Check the connection and try again.",
        ),
    ] {
        bar.set_state(state.into());
        bar.set_partial(state != "offer");
        bar.set_google_attribution(state != "offer");
        for (width, size) in [(320, 18.0), (360, 18.0), (320, 23.0), (360, 23.0)] {
            WindowInner::from_pub(harness.ui.window())
                .context()
                .set_platform_default_font_size(Some(LogicalLength::new(size)));
            harness.resize((width, 700, true));
            let case = format!("{state} at {width} px with text of {size}");
            let around = harness.find(text).expect(&case);
            assert!(
                around.left >= 0.0 && around.right <= width as f32,
                "{case}: {around:?}"
            );
            let mut parts = vec![harness.find("Translate with Google").expect(&case)];
            // A translation that failed has no menu.
            if state != "failed" {
                parts.push(harness.find("Translation options").expect(&case));
            }
            if state != "offer" {
                parts.push(harness.find("Show original").expect(&case));
                parts.push(harness.badge());
            }
            for (index, part) in parts.iter().enumerate() {
                assert!(
                    part.left >= around.left
                        && part.right <= around.right
                        && part.top >= around.top
                        && part.bottom <= around.bottom,
                    "{case}: {part:?} leaves {around:?}"
                );
                for other in &parts[..index] {
                    assert!(part.apart(*other) >= 7.5, "{case}: {part:?} on {other:?}");
                }
            }
        }
    }
}

#[test]
fn the_composer_s_badge_stands_between_the_text_and_the_buttons() {
    let harness = Harness::new("composer");
    for size in SIZES {
        harness.resize(size);
        harness.ui.set_translated_by_google(false);
        harness.settle();
        assert!(harness.find(BADGE).is_none());
        harness.ui.set_translated_by_google(true);
        harness.settle();
        let badge = harness.badge();
        let send = harness.find("Send").expect("Send");
        assert!(badge.bottom <= send.top, "{badge:?} above {send:?}");
    }
}

#[test]
fn the_composer_s_dialog_names_google_beside_its_badge() {
    let harness = Harness::new("composer");
    harness.ui.set_asking(true);
    for size in SIZES {
        harness.resize(size);
        harness.ui.set_with_google(false);
        harness.settle();
        assert!(harness.find(BADGE).is_none());
        assert!(harness.find("Translate with Google").is_none());
        harness.ui.set_with_google(true);
        harness.settle();
        let badge = harness.badge();
        let button = harness.find("Translate with Google").expect("the button");
        assert!(
            badge.bottom + 8.0 <= button.top,
            "{badge:?} over {button:?}"
        );
        assert!(button.right <= size.0 as f32, "{button:?}");
    }
}

#[test]
fn a_message_kept_open_has_the_badge_of_its_own_translation() {
    let harness = Harness::new("mail");
    let reader = harness.ui.global::<ReaderUi>();
    reader.set_email_content_aspect(0.1);
    let show = |by_google| {
        let rows = [0, 1]
            .map(|index| ThreadMessageRow {
                index,
                selected: index == 0,
                open: index == 1,
                body_extra: if index == 1 { 60.0 } else { 0.0 },
                by_google: by_google && index == 1,
                ..Default::default()
            })
            .to_vec();
        reader.set_thread_messages(ModelRc::new(VecModel::from(rows)));
        harness.settle();
    };
    for size in SIZES {
        harness.resize(size);
        show(false);
        assert!(harness.find(BADGE).is_none(), "another service made it");
        show(true);
        harness.badge();
    }
}
