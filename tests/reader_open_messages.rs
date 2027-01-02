//! Messages kept open beside the one being read are painted in parts, as
//! they come into view (#1398). The mail view has one pane for wide and one
//! for narrow windows, and only the one on screen may say which part that is.
//! The toolbar over them has room for the actions it offers at every width.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader, OpenMessages, ThreadMessageRow } from "../ui/models.slint";
    export { MessageColors } from "../ui/message-colors.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component OpenMessagesHarness inherits Window {
        in property <bool> mail: true;
        // How wide the list beside the message is, if more than its least.
        in property <length> list: 0px;
        callback composed(string);
        preferred-width: 1200px;
        preferred-height: 600px;

        // As in the app, leaving Mail drops its view.
        if root.mail : MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail-sidebar-collapsed: true;
            list-pane-width: root.list;
            has-selected: true;
            // The same width at which the app turns to one pane.
            compact: root.width < 980px;
            compact-page: "message";
            compose_message_action(action) => { root.composed(action); }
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

/// A wide window, and one that shows a single pane as on a phone.
const WIDE: (u32, u32) = (1200, 600);
const NARROW: (u32, u32) = (420, 700);

/// How tall the body of a kept message is.
const BODY: f32 = 6000.0;

struct Harness {
    ui: OpenMessagesHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    /// The part of the open message in view, as the reader reports it.
    view: Rc<Cell<(f32, f32)>>,
    /// The part of each kept message in view, as last reported.
    parts: Rc<RefCell<HashMap<i32, (f32, f32)>>>,
}

impl Harness {
    /// The first message open, `aspect` times as tall as it is wide, and
    /// `kept` long ones kept open after it.
    fn new(size: (u32, u32), aspect: f32, kept: i32) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = OpenMessagesHarness::new().unwrap();
        let reader = ui.global::<ReaderUi>();
        let view = Rc::new(Cell::new((f32::NAN, f32::NAN)));
        let seen = view.clone();
        reader.on_email_scroll(move |y, height| seen.set((y, height)));
        let parts = Rc::new(RefCell::new(HashMap::new()));
        let reported = parts.clone();
        ui.global::<OpenMessages>()
            .on_region(move |index, start, height| {
                reported.borrow_mut().insert(index, (start, height));
            });
        let rows = (0..=kept)
            .map(|index| ThreadMessageRow {
                index,
                selected: index == 0,
                open: index > 0,
                body_extra: if index > 0 { BODY } else { 0.0 },
                extra_above: (index - 1).max(0) as f32 * BODY,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        reader.set_thread_messages(ModelRc::new(VecModel::from(rows)));
        reader.set_email_content_aspect(aspect);
        ui.global::<EmailReader>().set_message_id(1);
        ui.window()
            .set_size(slint::PhysicalSize::new(size.0, size.1));
        ui.show().unwrap();
        let harness = Self {
            ui,
            window,
            clock,
            view,
            parts,
        };
        harness.resize(size);
        harness
    }

    fn draw(&self, ms: u64) -> Vec<Rgb8Pixel> {
        let size = self.ui.window().size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    fn settle(&self) {
        for ms in [40, 40, 40, 40, 80, 500, 500] {
            self.draw(ms);
        }
    }

    fn resize(&self, (width, height): (u32, u32)) {
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        self.settle();
    }

    /// The buttons on screen with these names, the menu's too while it is
    /// open, each with where it starts and ends, from left to right.
    fn buttons(&self, names: &[&'static str]) -> Vec<(&'static str, f32, f32)> {
        let mut found = Vec::new();
        self.visit(|item, name| {
            if let Some(name) = names.iter().find(|wanted| **wanted == name) {
                let start = item.map_to_window(item.geometry().origin).x;
                found.push((*name, start, start + item.geometry().width()));
            }
        });
        found.sort_by(|one, other| one.1.total_cmp(&other.1));
        found
    }

    /// The toolbar's buttons, as [`Self::buttons`] gives them. The message
    /// has a Reply of its own below its text.
    fn toolbar(&self) -> Vec<(&'static str, f32, f32)> {
        let (mut found, mut row) = (Vec::new(), None);
        self.visit(|item, name| {
            let Some(name) = TOOLBAR.iter().find(|wanted| **wanted == name) else {
                return;
            };
            let start = item.map_to_window(item.geometry().origin);
            let size = item.geometry().size;
            if *name == MORE {
                row = Some(start.y + size.height / 2.0);
            }
            let button = (*name, start.x, start.x + size.width);
            found.push((button, start.y..start.y + size.height));
        });
        let row = row.expect("the toolbar has its menu");
        found.retain(|(_, height)| height.contains(&row));
        found.sort_by(|one, other| one.0.1.total_cmp(&other.0.1));
        found.into_iter().map(|(button, _)| button).collect()
    }

    fn visit(&self, mut see: impl FnMut(&ItemRc, &str)) {
        let inner = WindowInner::from_pub(self.ui.window());
        let popups = inner.active_popups();
        let popups = popups.iter().map(|popup| popup.component.clone());
        for tree in popups.chain([inner.component()]) {
            ItemRc::new_root(tree).visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                if let Some(name) = name
                    && item.is_visible()
                    && item.accessible_role() == AccessibleRole::Button
                {
                    see(item, &name);
                }
                ControlFlow::<()>::Continue(())
            });
        }
    }

    fn click(&self, name: &str) {
        let mut middle = None;
        self.visit(|item, label| {
            if label == name && middle.is_none() {
                let rect = item.geometry();
                let at = item.map_to_native_window(rect.origin) + rect.size.to_vector() / 2.0;
                middle = Some(LogicalPosition::new(at.x, at.y));
            }
        });
        let position = middle.unwrap_or_else(|| panic!("no {name} button"));
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.settle();
    }

    fn wheel(&self, delta_y: f32) {
        let size = self.ui.window().size();
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(size.width as f32 - 100.0, 380.0),
                delta_x: 0.0,
                delta_y,
            });
        self.settle();
    }

    fn part(&self, index: i32) -> (f32, f32) {
        self.parts
            .borrow()
            .get(&index)
            .copied()
            .unwrap_or((0.0, 0.0))
    }

    /// Scroll until a kept message has come into view from below, and give
    /// where its body starts, measured like `view`.
    fn body_top(&self, index: i32) -> f32 {
        for _ in 0..400 {
            let (start, height) = self.part(index);
            if start == 0.0 && height > 0.0 {
                let (y, visible) = self.view.get();
                assert!(height < visible, "it came in from below");
                return y + visible - height;
            }
            self.wheel(-100.0);
        }
        panic!("message {index} never came into view");
    }

    /// The kept message at `index`, whose body starts at `top`, has the part
    /// on screen painted, and nothing painted when none of it is.
    #[track_caller]
    fn assert_in_view(&self, index: i32, top: f32) {
        let (y, visible) = self.view.get();
        let start = (y - top).clamp(0.0, BODY);
        let end = (y + visible - top).clamp(0.0, BODY);
        let (at, height) = self.part(index);
        if start == end {
            assert_eq!(height, 0.0, "message {index} is out of view");
            return;
        }
        assert!(
            (at - start).abs() < 1.0 && (at + height - end).abs() < 1.0,
            "message {index} shows {start} to {end}, but {at} to {} is painted",
            at + height
        );
    }
}

/// Scroll through a message step by step, in one jump, and back.
fn scroll_through(size: (u32, u32)) {
    let h = Harness::new(size, 1.5, 1);
    let top = h.body_top(1);
    for delta in [
        -100.0, -100.0, -400.0, -400.0, -400.0, -3000.0, 120.0, 2000.0, -20000.0, 60.0,
    ] {
        h.wheel(delta);
        h.assert_in_view(1, top);
        assert!(h.part(1).1 > 0.0, "it is in view");
    }
}

#[test]
fn a_kept_message_is_painted_where_it_is_scrolled_to() {
    scroll_through(WIDE);
}

#[test]
fn a_kept_message_is_painted_in_a_narrow_window() {
    scroll_through(NARROW);
}

#[test]
fn each_of_several_kept_messages_is_painted_where_it_is_in_view() {
    let h = Harness::new(WIDE, 1.5, 3);
    let tops = [1, 2, 3].map(|index| h.body_top(index));
    for delta in [0.0, -700.0, 5800.0, -300.0, 6100.0, 900.0] {
        h.wheel(delta);
        for (index, top) in (1..).zip(tops) {
            h.assert_in_view(index, top);
        }
    }
}

#[test]
fn a_kept_message_stays_painted_as_the_window_changes() {
    let h = Harness::new(WIDE, 1.5, 1);
    let top = h.body_top(1);
    h.wheel(-2000.0);
    h.assert_in_view(1, top);
    h.resize((1200, 1000));
    h.assert_in_view(1, top);
    assert!(h.part(1).1 > 600.0, "a taller window shows more");

    // The narrow window has a pane of its own. The open message above has
    // another height there, so its place is measured again.
    h.resize(NARROW);
    h.wheel(20000.0);
    let narrow = h.body_top(1);
    h.wheel(-1500.0);
    h.assert_in_view(1, narrow);
    assert!(h.part(1).0 > 0.0, "it is scrolled past its start");

    h.resize(WIDE);
    h.wheel(-300.0);
    h.assert_in_view(1, top);
    assert!(h.part(1).0 > 0.0, "it is still scrolled past its start");
}

#[test]
fn a_kept_message_in_view_is_painted_after_coming_back_to_mail() {
    // Under a short message it is in view without scrolling.
    let h = Harness::new(WIDE, 0.2, 1);
    let before = h.part(1);
    assert!(before.0 == 0.0 && before.1 > 0.0, "it is in view");
    h.ui.set_mail(false);
    h.settle();
    h.parts.borrow_mut().clear();
    h.ui.set_mail(true);
    h.settle();
    assert_eq!(h.part(1), before);
}

#[test]
fn the_open_message_is_in_view_after_coming_back_to_mail() {
    let h = Harness::new(WIDE, 3.0, 0);
    let reader = h.ui.global::<ReaderUi>();
    // The last message of a long conversation, far below the first one.
    let rows = (0..20)
        .map(|index| ThreadMessageRow {
            index,
            selected: index == 19,
            ..Default::default()
        })
        .collect::<Vec<_>>();
    reader.set_thread_messages(ModelRc::new(VecModel::from(rows)));
    reader.set_selected_thread_index(19);
    for size in [WIDE, NARROW] {
        h.resize(size);
        let before = h.view.get();
        assert!(before.0 > -300.0, "its body starts at {}", -before.0);
        h.ui.set_mail(false);
        h.settle();
        h.view.set((f32::NAN, f32::NAN));
        h.ui.set_mail(true);
        h.draw(0);
        assert_eq!(h.view.get(), before, "in the first picture");
        h.settle();
        assert_eq!(h.view.get(), before);
    }
}

#[test]
fn another_message_shows_at_once_with_its_scroll_bar() {
    let h = Harness::new(WIDE, 1.5, 0);
    h.ui.global::<EmailReader>().set_message_id(2);
    h.ui.global::<ReaderUi>().set_email_content_aspect(3.0);
    h.draw(16);
    h.window.request_redraw();
    let soon = h.draw(16);
    h.window.request_redraw();
    assert!(h.draw(500) == soon, "the reader still changed");
}

const CONTINUE: &str = "Continue editing";
const MORE: &str = "More message actions";
const TOOLBAR: [&str; 11] = [
    CONTINUE,
    "Reply",
    "Reply all",
    "Forward",
    "Archive message",
    "Star message",
    "Mark as unread",
    "Move to spam",
    "Move to trash",
    "Manage labels",
    MORE,
];

/// On a phone Continue editing has Star's place, which is in More then, and
/// every other button stays.
#[test]
fn continue_editing_takes_the_place_of_star_on_a_phone() {
    let h = Harness::new((390, 844), 1.0, 0);
    let names = || h.toolbar().into_iter().map(|(name, ..)| name);
    let rest = ["Move to trash", "Manage labels", MORE];
    let without = ["Reply", "Archive message", "Star message"];
    assert!(names().eq(without.into_iter().chain(rest)));

    let reader = h.ui.global::<ReaderUi>();
    reader.set_draft_beside(true);
    h.settle();
    let with = [CONTINUE, "Reply", "Archive message"];
    let shown = names().collect::<Vec<_>>();
    assert!(
        shown.iter().copied().eq(with.into_iter().chain(rest)),
        "{shown:?}"
    );

    let asked = Rc::new(RefCell::new(Vec::new()));
    let list = asked.clone();
    h.ui.on_composed(move |action| list.borrow_mut().push(action.to_string()));
    h.click(CONTINUE);
    assert_eq!(*asked.borrow(), ["edit_draft"]);

    // A draft that is open has its own buttons.
    reader.set_draft_beside(false);
    reader.set_selected_is_draft(true);
    h.settle();
    assert!(!names().any(|name| name == CONTINUE || name == "Reply"));
}

/// At the usual width of an Android phone there is no room for Archive and
/// Delete, but for Star beside Continue editing.
#[test]
fn star_stays_beside_continue_editing_on_a_narrow_phone() {
    let h = Harness::new((360, 800), 1.0, 0);
    let names = || h.toolbar().into_iter().map(|(name, ..)| name);
    let rest = ["Reply", "Star message", "Manage labels", MORE];
    assert!(names().eq(rest));
    h.ui.global::<ReaderUi>().set_draft_beside(true);
    h.settle();
    let shown = names().collect::<Vec<_>>();
    assert!(
        shown.iter().copied().eq([CONTINUE].into_iter().chain(rest)),
        "{shown:?}"
    );
}

/// Beside the list Star comes once as the message gets wider, and stays.
#[test]
fn star_comes_once_as_the_pane_gets_wider() {
    let h = Harness::new((1200, 600), 1.0, 0);
    h.ui.global::<ReaderUi>().set_draft_beside(true);
    let mut shown = Vec::new();
    for list in (590..=900).rev().step_by(10) {
        h.ui.set_list(list as f32);
        h.settle();
        assert_eq!(h.buttons(&[CONTINUE]).len(), 1, "list at {list}");
        shown.push(!h.buttons(&["Star message"]).is_empty());
    }
    shown.dedup();
    assert_eq!(shown, [false, true]);
}

/// The More menu has it beside Reply, whatever the toolbar has room for.
#[test]
fn the_menu_offers_continue_editing() {
    let h = Harness::new((320, 700), 1.0, 0);
    let reader = h.ui.global::<ReaderUi>();
    let offered = || {
        h.click(MORE);
        let entries = h.buttons(&[CONTINUE, "Edit as new"]).len();
        WindowInner::from_pub(h.ui.window()).close_all_popups();
        h.settle();
        entries
    };
    assert_eq!(offered(), 1);
    reader.set_draft_beside(true);
    h.settle();
    // The toolbar's button and the menu's entry.
    assert_eq!(offered(), 3);
}

/// At every width the toolbar's buttons are beside each other in the window,
/// and Continue editing, Reply and More are among them.
#[test]
fn the_toolbar_has_room_for_continue_editing() {
    let h = Harness::new((320, 600), 1.0, 0);
    h.ui.global::<ReaderUi>().set_draft_beside(true);
    for width in (320..=1640).step_by(60) {
        h.resize((width, 600));
        let buttons = h.toolbar();
        for name in [CONTINUE, "Reply", MORE] {
            let found = buttons.iter().filter(|button| button.0 == name).count();
            assert_eq!(found, 1, "{name} at {width}");
        }
        for pair in buttons.windows(2) {
            assert!(pair[0].2 <= pair[1].1 + 0.5, "{pair:?} at {width}");
        }
        let end = buttons.last().unwrap().2;
        assert!(end <= width as f32, "{end} at {width}");
    }
}

/// Window buttons can leave the toolbar as little room as a window this narrow
/// does. The buttons stay clear of its edge there too.
#[test]
fn the_narrowest_toolbar_keeps_its_buttons_inside() {
    let h = Harness::new((216, 600), 1.0, 0);
    h.ui.global::<ReaderUi>().set_draft_beside(true);
    for width in 216..=232 {
        h.resize((width, 600));
        let buttons = h.toolbar();
        assert_eq!(buttons.last().unwrap().0, MORE, "at {width}");
        let end = buttons.last().unwrap().2;
        assert!(end <= width as f32 - 7.5, "{end} at {width}");
    }
    assert!(!h.buttons(&[CONTINUE]).is_empty());
}

/// The colors' button says what it does to the message, whichever way
/// messages open.
#[test]
fn the_colors_button_names_the_other_colors() {
    const APP: &str = "Follow app theme";
    const SENDER: &str = "Show original colors";
    const SETTING: &str = "Use message appearance";
    let h = Harness::new((1640, 600), 1.0, 0);
    h.ui.global::<EmailReader>().set_available(true);
    h.settle();
    let colors = h.ui.global::<MessageColors>();
    let named = || {
        let found = h.buttons(&[APP, SENDER, SETTING]);
        found.into_iter().map(|(name, ..)| name).collect::<Vec<_>>()
    };
    for (preference, first, then) in [
        ("system", SENDER, SETTING),
        ("light", SENDER, SETTING),
        ("dark", SENDER, SETTING),
        ("original", APP, SENDER),
    ] {
        colors.set_preference(preference.into());
        h.settle();
        assert_eq!(named(), [first], "{preference}");
        h.click(first);
        assert_eq!(colors.get_original(), preference != "original");
        assert_eq!(named(), [then], "{preference}, switched");
        h.click(then);
        assert_eq!(named(), [first], "{preference}, switched back");
    }
}

/// Behind a message lies its own background, where it isn't painted yet and
/// under the placeholder of one that still loads, so no other color shows
/// before or between its parts.
#[test]
fn a_messages_own_background_lies_behind_it() {
    let h = Harness::new(WIDE, 1.0, 1);
    // The message kept open is as tall as its body, with no room below it.
    let rows = [false, true].map(|open| ThreadMessageRow {
        index: i32::from(open),
        selected: !open,
        open,
        body_aspect: if open { 8.0 } else { 0.0 },
        ..Default::default()
    });
    let rows = ModelRc::new(VecModel::from(rows.to_vec()));
    h.ui.global::<ReaderUi>().set_thread_messages(rows);
    h.settle();
    let colors = h.ui.global::<MessageColors>();
    let pixel = || {
        let at = (450 * WIDE.0 + 1150) as usize;
        h.window.request_redraw();
        h.draw(500)[at]
    };
    let is = |color: slint::Color| Rgb8Pixel::new(color.red(), color.green(), color.blue());
    let reader = h.ui.global::<EmailReader>();
    let schemes = |place: &str| {
        for scheme in ["dark", "original"] {
            colors.set_preference(scheme.into());
            h.settle();
            let background = is(colors.get_background());
            assert_eq!(pixel(), background, "{scheme}, {place}");
            if place == "open" {
                reader.set_body_pending(true);
                h.settle();
                assert_eq!(pixel(), background, "{scheme}, still loading");
                reader.set_body_pending(false);
            }
        }
    };
    schemes("open");
    // Where only the message kept open is in view.
    let top = h.body_top(1);
    while h.view.get().0 < top + 200.0 {
        h.wheel(-100.0);
    }
    schemes("kept open");
}
