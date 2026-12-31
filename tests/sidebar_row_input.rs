//! Taps, right-clicks and long presses on sidebar rows, which also have menus.
use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { SidebarItem, SidebarSectionHeader } from "../ui/components/sidebar-controls.slint";
    import { MailDragSource } from "../ui/components/mail-drag-source.slint";
    import { MailboxRole, MailDragApi, SidebarVisibility } from "../ui/models.slint";
    import { ListView } from "std-widgets.slint";
    export { MailboxRole, MailDragApi, SidebarVisibility }
    export { SidebarViewsUi } from "../ui/sidebar-views.slint";
    export { UiDirection } from "../ui/design-system.slint";

    // Mail, or another payload, dragged from the right onto sidebar rows.
    export component SidebarDragHarness inherits Window {
        width: 400px;
        height: 200px;
        in-out property <bool> folder-open: false;
        in-out property <bool> more-open: false;
        in-out property <bool> account-open: false;
        in-out property <bool> searches-open: false;
        in-out property <int> folder-opens;
        in-out property <int> more-clicks;
        MailDragSource {
            x: 300px;
            y: 0px;
            width: 100px;
            height: 40px;
            data: MailDragApi.make-transfer(1, 1);
            // It takes the press, as a mail row does.
            TouchArea {}
        }
        MailDragSource {
            x: 300px;
            y: 60px;
            width: 100px;
            height: 40px;
            data: MailDragApi.make-transfer(2, 1);
            // It takes the press, as a mail row does.
            TouchArea {}
        }
        SidebarItem {
            x: 0px;
            y: 0px;
            width: 260px;
            label: "Projects";
            scope: "Folder:5";
            account-id: 1;
            folder-id: 5;
            has-children: true;
            expanded: root.folder-open;
            mail-drop-enabled: true;
            opens-on-drag: true;
            toggled(id, open) => {
                root.folder-open = open;
                root.folder-opens += 1;
            }
        }
        SidebarItem {
            x: 0px;
            y: 40px;
            width: 260px;
            label: root.more-open ? "Less" : "More";
            disclosure: true;
            disclosure-open: root.more-open;
            opens-on-drag: true;
            clicked(scope) => {
                root.more-open = !root.more-open;
                root.more-clicks += 1;
            }
        }
        SidebarSectionHeader {
            x: 0px;
            y: 80px;
            width: 260px;
            label: "Flectar";
            open: root.account-open;
            opens-on-drag: true;
            toggled(open) => { root.account-open = open; }
        }
        SidebarItem {
            x: 0px;
            y: 120px;
            width: 260px;
            label: "Sent";
            scope: "Sent";
        }
        // Saved searches take no mail, so they don't open for it.
        SidebarSectionHeader {
            x: 0px;
            y: 160px;
            width: 260px;
            label: "Saved searches";
            open: root.searches-open;
            toggled(open) => { root.searches-open = open; }
        }
    }

    // A sidebar longer than its window, with mail dragged from the right.
    export component SidebarScrollHarness inherits Window {
        width: 400px;
        height: 200px;
        in-out property <length> scroll-y;
        MailDragSource {
            x: 300px;
            y: 0px;
            width: 100px;
            height: 40px;
            data: MailDragApi.make-transfer(1, 1);
            // It takes the press, as a mail row does.
            TouchArea {}
        }
        ListView {
            x: 0px;
            width: 260px;
            // As the sidebar's, which hands it on to the views.
            content-y <=> root.scroll-y;
            mouse-drag-pan-enabled: false;
            for i in 20: Rectangle {
                height: 40px;
                SidebarItem {
                    y: 0px;
                    width: parent.width;
                    height: parent.height;
                    label: "Folder " + i;
                    scope: "Folder:" + i;
                    account-id: 1;
                    folder-id: i;
                    mail-drop-enabled: true;
                }
            }
        }
    }

    export component SidebarRowHarness inherits Window {
        width: 260px;
        height: 300px;
        in-out property <string> selected-scope;
        in-out property <int> folder-toggles;
        in-out property <int> new-subfolders;
        in-out property <int> account-toggles;
        in-out property <int> checks;
        SidebarItem {
            y: 0px;
            width: parent.width;
            label: "Projects";
            scope: "Folder:5";
            account-id: 1;
            folder-id: 5;
            has-children: true;
            folder-menu-enabled: true;
            can-create-child: true;
            clicked(scope) => { root.selected-scope = scope; }
            toggled(id, open) => { root.folder-toggles += 1; }
            new-subfolder(account, folder, name) => { root.new-subfolders += 1; }
        }
        SidebarSectionHeader {
            y: 40px;
            width: parent.width;
            label: "Flectar";
            detail: "alex@flectar.com";
            account-menu: true;
            toggled(open) => { root.account-toggles += 1; }
            check-mail => { root.checks += 1; }
        }
        SidebarItem {
            y: 120px;
            width: parent.width;
            label: "Spam";
            scope: "Spam";
            view: { role: MailboxRole.spam, visibility: SidebarVisibility.always, offers-if-not-empty: true };
        }
        SidebarItem {
            y: 160px;
            width: parent.width;
            label: "Sent";
            scope: "Sent";
            view: { role: MailboxRole.sent, visibility: SidebarVisibility.always, offers-if-not-empty: false };
        }
        SidebarItem {
            y: 200px;
            width: parent.width;
            label: "Starred";
            scope: "Starred";
            view: { role: MailboxRole.starred, visibility: SidebarVisibility.always, offers-if-not-empty: true, offers-never: true };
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

fn click(window: &slint::Window, x: f32, y: f32, button: PointerEventButton) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn touch(window: &slint::Window, x: f32, y: f32, phase: TouchPhase) {
    window.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
        id: 0,
        position: LogicalPoint::new(x, y),
        phase,
        event_time: None,
        history: Default::default(),
    }));
}

/// Runs the open menu's first item, if a menu is open.
fn run_first_menu_item(window: &slint::Window) {
    for key in [Key::DownArrow, Key::Return] {
        window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }
}

// Slint's Android build turns a press on a menu's own area into a wait for a
// long press, so rows keep their touch area inside it: taps reach the row on
// every platform, and the row opens the menu itself.
#[test]
fn rows_take_taps_and_open_their_menus_on_right_click_or_hold() {
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = SidebarRowHarness::new().unwrap();
    ui.show().unwrap();
    let advance = |ms: u64| {
        clock.set(clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    };

    click(ui.window(), 10.0, 14.0, PointerEventButton::Left);
    assert_eq!(
        ui.get_folder_toggles(),
        1,
        "the disclosure folds the folder"
    );
    click(ui.window(), 150.0, 14.0, PointerEventButton::Left);
    assert_eq!(ui.get_selected_scope(), "Folder:5", "a click selects it");
    click(ui.window(), 150.0, 60.0, PointerEventButton::Left);
    assert_eq!(ui.get_account_toggles(), 1, "a click folds the account");

    ui.set_selected_scope("".into());
    touch(ui.window(), 150.0, 14.0, TouchPhase::Started);
    advance(100);
    touch(ui.window(), 150.0, 14.0, TouchPhase::Ended);
    advance(600);
    assert_eq!(ui.get_selected_scope(), "Folder:5", "a tap selects it");
    run_first_menu_item(ui.window());
    assert_eq!(ui.get_new_subfolders(), 0, "a tap opens no menu");

    // Up to half a second it still is one. Nothing here scrolls, so the press
    // is on the row at once.
    ui.set_selected_scope("".into());
    touch(ui.window(), 150.0, 14.0, TouchPhase::Started);
    for _ in 0..30 {
        advance(16);
    }
    touch(ui.window(), 150.0, 14.0, TouchPhase::Ended);
    assert_eq!(ui.get_selected_scope(), "Folder:5", "a slow tap as well");
    run_first_menu_item(ui.window());
    assert_eq!(ui.get_new_subfolders(), 0, "a slow tap opens no menu");

    // Holding a finger still for half a second opens the menu, as on Android
    // and iOS, and lifting it afterwards is not a tap.
    ui.set_selected_scope("".into());
    touch(ui.window(), 150.0, 14.0, TouchPhase::Started);
    for _ in 0..33 {
        advance(16);
    }
    touch(ui.window(), 150.0, 14.0, TouchPhase::Ended);
    assert_eq!(ui.get_selected_scope(), "");
    run_first_menu_item(ui.window());
    assert_eq!(ui.get_new_subfolders(), 1, "the hold opened the menu");

    // A finger that moves is scrolling the sidebar.
    touch(ui.window(), 150.0, 14.0, TouchPhase::Started);
    advance(100);
    touch(ui.window(), 150.0, 30.0, TouchPhase::Moved);
    advance(600);
    touch(ui.window(), 150.0, 30.0, TouchPhase::Ended);
    run_first_menu_item(ui.window());
    assert_eq!(ui.get_new_subfolders(), 1, "scrolling opens no menu");

    click(ui.window(), 150.0, 60.0, PointerEventButton::Right);
    run_first_menu_item(ui.window());
    assert_eq!(ui.get_checks(), 1, "a right-click opens the account's menu");
    assert_eq!(ui.get_account_toggles(), 1, "without folding the account");

    // From right to left the disclosure is on the right, and the row reaches
    // to the left edge.
    i_slint_core::mirroring::set_right_to_left(true);
    ui.global::<UiDirection>().set_right_to_left(true);
    advance(16);
    ui.set_selected_scope("".into());
    click(ui.window(), 250.0, 14.0, PointerEventButton::Left);
    assert_eq!(ui.get_folder_toggles(), 2);
    assert_eq!(ui.get_selected_scope(), "");
    click(ui.window(), 10.0, 14.0, PointerEventButton::Left);
    assert_eq!(ui.get_folder_toggles(), 2);
    assert_eq!(ui.get_selected_scope(), "Folder:5");
    i_slint_core::mirroring::set_right_to_left(false);
    ui.global::<UiDirection>().set_right_to_left(false);
    advance(16);

    // A built-in mailbox's menu opens a page of choices for when the sidebar
    // shows it, where Sent has no "If not empty", which it would never be.
    let chosen = Rc::new(RefCell::new(Vec::new()));
    ui.global::<SidebarViewsUi>().on_choose({
        let chosen = chosen.clone();
        move |role, visibility| chosen.borrow_mut().push((role, visibility))
    });
    for y in [134.0, 174.0] {
        click(ui.window(), 150.0, y, PointerEventButton::Right);
        // "Show in sidebar", then the choice after "Always".
        run_first_menu_item(ui.window());
        run_first_menu_item(ui.window());
    }
    assert_eq!(
        *chosen.borrow(),
        [
            (MailboxRole::Spam, SidebarVisibility::IfNotEmpty),
            (MailboxRole::Sent, SidebarVisibility::UnderMore),
        ]
    );
    // Starred has "Never" at the end, and no other mailbox has it.
    chosen.borrow_mut().clear();
    for y in [134.0, 214.0] {
        click(ui.window(), 150.0, y, PointerEventButton::Right);
        run_first_menu_item(ui.window());
        for key in [Key::End, Key::Return] {
            let window = ui.window();
            window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        }
    }
    assert_eq!(
        *chosen.borrow(),
        [
            (MailboxRole::Spam, SidebarVisibility::UnderMore),
            (MailboxRole::Starred, SidebarVisibility::Never),
        ]
    );
}

/// Mail from the list, and another payload, such as files.
struct Mail;
struct Files;

fn pointer_to(window: &slint::Window, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    // A frame follows every event, as in the app's event loop.
    slint::platform::update_timers_and_animations();
}

/// Presses on the drag source at `y` and moves past the drag threshold.
fn start_drag(window: &slint::Window, y: f32) {
    drag_from(window, 350.0, 320.0, y);
}

fn drag_from(window: &slint::Window, x: f32, next_x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    pointer_to(window, next_x, y);
}

fn release(window: &slint::Window, x: f32, y: f32) {
    window.dispatch_event(WindowEvent::PointerReleased {
        position: slint::LogicalPosition::new(x, y),
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
}

// Mail held over a closed folder, More or account opens it, so the mail can
// reach what's inside. Passing over a row on the way opens nothing.
#[test]
fn closed_rows_open_while_mail_is_held_over_them() {
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = SidebarDragHarness::new().unwrap();
    let advance = |ms: u64| {
        clock.set(clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    };
    let is_mail = |data: &slint::DataTransfer| {
        data.user_data()
            .is_some_and(|payload| payload.downcast::<Mail>().is_ok())
    };
    let api = ui.global::<MailDragApi>();
    api.on_make_transfer(|source, _| {
        let mut transfer = slint::DataTransfer::default();
        if source == 1 {
            transfer.set_user_data(Rc::new(Mail));
        } else {
            transfer.set_user_data(Rc::new(Files));
        }
        transfer
    });
    api.on_carries_mail(move |data| is_mail(&data));
    api.on_can_drop_on_mailbox(move |data, scope, _, _| is_mail(&data) && scope == "Folder:5");
    let drops = Rc::new(Cell::new(0));
    api.on_drop_on_mailbox({
        let drops = drops.clone();
        move |_, scope, _, _| {
            assert_eq!(scope, "Folder:5");
            drops.set(drops.get() + 1);
            true
        }
    });
    // The app closes what a drag opened when it ends without a drop.
    let drags = Rc::new(RefCell::new(Vec::new()));
    api.on_drag_started({
        let drags = drags.clone();
        move || drags.borrow_mut().push("started")
    });
    api.on_drag_finished({
        let drags = drags.clone();
        move |dropped| {
            drags
                .borrow_mut()
                .push(if dropped { "dropped" } else { "not dropped" });
        }
    });
    // The sources read their payload when they show.
    ui.show().unwrap();
    let w = ui.window();

    start_drag(w, 20.0);
    pointer_to(w, 130.0, 16.0);
    advance(300);
    assert!(
        !ui.get_folder_open(),
        "passing over a folder leaves it closed"
    );
    advance(1200);
    assert!(ui.get_folder_open(), "holding mail over it opens it");

    pointer_to(w, 130.0, 56.0);
    advance(300);
    assert!(!ui.get_more_open());
    advance(1200);
    assert!(
        ui.get_more_open(),
        "More opens too, though mail can't land on it"
    );
    advance(2000);
    assert_eq!(ui.get_more_clicks(), 1, "an open row stays open");
    assert_eq!(ui.get_folder_opens(), 1);

    pointer_to(w, 130.0, 96.0);
    advance(300);
    pointer_to(w, 130.0, 136.0);
    advance(1500);
    assert!(
        !ui.get_account_open(),
        "mail that moves on leaves the account closed"
    );
    pointer_to(w, 130.0, 96.0);
    advance(1500);
    assert!(ui.get_account_open(), "an account opens like a folder");

    pointer_to(w, 130.0, 176.0);
    advance(1500);
    assert!(
        !ui.get_searches_open(),
        "a heading whose rows take no mail stays closed"
    );

    // Letting go over a closed row drops nothing there, and ends the wait.
    ui.set_more_open(false);
    pointer_to(w, 130.0, 56.0);
    advance(300);
    release(w, 130.0, 56.0);
    advance(1500);
    assert!(!ui.get_more_open(), "the wait ends with the drag");
    assert_eq!(drops.get(), 0);
    assert_eq!(drags.take(), ["started", "not dropped"]);

    // An open folder still takes mail.
    start_drag(w, 20.0);
    pointer_to(w, 130.0, 16.0);
    release(w, 130.0, 16.0);
    assert_eq!(drops.get(), 1);
    assert_eq!(drags.take(), ["started", "dropped"]);

    // Other drags open nothing.
    ui.set_folder_open(false);
    start_drag(w, 80.0);
    pointer_to(w, 130.0, 56.0);
    advance(1500);
    pointer_to(w, 130.0, 16.0);
    advance(1500);
    release(w, 130.0, 16.0);
    assert!(!ui.get_more_open() && !ui.get_folder_open());
    assert_eq!(drops.get(), 1);
    assert_eq!(drags.take(), ["started", "not dropped"]);

    // From right to left the mail comes from the left, and the rows reach to
    // the right edge.
    i_slint_core::mirroring::set_right_to_left(true);
    ui.global::<UiDirection>().set_right_to_left(true);
    advance(300);
    drag_from(w, 50.0, 80.0, 20.0);
    pointer_to(w, 390.0, 16.0);
    advance(1500);
    assert!(ui.get_folder_open());
    release(w, 390.0, 16.0);
    assert_eq!(drops.get(), 2);
    assert_eq!(drags.take(), ["started", "dropped"]);
}

// Mail held near the top or bottom of the sidebar scrolls it, so the mail can
// reach folders out of view. Mail on its way past the edge doesn't.
#[test]
fn the_sidebar_scrolls_while_mail_is_held_near_its_edge() {
    let clock = Rc::new(Cell::new(Duration::ZERO));
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = SidebarScrollHarness::new().unwrap();
    // Frame by frame, as the app's event loop runs.
    let frames = |ms: u64| {
        for _ in 0..ms / 16 {
            clock.set(clock.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
        }
    };
    let api = ui.global::<MailDragApi>();
    api.on_make_transfer(|_, _| {
        let mut transfer = slint::DataTransfer::default();
        transfer.set_user_data(Rc::new(Mail));
        transfer
    });
    api.on_carries_mail(|_| true);
    api.on_can_drop_on_mailbox(|_, _, _, _| true);
    let dropped = Rc::new(RefCell::new(Vec::new()));
    api.on_drop_on_mailbox({
        let dropped = dropped.clone();
        move |_, scope, _, _| {
            dropped.borrow_mut().push(scope);
            true
        }
    });
    ui.show().unwrap();
    let w = ui.window();

    start_drag(w, 20.0);
    pointer_to(w, 130.0, 195.0);
    frames(160);
    pointer_to(w, 130.0, 100.0);
    frames(500);
    assert_eq!(ui.get_scroll_y(), 0.0, "passing the edge doesn't scroll");

    pointer_to(w, 130.0, 195.0);
    frames(500);
    let scrolled = ui.get_scroll_y();
    assert!(scrolled < -100.0, "holding mail there scrolls: {scrolled}");
    pointer_to(w, 130.0, 100.0);
    let stopped = ui.get_scroll_y();
    frames(500);
    assert_eq!(ui.get_scroll_y(), stopped, "it stops away from the edge");

    // At the end, the mail drops on the last folder, which came under it.
    pointer_to(w, 130.0, 195.0);
    frames(2000);
    assert_eq!(ui.get_scroll_y(), -600.0);
    release(w, 130.0, 195.0);
    assert_eq!(*dropped.borrow(), ["Folder:19"]);

    // And back up at the top.
    start_drag(w, 20.0);
    pointer_to(w, 130.0, 2.0);
    frames(2000);
    assert_eq!(ui.get_scroll_y(), 0.0);
    release(w, 130.0, 2.0);
    assert_eq!(*dropped.borrow(), ["Folder:19", "Folder:0"]);
}
