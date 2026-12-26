//! The edge of the sidebar beside Mail, Calendar, Contacts and Files: dragging
//! it changes the width for all four (#1558).

use flectar_mail::{
    AccountRow, AppIcon, AppWindow, LayoutMetrics, MailboxRow, MotionSettings, SidebarPane,
    SidebarRow, SidebarRowKind,
};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

const VIEWS: [&str; 4] = ["mail", "calendar", "contacts", "files"];
const EDGE: &str = "Sidebar width";
const LIST_EDGE: &str = "Message list width";

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Harness {
    app: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    /// What the app was asked to keep, 0 for the look's own width.
    saved: Rc<RefCell<Vec<f32>>>,
}

impl Harness {
    fn new(width: u32) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.global::<MotionSettings>().set_enabled(false);
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        // Without an account the window shows the welcome screen.
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            ..Default::default()
        }])));
        app.set_active_view("mail".into());
        let saved = Rc::new(RefCell::new(Vec::new()));
        let log = saved.clone();
        app.global::<SidebarPane>()
            .on_save(move |width| log.borrow_mut().push(width));
        app.show().unwrap();
        let harness = Self { app, window, saved };
        harness.resize(width);
        harness
    }

    fn resize(&self, width: u32) {
        self.app
            .window()
            .set_size(slint::PhysicalSize::new(width, 800));
        self.draw();
    }

    fn draw(&self) {
        slint::platform::update_timers_and_animations();
        let size = self.app.window().size();
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            let width = size.width as usize;
            let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
            renderer.render(&mut pixels, width);
        });
    }

    fn view(&self, view: &str) {
        self.app.set_active_view(view.into());
        self.draw();
    }

    fn find(&self, label: &str) -> Option<ItemRc> {
        let inner = WindowInner::from_pub(self.app.window());
        ItemRc::new_root(inner.component()).visit_descendants(|item| {
            let named = item
                .accessible_string_property(AccessibleStringProperty::Label)
                .is_some_and(|text| text == label);
            if named && item.is_visible() {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    }

    fn at(&self, label: &str) -> LogicalPosition {
        let item = self
            .find(label)
            .unwrap_or_else(|| panic!("no element labelled {label:?}"));
        let geometry = item.geometry();
        let origin = item.map_to_window(geometry.origin);
        LogicalPosition::new(
            origin.x + geometry.width() / 2.0,
            origin.y + geometry.height() / 2.0,
        )
    }

    fn left(&self, label: &str) -> f32 {
        let item = self.find(label).unwrap();
        item.map_to_window(item.geometry().origin).x
    }

    fn value(&self, property: AccessibleStringProperty) -> f32 {
        let edge = self.find(EDGE).expect("the sidebar has an edge");
        let value = edge.accessible_string_property(property);
        value.unwrap().parse().unwrap()
    }

    fn width(&self) -> f32 {
        self.app.global::<SidebarPane>().get_width()
    }

    fn usual(&self) -> f32 {
        self.app.global::<LayoutMetrics>().get_sidebar_width()
    }

    fn saved(&self) -> Vec<f32> {
        std::mem::take(&mut *self.saved.borrow_mut())
    }

    fn moved(&self, position: LogicalPosition) {
        self.app
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
    }

    fn press(&self, position: LogicalPosition) {
        self.moved(position);
        self.app
            .window()
            .dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
    }

    fn release(&self, position: LogicalPosition) {
        self.app
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        self.draw();
    }

    fn click_edge(&self) {
        let edge = self.at(EDGE);
        self.press(edge);
        self.release(edge);
    }

    /// Drag the edge there in two steps.
    fn drag(&self, by: f32) {
        let from = self.at(EDGE);
        let to = LogicalPosition::new(from.x + by, from.y);
        self.press(from);
        self.moved(LogicalPosition::new(from.x + by / 2.0, from.y));
        self.draw();
        self.moved(to);
        self.draw();
        self.release(to);
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.app.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }
}

#[test]
fn a_dragged_edge_sets_the_width_of_every_sidebar() {
    let harness = Harness::new(1400);
    let usual = harness.usual();
    let mut width = usual;
    for view in VIEWS {
        harness.view(view);
        assert_eq!(harness.width(), width, "{view} has a width of its own");
        let edge = harness.at(EDGE).x;
        harness.drag(20.0);
        width += 20.0;
        assert_eq!(harness.width(), width, "{view}");
        assert_eq!(harness.at(EDGE).x, edge + 20.0, "{view}");
        assert_eq!(harness.saved(), [width], "{view}");
    }

    // Back at the look's own width there is nothing to keep.
    harness.drag(usual - width);
    assert_eq!(harness.width(), usual);
    assert_eq!(harness.saved(), [0.0]);
}

#[test]
fn the_list_stays_beside_a_dragged_edge() {
    let harness = Harness::new(1400);
    // The sidebar slides as it folds, and only then.
    harness.app.global::<MotionSettings>().set_enabled(true);
    let list = harness.at(LIST_EDGE).x;
    let from = harness.at(EDGE);
    harness.press(from);
    harness.moved(LogicalPosition::new(from.x + 60.0, from.y));
    harness.draw();
    assert_eq!(harness.at(LIST_EDGE).x, list + 60.0);
}

#[test]
fn a_double_click_brings_the_usual_width_back() {
    let harness = Harness::new(1400);
    harness.drag(80.0);
    assert_eq!(harness.saved(), [harness.usual() + 80.0]);
    let edge = harness.at(EDGE);
    harness.press(edge);
    harness.release(edge);
    assert!(harness.saved().is_empty(), "one click chose a width");
    harness.press(edge);
    harness.release(edge);
    assert_eq!(harness.width(), harness.usual());
    assert_eq!(harness.saved().last(), Some(&0.0));
}

#[test]
fn the_list_and_the_message_keep_their_room() {
    let harness = Harness::new(1400);
    let metrics = harness.app.global::<LayoutMetrics>();
    harness.drag(1000.0);
    let widest = harness.width();
    assert_eq!(widest, 560.0);
    harness.drag(-1000.0);
    assert_eq!(harness.width(), metrics.get_sidebar_pane_min_width());
    harness.drag(1000.0);
    harness.saved();

    for window in [1000, 1100, 1200] {
        harness.resize(window);
        let width = harness.width();
        assert!(
            (harness.usual()..widest).contains(&width),
            "{window}: {width}"
        );
        // The edge starts 1 px before the line, and the list's 4 px before.
        let sidebar = harness.left(EDGE) + 1.0;
        let list = harness.left(LIST_EDGE) + 4.0;
        assert!(
            list - (sidebar + 1.0) >= metrics.get_list_pane_width(),
            "the list is squeezed at {window}"
        );
        assert!(
            window as f32 - (list + 1.0) >= metrics.get_detail_pane_min_width(),
            "the message is squeezed at {window}"
        );
        // A click in a small window doesn't give the wide one its width.
        // Neither does a key that can't go any further.
        harness.click_edge();
        harness.key(Key::RightArrow);
        harness.key(Key::End);
        let edge = harness.find(EDGE).unwrap();
        edge.accessible_action(&AccessibilityAction::Increment);
        assert!(harness.saved().is_empty(), "saved at {window}");
    }
    harness.resize(1400);
    assert_eq!(harness.width(), widest);
}

#[test]
fn the_folders_scroll_bar_is_not_the_edge() {
    let harness = Harness::new(1400);
    let folders: Vec<_> = (0..60)
        .map(|index| SidebarRow {
            key: format!("folder-{index}").into(),
            kind: SidebarRowKind::Folder,
            mailbox: MailboxRow {
                label: format!("Folder {index}").into(),
                is_selectable: true,
                ..Default::default()
            },
            show_row: true,
            ..Default::default()
        })
        .collect();
    harness
        .app
        .set_sidebar_rows(ModelRc::new(VecModel::from(folders)));
    harness.draw();
    let first = harness.at("Folder 0");
    // On the bar, 3.5 px before the line. Counted from the sidebar, because the
    // edge's own place is what this checks.
    let metrics = harness.app.global::<LayoutMetrics>();
    let line = metrics.get_product_rail_width() + harness.width() - 1.0;
    let thumb = LogicalPosition::new(line - 3.5, first.y + 40.0);
    harness.press(thumb);
    harness.moved(LogicalPosition::new(thumb.x, thumb.y + 150.0));
    harness.draw();
    harness.release(LogicalPosition::new(thumb.x, thumb.y + 150.0));
    assert!(
        harness.find("Folder 0").is_none() && harness.find("Folder 30").is_some(),
        "the folders didn't scroll"
    );
    assert_eq!(harness.width(), harness.usual());
    assert!(harness.saved().is_empty());
}

#[test]
fn keys_and_screen_readers_change_the_width() {
    let harness = Harness::new(1400);
    harness.click_edge();
    let usual = harness.usual();
    harness.key(Key::RightArrow);
    assert_eq!(harness.width(), usual + 16.0);
    assert_eq!(harness.saved(), [usual + 16.0]);
    harness.key(Key::LeftArrow);
    assert_eq!(harness.width(), usual);
    harness.key(Key::End);
    assert_eq!(
        harness.width(),
        harness.value(AccessibleStringProperty::ValueMaximum)
    );
    harness.key(Key::Home);
    assert_eq!(
        harness.width(),
        harness.value(AccessibleStringProperty::ValueMinimum)
    );

    harness.saved();
    let edge = harness.find(EDGE).unwrap();
    edge.accessible_action(&AccessibilityAction::SetValue("300".into()));
    assert_eq!(harness.value(AccessibleStringProperty::Value), 300.0);
    edge.accessible_action(&AccessibilityAction::Increment);
    edge.accessible_action(&AccessibilityAction::Decrement);
    assert_eq!(harness.saved(), [300.0, 316.0, 300.0]);
}

#[test]
fn a_phone_and_a_tablet_keep_the_usual_width() {
    let harness = Harness::new(1400);
    harness.app.global::<SidebarPane>().set_chosen(400.0);
    assert_eq!(harness.width(), 400.0);
    // A narrow window has the phone's layout, without the sidebar.
    harness.resize(700);
    assert!(harness.find(EDGE).is_none());
    harness.resize(1400);
    for platform in ["android", "ios", "ohos"] {
        harness
            .app
            .global::<AppIcon>()
            .set_platform(platform.into());
        for view in VIEWS {
            harness.view(view);
            assert_eq!(harness.width(), harness.usual(), "{platform}, {view}");
            assert!(harness.find(EDGE).is_none(), "{platform}, {view}");
        }
    }
}
