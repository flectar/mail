use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{
    AccessibleRole, BasicBorderRectangle, BorderRectangle, ComplexText, Rectangle, SimpleText,
};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailRow, ListAttachment, MailLabelRow, MailListEntry } from "../ui/models.slint";
    export { MailAttachments, MailDragApi, MailListNavigation, MailNavigationTarget } from "../ui/models.slint";
    export { MailLimits } from "../ui/mail-limits.slint";
    export { ListColumn, ListColumnsUi } from "../ui/list-columns.slint";
    export { ReaderWindows } from "../ui/reader-ui.slint";
    export { TabsUi } from "../ui/components/workspace-navigation.slint";
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    import { MotionSettings } from "../ui/design-system.slint";

    export component DesktopListHarness inherits Window {
        preferred-width: 397px;
        preferred-height: 260px;
        in-out property <[EmailRow]> emails: [];
        in-out property <[MailListEntry]> entries: [];
        in property <bool> compact;
        in-out property <bool> dense-rows: false;
        in-out property <bool> compact-rows: false;
        in-out property <int> preview-lines: 1;
        in-out property <length> text-size: 12px;
        default-font-size: root.text-size;
        in-out property <bool> show-avatars: true;
        in-out property <bool> spans-accounts: true;
        in-out property <int> selection-count: 0;
        in-out property <length> widest;
        in-out property <string> scope: "Unified Inbox";
        out property <length> offset: -pane.scroll-y;
        callback selected(int);
        callback checked(int, bool);
        callback row-action(int, string);
        callback toggled(int);
        public function follow-layout() { pane.follow-layout(); }
        init => { MotionSettings.enabled = false; }

        pane := MailListPane {
            width: parent.width;
            height: parent.height;
            selected_scope: root.scope;
            emails: root.emails;
            list_entries: root.entries;
            compact: root.compact;
            dense: root.dense-rows;
            compact-rows: root.compact-rows;
            preview-lines: root.preview-lines;
            show-avatars: root.show-avatars;
            spans-accounts: root.spans-accounts;
            selection-count: root.selection-count;
            widest: root.widest;
            surface: #18191a;
            heading: white;
            body-text: white;
            secondary-text: #cccccc;
            muted-text: #999999;
            border: #3a3b3c;
            border-subtle: #303030;
            accent: #5ca3ff;
            select_email(id) => { root.selected(id); }
            set_email_checked(id, checked) => { root.checked(id, checked); }
            message_action_for_email(id, action) => { root.row-action(id, action); }
            toggle_thread_expanded(id) => { root.toggled(id); }
        }
    }

    // The list on a phone, with its bars over the first row's room.
    export component PhoneListHarness inherits Window {
        preferred-width: 397px;
        preferred-height: 480px;
        in-out property <[MailListEntry]> entries: [];
        out property <length> offset: -pane.scroll-y;
        callback selected(int);
        callback toggled(int);
        init => { MotionSettings.enabled = false; }

        pane := MailListPane {
            width: parent.width;
            height: parent.height;
            compact: true;
            select_email(id) => { root.selected(id); }
            toggle_thread_expanded(id) => { root.toggled(id); }
            list_entries: root.entries;
            surface: #18191a;
        }
    }

    export component MailListHarness inherits Window {
        preferred-width: 397px;
        preferred-height: 480px;
        in-out property <[EmailRow]> emails: [];
        in-out property <[MailListEntry]> entries: [];
        in-out property <bool> more: false;
        in-out property <bool> paging: false;
        in-out property <int> revision: 0;
        callback group-toggled();
        callback page-requested();
        init => { MotionSettings.enabled = false; }

        MailListPane {
            width: parent.width;
            height: parent.height;
            compact: true;
            emails: root.emails;
            list_entries: root.entries;
            can_load_more: root.more;
            loading_more: root.paging;
            content_revision: root.revision;
            surface: #18191a;
            heading: white;
            body-text: white;
            secondary-text: #cccccc;
            muted-text: #999999;
            border-subtle: #303030;
            accent: #5ca3ff;
            toggle_mail_group(key) => { root.group-toggled(); }
            load_more => { root.page-requested(); }
        }
    }

    // Leaving the mail view for another screen destroys its list, and the
    // mail view focuses the list again as it's created.
    export component ReshownListHarness inherits Window {
        preferred-width: 397px;
        preferred-height: 480px;
        in-out property <[EmailRow]> emails: [];
        in-out property <[MailListEntry]> entries: [];
        in-out property <bool> shown: true;
        callback page-requested();
        init => { MotionSettings.enabled = false; }

        if root.shown : Rectangle {
            init => { list.focus-list(false); }
            list := MailListPane {
                width: parent.width;
                height: parent.height;
                emails: root.emails;
                list_entries: root.entries;
                can_load_more: true;
                surface: #18191a;
                heading: white;
                body-text: white;
                secondary-text: #cccccc;
                muted-text: #999999;
                border-subtle: #303030;
                accent: #5ca3ff;
                load_more => { root.page-requested(); }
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

#[test]
fn toggling_a_date_group_keeps_infinite_pagination_active() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailListHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(397, 480));
    ui.set_emails(ModelRc::new(VecModel::from(vec![EmailRow {
        id: 1,
        sender: "Sender".into(),
        subject: "Subject".into(),
        ..Default::default()
    }])));
    ui.set_entries(ModelRc::new(VecModel::from(vec![
        MailListEntry {
            is_header: true,
            group_key: "this-week".into(),
            group_kind: "this-week".into(),
            group_count: 1,
            expanded: true,
            ..Default::default()
        },
        MailListEntry {
            email_index: 0,
            email: EmailRow {
                id: 1,
                sender: "Sender".into(),
                subject: "Subject".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    ])));
    let toggles = Rc::new(Cell::new(0));
    let pages = Rc::new(Cell::new(0));
    let count = toggles.clone();
    ui.on_group_toggled(move || count.set(count.get() + 1));
    let count = pages.clone();
    ui.on_page_requested(move || count.set(count.get() + 1));
    ui.show().unwrap();

    let position = slint::LogicalPosition::new(80.0, 82.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        toggles.get(),
        1,
        "the date group should respond to the click"
    );

    // A screen reader's command to close it.
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let group = root.visit_descendants(|item| {
        match item.accessible_string_property(AccessibleStringProperty::Id) {
            Some(id) if id == "mail-group-this-week" => ControlFlow::Break(item.clone()),
            _ => ControlFlow::Continue(()),
        }
    });
    group
        .unwrap()
        .accessible_action(&AccessibilityAction::Expand);
    assert_eq!(toggles.get(), 2, "the open group should close");

    ui.set_more(true);
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(
        pages.get(),
        1,
        "pagination should still load after a group click"
    );

    // Finish collapsing all loaded mail, then commit multiple pages whose
    // messages belong to the same collapsed section. No scroll gesture or
    // change in visible height should be needed to reach the older mail.
    ui.set_more(false);
    ui.set_entries(ModelRc::new(VecModel::from(vec![MailListEntry {
        is_header: true,
        group_key: "this-week".into(),
        group_kind: "this-week".into(),
        group_count: 1,
        expanded: false,
        ..Default::default()
    }])));
    let settle = || {
        let mut pixels = vec![slint::Rgb8Pixel::default(); 397 * 480];
        for _ in 0..8 {
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 397);
            });
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    settle();
    for revision in 1..=3 {
        ui.set_paging(true);
        ui.set_emails(ModelRc::new(VecModel::from(
            (1..=revision + 1)
                .map(|id| EmailRow {
                    id,
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        )));
        ui.set_revision(revision);
        ui.set_paging(false);
        ui.set_more(true);
        settle();
        assert_eq!(
            pages.get(),
            revision + 1,
            "pages hidden in a collapsed section must not stall pagination"
        );
    }
    ui.set_more(false);
    ui.set_revision(4);
    settle();
    assert_eq!(pages.get(), 4, "stop when the mailbox is exhausted");
}

thread_local! {
    // The platform clock, advanced by `settle`.
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// A headless desktop that keeps what is copied.
struct Desktop(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);

impl Platform for Desktop {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
    fn set_clipboard_text(&self, text: &str, _: slint::platform::Clipboard) {
        *self.1.borrow_mut() = text.to_owned();
    }
}

/// A desktop list showing one row, and what the row copies, opens and asks
/// of its files.
struct DesktopList {
    ui: DesktopListHarness,
    window: Rc<MinimalSoftwareWindow>,
    clipboard: Rc<RefCell<String>>,
    opened: Rc<Cell<i32>>,
    file_commands: Rc<RefCell<Vec<(String, String)>>>,
    row_actions: Rc<RefCell<Vec<(i32, String)>>>,
}

fn desktop_list(email: EmailRow) -> DesktopList {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Desktop(window.clone(), clipboard.clone()))).unwrap();
    let ui = DesktopListHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(397, 260));
    show_row(&ui, email);
    let opened = Rc::new(Cell::new(-1));
    let target = opened.clone();
    ui.on_selected(move |id| target.set(id));
    let file_commands = Rc::new(RefCell::new(Vec::new()));
    let log = file_commands.clone();
    ui.global::<MailAttachments>()
        .on_command(move |command, id| {
            log.borrow_mut().push((command.to_string(), id.to_string()));
        });
    let row_actions = Rc::new(RefCell::new(Vec::new()));
    let log = row_actions.clone();
    ui.on_row_action(move |id, action| log.borrow_mut().push((id, action.to_string())));
    ui.show().unwrap();
    settle(&window, Duration::ZERO);
    DesktopList {
        ui,
        window,
        clipboard,
        opened,
        file_commands,
        row_actions,
    }
}

/// Puts `email` in the list as its only row.
fn show_row(ui: &DesktopListHarness, email: EmailRow) {
    ui.set_emails(ModelRc::new(VecModel::from(vec![email.clone()])));
    ui.set_entries(ModelRc::new(VecModel::from(vec![MailListEntry {
        email_index: 0,
        email,
        ..Default::default()
    }])));
}

fn settle(window: &MinimalSoftwareWindow, advance: Duration) {
    CLOCK.set(CLOCK.get() + advance);
    let size = window.size();
    let width = size.width as usize;
    let mut pixels = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width);
        });
    }
}

#[test]
fn a_mail_list_made_again_waits_for_its_rows_before_paging() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Desktop(window.clone(), Rc::default()))).unwrap();
    let ui = ReshownListHarness::new().unwrap();
    // A new list's cursor starts on its first message.
    ui.global::<MailListNavigation>()
        .on_target(|_, _, _, _| MailNavigationTarget {
            id: 1,
            ..Default::default()
        });
    ui.window().set_size(slint::PhysicalSize::new(397, 480));
    let emails = (1..=30)
        .map(|id| EmailRow {
            id,
            sender: format!("Sender {id}").into(),
            subject: format!("Subject {id}").into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    ui.set_entries(ModelRc::new(VecModel::from(
        emails
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, email)| MailListEntry {
                email_index: index as i32,
                email,
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_emails(ModelRc::new(VecModel::from(emails)));
    let pages = Rc::new(Cell::new(0));
    let count = pages.clone();
    ui.on_page_requested(move || count.set(count.get() + 1));
    ui.show().unwrap();
    let wait = || {
        for _ in 0..2 {
            settle(&window, Duration::from_millis(2));
        }
    };
    wait();
    assert_eq!(pages.get(), 0, "30 rows fill the list");
    // Going to Settings and back makes the list again, with the same rows.
    for _ in 0..3 {
        ui.set_shown(false);
        wait();
        ui.set_shown(true);
        wait();
    }
    assert_eq!(
        pages.get(),
        0,
        "a list made again asks for no page while its rows fill it"
    );
}

/// Another folder's mail arrives in an empty list, often a while before the
/// frame that lays it out.
#[test]
fn another_folder_lays_out_its_rows_before_paging() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Desktop(window.clone(), Rc::default()))).unwrap();
    let ui = MailListHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(397, 480));
    let pages = Rc::new(Cell::new(0));
    let count = pages.clone();
    ui.on_page_requested(move || count.set(count.get() + 1));
    ui.show().unwrap();
    settle(&window, Duration::from_millis(2));
    let emails = (1..=25)
        .map(|id| EmailRow {
            id,
            sender: format!("Sender {id}").into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let entries = (0..).zip(emails.iter().cloned());
    ui.set_entries(ModelRc::new(VecModel::from(
        entries
            .map(|(email_index, email)| MailListEntry {
                email_index,
                email,
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    ui.set_emails(ModelRc::new(VecModel::from(emails)));
    ui.set_revision(1);
    ui.set_more(true);
    for _ in 0..8 {
        CLOCK.set(CLOCK.get() + Duration::from_millis(2));
        slint::platform::update_timers_and_animations();
    }
    assert_eq!(pages.get(), 0, "no frame has laid out the rows yet");
    for _ in 0..200 {
        settle(&window, Duration::from_millis(2));
    }
    assert_eq!(pages.get(), 0, "25 rows fill the list");
}

/// A day's header and its two messages, and then the rest under another
/// header, as an inbox starts.
fn dated_entries() -> ModelRc<MailListEntry> {
    let header = |kind: &str| MailListEntry {
        is_header: true,
        group_key: kind.into(),
        group_kind: kind.into(),
        group_count: 2,
        expanded: true,
        ..Default::default()
    };
    let message = |id| MailListEntry {
        email_index: id - 1,
        email: EmailRow {
            id,
            sender: format!("Sender {id}").into(),
            subject: format!("Subject {id}").into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut entries = vec![header("today"), message(1), message(2), header("yesterday")];
    entries.extend((3..=40).map(message));
    ModelRc::new(VecModel::from(entries))
}

/// Where the list's first row starts, if the list has it laid out.
fn first_header(window: &slint::Window) -> Option<f32> {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if label.is_some_and(|label| label.starts_with("Today")) {
            ControlFlow::Break(item.map_to_window(item.geometry().origin).y)
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Going back to the top puts the first row right at the top, however far down
/// the list was: after the wheel, with the list replaced once or twice before
/// its rows are laid out, and with an open message further down in view, as
/// after a start (#1500).
#[test]
fn the_list_goes_back_to_its_first_row() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Desktop(window.clone(), Rc::default()))).unwrap();
    let ui = DesktopListHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(|_, _, _, _| MailNavigationTarget {
            id: 5,
            entry_index: 6,
            ..Default::default()
        });
    ui.window().set_size(slint::PhysicalSize::new(397, 480));
    ui.set_entries(dated_entries());
    ui.show().unwrap();
    let wait = || {
        for _ in 0..4 {
            settle(&window, Duration::from_millis(250));
        }
    };
    wait();
    let top = first_header(ui.window()).expect("the first header");
    let tabs = ui.global::<TabsUi>();
    let replace = || tabs.set_list_replaced(tabs.get_list_replaced() + 1);
    let at_top = |case: &str| {
        wait();
        assert_eq!(first_header(ui.window()), Some(top), "{case}");
        assert_eq!(ui.get_offset(), 0.0, "{case}");
    };
    for steps in 1..12 {
        let down = || {
            for _ in 0..steps {
                ui.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(200.0, 300.0),
                    delta_x: 0.0,
                    delta_y: -60.0,
                });
                wait();
            }
            assert!(ui.get_offset() > 0.0);
        };
        down();
        replace();
        at_top(&format!("the same mailbox after {steps} steps"));
        down();
        ui.set_scope(format!("Folder:{steps}").into());
        slint::platform::update_timers_and_animations();
        replace();
        at_top(&format!("another mailbox after {steps} steps"));
    }
    ui.invoke_follow_layout();
    wait();
    assert!(ui.get_offset() > 0.0, "the open message is in view");
    replace();
    at_top("the list of a start");
}

/// The same on a phone, where the first row has the room for the bars above it.
#[test]
fn a_phones_list_replaced_twice_goes_back_to_its_first_row() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Desktop(window.clone(), Rc::default()))).unwrap();
    let ui = PhoneListHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(397, 480));
    ui.set_entries(dated_entries());
    ui.show().unwrap();
    let wait = || {
        for _ in 0..4 {
            settle(&window, Duration::from_millis(250));
        }
    };
    wait();
    let top = first_header(ui.window()).expect("the first header");
    let tabs = ui.global::<TabsUi>();
    for _ in 0..6 {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(200.0, 300.0),
            delta_x: 0.0,
            delta_y: -60.0,
        });
        wait();
    }
    assert!(ui.get_offset() > 0.0);
    for _ in 0..2 {
        tabs.set_list_replaced(tabs.get_list_replaced() + 1);
        slint::platform::update_timers_and_animations();
    }
    wait();
    assert_eq!(first_header(ui.window()), Some(top));
    assert_eq!(ui.get_offset(), 0.0);
}

/// A list that a finger touches. It checks messages as the app does, and keeps
/// what came of each touch.
struct TouchedList {
    ui: DesktopListHarness,
    window: Rc<MinimalSoftwareWindow>,
    done: Rc<RefCell<Vec<String>>>,
}

impl TouchedList {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        slint::platform::set_platform(Box::new(Desktop(window.clone(), Rc::default()))).unwrap();
        let ui = DesktopListHarness::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(397, 480));
        ui.set_entries(dated_entries());
        let done = Rc::new(RefCell::new(Vec::new()));
        let log = done.clone();
        ui.on_selected(move |id| log.borrow_mut().push(format!("open {id}")));
        let (log, weak) = (done.clone(), ui.as_weak());
        ui.on_checked(move |id, checked| {
            let ui = weak.unwrap();
            let entries = ui.get_entries();
            for index in 0..entries.row_count() {
                let mut entry = entries.row_data(index).unwrap();
                if entry.email.id == id {
                    entry.email.checked = checked;
                    entries.set_row_data(index, entry);
                }
            }
            let change = if checked { 1 } else { -1 };
            ui.set_selection_count(ui.get_selection_count() + change);
            let what = if checked { "check" } else { "uncheck" };
            log.borrow_mut().push(format!("{what} {id}"));
        });
        let log = done.clone();
        let windows = ui.global::<ReaderWindows>();
        windows.set_available(true);
        windows.on_open(move |id| log.borrow_mut().push(format!("window {id}")));
        let log = done.clone();
        let drags = ui.global::<MailDragApi>();
        drags.on_make_transfer(|_, _| {
            let mut transfer = slint::DataTransfer::default();
            transfer.set_user_data(Rc::new(()));
            transfer
        });
        drags.on_drag_started(move || log.borrow_mut().push("drag".into()));
        ui.show().unwrap();
        let list = Self { ui, window, done };
        list.wait(500);
        list
    }

    fn wait(&self, ms: u64) {
        for _ in 0..ms / 10 {
            settle(&self.window, Duration::from_millis(10));
        }
    }

    fn touch(&self, (x, y): (f32, f32), phase: TouchPhase) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
        self.wait(10);
    }

    /// A tap of 50 ms, and as long again after it.
    fn tap(&self, at: (f32, f32)) {
        self.touch(at, TouchPhase::Started);
        self.wait(40);
        self.touch(at, TouchPhase::Ended);
        self.wait(40);
    }

    /// Where the message is on the screen now.
    fn place(&self, id: i32) -> (f32, f32) {
        let sender = shown_text(self.ui.window(), &format!("Sender {id}")).unwrap();
        let (_, y, _, height) = bounds(&sender);
        (200.0, y + height / 2.0)
    }

    fn done(&self) -> Vec<String> {
        self.done.take()
    }
}

/// A finger that scrolls opens nothing, however long it rests first, next to an
/// open message as on a phone.
#[test]
fn a_finger_opens_a_message_as_it_lifts() {
    let list = TouchedList::new();
    for compact in [false, true] {
        list.ui.set_compact(compact);
        list.wait(500);
        for rest in [0, 150, 300] {
            let case = format!("compact {compact}, after {rest} ms");
            let start = list.ui.get_offset();
            list.touch((200.0, 400.0), TouchPhase::Started);
            list.wait(rest);
            for step in 1..=20 {
                list.touch((200.0, 400.0 - 10.0 * step as f32), TouchPhase::Moved);
            }
            list.touch((200.0, 200.0), TouchPhase::Ended);
            list.wait(2000);
            assert!(list.ui.get_offset() > start + 150.0, "it scrolls, {case}");
            assert_eq!(list.done(), [""; 0], "{case}");

            list.touch((200.0, 300.0), TouchPhase::Started);
            list.wait(rest);
            assert_eq!(list.done(), [""; 0], "not before it lifts, {case}");
            list.touch((200.0, 300.0), TouchPhase::Ended);
            list.wait(600);
            let done = list.done();
            assert!(
                done.len() == 1 && done[0].starts_with("open "),
                "{case}: {done:?}"
            );
        }
    }
}

/// In a wide window the toolbar that comes with the first checked message moves
/// the rows, and one that slides away under a finger would be dragged. So that
/// message is checked as the finger lifts there, and dragged if it moves.
#[test]
fn a_held_message_stays_under_the_finger() {
    let list = TouchedList::new();
    let (x, y) = list.place(2);
    let top = first_header(list.ui.window()).unwrap();
    let hold = || {
        list.touch((x, y), TouchPhase::Started);
        list.wait(700);
        // A finger never holds quite still.
        for by in [1.0, 3.0, 2.0] {
            list.touch((x + by, y - by), TouchPhase::Moved);
        }
        list.wait(300);
    };
    hold();
    assert_eq!(list.done(), [""; 0]);
    assert_eq!(first_header(list.ui.window()), Some(top));
    list.touch((x, y), TouchPhase::Ended);
    list.wait(600);
    assert_eq!(list.done(), ["check 2"]);
    assert!(first_header(list.ui.window()).unwrap() > top);
    list.tap(list.place(2));
    list.wait(600);
    assert_eq!(list.done(), ["uncheck 2"]);

    hold();
    for by in [10.0, 20.0, 40.0] {
        list.touch((x + by, y), TouchPhase::Moved);
    }
    list.touch((x + 40.0, y), TouchPhase::Ended);
    list.wait(600);
    assert_eq!(list.done(), ["drag"]);

    // On a phone, where nothing drags a message, it is checked right away.
    list.ui.set_compact(true);
    list.wait(500);
    let (x, y) = list.place(2);
    list.touch((x, y), TouchPhase::Started);
    list.wait(700);
    assert_eq!(list.done(), ["check 2"]);
    list.touch((x, y), TouchPhase::Ended);
    list.wait(600);
    assert_eq!(list.done(), [""; 0]);
}

/// While messages are checked, a finger's taps check and uncheck more of them, in
/// a wide window too. A hold checks one right away, as the toolbar is there
/// already, and a drag can go on from it.
#[test]
fn a_finger_checks_more_messages() {
    let list = TouchedList::new();
    let top = first_header(list.ui.window()).unwrap();
    let at = list.place(1);
    list.touch(at, TouchPhase::Started);
    list.wait(700);
    list.touch(at, TouchPhase::Ended);
    list.wait(600);
    assert_eq!(list.done(), ["check 1"]);
    let below = first_header(list.ui.window()).unwrap();
    assert!(below > top);

    let at = list.place(3);
    list.tap(at);
    assert_eq!(list.done(), ["check 3"]);
    list.tap(at);
    list.wait(600);
    assert_eq!(list.done(), ["uncheck 3"]);

    let (x, y) = at;
    list.touch((x, y), TouchPhase::Started);
    list.wait(700);
    assert_eq!(list.done(), ["check 3"]);
    assert_eq!(first_header(list.ui.window()), Some(below));
    for by in [1.0, 10.0, 20.0, 40.0] {
        list.touch((x + by, y), TouchPhase::Moved);
    }
    list.touch((x + 40.0, y), TouchPhase::Ended);
    list.wait(600);
    assert_eq!(list.done(), ["drag"]);

    for id in [3, 1] {
        list.tap(list.place(id));
        assert_eq!(list.done(), [format!("uncheck {id}")]);
    }
    assert_eq!(first_header(list.ui.window()), Some(top));
    list.wait(1000);
    assert_eq!(list.done(), [""; 0]);
}

fn label(id: i32, name: &str) -> MailLabelRow {
    MailLabelRow {
        id,
        name: name.into(),
        color: slint::Color::from_rgb_u8(0x4a, 0x86, 0xe8),
        applied: true,
        ..Default::default()
    }
}

/// The shown element with this accessible label, of `role` if given.
fn labelled(window: &slint::Window, label: &str, role: Option<AccessibleRole>) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && role.is_none_or(|role| item.accessible_role() == role)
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

/// The shown text `text`, which has no role of its own.
fn shown_text(window: &slint::Window, text: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let shows = if let Some(simple) = item.downcast::<SimpleText>() {
            simple.as_pin_ref().text() == text
        } else if let Some(complex) = item.downcast::<ComplexText>() {
            complex.as_pin_ref().text() == text
        } else {
            false
        };
        if shows && item.is_visible() {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The shown element with this accessible id.
fn with_id(window: &slint::Window, id: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Id)
                .as_deref()
                == Some(id)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The shown dot in the list's accent color, as an unread row has.
fn unread_dot(window: &slint::Window) -> Option<ItemRc> {
    let accent = slint::Color::from_rgb_u8(0x5c, 0xa3, 0xff);
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let background = if let Some(rect) = item.downcast::<Rectangle>() {
            Some(rect.as_pin_ref().background())
        } else if let Some(rect) = item.downcast::<BasicBorderRectangle>() {
            Some(rect.as_pin_ref().background())
        } else {
            item.downcast::<BorderRectangle>()
                .map(|rect| rect.as_pin_ref().background())
        };
        let size = item.geometry().size;
        if item.is_visible()
            && background.is_some_and(|background| background.color() == accent)
            && size.width == size.height
            && size.width <= 12.0
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Left edge, top, width and height in the window.
fn bounds(item: &ItemRc) -> (f32, f32, f32, f32) {
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    (origin.x, origin.y, geometry.width(), geometry.height())
}

fn hover(window: &slint::Window, x: f32, y: f32) {
    window.dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(x, y),
    });
}

fn click(window: &slint::Window, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

#[test]
fn verification_code_chip_copies_instead_of_opening_the_message() {
    let DesktopList {
        ui,
        window,
        clipboard,
        opened,
        ..
    } = desktop_list(EmailRow {
        id: 7,
        sender: "GitHub".into(),
        subject: "Please verify your device".into(),
        preview: "Verification code: 482913".into(),
        labels: ModelRc::new(VecModel::from(vec![label(1, "Security"), label(2, "Work")])),
        verification_code: "482913".into(),
        verification_code_spelled: "4 8 2 9 1 3".into(),
        ..Default::default()
    });
    let copy = "Copy verification code 4 8 2 9 1 3";
    let copied = "Copied verification code 4 8 2 9 1 3";
    let chip = labelled(ui.window(), copy, Some(AccessibleRole::Button)).expect("the code chip");
    let (x, y, width, height) = bounds(&chip);

    // The code leads the detail line; one label still fits beside it.
    let security = labelled(ui.window(), "Security", None).expect("the first label");
    assert!(bounds(&security).0 > x + width, "labels follow the code");
    assert!(labelled(ui.window(), "Work", None).is_none());
    assert!(labelled(ui.window(), "+1", None).is_some());

    click(ui.window(), x + width / 2.0, y + height / 2.0);
    settle(&window, Duration::ZERO);
    assert_eq!(*clipboard.borrow(), "482913");
    assert_eq!(
        opened.get(),
        -1,
        "copying the code must not open the message"
    );
    assert!(labelled(ui.window(), copied, Some(AccessibleRole::Button)).is_some());
    assert!(
        labelled(ui.window(), copied, Some(AccessibleRole::Text)).is_some(),
        "screen readers hear about the copy"
    );

    // The confirmation lasts a moment.
    settle(&window, Duration::from_secs(2));
    assert!(labelled(ui.window(), copy, Some(AccessibleRole::Button)).is_some());
    assert!(labelled(ui.window(), copied, None).is_none());

    // The rest of the row still opens the message.
    click(ui.window(), x + width / 2.0, y - 24.0);
    assert_eq!(opened.get(), 7);
}

#[test]
fn labels_past_the_limit_take_no_room() {
    let DesktopList { ui, .. } = desktop_list(EmailRow {
        id: 1,
        sender: "Cloudflare".into(),
        subject: "Your weekly traffic report".into(),
        preview: "Requests were up 18% across flectar.com".into(),
        labels: ModelRc::new(VecModel::from(vec![
            label(1, "Reports"),
            label(2, "Marketing"),
            label(3, "Travel"),
        ])),
        ..Default::default()
    });
    let (marketing_x, _, marketing_width, _) =
        bounds(&labelled(ui.window(), "Marketing", None).expect("the second label"));
    let (more_x, ..) = bounds(&labelled(ui.window(), "+1", None).expect("the label count"));
    assert!(labelled(ui.window(), "Travel", None).is_none());
    // The count follows the second chip's end padding and one gap; a hidden
    // third chip would push it further right.
    let gap = more_x - (marketing_x + marketing_width);
    assert!(gap < 10.0, "hidden labels took {gap}px");
}

#[test]
fn labels_without_room_for_their_names_are_counted() {
    let DesktopList { ui, window, .. } = desktop_list(EmailRow {
        id: 1,
        sender: "Cloudflare".into(),
        subject: "Your weekly traffic report".into(),
        preview: "Requests were up 18% across flectar.com".into(),
        labels: ModelRc::new(VecModel::from(vec![
            label(1, "Reports"),
            label(2, "Marketing"),
            label(3, "Travel"),
        ])),
        ..Default::default()
    });

    // A narrower list keeps one label readable and counts the rest,
    ui.window().set_size(slint::PhysicalSize::new(320, 260));
    settle(&window, Duration::ZERO);
    let reports = labelled(ui.window(), "Reports", None).expect("the first label");
    let width = bounds(&reports).2;
    assert!(width >= 28.0, "the label was cut to {width}px");
    assert!(labelled(ui.window(), "Marketing", None).is_none());
    assert!(labelled(ui.window(), "+2", None).is_some());

    // and a narrower one only counts them.
    ui.window().set_size(slint::PhysicalSize::new(260, 260));
    settle(&window, Duration::ZERO);
    assert!(labelled(ui.window(), "Reports", None).is_none());
    assert!(labelled(ui.window(), "+3", None).is_some());
}

#[test]
fn a_preview_too_narrow_for_a_word_is_left_out() {
    let preview = "Requests were up 18% across flectar.com";
    let row = |labels: Vec<MailLabelRow>| EmailRow {
        id: 1,
        sender: "Cloudflare".into(),
        subject: "Your weekly traffic report".into(),
        preview: preview.into(),
        labels: ModelRc::new(VecModel::from(labels)),
        ..Default::default()
    };
    let DesktopList { ui, window, .. } = desktop_list(row(vec![label(1, "VIP")]));
    assert!(labelled(ui.window(), preview, None).is_some());

    // A second label leaves the preview a sliver, which would show only "…".
    let email = row(vec![label(1, "Quarterly reports"), label(2, "VIP")]);
    ui.set_emails(ModelRc::new(VecModel::from(vec![email.clone()])));
    ui.set_entries(ModelRc::new(VecModel::from(vec![MailListEntry {
        email_index: 0,
        email,
        ..Default::default()
    }])));
    settle(&window, Duration::ZERO);
    assert!(labelled(ui.window(), "VIP", None).is_some());
    assert!(labelled(ui.window(), preview, None).is_none());
}

/// A name that is cut beside a preview.
const LONG_LABEL: &str = "Quarterly reports for the whole board";

/// A row with one label and a preview.
fn labelled_row(name: &str, preview: &str) -> EmailRow {
    EmailRow {
        id: 1,
        sender: "Cloudflare".into(),
        subject: "Your weekly traffic report".into(),
        preview: preview.into(),
        labels: ModelRc::new(VecModel::from(vec![label(1, name)])),
        ..Default::default()
    }
}

/// How much of its name's width the label `name` has.
fn share_shown(window: &slint::Window, name: &str) -> f32 {
    share_of(window, &labelled(window, name, None).expect("the label"))
}

/// How much of the width it asks for `item` has.
fn share_of(window: &slint::Window, item: &ItemRc) -> f32 {
    let whole = item
        .borrow()
        .as_ref()
        .layout_info(
            i_slint_core::layout::Orientation::Horizontal,
            -1.0,
            &WindowInner::from_pub(window).window_adapter(),
            item,
        )
        .preferred;
    bounds(item).2 / whole
}

#[test]
fn a_label_beside_a_preview_shows_as_much_of_its_name_at_every_text_size() {
    let preview = "Requests were up 18% across flectar.com";
    let DesktopList { ui, window, .. } = desktop_list(labelled_row(LONG_LABEL, preview));
    let mut shares = Vec::new();
    // The list is as wide as its text, so that the preview shows.
    for (size, width) in [(12.0, 520), (18.0, 780)] {
        ui.set_text_size(size);
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        assert!(labelled(ui.window(), preview, None).is_some());
        shares.push(share_shown(ui.window(), LONG_LABEL));
    }
    assert!(shares[0] < 0.9, "the name isn't cut: {shares:?}");
    assert!((shares[0] - shares[1]).abs() < 0.05, "{shares:?}");
}

#[test]
fn a_label_takes_the_room_of_a_missing_preview() {
    let DesktopList { ui, window, .. } = desktop_list(labelled_row(LONG_LABEL, "Up 18%"));
    let beside = share_shown(ui.window(), LONG_LABEL);
    show_row(&ui, labelled_row(LONG_LABEL, ""));
    settle(&window, Duration::ZERO);
    let alone = share_shown(ui.window(), LONG_LABEL);
    assert!(alone > beside + 0.05, "{alone} after {beside}");
}

#[test]
fn a_wider_list_never_shows_less_of_a_label() {
    let preview = "Requests were up 18% across flectar.com";
    let names = [
        &["Team reports", "Travel plans"][..],
        &["VIP", LONG_LABEL],
        &[LONG_LABEL],
    ];
    let DesktopList { ui, window, .. } = desktop_list(labelled_row("VIP", preview));
    for names in names {
        let mut email = labelled_row("", preview);
        email.labels = ModelRc::new(VecModel::from(
            (1..)
                .zip(names)
                .map(|(id, name)| label(id, name))
                .collect::<Vec<_>>(),
        ));
        show_row(&ui, email);
        let mut before = vec![0.0; names.len()];
        let mut previews = 0;
        for width in (350..=900).step_by(10) {
            ui.window().set_size(slint::PhysicalSize::new(width, 260));
            settle(&window, Duration::ZERO);
            let shown = labelled(ui.window(), preview, None).is_some();
            // Once the preview is there, it stays.
            assert!(shown || previews == 0, "{names:?}, {width}px");
            previews += usize::from(shown);
            for (name, before) in names.iter().zip(&mut before) {
                let now = share_shown(ui.window(), name);
                assert!(
                    now > *before - 0.005,
                    "{name}: {now} after {before} at {width}px"
                );
                *before = now;
            }
        }
        assert!((10..56).contains(&previews), "{names:?}: {previews}");
        for (name, share) in names.iter().zip(before) {
            assert_eq!(share > 0.99, *name != LONG_LABEL, "{name}: {share}");
        }
    }
}

#[test]
fn the_longer_of_two_names_shortens_first() {
    let DesktopList { ui, window, .. } = desktop_list(labelled_row("VIP", ""));
    ui.set_text_size(18.0);
    for names in [["Reports", "Marketing team"], ["Marketing team", "Reports"]] {
        let mut email = labelled_row("", "Requests were up 18%");
        // As wide as the room for it, which leaves the labels the least.
        email.account = "anna@heidelberg-choir.example".into();
        email.labels = ModelRc::new(VecModel::from(vec![label(1, names[0]), label(2, names[1])]));
        show_row(&ui, email);
        let mut cut = 0;
        let mut least = f32::MAX;
        for width in (350..=560).step_by(10) {
            ui.window().set_size(slint::PhysicalSize::new(width, 260));
            settle(&window, Duration::ZERO);
            let longer = labelled(ui.window(), "Marketing team", None);
            if labelled(ui.window(), "Reports", None).is_none() || longer.is_none() {
                continue;
            }
            let longer = bounds(&longer.unwrap()).2;
            least = least.min(longer);
            let (short, long) = (
                share_shown(ui.window(), "Reports"),
                share_shown(ui.window(), "Marketing team"),
            );
            if long < 0.99 && longer > least + 1.0 {
                cut += 1;
                assert!(short > 0.99, "{names:?}, {width}px: {short} and {long}");
            }
        }
        assert!(cut > 2, "{names:?}: {cut}");
    }
}

/// A desktop list showing a receipt that carries `attachment`.
fn receipt_list(
    attachment: ListAttachment,
    attachment_total: i32,
    labels: Vec<MailLabelRow>,
) -> DesktopList {
    desktop_list(EmailRow {
        id: 9,
        sender: "Stripe".into(),
        subject: "Your August receipt is ready".into(),
        preview: "Payment received for your monthly plan".into(),
        labels: ModelRc::new(VecModel::from(labels)),
        attachment,
        attachment_total,
        ..Default::default()
    })
}

fn receipt(previewable: bool) -> ListAttachment {
    ListAttachment {
        id: "101".into(),
        stem: "Receipt-0818".into(),
        extension: ".pdf".into(),
        kind: "pdf".into(),
        previewable,
    }
}

#[test]
fn file_chip_previews_instead_of_opening_the_message() {
    let DesktopList {
        ui,
        window,
        opened,
        file_commands,
        ..
    } = receipt_list(receipt(true), 2, Vec::new());
    let chip = labelled(
        ui.window(),
        "Preview Receipt-0818.pdf, 1 more file",
        Some(AccessibleRole::Button),
    )
    .expect("the file chip");
    let (x, y, width, height) = bounds(&chip);

    click(ui.window(), x + width / 2.0, y + height / 2.0);
    settle(&window, Duration::ZERO);
    assert_eq!(
        *file_commands.borrow(),
        [("preview-listed".to_owned(), "101".to_owned())]
    );
    assert_eq!(
        opened.get(),
        -1,
        "previewing the file must not open the message"
    );

    // The rest of the row still opens the message.
    click(ui.window(), x + width / 2.0, y - 24.0);
    assert_eq!(opened.get(), 9);
}

#[test]
fn file_chip_downloads_files_without_a_preview() {
    let DesktopList {
        ui,
        window,
        opened,
        file_commands,
        ..
    } = receipt_list(receipt(false), 1, Vec::new());
    let chip = labelled(
        ui.window(),
        "Download Receipt-0818.pdf",
        Some(AccessibleRole::Button),
    )
    .expect("the file chip");
    let (x, y, width, height) = bounds(&chip);

    click(ui.window(), x + width / 2.0, y + height / 2.0);
    settle(&window, Duration::ZERO);
    assert_eq!(
        *file_commands.borrow(),
        [("download-listed".to_owned(), "101".to_owned())]
    );
    assert_eq!(opened.get(), -1);
}

fn two_labels() -> Vec<MailLabelRow> {
    vec![label(1, "Work"), label(2, "Marketing")]
}

#[test]
fn a_label_shows_beside_a_short_file_name() {
    let short = ListAttachment {
        stem: "a".into(),
        ..receipt(true)
    };
    let DesktopList { ui, .. } = receipt_list(short, 1, two_labels());
    let file = labelled(ui.window(), "Preview a.pdf", None).expect("the file chip");
    let work = labelled(ui.window(), "Work", None).expect("the first label");
    let (file_x, _, file_width, _) = bounds(&file);
    assert!(
        bounds(&work).0 > file_x + file_width,
        "labels follow the file"
    );
    assert!(labelled(ui.window(), "Marketing", None).is_none());
    assert!(labelled(ui.window(), "+1", None).is_some());
}

#[test]
fn labels_beside_a_long_file_name_are_only_counted() {
    let long = ListAttachment {
        stem: "Traffic report for every flectar.com zone, week 43".into(),
        ..receipt(true)
    };
    let DesktopList { ui, .. } = receipt_list(long, 1, two_labels());
    // The file keeps its room rather than sharing it with a label cut down
    // to its icon.
    let file = labelled(
        ui.window(),
        "Preview Traffic report for every flectar.com zone, week 43.pdf",
        None,
    )
    .expect("the file chip");
    assert!(labelled(ui.window(), "Work", None).is_none());
    assert!(labelled(ui.window(), "+2", None).is_some());
    let width = bounds(&file).2;
    assert!(width >= 149.0, "the file chip gave up its room: {width}px");
}

#[test]
fn a_file_chip_grows_with_the_text_and_into_the_room_of_a_missing_preview() {
    let file = ListAttachment {
        stem: "Traffic report for every zone".into(),
        ..receipt(true)
    };
    let name = "Preview Traffic report for every zone.pdf";
    let preview = "Payment received for your monthly plan";
    let DesktopList { ui, window, .. } = receipt_list(file.clone(), 1, Vec::new());
    let mut widths = Vec::new();
    for (size, width) in [(12.0, 440), (18.0, 660)] {
        ui.set_text_size(size);
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        assert!(labelled(ui.window(), preview, None).is_some());
        widths.push(bounds(&labelled(ui.window(), name, None).expect("the file chip")).2);
    }
    // The icon and the padding keep their size, the name has room for as
    // many letters.
    let growth = (widths[1] - 27.0) / (widths[0] - 27.0);
    assert!((growth - 1.5).abs() < 0.05, "{widths:?}");

    show_row(
        &ui,
        EmailRow {
            id: 9,
            subject: "Your August receipt is ready".into(),
            attachment: file,
            attachment_total: 1,
            ..Default::default()
        },
    );
    settle(&window, Duration::ZERO);
    let alone = bounds(&labelled(ui.window(), name, None).expect("the file chip")).2;
    assert!(alone > widths[1] + 20.0, "{alone}px after {widths:?}");
}

#[test]
fn labels_leave_room_for_the_note_that_nobody_replied() {
    let mut email = labelled_row("Reports", "");
    email.time = "9:41 AM".into();
    email.reply_due = true;
    email.labels = ModelRc::new(VecModel::from(vec![
        label(1, "Reports"),
        label(2, "Marketing"),
    ]));
    let DesktopList { ui, window, .. } = desktop_list(email.clone());
    // One label beside the note, and the other is counted.
    assert!(share_shown(ui.window(), "Reports") > 0.99);
    assert!(labelled(ui.window(), "Marketing", None).is_none());
    assert!(labelled(ui.window(), "+1", None).is_some());

    // A wide list has room for both.
    ui.window().set_size(slint::PhysicalSize::new(900, 260));
    settle(&window, Duration::ZERO);
    assert!(share_shown(ui.window(), "Reports") > 0.99);
    assert!(share_shown(ui.window(), "Marketing") > 0.99);

    // With a file as well, the count stays inside the line at every width.
    email.attachment = receipt(true);
    email.attachment_total = 1;
    show_row(&ui, email);
    let mut counted = 0;
    let widths = |size: f32| (240..=420).step_by(6).map(move |width| (size, width));
    for (size, width) in widths(12.0).chain(widths(18.0).map(|(size, width)| (size, width * 3 / 2)))
    {
        ui.set_text_size(size);
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        let (time_x, _, time_width, _) =
            bounds(&labelled(ui.window(), "9:41 AM", None).expect("the time"));
        for count in ["+1", "+2"] {
            if let Some(count) = labelled(ui.window(), count, None) {
                let (x, _, count_width, _) = bounds(&count);
                counted += 1;
                assert!(
                    x + count_width <= time_x + time_width + 0.5,
                    "the count is cut in a list {width}px wide, with text of {size}px"
                );
            }
        }
    }
    assert!(counted > 10, "the count showed {counted} times");
}

#[test]
fn the_note_that_nobody_replied_shortens_before_it_hides() {
    let mut email = labelled_row("Reports", "");
    email.time = "9:41 AM".into();
    let DesktopList { ui, window, .. } = desktop_list(email.clone());
    // Large text, where the words are as wide as longer ones in other languages.
    ui.set_text_size(24.0);
    settle(&window, Duration::ZERO);
    let height = bounds(&with_id(ui.window(), "mail-row-1").expect("the row")).3;

    email.reply_due = true;
    show_row(&ui, email);
    let (mut shortened, mut whole) = (0, 0);
    for width in (260..=560).step_by(10) {
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        let Some(note) = shown_text(ui.window(), "No reply") else {
            assert_eq!(shortened + whole, 0, "hidden in a list {width}px wide");
            continue;
        };
        if share_of(ui.window(), &note) > 0.99 {
            whole += 1;
        } else {
            shortened += 1;
        }
        // The account's name has the last 98px of the line.
        let (time_x, _, time_width, _) =
            bounds(&labelled(ui.window(), "9:41 AM", None).expect("the time"));
        let (x, _, note_width, _) = bounds(&note);
        assert!(
            x + note_width <= time_x + time_width - 98.0,
            "the note is cut in a list {width}px wide"
        );
        let row = with_id(ui.window(), "mail-row-1").expect("the row");
        assert!((bounds(&row).3 - height).abs() < 0.5);
    }
    assert!(shortened > 0 && whole > 0, "{shortened} and {whole}");
}

/// The mark of an ignored conversation has a place in the line's sum: what
/// follows it moves over or is counted, and nothing runs out of the line.
#[test]
fn the_mark_of_an_ignored_conversation_shares_the_line() {
    let mut email = labelled_row("Reports", "");
    email.time = "9:41 AM".into();
    email.ignored = true;
    let DesktopList { ui, window, .. } = desktop_list(email.clone());
    let mark = shown_text(ui.window(), "Ignored").expect("the mark");
    let (mark_x, _, mark_width, _) = bounds(&mark);
    let label_x = bounds(&labelled(ui.window(), "Reports", None).expect("the label")).0;
    assert!(share_of(ui.window(), &mark) > 0.99);
    assert!(label_x > mark_x + mark_width);

    // With all that the line can hold, in every width and text size.
    email.reply_due = true;
    email.verification_code = "482913".into();
    email.attachment = receipt(true);
    email.attachment_total = 1;
    email.labels = ModelRc::new(VecModel::from(two_labels()));
    show_row(&ui, email.clone());
    let widths = |size: f32| (240..=900).step_by(20).map(move |width| (size, width));
    let (mut marked, mut counted) = (0, 0);
    for (size, width) in widths(12.0).chain(widths(18.0)).chain(widths(24.0)) {
        ui.set_text_size(size);
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        let (time_x, _, time_width, _) =
            bounds(&labelled(ui.window(), "9:41 AM", None).expect("the time"));
        let line_end = time_x + time_width + 0.5;
        let mut end = 0.0;
        // In the order of the line, each after the one before it.
        for text in ["Ignored", "No reply", "482913"] {
            let Some(item) = shown_text(ui.window(), text) else {
                continue;
            };
            let (x, _, width_shown, _) = bounds(&item);
            if width_shown < 1.0 {
                continue;
            }
            marked += i32::from(text == "Ignored");
            assert!(
                x >= end,
                "{text} overlaps in {width}px with text of {size}px"
            );
            end = x + width_shown;
            assert!(
                end <= line_end,
                "{text} is cut in a list {width}px wide, with text of {size}px"
            );
        }
        for count in ["+1", "+2"] {
            if let Some(count) = labelled(ui.window(), count, None) {
                let (x, _, count_width, _) = bounds(&count);
                counted += 1;
                assert!(x >= end);
                assert!(
                    x + count_width <= line_end,
                    "the count is cut in a list {width}px wide, with text of {size}px"
                );
            }
        }
    }
    assert!(marked > 50, "the mark showed {marked} times");
    assert!(counted > 10, "the count showed {counted} times");
}

#[test]
fn a_label_alone_in_a_wide_list_shows_its_whole_name() {
    let name = LONG_LABEL;
    let DesktopList { ui, window, .. } = desktop_list(labelled_row(name, ""));
    ui.window().set_size(slint::PhysicalSize::new(900, 260));
    settle(&window, Duration::ZERO);
    assert!(share_shown(ui.window(), name) > 0.99);
    let width = bounds(&labelled(ui.window(), name, None).unwrap()).2;
    assert!(width > 180.0, "{width}px");
}

#[test]
fn the_count_of_labels_grows_with_the_text() {
    let mut email = labelled_row("Reports", "");
    email.labels = ModelRc::new(VecModel::from(
        (1..=14)
            .map(|id| label(id, &format!("Label {id}")))
            .collect::<Vec<_>>(),
    ));
    let DesktopList { ui, window, .. } = desktop_list(email);
    let mut widths = Vec::new();
    for (size, width) in [(12.0, 397), (18.0, 596)] {
        ui.set_text_size(size);
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        widths.push(bounds(&labelled(ui.window(), "+12", None).expect("the count")).2);
    }
    assert!(widths[1] > widths[0] * 1.2, "{widths:?}");
}

#[test]
fn a_subject_reaches_to_the_label_beside_it() {
    let DesktopList { ui, window, .. } = desktop_list(labelled_row(LONG_LABEL, ""));
    ui.set_preview_lines(0);
    ui.set_text_size(18.0);
    for width in [350, 400, 600] {
        ui.window().set_size(slint::PhysicalSize::new(width, 260));
        settle(&window, Duration::ZERO);
        let subject = shown_text(ui.window(), "Your weekly traffic report").expect("the subject");
        let (x, _, subject_width, _) = bounds(&subject);
        let label = bounds(&labelled(ui.window(), LONG_LABEL, None).expect("the label")).0;
        // The label's own icon stands in between.
        let gap = label - x - subject_width;
        assert!(
            (0.0..34.0).contains(&gap),
            "{gap}px in a list {width}px wide"
        );
    }
}

#[test]
fn a_label_has_the_same_room_in_a_dense_row() {
    let name = LONG_LABEL;
    let preview = "Requests were up 18%";
    let DesktopList { ui, window, .. } = desktop_list(labelled_row(name, preview));
    let mut widths = Vec::new();
    for dense in [false, true] {
        ui.set_dense_rows(dense);
        ui.window().set_size(slint::PhysicalSize::new(1100, 260));
        settle(&window, Duration::ZERO);
        assert!(labelled(ui.window(), preview, None).is_some());
        widths.push(bounds(&labelled(ui.window(), name, None).expect("the label")).2);
    }
    assert!((widths[0] - widths[1]).abs() < 0.5, "{widths:?}");
}

#[test]
fn selection_checkbox_sits_on_the_avatar_in_every_density() {
    let list = desktop_list(EmailRow {
        id: 1,
        sender: "Sender".into(),
        initials: "QZ".into(),
        subject: "Subject".into(),
        ..Default::default()
    });
    list.ui.set_selection_count(1);
    for (case, dense, compact) in [
        ("comfortable", false, false),
        ("compact", false, true),
        ("dense", true, false),
    ] {
        list.ui.set_dense_rows(dense);
        list.ui.set_compact_rows(compact);
        settle(&list.window, Duration::ZERO);
        let window = list.ui.window();
        let check = labelled(window, "Select Sender", Some(AccessibleRole::Checkbox))
            .expect("the row's selection checkbox");
        // The avatar's initials fill its circle.
        let avatar = labelled(window, "QZ", Some(AccessibleRole::Text)).expect("the row's avatar");
        let (cx, cy, cw, ch) = bounds(&check);
        let (ax, ay, aw, ah) = bounds(&avatar);
        assert!(
            (cx + cw / 2.0 - (ax + aw / 2.0)).abs() < 0.5
                && (cy + ch / 2.0 - (ay + ah / 2.0)).abs() < 0.5
                && cw <= aw + 0.5
                && ch <= ah + 0.5,
            "{case} rows should put the checkbox on the avatar: checkbox {:?}, avatar {:?}",
            (cx, cy, cw, ch),
            (ax, ay, aw, ah)
        );
    }
}

/// The center of the shown button with this label.
fn button_center(window: &slint::Window, label: &str) -> (f32, f32) {
    let button = labelled(window, label, Some(AccessibleRole::Button))
        .unwrap_or_else(|| panic!("the {label} button is shown"));
    let (x, y, width, height) = bounds(&button);
    (x + width / 2.0, y + height / 2.0)
}

#[test]
fn hover_actions_take_the_place_of_the_time() {
    let email = EmailRow {
        id: 7,
        sender: "GitHub".into(),
        subject: "Dependabot resolved 3 alerts".into(),
        time: "8:16 AM".into(),
        unread: true,
        ..Default::default()
    };
    let list = desktop_list(email.clone());
    let window = list.ui.window();
    let actions = ["Star message", "Mark as read", "Archive", "Move to trash"];
    let time = labelled(window, "8:16 AM", Some(AccessibleRole::Text)).expect("the time");
    let (time_x, _, time_width, _) = bounds(&time);
    assert!(
        actions
            .iter()
            .all(|action| labelled(window, action, Some(AccessibleRole::Button)).is_none()),
        "the actions wait for the pointer"
    );

    for (case, dense, compact) in [
        ("comfortable", false, false),
        ("compact", false, true),
        ("dense", true, false),
    ] {
        list.ui.set_dense_rows(dense);
        list.ui.set_compact_rows(compact);
        settle(&list.window, Duration::ZERO);
        let row = with_id(window, "mail-row-7").expect("the row");
        let (_, row_y, _, row_height) = bounds(&row);
        let sender = labelled(window, "GitHub", Some(AccessibleRole::Text)).expect("the sender");
        let (_, sender_y, _, sender_height) = bounds(&sender);
        hover(window, 200.0, row_y + row_height / 2.0);
        settle(&list.window, Duration::ZERO);

        assert!(
            labelled(window, "8:16 AM", Some(AccessibleRole::Text)).is_none(),
            "{case}: the actions take the time's place"
        );
        let mut end = f32::MIN;
        for action in actions {
            let button = labelled(window, action, Some(AccessibleRole::Button))
                .unwrap_or_else(|| panic!("{case}: {action} shows on hover"));
            let (x, y, width, height) = bounds(&button);
            assert!(
                x >= end - 0.5,
                "{case}: {action} follows the action before it"
            );
            assert!(
                y >= row_y - 0.5 && y + height <= row_y + row_height + 0.5,
                "{case}: {action} stays inside its row"
            );
            assert!(
                (y + height / 2.0 - (sender_y + sender_height / 2.0)).abs() < 1.5,
                "{case}: {action} sits on the sender's line"
            );
            end = x + width;
        }
        // The glyph inside the last button, 16 px in 32, ends where the time did.
        assert!(
            (end - 8.0 - (time_x + time_width)).abs() < 0.5,
            "{case}: the actions end at {}, the time at {}",
            end - 8.0,
            time_x + time_width
        );
    }

    for action in actions {
        let (x, y) = button_center(window, action);
        click(window, x, y);
        settle(&list.window, Duration::ZERO);
    }
    assert_eq!(
        *list.row_actions.borrow(),
        [
            (7, "star".to_string()),
            (7, "mark_read".to_string()),
            (7, "archive".to_string()),
            (7, "trash".to_string()),
        ]
    );
    assert_eq!(list.opened.get(), -1, "an action doesn't open the message");

    // A starred message that was read offers the opposite actions, and one
    // in Trash, which a search in the Inbox finds, is deleted for good.
    list.row_actions.borrow_mut().clear();
    show_row(
        &list.ui,
        EmailRow {
            starred: true,
            unread: false,
            limits: MailLimits {
                deletes_for_good: true,
                ..Default::default()
            },
            ..email
        },
    );
    settle(&list.window, Duration::ZERO);
    let row = with_id(window, "mail-row-7").expect("the row");
    let (_, row_y, _, row_height) = bounds(&row);
    hover(window, 201.0, row_y + row_height / 2.0);
    settle(&list.window, Duration::ZERO);
    for action in [
        "Remove star",
        "Mark as unread",
        "Delete permanently\u{2026}",
    ] {
        let (x, y) = button_center(window, action);
        click(window, x, y);
        settle(&list.window, Duration::ZERO);
    }
    assert_eq!(
        *list.row_actions.borrow(),
        [
            (7, "unstar".to_string()),
            (7, "mark_unread".to_string()),
            (7, "delete_permanently".to_string()),
        ]
    );

    // Checked messages act from the toolbar instead.
    list.ui.set_selection_count(1);
    settle(&list.window, Duration::ZERO);
    assert!(labelled(window, "Remove star", Some(AccessibleRole::Button)).is_none());
    list.ui.set_selection_count(0);

    // The time comes back when the pointer leaves.
    hover(window, 200.0, row_y + row_height + 40.0);
    settle(&list.window, Duration::ZERO);
    assert!(labelled(window, "Remove star", Some(AccessibleRole::Button)).is_none());
    assert!(labelled(window, "8:16 AM", Some(AccessibleRole::Text)).is_some());
}

/// Mail of a shared mailbox offers only what its folder allows.
#[test]
fn hover_actions_leave_out_what_the_folder_does_not_allow() {
    let email = |limits| EmailRow {
        id: 7,
        sender: "GitHub".into(),
        subject: "Dependabot resolved 3 alerts".into(),
        time: "8:16 AM".into(),
        unread: true,
        limits,
        ..Default::default()
    };
    let stays = MailLimits {
        no_archive: true,
        no_spam: true,
        no_trash: true,
        no_moving: true,
        ..Default::default()
    };
    let list = desktop_list(email(stays.clone()));
    let window = list.ui.window();
    let button = |label| labelled(window, label, Some(AccessibleRole::Button));
    let time = || labelled(window, "8:16 AM", Some(AccessibleRole::Text));
    let point_at_the_row = |x| {
        let row = with_id(window, "mail-row-7").expect("the row");
        let (_, y, _, height) = bounds(&row);
        hover(window, x, y + height / 2.0);
        settle(&list.window, Duration::ZERO);
    };
    let (time_x, _, time_width, _) = bounds(&time().expect("the time"));

    point_at_the_row(200.0);
    assert!(time().is_none());
    assert!(button("Star message").is_some());
    assert!(button("Archive").is_none() && button("Move to trash").is_none());
    // The last of them still ends where the time did.
    let (x, _, width, _) = bounds(&button("Mark as read").expect("the read button"));
    assert!((x + width - 8.0 - (time_x + time_width)).abs() < 0.5);

    // The time stays where there is nothing to offer.
    let nothing = MailLimits {
        no_marking: true,
        no_starring: true,
        ..stays
    };
    show_row(&list.ui, email(nothing));
    settle(&list.window, Duration::ZERO);
    point_at_the_row(201.0);
    assert!(time().is_some());
    assert!(button("Star message").is_none() && button("Mark as read").is_none());
}

#[test]
fn rows_name_their_account_only_in_a_view_across_accounts() {
    let preview = "Security updates were merged into main";
    let list = desktop_list(EmailRow {
        id: 3,
        sender: "GitHub".into(),
        subject: "Dependabot".into(),
        preview: preview.into(),
        time: "8:16 AM".into(),
        account: "Work".into(),
        ..Default::default()
    });
    list.ui
        .window()
        .set_size(slint::PhysicalSize::new(1000, 260));
    let window = list.ui.window();
    let shown = |text: &str| {
        bounds(
            &labelled(window, text, Some(AccessibleRole::Text))
                .unwrap_or_else(|| panic!("{text} shows")),
        )
    };
    let row_label = || {
        with_id(window, "mail-row-3")
            .and_then(|row| row.accessible_string_property(AccessibleStringProperty::Label))
            .expect("the row's label")
            .to_string()
    };
    for (case, dense, compact) in [
        ("comfortable", false, false),
        ("compact", false, true),
        ("dense", true, false),
    ] {
        list.ui.set_dense_rows(dense);
        list.ui.set_compact_rows(compact);
        // Dense rows give the account a column of its own.
        let account = if dense { "Account: Work" } else { "Work" };
        for spans in [true, false] {
            list.ui.set_spans_accounts(spans);
            settle(&list.window, Duration::ZERO);
            assert_eq!(
                labelled(window, account, Some(AccessibleRole::Text)).is_some(),
                spans,
                "{case} rows name the account only in a view across accounts"
            );
            assert_eq!(
                row_label().contains("Work"),
                spans,
                "{case}: a screen reader hears what the row shows: {}",
                row_label()
            );
            // The preview takes the room the account leaves.
            let (time_x, _, time_width, _) = shown("8:16 AM");
            let (preview_x, _, preview_width, _) = shown(preview);
            let end = preview_x + preview_width;
            let expected = match (dense, spans) {
                (true, true) => time_x - 54.0 - 12.0,
                (true, false) => time_x - 12.0,
                (false, true) => time_x + time_width - 98.0,
                (false, false) => time_x + time_width,
            };
            assert!(
                (end - expected).abs() < 0.5,
                "{case}: the preview ends at {end}, not {expected}"
            );
        }
    }
}

#[test]
fn unread_dot_keeps_its_place_whatever_the_name() {
    let unread = |sender: &str| EmailRow {
        id: 1,
        sender: sender.into(),
        initials: "QZ".into(),
        subject: "Subject".into(),
        time: "8:16 AM".into(),
        unread: true,
        ..Default::default()
    };
    let list = desktop_list(unread("Bo"));
    let window = list.ui.window();
    for (case, dense, compact, avatars) in [
        ("comfortable", false, false, true),
        ("compact", false, true, true),
        ("dense", true, false, true),
        ("comfortable avatar-less", false, false, false),
        ("dense avatar-less", true, false, false),
    ] {
        list.ui.set_dense_rows(dense);
        list.ui.set_compact_rows(compact);
        list.ui.set_show_avatars(avatars);
        let mut lefts = Vec::new();
        for name in ["Bo", "Maximilian Alexander von Hohenberg"] {
            show_row(&list.ui, unread(name));
            settle(&list.window, Duration::ZERO);
            let dot = unread_dot(window)
                .unwrap_or_else(|| panic!("{case} rows mark {name}'s mail as unread"));
            let sender = labelled(window, name, Some(AccessibleRole::Text))
                .unwrap_or_else(|| panic!("{case} rows show {name}"));
            let (x, y, width, height) = bounds(&dot);
            let (sender_x, sender_y, _, sender_height) = bounds(&sender);
            assert!(
                (y + height / 2.0 - (sender_y + sender_height / 2.0)).abs() < 0.5,
                "{case} rows should center the dot on the sender's line: dot {:?}, {name} {:?}",
                (y, height),
                (sender_y, sender_height)
            );
            // The avatar's initials fill its circle.
            let next = if avatars {
                bounds(&labelled(window, "QZ", Some(AccessibleRole::Text)).expect("the avatar")).0
            } else {
                sender_x
            };
            assert!(
                next - (x + width) >= 4.0,
                "{case} rows crowd the dot: it ends at {}px and the next item starts at {next}px",
                x + width
            );
            lefts.push(x);
        }
        assert!(
            (lefts[0] - lefts[1]).abs() < 0.5,
            "{case} rows move the dot with the name: {lefts:?}"
        );
    }

    let row_label = || {
        with_id(window, "mail-row-1")
            .and_then(|row| row.accessible_string_property(AccessibleStringProperty::Label))
            .expect("the row's label")
            .to_string()
    };
    assert!(
        row_label().starts_with("Unread, Maximilian Alexander von Hohenberg, Subject"),
        "a screen reader hears that the mail is unread first: {}",
        row_label()
    );
    show_row(
        &list.ui,
        EmailRow {
            unread: false,
            ..unread("Bo")
        },
    );
    settle(&list.window, Duration::ZERO);
    assert!(unread_dot(window).is_none(), "a read row has no dot");
    assert!(
        row_label().starts_with("Bo, Subject"),
        "a read row isn't called unread: {}",
        row_label()
    );
}

#[test]
fn a_dense_subject_takes_the_room_it_needs() {
    let preview = "Security updates were merged into main";
    let row = |subject: &str| EmailRow {
        id: 1,
        sender: "GitHub".into(),
        subject: subject.into(),
        preview: preview.into(),
        time: "8:16 AM".into(),
        account: "Work".into(),
        ..Default::default()
    };
    let short = "Hello";
    let long = "Quarterly planning notes for the design, engineering and marketing teams, \
        with the agenda and the budget attached";
    let list = desktop_list(row(short));
    list.ui.set_dense_rows(true);
    list.ui
        .window()
        .set_size(slint::PhysicalSize::new(1100, 260));
    settle(&list.window, Duration::ZERO);
    let window = list.ui.window();
    let shown = |text: &str| {
        bounds(
            &labelled(window, text, Some(AccessibleRole::Text))
                .unwrap_or_else(|| panic!("{text} shows")),
        )
    };

    // A short subject keeps its own length, and its preview follows it.
    let (subject_x, _, subject_width, _) = shown(short);
    let (preview_x, ..) = shown(preview);
    assert!(subject_width < 100.0, "{short} takes {subject_width}px");
    assert!(
        (preview_x - (subject_x + subject_width + 12.0)).abs() < 0.5,
        "the preview starts at {preview_x}, {short} ends at {}",
        subject_x + subject_width
    );

    // A long one takes most of the line, past the 260px it once had, and
    // leaves the rest to its preview.
    show_row(&list.ui, row(long));
    settle(&list.window, Duration::ZERO);
    let (subject_x, _, subject_width, _) = shown(long);
    let (account_x, ..) = shown("Account: Work");
    let room = account_x - subject_x - 2.0;
    assert!(
        subject_width > 260.0 && (subject_width - room * 0.6).abs() < 0.5,
        "the subject takes {subject_width}px of {room}px"
    );
    let (preview_x, ..) = shown(preview);
    assert!(
        (preview_x - (subject_x + subject_width + 12.0)).abs() < 0.5,
        "the preview starts at {preview_x}, the subject ends at {}",
        subject_x + subject_width
    );
}

/// A wide list with columns, each 120px wide, and what they ask for.
fn table() -> (DesktopList, Rc<RefCell<Vec<String>>>) {
    let list = desktop_list(EmailRow {
        id: 7,
        account: "Work".into(),
        sender: "Ada Moss".into(),
        subject: "Plans".into(),
        time: "10:24".into(),
        size: "3 KB".into(),
        mailbox: "Projects".into(),
        unread: true,
        starred: true,
        message_count: 3,
        ignored: true,
        ..Default::default()
    });
    let keys = ["starred", "sender", "subject", "date", "size", "folder"];
    let columns = keys.iter().enumerate().map(|(index, key)| ListColumn {
        key: (*key).into(),
        width: 120.0,
        trailing: index > 2,
    });
    let asked = Rc::new(RefCell::new(Vec::new()));
    let ui = list.ui.global::<ListColumnsUi>();
    ui.set_columns(ModelRc::new(columns.collect::<VecModel<_>>()));
    ui.set_tables(true);
    let log = asked.clone();
    ui.on_show_table(move |shown| log.borrow_mut().push(format!("table {shown}")));
    let log = asked.clone();
    ui.on_show_everywhere(move || log.borrow_mut().push("everywhere".into()));
    let log = asked.clone();
    ui.on_toggle(move |key| log.borrow_mut().push(format!("toggle {key}")));
    let log = asked.clone();
    ui.on_move(move |key, by| log.borrow_mut().push(format!("move {key} {by}")));
    let log = asked.clone();
    ui.on_resize(move |key, width| {
        log.borrow_mut()
            .push(format!("resize {key} {}", width.round()));
    });
    let log = asked.clone();
    ui.on_resized(move || log.borrow_mut().push("resized".into()));
    let log = asked.clone();
    ui.on_make_room(move |width| log.borrow_mut().push(format!("room {width}")));
    list.ui
        .window()
        .set_size(slint::PhysicalSize::new(900, 640));
    settle(&list.window, Duration::ZERO);
    (list, asked)
}

fn head(window: &slint::Window, column: &str) -> Option<ItemRc> {
    let label = format!("{column} column");
    labelled(window, &label, Some(AccessibleRole::Button))
}

fn row_label(window: &slint::Window) -> String {
    let row = with_id(window, "mail-row-7").expect("the row");
    row.accessible_string_property(AccessibleStringProperty::Label)
        .expect("the row says what it shows")
        .into()
}

/// The entry of an open menu that begins with `title`.
fn menu_entry(window: &slint::Window, title: &str) -> Option<ItemRc> {
    let popups = WindowInner::from_pub(window).active_popups();
    popups.iter().find_map(|popup| {
        let root = ItemRc::new_root(popup.component.clone());
        root.visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.is_visible() && label.is_some_and(|label| label.starts_with(title)) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    })
}

fn choose(list: &DesktopList, title: &str) {
    let entry = menu_entry(list.ui.window(), title);
    let entry = entry.unwrap_or_else(|| panic!("{title} is offered"));
    // A menu is a popup, with a place of its own in the window.
    let middle = entry.map_to_native_window(entry.geometry().center());
    click(list.ui.window(), middle.x, middle.y);
    settle(&list.window, Duration::ZERO);
}

/// Presses a key, with `modifier` held.
fn press(list: &DesktopList, modifier: Option<slint::platform::Key>, text: slint::platform::Key) {
    let window = list.ui.window();
    let held = modifier.map(slint::SharedString::from);
    if let Some(text) = held.clone() {
        window.dispatch_event(WindowEvent::KeyPressed { text });
    }
    window.dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: text.into() });
    if let Some(text) = held {
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
    settle(&list.window, Duration::ZERO);
}

fn drag(list: &DesktopList, x: f32, y: f32, by: f32) {
    let window = list.ui.window();
    let button = PointerEventButton::Left;
    let position = slint::LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    let position = slint::LogicalPosition::new(x + by, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    settle(&list.window, Duration::ZERO);
}

#[test]
fn a_wide_list_shows_its_columns_and_names_them_to_a_screen_reader() {
    let (list, _) = table();
    let window = list.ui.window();
    assert_eq!(
        row_label(window),
        "Unread, Starred, Sender: Ada Moss, Subject: Plans, Date: 10:24, \
         Size: 3 KB, Folder: Projects, Work, 3 messages, Ignored"
    );
    for (column, value) in [
        ("Sender", "Ada Moss"),
        ("Subject", "Plans"),
        ("Date", "10:24"),
        ("Size", "3 KB"),
        ("Folder", "Projects"),
    ] {
        let (head_x, _, head_width, _) = bounds(&head(window, column).expect("the column's head"));
        let shown = shown_text(window, value).unwrap_or_else(|| panic!("{value} shows"));
        let (x, _, width, _) = bounds(&shown);
        // Numbers and their head end at the same place, which the cell does.
        assert!(
            (x - head_x).abs() < 0.5 && width <= head_width + 0.5,
            "{value} is {width}px from {x}, under a head {head_width}px from {head_x}"
        );
    }

    // Too narrow for columns, the list is what it is without them.
    list.ui
        .window()
        .set_size(slint::PhysicalSize::new(500, 640));
    settle(&list.window, Duration::ZERO);
    assert!(head(window, "Sender").is_none());
    assert_eq!(
        row_label(window),
        "Unread, Ada Moss, Plans, Work, 3 messages, Ignored"
    );
}

#[test]
fn a_rows_actions_work_in_a_table() {
    let (list, _) = table();
    let window = list.ui.window();
    let row = with_id(window, "mail-row-7").expect("the row");
    let (x, y, width, height) = bounds(&row);
    hover(window, x + width / 2.0, y + height / 2.0);
    settle(&list.window, Duration::ZERO);
    let (button_x, button_y) = button_center(window, "Archive");
    assert!((button_y - (y + height / 2.0)).abs() < 1.0);
    click(window, button_x, button_y);
    settle(&list.window, Duration::ZERO);
    assert_eq!(
        *list.row_actions.borrow(),
        [(7, "archive".to_string())],
        "the button acts on its row"
    );
    assert_eq!(list.opened.get(), -1);
    // The number beside the subject opens the conversation in the list.
    let toggled = Rc::new(Cell::new(-1));
    let target = toggled.clone();
    list.ui.on_toggled(move |id| target.set(id));
    let (number_x, number_y) = button_center(window, "Expand conversation");
    click(window, number_x, number_y);
    assert_eq!((toggled.get(), list.opened.get()), (7, -1));
    let sender = bounds(&shown_text(window, "Ada Moss").expect("the sender"));
    click(window, sender.0 + 4.0, sender.1 + sender.3 / 2.0);
    assert_eq!(list.opened.get(), 7, "a click on a cell opens the message");
}

#[test]
fn columns_move_resize_and_hide_from_their_heads() {
    use slint::platform::Key;
    let (list, asked) = table();
    let window = list.ui.window();
    let took = || std::mem::take(&mut *asked.borrow_mut());
    let (x, y, width, height) = bounds(&head(window, "Sender").expect("the sender's head"));
    let middle = y + height / 2.0;
    click(window, x + 20.0, middle);
    settle(&list.window, Duration::ZERO);
    assert_eq!(took(), [""; 0], "a click changes nothing by itself");

    // The arrow keys go from the head that was clicked.
    press(&list, Some(Key::Control), Key::RightArrow);
    assert_eq!(took(), ["move sender 1"]);
    press(&list, None, Key::RightArrow);
    press(&list, Some(Key::Shift), Key::RightArrow);
    assert_eq!(took(), ["resize date 136", "resized"]);
    press(&list, Some(Key::Shift), Key::F10);
    choose(&list, "Hide column");
    assert_eq!(took(), ["toggle date"]);

    press(&list, None, Key::LeftArrow);
    press(&list, None, Key::Return);
    let hide = menu_entry(window, "Hide column").expect("the subject's menu");
    let enabled = hide.accessible_string_property(AccessibleStringProperty::Enabled);
    assert_eq!(enabled.as_deref(), Some("false"), "the subject stays");
    press(&list, None, Key::Escape);

    // A column's line is on the side of the subject.
    drag(&list, x + width + 4.0, middle, 30.0);
    assert_eq!(took(), ["resize sender 150", "resized"]);
    let (x, ..) = bounds(&head(window, "Date").expect("the date's head"));
    drag(&list, x - 4.0, middle, -20.0);
    assert_eq!(took(), ["resize date 140", "resized"]);
}

/// Also where the columns need more than there is, and show with less than
/// they are saved with.
#[test]
fn a_column_gets_wider_and_narrower_as_its_commands_say() {
    use slint::platform::Key;
    let (list, asked) = table();
    let window = list.ui.window();
    let date = || bounds(&head(window, "Date").expect("the date's head"));
    // Gives the table the width that was asked for, and says what shows.
    let resized = || {
        let asked = std::mem::take(&mut *asked.borrow_mut());
        let width = asked[0].strip_prefix("resize date ").expect("a resize");
        let columns = list.ui.global::<ListColumnsUi>().get_columns();
        let mut column = columns.row_data(3).expect("the date's column");
        column.width = width.parse().expect("a width");
        columns.set_row_data(3, column);
        settle(&list.window, Duration::ZERO);
        date().2
    };
    let command = |title| {
        press(&list, Some(Key::Shift), Key::F10);
        choose(&list, title);
        resized()
    };
    for (size, squeezed) in [(900, false), (600, true)] {
        window.set_size(slint::PhysicalSize::new(size, 640));
        settle(&list.window, Duration::ZERO);
        let (x, y, first, height) = date();
        assert_eq!(first < 110.0, squeezed, "{first}");
        click(window, x + first / 2.0, y + height / 2.0);
        settle(&list.window, Duration::ZERO);

        let wider = command("Wider");
        assert!(wider > first + 1.0, "{size}: {first} to {wider}");
        let narrower = command("Narrower");
        assert!(narrower < wider - 1.0, "{size}: {wider} to {narrower}");
        press(&list, Some(Key::Shift), Key::RightArrow);
        let wider = resized();
        assert!(wider > narrower + 1.0, "{size}: {narrower} to {wider}");
        press(&list, Some(Key::Shift), Key::LeftArrow);
        let narrower = resized();
        assert!(narrower < wider - 1.0, "{size}: {wider} to {narrower}");

        // The date's line is before it, so it gets wider to the left.
        drag(&list, date().0 - 4.0, y + height / 2.0, -10.0);
        let dragged = resized();
        assert!(dragged > narrower + 1.0, "{size}: {narrower} to {dragged}");
        drag(&list, date().0 - 4.0, y + height / 2.0, 10.0);
        let back = resized();
        assert!(back < dragged - 1.0, "{size}: {dragged} to {back}");
    }
}

#[test]
fn a_date_shows_whole_where_the_columns_give_way() {
    use slint::platform::Key;
    let (list, asked) = table();
    let window = list.ui.window();
    window.set_size(slint::PhysicalSize::new(600, 640));
    settle(&list.window, Duration::ZERO);
    let width = |column| bounds(&head(window, column).expect("the column's head")).2;
    let (squeezed, size) = (width("Date"), width("Size"));
    let ui = list.ui.global::<ListColumnsUi>();
    ui.set_longest_dates("Sep 12\n20. Sept. 2025".into());
    settle(&list.window, Duration::ZERO);
    let whole = width("Date");
    assert!(whole > squeezed + 5.0, "it was {squeezed}, now {whole}");
    assert!(width("Size") < size - 0.5, "the others give way more");
    ui.set_longest_dates("Sep 12".into());
    settle(&list.window, Duration::ZERO);
    assert!(
        (width("Date") - squeezed).abs() < 0.5,
        "it asks for no more"
    );
    ui.set_longest_dates("Sep 12\n20. Sept. 2025".into());
    settle(&list.window, Duration::ZERO);

    // Made narrower than its dates, it is so from the first step.
    let (x, y, _, height) = bounds(&head(window, "Date").expect("the date's head"));
    let narrowed = || {
        let asked = std::mem::take(&mut *asked.borrow_mut());
        let to = asked[0].strip_prefix("resize date ").expect("a resize");
        to.parse::<f32>().expect("a width")
    };
    drag(&list, x - 4.0, y + height / 2.0, 10.0);
    assert!(
        (narrowed() - (whole - 10.0)).abs() < 1.0,
        "dragged from {whole}"
    );
    click(window, x + 20.0, y + height / 2.0);
    settle(&list.window, Duration::ZERO);
    press(&list, Some(Key::Shift), Key::LeftArrow);
    let asked = narrowed();
    assert!((asked - (whole - 16.0)).abs() < 1.0, "a step from {whole}");
    let columns = ui.get_columns();
    let mut column = columns.row_data(3).expect("the date's column");
    column.width = asked;
    columns.set_row_data(3, column);
    settle(&list.window, Duration::ZERO);
    assert!(width("Date") < whole - 1.0, "who asks for less gets it");
}

#[test]
fn a_label_without_room_in_its_column_is_counted() {
    let list = desktop_list(EmailRow {
        id: 7,
        subject: "Plans".into(),
        labels: ModelRc::new(VecModel::from(vec![
            label(1, "Travel"),
            label(2, "Receipts"),
        ])),
        ..Default::default()
    });
    let window = list.ui.window();
    window.set_size(slint::PhysicalSize::new(900, 640));
    let ui = list.ui.global::<ListColumnsUi>();
    let shown = |width| {
        let columns = [("subject", 0.0), ("labels", width)].map(|(key, width)| ListColumn {
            key: key.into(),
            width,
            trailing: key == "labels",
        });
        ui.set_columns(ModelRc::new(VecModel::from(columns.to_vec())));
        settle(&list.window, Duration::ZERO);
        ["Travel", "Receipts", "+1", "+2"].map(|text| shown_text(window, text).is_some())
    };
    assert_eq!(shown(300.0), [true, true, false, false]);
    assert_eq!(shown(100.0), [true, false, true, false]);
    assert_eq!(shown(32.0), [false, false, false, true]);
}

#[test]
fn the_filter_menu_offers_columns_where_they_fit() {
    let (list, asked) = table();
    let window = list.ui.window();
    let took = || std::mem::take(&mut *asked.borrow_mut());
    let open = || {
        let (x, y) = button_center(window, "Filter and sort mail");
        click(window, x, y);
        settle(&list.window, Duration::ZERO);
    };
    let says = |title: &str, property| {
        menu_entry(window, title)
            .unwrap_or_else(|| panic!("{title} is offered"))
            .accessible_string_property(property)
            .map(String::from)
    };
    open();
    assert_eq!(
        says("Show as table", AccessibleStringProperty::Checked).as_deref(),
        Some("true")
    );
    choose(&list, "Columns");
    for (column, shown) in [("Size", "true"), ("Labels", "false")] {
        assert_eq!(
            says(column, AccessibleStringProperty::Checked).as_deref(),
            Some(shown),
            "{column}"
        );
    }
    choose(&list, "Labels");
    assert_eq!(took(), ["toggle labels"]);
    open();
    choose(&list, "Show every folder like this");
    open();
    choose(&list, "Show as table");
    assert_eq!(took(), ["everywhere", "table false"]);

    window.set_size(slint::PhysicalSize::new(500, 640));
    settle(&list.window, Duration::ZERO);
    open();
    assert_eq!(
        says("Show as table", AccessibleStringProperty::Enabled).as_deref(),
        Some("false")
    );
    assert!(menu_entry(window, "Columns").is_none(), "no table shows");
    press(&list, None, slint::platform::Key::Escape);

    // In a window with room for it, the list takes what a table needs.
    for (widest, room) in [(600.0, "room 600"), (1200.0, "room 720")] {
        list.ui.set_widest(widest);
        settle(&list.window, Duration::ZERO);
        open();
        assert_eq!(
            says("Show as table", AccessibleStringProperty::Checked).as_deref(),
            Some("false")
        );
        choose(&list, "Show as table");
        assert_eq!(took(), [room], "the list has its columns already");
    }
    let ui = list.ui.global::<ListColumnsUi>();
    ui.set_columns(ModelRc::default());
    ui.set_tables(false);
    settle(&list.window, Duration::ZERO);
    open();
    assert!(menu_entry(window, "Show every folder like this").is_none());
    choose(&list, "Show as table");
    assert_eq!(took(), ["table true", "room 720"]);
}

/// Moves a pressed pointer to `x` in steps, as a hand does.
fn drag_head(list: &DesktopList, from: f32, y: f32, to: f32) {
    let window = list.ui.window();
    let button = PointerEventButton::Left;
    let position = slint::LogicalPosition::new(from, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    for step in 1_u8..=4 {
        let x = from + (to - from) * f32::from(step) / 4.0;
        let position = slint::LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        settle(&list.window, Duration::ZERO);
    }
}

fn release(list: &DesktopList, x: f32, y: f32) {
    let position = slint::LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    list.ui
        .window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    settle(&list.window, Duration::ZERO);
}

#[test]
fn a_column_moves_where_its_head_is_dragged() {
    let (list, asked) = table();
    let window = list.ui.window();
    let took = || std::mem::take(&mut *asked.borrow_mut());
    let middle = |column| {
        let (x, y, width, height) = bounds(&head(window, column).expect("the column's head"));
        (x + width / 2.0, y + height / 2.0)
    };
    let (sender, y) = middle("Sender");
    let (date, _) = middle("Date");
    let (size, _) = middle("Size");

    drag_head(&list, sender, y, date);
    assert_eq!(took(), [""; 0], "nothing moves before the release");
    release(&list, date, y);
    assert_eq!(took(), ["move sender 2"]);
    // Past the last head it goes to the end, and past the first to the start.
    drag_head(&list, size, y, 890.0);
    release(&list, 890.0, y);
    assert_eq!(took(), ["move size 1"]);
    drag_head(&list, date, y, 2.0);
    release(&list, 2.0, y);
    assert_eq!(took(), ["move date -3"]);

    // A hand that shakes, a drag back to the start and Escape move nothing.
    drag_head(&list, sender, y, sender + 4.0);
    release(&list, sender + 4.0, y);
    drag_head(&list, sender, y, date);
    let position = slint::LogicalPosition::new(sender, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    settle(&list.window, Duration::ZERO);
    release(&list, sender, y);
    drag_head(&list, sender, y, date);
    press(&list, None, slint::platform::Key::Escape);
    let position = slint::LogicalPosition::new(size, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    settle(&list.window, Duration::ZERO);
    release(&list, size, y);
    assert_eq!(took(), [""; 0]);
}

#[test]
fn a_heads_menu_offers_the_other_columns() {
    let (list, asked) = table();
    let window = list.ui.window();
    let (x, y, width, height) = bounds(&head(window, "Date").expect("the date's head"));
    click(window, x + width / 2.0, y + height / 2.0);
    press(&list, None, slint::platform::Key::Return);
    choose(&list, "Columns");
    choose(&list, "Labels");
    assert_eq!(*asked.borrow(), ["toggle labels"]);
}

#[test]
fn a_click_on_a_star_changes_the_star_alone() {
    let (list, _) = table();
    let window = list.ui.window();
    let (x, ..) = bounds(&head(window, "Star").expect("the stars' head"));
    let (_, y, _, height) = bounds(&with_id(window, "mail-row-7").expect("the row"));
    click(window, x + 8.0, y + height / 2.0);
    settle(&list.window, Duration::ZERO);
    assert_eq!(*list.row_actions.borrow(), [(7, "unstar".to_string())]);
    assert_eq!(list.opened.get(), -1);
}

/// A row of the user's own mail names the people it is to, so it doesn't say
/// that they sent it.
#[test]
fn sent_mail_is_not_from_its_recipients() {
    let (list, _) = table();
    let window = list.ui.window();
    let entries = list.ui.get_entries();
    let mut entry = entries.row_data(0).expect("the row");
    entry.email.to_others = true;
    entries.set_row_data(0, entry);
    settle(&list.window, Duration::ZERO);
    assert!(shown_text(window, "To: Ada Moss").is_some());
    let said = row_label(window);
    assert!(said.contains("Recipient: Ada Moss, Subject"), "{said}");

    // Every row of Sent does, which the head says once.
    list.ui.global::<ListColumnsUi>().set_own_mail(true);
    settle(&list.window, Duration::ZERO);
    assert!(head(window, "Sender").is_none());
    let (x, y, width, height) = bounds(&head(window, "Recipient").expect("the head"));
    assert!(shown_text(window, "Ada Moss").is_some());
    click(window, x + width / 2.0, y + height / 2.0);
    press(&list, None, slint::platform::Key::Return);
    choose(&list, "Columns");
    assert!(menu_entry(window, "Size").is_some());
    assert!(menu_entry(window, "Sender").is_none());
}

/// A row of a conversation of `count` messages, which came at ten.
fn conversation(count: i32) -> EmailRow {
    EmailRow {
        id: 7,
        sender: "Ana".into(),
        subject: "Minutes".into(),
        time: "10:00".into(),
        message_count: count,
        ..Default::default()
    }
}

/// The number of messages stands before the time, which keeps its place. A
/// click on it opens the conversation in the list and not in the reader.
#[test]
fn the_number_of_messages_opens_the_conversation_in_the_list() {
    let list = desktop_list(conversation(1));
    let window = list.ui.window();
    let toggled = Rc::new(RefCell::new(Vec::new()));
    let log = toggled.clone();
    list.ui.on_toggled(move |id| log.borrow_mut().push(id));
    let button = |label: &str| labelled(window, label, Some(AccessibleRole::Button));
    assert!(button("Expand conversation").is_none());
    let time = |case: &str| {
        let time = shown_text(window, "10:00").unwrap_or_else(|| panic!("no time, {case}"));
        let (x, _, width, _) = bounds(&time);
        x + width
    };
    let alone = time("one message");

    for count in [2, 48, 120] {
        show_row(&list.ui, conversation(count));
        settle(&list.window, Duration::ZERO);
        assert_eq!(time("more messages"), alone, "{count} messages");
        let (x, y, width, height) = bounds(&button("Expand conversation").unwrap());
        assert!(x + width <= alone, "{count} messages");
        list.opened.set(-1);
        click(window, x + width / 2.0, y + height / 2.0);
        assert_eq!(toggled.take(), [7], "{count} messages");
        assert_eq!(list.opened.get(), -1, "{count} messages");
        hover(window, 0.0, 0.0);
    }

    // The unsent messages that Drafts counts have no list to open.
    let mut drafts = conversation(3);
    drafts.counts_unsent = true;
    show_row(&list.ui, drafts);
    settle(&list.window, Duration::ZERO);
    assert!(shown_text(window, "3").is_some());
    assert!(button("Expand conversation").is_none());
}

/// A finger finds the small number, and opens the message beside it.
#[test]
fn a_finger_finds_the_number_of_messages() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Desktop(window.clone(), Rc::default()))).unwrap();
    let ui = PhoneListHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(397, 480));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let log = calls.clone();
    ui.on_toggled(move |id| log.borrow_mut().push(("toggled", id)));
    let log = calls.clone();
    ui.on_selected(move |id| log.borrow_mut().push(("opened", id)));
    ui.set_entries(ModelRc::new(VecModel::from(vec![MailListEntry {
        email: conversation(3),
        ..Default::default()
    }])));
    ui.show().unwrap();
    settle(&window, Duration::ZERO);
    let number = labelled(
        ui.window(),
        "Expand conversation",
        Some(AccessibleRole::Button),
    );
    let (x, y, width, height) = bounds(&number.unwrap());
    assert!(width < 44.0 && height < 44.0);
    let (row_x, row_y, _, row_height) = bounds(&with_id(ui.window(), "mail-row-7").unwrap());
    let middle = (x + width / 2.0, y + height / 2.0);
    for (by_x, by_y) in [(0.0, 0.0), (-20.0, 0.0), (20.0, 0.0), (0.0, 20.0)] {
        click(ui.window(), middle.0 + by_x, middle.1 + by_y);
        assert_eq!(calls.take(), [("toggled", 7)], "{by_x}, {by_y}");
    }
    click(ui.window(), row_x + 120.0, row_y + row_height - 8.0);
    assert_eq!(calls.take(), [("opened", 7)]);
}
