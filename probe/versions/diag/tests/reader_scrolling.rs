//! Exercise the real scrolling card, both layouts' shared body offset and the
//! address of a link over the message.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::{LogicalPoint, LogicalRect};
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailLink, EmailReader, ThreadMessageRow } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component ReaderScrollHarness inherits Window {
        in property <length> text-size;
        out property <length> message-room: mail.email-viewport-height;
        preferred-width: 1200px;
        preferred-height: 600px;
        default-font-size: root.text-size;

        mail := MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail-sidebar-collapsed: true;
            has-selected: true;
            compact: root.width < 980px;
            compact-page: "message";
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

// Measure the on-screen position independently of what the pane tells Rust.
fn visible_rect(window: &slint::Window, label: &str) -> Option<LogicalRect> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
            && item.is_visible()
        {
            let mut rect = item.geometry();
            rect.origin = item.map_to_window(rect.origin);
            ControlFlow::Break(rect)
        } else {
            ControlFlow::Continue(())
        }
    })
}

struct Harness {
    ui: ReaderScrollHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    painted: Rc<Cell<f32>>,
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
        let ui = ReaderScrollHarness::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 600));
        let reader = ui.global::<ReaderUi>();
        reader.set_selected_subject("Scroll test".into());
        reader.set_selected_sender("Sender".into());
        reader.on_plain_text(|_| "Message body".into());
        reader.set_has_plain_text(true);
        let painted = Rc::new(Cell::new(f32::NAN));
        let offset = painted.clone();
        reader.on_email_scroll(move |y, _| offset.set(y));
        ui.show().unwrap();

        let harness = Self {
            ui,
            window,
            clock,
            painted,
        };
        harness.open(1, 3.0);
        harness.settle();
        harness
    }

    fn advance(&self, ms: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    }

    fn settle(&self) {
        let mut pixels = vec![Rgb8Pixel::default(); 1200 * 600];
        for ms in [40, 40, 40, 40, 80, 500, 500] {
            self.advance(ms);
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 1200);
            });
        }
    }

    fn open(&self, id: i32, aspect: f32) {
        self.ui.global::<EmailReader>().set_message_id(id);
        let reader = self.ui.global::<ReaderUi>();
        reader.set_email_scroll_y(0.0);
        reader.set_email_content_aspect(aspect);
        self.advance(0);
    }

    fn wheel(&self, x: f32, y: f32, delta_y: f32) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(x, y),
                delta_x: 0.0,
                delta_y,
            });
    }

    fn point_at(&self, at: LogicalPoint) {
        self.ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(at.x, at.y),
        });
        self.settle();
    }

    fn click(&self, at: LogicalPoint) {
        self.point_at(at);
        let position = LogicalPosition::new(at.x, at.y);
        let button = PointerEventButton::Left;
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn touch(&self, x: f32, y: f32, phase: TouchPhase) {
        self.touch_by(0, x, y, phase);
    }

    fn touch_by(&self, finger: i32, x: f32, y: f32, phase: TouchPhase) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: finger,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
        self.advance(16);
    }

    fn press(&self, key: Key) {
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        self.settle();
    }

    fn rect(&self, label: &str) -> Option<LogicalRect> {
        visible_rect(self.ui.window(), label)
    }

    fn position(&self) -> LogicalPoint {
        self.rect("Message body")
            .expect("visible message body")
            .origin
    }

    fn heading_visible(&self) -> bool {
        self.rect("Scroll test").is_some()
    }
}

#[track_caller]
fn assert_near(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1.0,
        "expected {expected}px, got {actual}px"
    );
}

#[test]
fn opening_a_message_resets_the_card_and_cancels_the_previous_glide() {
    let h = Harness::new();
    let reader = h.ui.global::<ReaderUi>();
    let start = h.position().y;

    // Scroll only the sender, then open a different message at the same
    // thread index. Neither the body offset nor the range changes.
    h.wheel(950.0, 380.0, -40.0);
    h.settle();
    assert_near(h.position().y, start - 40.0);
    assert_eq!(reader.get_email_scroll_y(), 0.0);
    h.open(2, 3.0);
    h.settle();
    assert_eq!(h.position().y, start, "the previous card's offset leaked");

    // Another tick just after a switch must cover only its own distance.
    h.wheel(950.0, 380.0, -120.0);
    h.advance(60);
    h.open(3, 3.0);
    assert_eq!(h.position().y, start);
    h.wheel(950.0, 380.0, -120.0);
    h.settle();
    assert_near(h.position().y, start - 120.0);

    // A short message opened mid-scroll cannot scroll itself back up.
    h.wheel(950.0, 380.0, -120.0);
    h.advance(60);
    h.open(4, 0.15);
    h.settle();
    assert_eq!(h.position().y, start);
    assert_eq!(reader.get_email_scroll_y(), 0.0);
}

#[test]
fn the_wheel_and_scrollbar_keep_the_renderer_in_step_as_the_heading_slides() {
    let h = Harness::new();
    let reader = h.ui.global::<ReaderUi>();
    let start = h.position().y;
    let origin = h.painted.get();
    assert!(h.heading_visible());

    // A wheel tick glides after dispatch. The renderer must hear where it
    // ended, even when the heading slid away in the meantime.
    h.wheel(950.0, 380.0, -480.0);
    h.settle();
    assert_near(h.position().y, start - 480.0);
    assert!(!h.heading_visible(), "scrolling down hides the heading");
    assert_near(h.painted.get(), origin + 480.0);
    let body = reader.get_email_scroll_y();
    assert!(body < -300.0);

    // The scrollbar can take the wheel itself, without a flick callback.
    h.wheel(1194.0, 380.0, 120.0);
    h.settle();
    assert!(h.heading_visible(), "scrolling up brings the heading back");
    assert_near(reader.get_email_scroll_y(), body + 120.0);
    assert_near(h.painted.get(), origin + 360.0);

    // Keep scrolling up with the pointer where the subject comes back.
    for distance in [300.0, 240.0] {
        h.wheel(950.0, 100.0, 60.0);
        h.settle();
        assert_near(h.position().y, start - distance);
    }

    // A shorter layout has no scroll range. Growing it again must not
    // bring the old position back.
    reader.set_email_content_aspect(0.15);
    h.settle();
    assert_eq!(h.position().y, start);
    assert_eq!(reader.get_email_scroll_y(), 0.0);
    reader.set_email_content_aspect(3.0);
    h.settle();
    assert_eq!(h.position().y, start);
}

#[test]
fn fitting_a_wide_message_restores_the_left_edge() {
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    let left = h.position().x;
    email.set_width_ratio(1.5);
    h.settle();
    h.ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(950.0, 380.0),
        delta_x: -240.0,
        delta_y: 0.0,
    });
    h.settle();
    assert_near(h.position().x, left - 240.0);
    email.set_width_ratio(1.0);
    h.settle();
    assert_eq!(h.position().x, left);
}

#[test]
fn a_restore_waits_for_the_body_height_until_the_user_scrolls() {
    let h = Harness::new();
    let reader = h.ui.global::<ReaderUi>();
    let start = h.position().y;
    h.wheel(950.0, 380.0, -480.0);
    h.settle();
    let body_origin = h.position().y - reader.get_email_scroll_y();

    h.open(2, 0.15);
    h.settle();
    reader.set_email_scroll_y(-800.0);
    h.settle();
    assert_eq!(h.position().y, start);
    reader.set_email_content_aspect(3.0);
    h.settle();
    assert_near(h.position().y, body_origin - 800.0);
    h.wheel(950.0, 380.0, 120.0);
    h.settle();
    reader.set_email_content_aspect(4.0);
    h.settle();
    assert_near(reader.get_email_scroll_y(), -680.0);
}

#[test]
fn resizing_an_earlier_reply_keeps_the_message_being_read_in_place() {
    let h = Harness::new();
    let reader = h.ui.global::<ReaderUi>();
    let start = h.position().y;
    let origin = h.painted.get();
    // In a long conversation the old sender can be several screens away.
    // The paint request must match the new card as soon as it opens.
    let thread = |height| {
        let rows = (0..20)
            .map(|index| ThreadMessageRow {
                index,
                selected: index == 19,
                open: index == 18,
                body_extra: if index == 18 { height } else { 0.0 },
                extra_above: if index == 19 { height } else { 0.0 },
                ..Default::default()
            })
            .collect::<Vec<_>>();
        reader.set_thread_messages(ModelRc::new(VecModel::from(rows)));
    };
    thread(120.0);
    reader.set_selected_thread_index(19);
    h.open(2, 3.0);
    h.settle();
    assert_eq!(reader.get_email_scroll_y(), 0.0);
    assert!(h.position().y >= start, "the sender starts below the fade");
    assert_near(h.painted.get(), origin + start - h.position().y);

    // A reply kept open above the selected one finishes loading, then
    // shrinks while we're partway through the selected body.
    let before = h.position().y;
    thread(900.0);
    h.settle();
    assert_near(h.position().y, before);
    h.wheel(950.0, 380.0, -480.0);
    h.settle();
    let reading = h.position().y;
    assert_near(reading, before - 480.0);
    thread(120.0);
    h.settle();
    assert_near(h.position().y, reading);

    // Partway through the sender, the body offset is still zero. Resizing
    // a reply above it must not skip the start of the selected message.
    thread(900.0);
    h.open(3, 3.0);
    h.settle();
    h.wheel(950.0, 380.0, -80.0);
    h.settle();
    assert_eq!(reader.get_email_scroll_y(), 0.0);
    let partial = h.position().y;
    thread(120.0);
    h.settle();
    assert_near(h.position().y, partial);
    assert_near(h.painted.get(), origin + start - h.position().y);

    // Scrolling back into the earlier reply leaves that reply in place.
    // Only the selected message below it should move with the new height.
    h.wheel(950.0, 380.0, 160.0);
    h.settle();
    let earlier = h.position().y;
    thread(200.0);
    h.settle();
    assert_near(h.position().y, earlier + 80.0);
    assert_near(h.painted.get(), origin + start - h.position().y);
}

/// A picture above what is read gets its size while the message moves, by
/// itself or under a finger. The movement goes on and ends as far from where
/// it began as it does without one.
#[test]
fn a_scroll_goes_on_as_a_picture_above_gets_its_size() {
    let h = Harness::new();
    let reader = h.ui.global::<ReaderUi>();
    let swipe = |delta_y: f32, phase| {
        let event = BackendMouseEvent::Wheel {
            position: LogicalPoint::new(950.0, 380.0),
            delta_x: 0.0,
            delta_y,
            phase,
        };
        let window = h.ui.window();
        window.dispatch_event(WindowEvent::internal(InternalEvent::Mouse(event)));
        h.advance(16);
    };
    let wheel = |picture: &dyn Fn()| {
        // As the system sends it. The public event moves at once.
        swipe(-300.0, TouchPhase::Moved);
        h.advance(40);
        picture();
    };
    let touchpad = |picture: &dyn Fn()| {
        swipe(0.0, TouchPhase::Started);
        for _ in 0..6 {
            swipe(-25.0, TouchPhase::Moved);
        }
        swipe(0.0, TouchPhase::Ended);
        h.advance(40);
        picture();
    };
    let touch = |lifted: bool, picture: &dyn Fn()| {
        h.touch(950.0, 500.0, TouchPhase::Started);
        for step in 1..=8 {
            h.touch(950.0, 500.0 - 25.0 * step as f32, TouchPhase::Moved);
            if step == 4 && !lifted {
                picture();
            }
        }
        h.touch(950.0, 300.0, TouchPhase::Ended);
        h.advance(40);
        if lifted {
            picture();
        }
    };
    let flick = |picture: &dyn Fn()| touch(true, picture);
    let finger = |picture: &dyn Fn()| touch(false, picture);
    type Gesture<'a> = &'a dyn Fn(&dyn Fn());
    let gestures: [(&str, Gesture); 4] = [
        ("wheel", &wheel),
        ("touchpad", &touchpad),
        ("flick", &flick),
        ("finger", &finger),
    ];
    let (top, origin) = (h.position().y, h.painted.get());
    let mut id = 1;
    let mut run = |gesture: Gesture, grown: f32| {
        id += 1;
        h.open(id, 8.0);
        h.settle();
        h.wheel(950.0, 380.0, -500.0);
        h.settle();
        let start = h.position().y;
        gesture(&|| {
            if grown == 0.0 {
                return;
            }
            // What the app does once the message has its new layout.
            let before = h.position().y;
            let width = h.rect("Message body").unwrap().size.width;
            reader.set_email_content_aspect(8.0 + grown / width);
            reader.set_email_scroll_carried(-grown);
            reader.set_email_scroll_y(reader.get_email_scroll_y() - grown);
            h.advance(0);
            assert_near(h.position().y, before - grown);
        });
        let then = h.position().y;
        h.settle();
        let end = h.position().y;
        assert_near(h.painted.get(), origin + top - end);
        assert_eq!(reader.get_email_scroll_carried(), 0.0);
        (end - start + grown, end - then)
    };
    for (name, gesture) in gestures {
        let (alone, rest) = run(gesture, 0.0);
        eprintln!("TRACE {name} alone {alone} rest {rest}");
        assert!(alone < -150.0 && rest < -20.0, "{name}: {alone}, {rest}");
        for grown in [700.0, -90.0] {
            let (moved, left) = run(gesture, grown);
            eprintln!("TRACE {name} {grown}: {moved} left {left}");
            assert!((moved - alone).abs() < 1.5, "{name}: {moved} for {alone}");
            assert!((left - rest).abs() < 1.5, "{name}: {left} for {rest}");
        }
    }
}

#[test]
fn the_address_of_a_link_never_covers_what_is_pointed_at() {
    const ADDRESS: &str = "https://example.com/route-map";
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    // One link fills the message, so its address shows wherever we point.
    email.on_link_at(|_, _| ADDRESS.into());
    email.on_shown_address(|address| address);
    let start = h.position();
    let room = h.ui.get_message_room();

    // Pointing where the address shows sends it to the other side, and
    // pointing there sends it back. The message stays as it is throughout.
    let mut at = LogicalPoint::new(950.0, 380.0);
    for _ in 0..4 {
        h.point_at(at);
        let address = h.rect(ADDRESS).expect("the link's address");
        assert!(!address.contains(at), "{address:?} covers {at:?}");
        assert_eq!(h.position(), start);
        assert_eq!(h.ui.get_message_room(), room, "the message got shorter");
        at = address.center();
    }
    h.ui.window().dispatch_event(WindowEvent::PointerExited);
    h.settle();
    assert_eq!(h.rect(ADDRESS), None);
}

#[test]
fn the_address_of_a_link_fits_larger_text() {
    const ADDRESS: &str = "https://example.com/route-map";
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    email.on_link_at(|_, _| ADDRESS.into());
    email.on_shown_address(|address| address);
    h.ui.set_text_size(24.0);
    h.point_at(LogicalPoint::new(950.0, 380.0));
    let address = h.rect(ADDRESS).expect("the link's address");
    assert!(address.height() > 24.0, "24px text in {address:?}");
}

#[test]
fn a_finger_on_a_link_shows_no_address() {
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    email.on_link_at(|_, _| "https://example.com/".into());
    for (x, phase) in [
        (950.0, TouchPhase::Started),
        (952.0, TouchPhase::Moved),
        (952.0, TouchPhase::Ended),
    ] {
        h.touch(x, 380.0, phase);
        assert_eq!(email.get_destination(), "");
    }
}

/// As when two fingers move apart to make the message larger (#1491).
#[test]
fn two_fingers_on_a_link_do_not_open_it() {
    let h = Harness::new();
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let log = clicks.clone();
    h.ui.global::<ReaderUi>()
        .on_email_pointer_event(move |_, _, kind, _, _, _, _| {
            // A link opens where a press on it ends.
            if kind != "move" && kind != "cancel" {
                log.borrow_mut().push(kind.to_string());
            }
        });
    // Next to the list of messages, and on a phone.
    for width in [1200, 390] {
        h.ui.window().set_size(slint::PhysicalSize::new(width, 600));
        h.settle();
        let y = 380.0;
        let [left, right] = [width as f32 - 250.0, width as f32 - 150.0];
        h.touch(right, y, TouchPhase::Started);
        h.touch(right, y, TouchPhase::Ended);
        assert_eq!(clicks.take(), ["down", "up"], "one finger, {width}");

        for last in [0, 1] {
            let mut at = [left, right];
            h.touch_by(0, at[0], y, TouchPhase::Started);
            h.touch_by(1, at[1], y, TouchPhase::Started);
            for _ in 0..5 {
                at = [at[0] - 6.0, at[1] + 6.0];
                h.touch_by(0, at[0], y, TouchPhase::Moved);
                h.touch_by(1, at[1], y, TouchPhase::Moved);
            }
            for finger in [1 - last, last] {
                h.touch_by(finger as i32, at[finger], y, TouchPhase::Ended);
                // Longer than it takes to select a word.
                h.advance(700);
            }
            assert_eq!(clicks.take(), [""; 0], "{last} lifts last, {width}");
        }
    }
}

/// The address follows what lies under a still mouse as the message scrolls:
/// another link, text, and a link again. It never covers what is pointed at.
#[test]
fn the_address_follows_the_message_scrolling_under_a_still_mouse() {
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    // The message is a column of links, 40px each, and every third is text.
    fn line(y: f32) -> String {
        match (y / 40.0).floor() as i32 {
            text if text % 3 == 2 => String::new(),
            line => format!("https://example.com/{line}"),
        }
    }
    email.on_link_at(|_, y| line(y).into());
    email.on_shown_address(|address| address);

    let mut shown = 0;
    // The middle of the pane, and its bottom, where the address changes sides.
    for at in [
        LogicalPoint::new(950.0, 380.0),
        LogicalPoint::new(300.0, 585.0),
    ] {
        h.point_at(at);
        for delta in [-40.0, -40.0, -40.0, -120.0, -40.0, 80.0, 40.0, 40.0] {
            h.wheel(at.x, at.y, delta);
            h.settle();
            let expected = line(at.y - h.position().y);
            assert_eq!(email.get_destination(), expected, "after {delta}");
            if !expected.is_empty() {
                let address = h.rect(&expected).expect("the link's address");
                assert!(!address.contains(at), "{address:?} covers {at:?}");
                shown += 1;
            }
        }
    }
    assert!((1..16).contains(&shown), "links and text went by: {shown}");

    // Scrolled from the keyboard, the message moves under the mouse too.
    let at = LogicalPoint::new(950.0, 380.0);
    h.click(at);
    for _ in 0..3 {
        h.press(Key::DownArrow);
        assert_eq!(email.get_destination(), line(at.y - h.position().y));
    }

    // Once the mouse is gone, scrolling brings no address back.
    h.ui.window().dispatch_event(WindowEvent::PointerExited);
    h.settle();
    for _ in 0..3 {
        h.ui.global::<ReaderUi>()
            .set_email_scroll_y(-400.0 + h.ui.global::<ReaderUi>().get_email_scroll_y());
        h.settle();
        assert_eq!(email.get_destination(), "");
    }
}

/// Scrolling up brings the heading back over the message, and a link below
/// it isn't pointed at any more.
#[test]
fn the_address_goes_as_the_heading_covers_its_link() {
    const ADDRESS: &str = "https://example.com/route-map";
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    email.on_link_at(|_, _| ADDRESS.into());
    email.on_shown_address(|address| address);
    let subject = h.rect("Scroll test").expect("the heading").center();
    let at = LogicalPoint::new(950.0, subject.y);
    h.wheel(at.x, 380.0, -480.0);
    h.settle();
    assert!(!h.heading_visible());
    h.point_at(at);
    assert!(h.rect(ADDRESS).is_some());
    h.wheel(at.x, at.y, 60.0);
    h.settle();
    assert!(h.heading_visible());
    assert_eq!(h.rect(ADDRESS), None);
}

/// Tab shows the address of the link it reaches, wherever the mouse rests.
#[test]
fn a_link_reached_with_tab_keeps_its_address_under_a_still_mouse() {
    let h = Harness::new();
    let email = h.ui.global::<EmailReader>();
    email.on_link_at(|_, _| "".into());
    email.on_shown_address(|address| address);
    h.ui.global::<ReaderUi>()
        .set_email_links(ModelRc::new(VecModel::from(vec![EmailLink {
            x: 0.1,
            y: 2.0,
            width: 0.2,
            height: 0.03,
            url: "https://example.com/second".into(),
            name: "second".into(),
            text: "second".into(),
        }])));
    h.settle();
    h.click(LogicalPoint::new(950.0, 380.0));
    let start = h.position().y;
    h.press(Key::Tab);
    assert!(h.position().y < start, "the link scrolled into view");
    assert_eq!(email.get_destination(), "https://example.com/second");
}

#[test]
fn a_link_reached_with_tab_stays_clear_of_its_address() {
    let h = Harness::new();
    h.ui.global::<EmailReader>()
        .on_shown_address(|address| address);
    let link = |name: &str, y| EmailLink {
        x: 0.1,
        y,
        width: 0.2,
        height: 0.03,
        url: format!("https://example.com/{name}").into(),
        name: name.into(),
        text: name.into(),
    };
    h.ui.global::<ReaderUi>()
        .set_email_links(ModelRc::new(VecModel::from(vec![
            link("first", 1.0),
            link("second", 2.0),
        ])));
    h.settle();

    // From the message to a link below the pane, on to the next and back.
    h.click(LogicalPoint::new(950.0, 380.0));
    for (key, name) in [
        (Key::Tab, "first"),
        (Key::Tab, "second"),
        (Key::Backtab, "first"),
    ] {
        h.press(key);
        let focused = h.rect(&format!("Link: {name}")).expect("the focused link");
        let address = h
            .rect(&format!("https://example.com/{name}"))
            .expect("its address");
        assert!(
            focused.max_y() <= address.min_y(),
            "{address:?} covers {focused:?}"
        );
    }

    // The address goes once the focus moves on from the last link.
    h.press(Key::Tab);
    h.press(Key::Tab);
    assert_eq!(h.rect("https://example.com/second"), None);
}
