//! A click on a free part of a phone's drawer leaves the drawer open. One beside
//! it closes it, and the wheel and a finger still move the list in it.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MotionSettings } from "../ui/design-system.slint";
    import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
    import { AccountRow, MailboxRow, SidebarRow, SidebarRowKind } from "../ui/models.slint";
    import { FilesUi, FilesView } from "../ui/views/files-view.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { AccountRow, FilesUi, MailboxRow, SidebarRow, SidebarRowKind }

    export component Drawers inherits Window {
        in property <string> page;
        in property <[AccountRow]> accounts;
        in property <[SidebarRow]> rows;
        in-out property <bool> drawer-open;
        init => { MotionSettings.enabled = false; }

        if root.page == "settings" : SettingsDialog {
            compact: true;
            compact-nav-open <=> root.drawer-open;
        }
        if root.page == "files" : FilesView {
            width: 390px;
            height: parent.height;
            available-width: 390px;
            compact: true;
            account-model: root.accounts;
        }
        if root.page == "mail" : MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            compact: true;
            sidebar_rows: root.rows;
            folders-open <=> root.drawer-open;
        }
    }
}

const WIDTH: f32 = 390.0;
const HEIGHT: f32 = 1000.0;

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

struct Phone {
    page: &'static str,
    ui: Drawers,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Phone {
    fn new(page: &'static str) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = Drawers::new().unwrap();
        ui.set_page(page.into());
        ui.window().set_size(LogicalSize::new(WIDTH, HEIGHT));
        ui.show().unwrap();
        let phone = Self {
            page,
            ui,
            window,
            clock,
        };
        phone.draw();
        phone
    }

    fn draw(&self) {
        for _ in 0..2 {
            self.clock.set(self.clock.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            self.window.draw_if_needed(|renderer| {
                let mut pixels = vec![Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
                renderer.render(&mut pixels, WIDTH as usize);
            });
        }
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.draw();
    }

    fn finger(&self, x: f32, y: f32, phase: TouchPhase) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
        self.draw();
    }

    fn open(&self) {
        self.ui.set_drawer_open(true);
        self.ui.global::<FilesUi>().set_navigation_open(true);
        self.draw();
    }

    fn is_open(&self) -> bool {
        match self.page {
            "files" => self.ui.global::<FilesUi>().get_navigation_open(),
            _ => self.ui.get_drawer_open(),
        }
    }

    /// Clicks and taps on free parts of the open drawer, then clicks beside it.
    #[track_caller]
    fn try_free_parts(&self, free: [(f32, f32); 2]) {
        self.open();
        for (x, y) in free {
            for _ in 0..2 {
                self.click(x, y);
                assert!(self.is_open(), "a click at {x}, {y} closes the drawer");
            }
            self.finger(x, y, TouchPhase::Started);
            self.finger(x, y, TouchPhase::Ended);
            assert!(self.is_open(), "a tap at {x}, {y} closes the drawer");
        }
        self.click(WIDTH - 8.0, HEIGHT / 2.0);
        assert!(!self.is_open(), "a click beside it closes it");
    }

    /// Where the row called `name` starts.
    #[track_caller]
    fn top(&self, name: &str) -> f32 {
        let window = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component());
        window
            .visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.is_visible() && label.is_some_and(|label| label.starts_with(name)) {
                    ControlFlow::Break(item.map_to_window(item.geometry().origin).y)
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("{name} isn't shown"))
    }

    /// Moves the drawer's list by the row called `name`, with the wheel and
    /// with a finger.
    #[track_caller]
    fn try_list(&self, name: &str) {
        self.open();
        let before = self.top(name);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(150.0, before),
                delta_x: 0.0,
                delta_y: -60.0,
            });
        self.draw();
        let turned = self.top(name);
        assert!(turned < before - 30.0, "the wheel moves the list");

        self.finger(150.0, turned, TouchPhase::Started);
        for step in 1..=10 {
            self.finger(150.0, turned - 8.0 * step as f32, TouchPhase::Moved);
        }
        self.finger(150.0, turned - 80.0, TouchPhase::Ended);
        assert!(self.top(name) < turned - 40.0, "a finger moves the list");
        assert!(self.is_open(), "the drawer is still open");
    }
}

#[test]
fn the_settings_sections_stay_open() {
    let phone = Phone::new("settings");
    phone.try_free_parts([(4.0, 4.0), (150.0, HEIGHT - 40.0)]);
}

#[test]
fn the_file_sources_stay_open() {
    let phone = Phone::new("files");
    phone.try_free_parts([(4.0, 4.0), (150.0, 700.0)]);
    let accounts = (1..=20).map(|id| AccountRow {
        id,
        name: format!("Account {id:02}").into(),
        email: format!("person{id}@example.com").into(),
        ..Default::default()
    });
    phone
        .ui
        .set_accounts(ModelRc::new(VecModel::from_iter(accounts)));
    phone.try_list("Account 05");
}

#[test]
fn the_mail_folders_stay_open() {
    let phone = Phone::new("mail");
    let folders = |count| {
        let rows = (1..=count).map(|id| SidebarRow {
            key: format!("folder:{id}").into(),
            kind: SidebarRowKind::Folder,
            show_row: true,
            mailbox: MailboxRow {
                folder_id: id,
                label: format!("Folder {id:02}").into(),
                is_selectable: true,
                ..Default::default()
            },
            ..Default::default()
        });
        phone.ui.set_rows(ModelRc::new(VecModel::from_iter(rows)));
        phone.draw();
    };
    folders(3);
    phone.try_free_parts([(4.0, 4.0), (150.0, 700.0)]);
    folders(60);
    phone.try_list("Folder 10");
}
