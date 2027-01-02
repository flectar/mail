//! The mail sidebar keeps its rows in place (#2201).
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MailboxRow, SidebarRow, SidebarRowKind } from "../ui/models.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    import { SidebarRow } from "../ui/models.slint";
    import { MailView } from "../ui/views/mail-view.slint";

    export component SidebarHarness inherits Window {
        in property <[SidebarRow]> rows;
        in property <bool> compact;
        in property <bool> shown: true;
        // As the app keeps it while another section is open.
        in-out property <length> place;
        if root.shown: MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            compact: root.compact;
            folders-open: true;
            sidebar_rows: root.rows;
            selected_scope: "Unified Inbox";
            sidebar-scroll-y <=> root.place;
        }
    }
}

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

/// A made-up sidebar: accounts with folders, one row of another height.
fn rows(accounts: i32, folders: i32) -> Vec<SidebarRow> {
    let row = |kind, key: String| SidebarRow {
        key: key.into(),
        kind,
        open: true,
        show_row: true,
        ..Default::default()
    };
    let mut rows = vec![
        row(SidebarRowKind::UnifiedHeading, "unified".into()),
        row(SidebarRowKind::UnifiedInbox, "unified:Inbox".into()),
        row(SidebarRowKind::AccountsHeading, "accounts".into()),
    ];
    for account in 1..=accounts {
        rows.push(SidebarRow {
            mailbox: MailboxRow {
                account_id: account,
                label: format!("Account {account}").into(),
                detail: "someone@example.com".into(),
                is_account: true,
                ..Default::default()
            },
            ..row(SidebarRowKind::Account, format!("account:{account}"))
        });
        for folder in 1..=folders {
            rows.push(SidebarRow {
                mailbox: MailboxRow {
                    account_id: account,
                    folder_id: account * 1000 + folder,
                    label: format!("Folder {folder}").into(),
                    scope: format!("Folder:{account}:{folder}").into(),
                    is_selectable: true,
                    can_delete: true,
                    ..Default::default()
                },
                ..row(
                    SidebarRowKind::Folder,
                    format!("mailbox:{account}:{folder}"),
                )
            });
        }
        rows.push(row(
            SidebarRowKind::NewFolder,
            format!("new-folder:{account}"),
        ));
    }
    rows
}

struct App {
    now: Rc<Cell<Duration>>,
    ui: SidebarHarness,
    rows: Rc<VecModel<SidebarRow>>,
}

impl App {
    fn new() -> Self {
        let software = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let now = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: software.clone(),
            now: Rc::clone(&now),
        }))
        .unwrap();
        let ui = SidebarHarness::new().unwrap();
        let rows = Rc::new(VecModel::default());
        ui.set_rows(ModelRc::from(Rc::clone(&rows)));
        ui.show().unwrap();
        Self { now, ui, rows }
    }

    fn resize(&self, width: u32, height: u32) {
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
    }

    /// Lays out as often as frames are drawn, without the drawing.
    fn frames(&self, count: u32) {
        let component = WindowInner::from_pub(self.ui.window()).component();
        for _ in 0..count {
            self.now.set(self.now.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
            for _ in 0..10 {
                let laid_out = i_slint_core::item_tree::ensure_item_tree_instantiated(&component);
                if !i_slint_core::properties::ChangeTracker::run_change_handlers_once() && !laid_out
                {
                    break;
                }
            }
        }
    }

    fn wheel(&self, delta_y: f32) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(120.0, 400.0),
                delta_x: 0.0,
                delta_y,
            });
    }
}

/// Rows differ in height, and the place of the first one is worked out from
/// their mean when a turn of the wheel brings the list back to its top.
#[test]
fn no_room_is_left_above_the_first_row() {
    let app = App::new();
    let mut wrong = vec![];
    for compact in [false, true] {
        for folders in 6..32 {
            for shorter in [false, true] {
                app.ui.set_shown(false);
                app.frames(1);
                app.ui.set_place(0.0);
                app.ui.set_compact(compact);
                app.resize(if compact { 420 } else { 1200 }, 760);
                app.rows.set_vec(rows(1, folders));
                app.ui.set_shown(true);
                app.frames(30);
                for _ in 0..4 {
                    app.wheel(-400.0);
                    app.frames(20);
                }
                let end = app.ui.get_place();
                app.wheel(20.0 - end);
                app.frames(3);
                if shorter {
                    app.rows.remove(app.rows.row_count() - 2);
                }
                app.frames(60);
                let place = app.ui.get_place();
                if place > 0.0 {
                    wrong.push(format!(
                        "compact {compact}, {folders} folders, shorter {shorter}, from {end}: {place}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
}

/// Another section closes the mail view, which opens close to where it was. A
/// few pixels are left at each return, as the place is worked out from the mean
/// height of the rows that show.
#[test]
fn the_list_comes_back_where_it_was() {
    let app = App::new();
    app.resize(1200, 760);
    let mut wrong = vec![];
    for (accounts, folders) in [(1, 30), (2, 20), (3, 8)] {
        for down in [100.0, 200.0, 300.0, 450.0] {
            app.ui.set_shown(false);
            app.frames(1);
            app.ui.set_place(0.0);
            app.rows.set_vec(rows(accounts, folders));
            app.ui.set_shown(true);
            app.frames(30);
            app.wheel(-down);
            app.frames(30);
            let mut places = vec![app.ui.get_place()];
            assert!(places[0] < -50.0, "the list scrolls, {places:?}");
            for _ in 0..8 {
                app.ui.set_shown(false);
                app.frames(3);
                app.ui.set_shown(true);
                app.frames(30);
                places.push(app.ui.get_place());
            }
            if places.iter().any(|place| (place - places[0]).abs() > 30.0) {
                wrong.push(format!(
                    "{accounts} accounts, {folders} folders: {places:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
