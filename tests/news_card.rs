//! The card in About in Settings that offers news by email: it sends the
//! address in its field, says why one was refused, and shows what to look for
//! once one was taken. The keyboard's focus goes on to what takes the form's
//! place, everything has its room at any width and text size, and on a phone
//! it is a touch target.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{ComplexText, SimpleText, TextInput};
use i_slint_core::lengths::{LogicalPoint, LogicalRect, LogicalSize};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, SharedString, VecModel};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { NewsCard } from "../ui/components/news-card.slint";
    import { MotionSettings } from "../ui/design-system.slint";
    import { NewsProblem, ProductNews } from "../ui/product-news.slint";
    export { MotionSettings, NewsProblem, ProductNews }

    export component About inherits Window {
        in property <length> text-size: 12px;
        callback privacy-policy();
        out property <length> card-height: card.height;

        default-font-size: root.text-size;
        card := NewsCard {
            x: 16px;
            y: 16px;
            width: parent.width - 32px;
            compact: parent.width < 600px;
            open-privacy-policy => { root.privacy-policy(); }
        }
    }
}

const FIELD: &str = "Email address";
const CHOOSE: &str = "Choose one of your addresses";
const SUBSCRIBE: &str = "Subscribe";
const INBOX: &str = "Go to inbox";
const ANOTHER: &str = "Use another address";
const POLICY: &str = "Privacy policy";
/// The widths of a page of Settings on a computer and on a phone.
const DESKTOP: u32 = 760;
const PHONE: u32 = 360;

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The page, and what its card asked the app for.
struct Page {
    ui: About,
    asked: Rc<RefCell<Vec<String>>>,
}

impl Page {
    fn new(width: u32, own: &[&str]) -> Self {
        // Each test runs on a thread of its own, some with two pages.
        let _ = slint::platform::set_platform(Box::new(Headless));
        let ui = About::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        let asked = Rc::new(RefCell::new(Vec::new()));
        let news = ui.global::<ProductNews>();
        news.set_offered(true);
        let own = own.iter().map(|own| SharedString::from(*own));
        news.set_own_addresses(ModelRc::new(own.collect::<VecModel<_>>()));
        let log = |what: &'static str| {
            let asked = asked.clone();
            move || asked.borrow_mut().push(what.to_owned())
        };
        let subscribed = asked.clone();
        news.on_subscribe(move |address| subscribed.borrow_mut().push(address.into()));
        news.on_edited(log("edited"));
        news.on_open_inbox(log("inbox"));
        news.on_use_another(log("another"));
        ui.on_privacy_policy(log("policy"));
        ui.show().unwrap();
        ui.window().set_size(PhysicalSize::new(width, 1200));
        let page = Self { ui, asked };
        page.settle();
        page
    }

    fn news(&self) -> ProductNews<'_> {
        self.ui.global::<ProductNews>()
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            // What came is created as it is first visited.
            self.visit(|_| None::<()>);
        }
    }

    /// Goes through the open menu, if there is one, and then the page.
    fn visit<T>(&self, mut found: impl FnMut(&ItemRc) -> Option<T>) -> Option<T> {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut roots = vec![inner.component()];
        roots.extend(
            inner
                .active_popups()
                .iter()
                .map(|popup| popup.component.clone()),
        );
        roots.into_iter().rev().find_map(|root| {
            ItemRc::new_root(root).visit_descendants(|item| match found(item) {
                Some(found) => ControlFlow::Break(found),
                None => ControlFlow::Continue(()),
            })
        })
    }

    /// The element that shows with this label.
    fn find(&self, label: &str) -> Option<ItemRc> {
        self.visit(|item| (item.is_visible() && says(item, label)).then(|| item.clone()))
    }

    fn place(&self, label: &str) -> LogicalRect {
        let item = self
            .find(label)
            .unwrap_or_else(|| panic!("{label:?} doesn't show"));
        place_of(&item)
    }

    /// The box of the message with this subject in the picture of an inbox.
    fn message(&self, subject: &str) -> LogicalRect {
        let subject = self
            .visit(|item| (item.is_visible() && draws(item, subject)).then(|| item.clone()))
            .unwrap_or_else(|| panic!("{subject:?} doesn't show"));
        place_of(
            &subject
                .parent_item(ParentItemTraversalMode::StopAtPopups)
                .unwrap(),
        )
    }

    /// The field itself, as the hint in an empty one has the same label.
    fn field(&self) -> ItemRc {
        self.visit(|item| {
            let field = item.is_visible() && item.downcast::<TextInput>().is_some();
            (field && says(item, FIELD)).then(|| item.clone())
        })
        .expect("the field shows")
    }

    fn field_text(&self) -> SharedString {
        self.field()
            .accessible_string_property(AccessibleStringProperty::Value)
            .expect("the field tells its text")
    }

    fn click(&self, label: &str) {
        let place = self.place(label);
        let position = LogicalPosition::new(place.center().x, place.center().y);
        let button = PointerEventButton::Left;
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    fn has_focus(&self, label: &str) -> bool {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut item = inner.focus_item.borrow().upgrade();
        while let Some(current) = item {
            if says(&current, label) {
                return true;
            }
            item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        false
    }

    /// Takes what the card asked for since the last time.
    fn asked(&self) -> Vec<String> {
        self.asked.take()
    }

    /// As the app does once flectar.com took the address.
    fn taken(&self, address: &str, inbox_here: bool) {
        self.news().set_sending(false);
        self.news().set_address(address.into());
        self.news().set_just_asked(true);
        self.news().set_inbox_here(inbox_here);
        self.settle();
    }
}

fn says(item: &ItemRc, label: &str) -> bool {
    let said = item.accessible_string_property(AccessibleStringProperty::Label);
    said.as_deref() == Some(label)
}

fn draws(item: &ItemRc, text: &str) -> bool {
    let simple = item.downcast::<SimpleText>();
    let complex = item.downcast::<ComplexText>();
    simple.is_some_and(|item| item.as_pin_ref().text() == text)
        || complex.is_some_and(|item| item.as_pin_ref().text() == text)
}

fn place_of(item: &ItemRc) -> LogicalRect {
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_native_window(geometry.origin), geometry.size)
}

#[test]
fn subscribe_sends_the_address_in_the_field() {
    let page = Page::new(DESKTOP, &["ada@example.com", "ada@example.org"]);
    // The first of the user's own addresses is there already.
    assert_eq!(page.field_text(), "ada@example.com");
    page.click(SUBSCRIBE);
    assert_eq!(page.asked(), ["ada@example.com"]);

    page.click(CHOOSE);
    page.click("ada@example.org");
    assert_eq!(page.field_text(), "ada@example.org");
    assert_eq!(page.asked(), ["edited"]);

    page.click(FIELD);
    page.press(Key::End);
    page.press("x");
    page.press(Key::Return);
    assert_eq!(page.asked(), ["edited", "ada@example.orgx"]);

    page.click(POLICY);
    assert_eq!(page.asked(), ["policy"]);

    // One request at a time.
    page.news().set_sending(true);
    page.settle();
    assert!(page.find(SUBSCRIBE).is_none());
    page.click("Sending…");
    assert!(page.asked().is_empty());

    // One address needs no menu, and none leaves the field to be filled.
    let page = Page::new(DESKTOP, &["ada@example.com"]);
    assert!(page.find(CHOOSE).is_none());
    let page = Page::new(DESKTOP, &[]);
    assert_eq!(page.field_text(), "");
}

#[test]
fn a_refused_address_says_why_and_gets_the_cursor_back() {
    let page = Page::new(DESKTOP, &["ada@example"]);
    page.click(SUBSCRIBE);
    assert!(!page.has_focus(FIELD));
    page.news().set_problem(NewsProblem::Address);
    page.settle();
    assert!(page.has_focus(FIELD));
    let why = "Enter an email address such as name@example.com";
    let described = page
        .field()
        .accessible_string_property(AccessibleStringProperty::Description);
    assert_eq!(described.as_deref(), Some(why));
    assert!(
        page.find(why).is_some(),
        "the line under the field says it too"
    );
    assert!(page.find(POLICY).is_none());

    page.news().set_problem(NewsProblem::Unreachable);
    page.settle();
    let why = "flectar.com couldn't be reached. Try again in a moment.";
    assert!(page.find(why).is_some());
}

#[test]
fn the_keyboard_goes_on_to_what_takes_the_place_of_the_form() {
    let page = Page::new(DESKTOP, &["ada@example.com"]);
    page.click(FIELD);
    page.press(Key::Tab);
    assert!(page.has_focus(SUBSCRIBE));
    page.press(Key::Return);
    assert_eq!(page.asked(), ["ada@example.com"]);
    page.taken("ada@example.com", true);
    assert!(page.has_focus(INBOX));
    page.press(Key::Return);
    assert_eq!(page.asked(), ["inbox"]);
    page.press(Key::Tab);
    assert!(page.has_focus(ANOTHER));
    page.press(Key::Space);
    assert_eq!(page.asked(), ["another"]);
    page.news().set_address("".into());
    page.settle();
    assert!(page.has_focus(FIELD));
    assert_eq!(page.field_text(), "ada@example.com");

    // Without that account here there is no inbox to go to.
    page.press(Key::Return);
    page.taken("ada@example.com", false);
    assert!(page.find(INBOX).is_none());
    assert!(page.has_focus(ANOTHER));

    // A click puts no ring on the button that comes.
    let page = Page::new(DESKTOP, &["ada@example.com"]);
    page.click(SUBSCRIBE);
    page.taken("ada@example.com", true);
    assert!(!page.has_focus(INBOX) && !page.has_focus(ANOTHER));
    page.click(ANOTHER);
    assert_eq!(page.asked(), ["ada@example.com", "another"]);
}

#[test]
fn from_the_next_start_on_a_line_says_where_the_news_goes() {
    for width in [DESKTOP, PHONE] {
        let page = Page::new(width, &["ada@example.com"]);
        let offer = page.ui.get_card_height();
        page.news().set_address("ada@example.com".into());
        page.news().set_inbox_here(true);
        page.settle();
        let line = "It goes to ada@example.com once you've opened the link sent there.";
        assert!(page.find(line).is_some());
        assert!(page.find(INBOX).is_none() && page.find(FIELD).is_none());
        assert!(page.ui.get_card_height() < 0.7 * offer, "{width}");
        page.click(ANOTHER);
        assert_eq!(page.asked(), ["another"]);
    }
}

#[test]
fn everything_has_its_room_and_a_finger_hits_it_on_a_phone() {
    // The narrowest page beside the list of settings, and one in between, with
    // the text sizes that systems and the app's own setting come to.
    for (width, text_size) in [
        (DESKTOP, 12.),
        (678, 12.),
        (678, 16.),
        (678, 20.),
        (520, 24.),
        (PHONE, 12.),
        (PHONE, 24.),
        // Here the link to the policy needs a second line, as its longer names
        // do on a phone with large text.
        (260, 24.),
    ] {
        let page = Page::new(width, &["ada@example.com", "ada@example.org"]);
        page.ui.set_text_size(text_size);
        page.settle();
        let fits = |labels: &[&str], subject: Option<&str>| {
            let size = LogicalSize::new(width as f32 - 32., page.ui.get_card_height());
            let card = LogicalRect::new(LogicalPoint::new(16., 16.), size);
            let mut places = Vec::new();
            for label in labels {
                let place = page.place(label);
                assert!(
                    width != PHONE || place.height() >= 44.,
                    "{label}: {place:?}"
                );
                places.push((*label, place));
            }
            places.extend(subject.map(|subject| (subject, page.message(subject))));
            for (index, (label, place)) in places.iter().enumerate() {
                assert!(
                    card.contains_rect(place),
                    "{width} at {text_size}: {label} at {place:?} in {card:?}"
                );
                for (other, beside) in &places[index + 1..] {
                    assert!(
                        !place.intersects(beside),
                        "{width} at {text_size}: {label} is on {other}"
                    );
                }
            }
        };
        fits(&[SUBSCRIBE, CHOOSE, POLICY], Some("See what's new"));
        page.taken("ada@example.com", true);
        fits(&[INBOX, ANOTHER], Some("Confirm your address"));
        page.news().set_just_asked(false);
        page.settle();
        fits(&[ANOTHER], None);
    }
}
