//! Folders and Gmail labels go to the sidebar's favorites with the mouse
//! (#1486).
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MailboxRole, MailboxRow, MailDragApi, MailLabelRow, SidebarRow, SidebarRowKind } from "../ui/models.slint";
    export { FavoriteKey, FavoritesUi } from "../ui/favorites.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    import { SidebarRow } from "../ui/models.slint";
    import { MailView } from "../ui/views/mail-view.slint";

    export component FavoritesHarness inherits Window {
        in property <[SidebarRow]> rows;
        public function focus-view() { view.focus(); }
        view := MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            sidebar_rows: root.rows;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn row(kind: SidebarRowKind, folder_id: i32, label: &str, context: &str) -> SidebarRow {
    SidebarRow {
        key: format!("{kind:?}:{folder_id}").into(),
        kind,
        open: true,
        show_row: true,
        mailbox: MailboxRow {
            folder_id,
            label: label.into(),
            context: context.into(),
            is_selectable: true,
            favorite: kind == SidebarRowKind::Favorite,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A label of a Gmail account.
fn label(id: i32, name: &str) -> SidebarRow {
    SidebarRow {
        label: MailLabelRow {
            id,
            name: name.into(),
            display_name: name.into(),
            account_name: "Home".into(),
            gmail: true,
            ..Default::default()
        },
        ..row(SidebarRowKind::AccountLabel, -1, "", "")
    }
}

struct Sidebar {
    software: Rc<MinimalSoftwareWindow>,
    ui: FavoritesHarness,
}

impl Sidebar {
    fn draw(&self) {
        slint::platform::update_timers_and_animations();
        self.software.request_redraw();
        self.software.draw_if_needed(|renderer| {
            renderer.render(&mut vec![Rgb8Pixel::default(); 1200 * 700], 1200);
        });
    }

    /// A point of the row called `name`, `down` of the way from its top.
    fn point(&self, name: &str, down: f32) -> LogicalPosition {
        let root = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component());
        let item = root
            .visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.is_visible() && label.as_deref() == Some(name) {
                    std::ops::ControlFlow::Break(item.clone())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("{name} is shown"));
        let (at, size) = (item.map_to_window(item.geometry().origin), item.geometry());
        LogicalPosition::new(at.x + size.width() * 0.4, at.y + size.height() * down)
    }

    fn move_to(&self, position: LogicalPosition) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.draw();
    }

    /// Presses `from` and moves it to `to` without letting go.
    fn carry(&self, from: &str, to: LogicalPosition) {
        let position = self.point(from, 0.5);
        self.move_to(position);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
        for step in [0.3, 0.6, 1.0, 1.0] {
            self.move_to(LogicalPosition::new(
                position.x + (to.x - position.x) * step,
                position.y + (to.y - position.y) * step,
            ));
        }
    }

    fn let_go(&self, position: LogicalPosition) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        self.draw();
    }

    fn drag(&self, from: &str, to: &str, down: f32) {
        let to = self.point(to, down);
        self.carry(from, to);
        self.let_go(to);
    }
}

#[test]
fn folders_are_dragged_to_the_favorites_with_the_mouse_alone() {
    let software = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(software.clone()))).unwrap();
    let ui = FavoritesHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let favorites = ui.global::<FavoritesUi>();
    favorites.on_make_transfer(|folder| {
        let mut transfer = slint::DataTransfer::default();
        transfer.set_user_data(Rc::new(folder));
        transfer
    });
    // A label's id is told from a folder's by being negative here.
    let id = |key: &FavoriteKey| {
        if key.label_id >= 0 {
            -key.label_id
        } else {
            key.folder_id
        }
    };
    let folder = move |data: &slint::DataTransfer| {
        data.user_data()
            .and_then(|data| data.downcast::<FavoriteKey>().ok())
            .map(|key| id(&key))
    };
    favorites.on_carries_folder(move |data| folder(&data).is_some());
    let drops = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&drops);
    favorites.on_drop(move |data, target, below| {
        log.borrow_mut()
            .push((folder(&data).unwrap(), id(&target), below));
        true
    });
    let cancelled = Rc::new(Cell::new(0));
    let count = Rc::clone(&cancelled);
    ui.global::<MailDragApi>()
        .on_cancel_drag(move || count.set(count.get() + 1));
    use SidebarRowKind as Kind;
    ui.set_rows(ModelRc::new(VecModel::from(vec![
        row(Kind::FavoritesSection, -1, "", ""),
        row(Kind::Favorite, 1, "Notes", "Work"),
        row(Kind::Favorite, 2, "Travel", ""),
        row(Kind::Folder, 3, "Projects", "Work"),
        row(Kind::Folder, 4, "Recipes", "Work"),
        label(5, "Trips"),
    ])));
    ui.window().set_size(slint::PhysicalSize::new(1200, 700));
    ui.show().unwrap();
    let sidebar = Sidebar { software, ui };
    sidebar.draw();
    let dropped = || std::mem::take(&mut *drops.borrow_mut());

    // A line above or below a favorite says where the folder goes. Under the
    // heading it comes first.
    sidebar.drag("Projects", "Travel", 0.2);
    sidebar.drag("Projects", "Travel", 0.8);
    sidebar.drag("Travel", "Notes, Work", 0.2);
    sidebar.drag("Recipes", "Favorites", 0.5);
    sidebar.drag("Trips label, Home account", "Travel", 0.8);
    assert_eq!(
        dropped(),
        [
            (3, 2, false),
            (3, 2, true),
            (2, 1, false),
            (4, -1, true),
            (-5, 2, true)
        ]
    );

    // Another folder is no place for one.
    sidebar.drag("Projects", "Recipes", 0.5);
    assert_eq!(dropped(), []);

    // Escape gives the drag up.
    sidebar.ui.invoke_focus_view();
    let to = sidebar.point("Travel", 0.2);
    let window = sidebar.ui.window();
    let escape = || {
        window.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Escape.into(),
        });
    };
    escape();
    assert_eq!(cancelled.get(), 0);
    sidebar.carry("Projects", to);
    escape();
    assert_eq!(cancelled.get(), 1);
    // As the app does then.
    window.dispatch_event(WindowEvent::PointerExited);
    sidebar.let_go(to);
    assert_eq!(dropped(), []);
    sidebar.drag("Projects", "Travel", 0.2);
    assert_eq!(dropped(), [(3, 2, false)]);

    // A row that goes during its drag leaves Escape to the mail view, after
    // the one that ends the drag.
    let rows = sidebar.ui.get_rows();
    let rows = rows
        .as_any()
        .downcast_ref::<VecModel<SidebarRow>>()
        .unwrap();
    sidebar.carry("Recipes", to);
    let recipes = rows.remove(4);
    sidebar.draw();
    escape();
    assert_eq!(cancelled.get(), 2);
    window.dispatch_event(WindowEvent::PointerExited);
    sidebar.let_go(to);
    escape();
    assert_eq!(cancelled.get(), 2);
    assert_eq!(dropped(), []);
    rows.insert(4, recipes);
    sidebar.draw();

    // A finger that moves takes no folder along.
    let from = sidebar.point("Projects", 0.5);
    for (phase, down) in [
        (TouchPhase::Started, 0.0),
        (TouchPhase::Moved, 0.3),
        (TouchPhase::Moved, 0.7),
        (TouchPhase::Moved, 1.0),
        (TouchPhase::Ended, 1.0),
    ] {
        window.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
            id: 0,
            position: LogicalPoint::new(from.x, from.y + (to.y - from.y) * down),
            phase,
            event_time: None,
            history: Default::default(),
        }));
        sidebar.draw();
    }
    assert_eq!(dropped(), []);
}

/// A category whose section is hidden keeps its row while its mail is listed,
/// without the heading it is under otherwise (#2067).
#[test]
fn a_category_without_its_heading_is_in_line_with_the_mailboxes() {
    let software = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(software.clone()))).unwrap();
    let ui = FavoritesHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    use SidebarRowKind as Kind;
    let category = SidebarRow {
        kind: Kind::Category,
        ..label(4, "News")
    };
    let rows = [
        row(Kind::Important, -1, "", ""),
        row(Kind::Other, -1, "", ""),
        category,
    ];
    let model = Rc::new(VecModel::from(rows.to_vec()));
    ui.set_rows(ModelRc::from(model.clone()));
    ui.window().set_size(slint::PhysicalSize::new(1200, 700));
    ui.show().unwrap();
    let sidebar = Sidebar { software, ui };
    // Where the icon of each row starts.
    let starts = || {
        sidebar.draw();
        let mut pixels = vec![Rgb8Pixel::default(); 1200 * 700];
        sidebar.software.request_redraw();
        sidebar.software.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, 1200);
        });
        ["Important", "Other", "News"].map(|name| {
            let middle = sidebar.point(name, 0.5).y as usize;
            (15..200)
                .find(|x| {
                    (middle - 6..middle + 6).any(|y| pixels[y * 1200 + x] != pixels[y * 1200 + 14])
                })
                .unwrap_or_else(|| panic!("{name} has an icon"))
        })
    };
    let under_the_heading = starts();
    for (index, mut row) in rows.into_iter().enumerate() {
        row.stands_alone = true;
        model.set_row_data(index, row);
    }
    assert_eq!(starts(), under_the_heading.map(|start| start - 16));
}
