use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    import { EmailRow, MailListEntry } from "../ui/models.slint";

    export component SwipeHarness inherits Window {
        width: 390px;
        height: 600px;
        in property <[EmailRow]> emails;
        in property <[MailListEntry]> entries;
        in property <string> swipe-left: "archive";
        in property <string> swipe-right: "toggle_read";
        callback action-fired(int, string);
        callback email-selected(int);

        pane := MailListPane {
            width: parent.width;
            height: parent.height;
            compact: true;
            emails: root.emails;
            list_entries: root.entries;
            swipe-left-action: root.swipe-left;
            swipe-right-action: root.swipe-right;
            message_action_for_email(id, action) => {
                root.action-fired(id, action);
            }
            select_email(id) => {
                root.email-selected(id);
            }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn drag_arc(window: &MinimalSoftwareWindow, x0: f32, x1: f32, y0: f32, dy: f32, step_ms: u64) {
    let steps = 8;
    window.dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(x0, y0),
        button: PointerEventButton::Left,
    });
    for i in 1..=steps {
        if step_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(step_ms));
            slint::platform::update_timers_and_animations();
        }
        let frac = i as f32 / steps as f32;
        let x = x0 + (x1 - x0) * frac;
        let y = y0 + dy * frac;
        window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    }
    window.dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(x1, y0 + dy),
        button: PointerEventButton::Left,
    });
}

fn drag(window: &MinimalSoftwareWindow, x0: f32, x1: f32, y: f32) {
    drag_arc(window, x0, x1, y, 0.0, 20);
}

#[test]
fn swipe_left_and_right_fire_expected_actions() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let app = SwipeHarness::new().unwrap();
    app.window().set_size(slint::PhysicalSize::new(390, 600));

    let unread_row = EmailRow {
        id: 10,
        account_id: 1,
        sender: "Alice".into(),
        subject: "Unread message".into(),
        unread: true,
        ..Default::default()
    };

    let read_row = EmailRow {
        id: 20,
        account_id: 1,
        sender: "Bob".into(),
        subject: "Read message".into(),
        unread: false,
        ..Default::default()
    };

    let mut emails = vec![unread_row, read_row];
    for i in 2..20 {
        emails.push(EmailRow {
            id: 100 + i,
            account_id: 1,
            sender: format!("Sender {i}").into(),
            subject: format!("Message {i}").into(),
            ..Default::default()
        });
    }
    app.set_emails(ModelRc::new(VecModel::from(emails.clone())));
    let entries: Vec<MailListEntry> = emails
        .into_iter()
        .enumerate()
        .map(|(i, email)| MailListEntry {
            is_header: false,
            email_index: i as i32,
            email,
            ..Default::default()
        })
        .collect();
    app.set_entries(ModelRc::new(VecModel::from(entries)));

    let fired: Rc<RefCell<Vec<(i32, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let fired_clone = Rc::clone(&fired);
    app.on_action_fired(move |id, action| {
        fired_clone.borrow_mut().push((id, action.to_string()));
    });

    let selected: Rc<RefCell<Vec<i32>>> = Rc::new(RefCell::new(Vec::new()));
    let selected_clone = Rc::clone(&selected);
    app.on_email_selected(move |id| {
        selected_clone.borrow_mut().push(id);
    });

    app.show().unwrap();
    let mut buf = vec![slint::Rgb8Pixel::default(); 390 * 600];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut buf, 390);
        });
    }

    // Short swipe (< 15% threshold) should NOT fire anything.
    fired.borrow_mut().clear();
    drag(&window, 240.0, 210.0, 120.0);
    std::thread::sleep(std::time::Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    assert!(fired.borrow().is_empty(), "short swipe should cancel");

    // Swipe LEFT past threshold on row 0 (id=10) -> archive (after 160ms fly-out timer).
    fired.borrow_mut().clear();
    drag(&window, 300.0, 140.0, 120.0);
    std::thread::sleep(std::time::Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    assert_eq!(*fired.borrow(), vec![(10, "archive".to_string())]);

    // Swipe RIGHT past threshold on row 0 (id=10) -> toggle_read.
    fired.borrow_mut().clear();
    drag(&window, 80.0, 240.0, 120.0);
    slint::platform::update_timers_and_animations();
    assert_eq!(*fired.borrow(), vec![(10, "toggle_read".to_string())]);

    // Swipe RIGHT past threshold on row 1 (id=20) -> toggle_read.
    fired.borrow_mut().clear();
    drag(&window, 80.0, 240.0, 210.0);
    slint::platform::update_timers_and_animations();
    assert_eq!(*fired.borrow(), vec![(20, "toggle_read".to_string())]);

    // Fast diagonal horizontal swipe RIGHT (25px vertical drift in <100ms) inside a
    // scrollable 20-row ListView with PullToRefresh enabled must still trigger swipe.
    fired.borrow_mut().clear();
    drag_arc(&window, 80.0, 240.0, 120.0, 25.0, 5);
    slint::platform::update_timers_and_animations();
    assert_eq!(
        *fired.borrow(),
        vec![(10, "toggle_read".to_string())],
        "fast diagonal horizontal swipe right in scrollable list should trigger swipe, not scroll"
    );

    // Fast diagonal horizontal swipe RIGHT with steeper downward arc (~32 deg,
    // dx=160, dy=100) at the top of the list must still trigger row swipe
    // instead of being hijacked by PullToRefresh's downward handler.
    fired.borrow_mut().clear();
    drag_arc(&window, 80.0, 240.0, 120.0, 100.0, 5);
    slint::platform::update_timers_and_animations();
    assert_eq!(
        *fired.borrow(),
        vec![(10, "toggle_read".to_string())],
        "diagonal right-and-down swipe at top of list should trigger swipe, not pull-to-refresh"
    );

    // Fast diagonal horizontal swipe LEFT (-25px vertical drift in <100ms) must trigger archive.
    fired.borrow_mut().clear();
    drag_arc(&window, 280.0, 100.0, 210.0, -25.0, 5);
    std::thread::sleep(std::time::Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    assert_eq!(
        *fired.borrow(),
        vec![(20, "archive".to_string())],
        "fast diagonal horizontal swipe left in scrollable list should trigger swipe, not scroll"
    );

    // Slow deep drag past 50% (>195px on 390px row) must trigger the action
    // regardless of speed and must not double-fire on release.
    fired.borrow_mut().clear();
    drag_arc(&window, 340.0, 80.0, 120.0, 0.0, 35);
    std::thread::sleep(std::time::Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    assert_eq!(
        *fired.borrow(),
        vec![(10, "archive".to_string())],
        "slow >50% drag should trigger archive once without double-firing"
    );

    // Slow deep drag RIGHT past 50% must trigger toggle_read once without double-firing.
    fired.borrow_mut().clear();
    drag_arc(&window, 50.0, 310.0, 120.0, 0.0, 35);
    slint::platform::update_timers_and_animations();
    assert_eq!(
        *fired.borrow(),
        vec![(10, "toggle_read".to_string())],
        "slow >50% drag right should trigger toggle_read once without double-firing"
    );

    // Vertical scroll drag (mostly vertical with slight horizontal drift) must scroll
    // the list and NOT fire any swipe action.
    fired.borrow_mut().clear();
    drag_arc(&window, 200.0, 215.0, 420.0, -240.0, 10);
    std::thread::sleep(std::time::Duration::from_millis(220));
    slint::platform::update_timers_and_animations();
    assert!(
        fired.borrow().is_empty(),
        "vertical scroll drag should not trigger a horizontal swipe action"
    );
    selected.borrow_mut().clear();
    window.dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(200.0, 120.0),
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: LogicalPosition::new(200.0, 120.0),
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
    assert!(
        selected.borrow().first().copied().unwrap_or(10) != 10,
        "list should have scrolled past row 0 (id=10), got {:?}",
        selected.borrow()
    );
}
