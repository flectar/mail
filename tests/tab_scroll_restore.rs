//! A shown tab scrolls the real mail list back to where it was left, on a
//! deterministic clock and without a display server.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailRow, MailListEntry } from "../ui/models.slint";
    export { MailListNavigation, MailNavigationTarget } from "../ui/models.slint";
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    import { MotionSettings } from "../ui/design-system.slint";
    export { TabsUi } from "../ui/components/workspace-navigation.slint";

    export component TabScrollHarness inherits Window {
        preferred-width: 400px;
        preferred-height: 480px;
        in-out property <[MailListEntry]> entries: [];
        in-out property <string> scope: "Unified Inbox";
        in property <bool> behind-message;
        out property <length> offset: -pane.scroll-y;
        init => { MotionSettings.enabled = false; }

        pane := MailListPane {
            visible: !root.behind-message;
            width: parent.width;
            height: parent.height;
            list_entries: root.entries;
            selected_scope: root.scope;
            surface: #18191a;
            heading: white;
            body-text: white;
            secondary-text: #cccccc;
            muted-text: #999999;
            border-subtle: #303030;
            accent: #5ca3ff;
        }
    }
}

// Compile the production resolver against this harness's generated UI types.
#[allow(dead_code)]
#[path = "../src/mail_navigation.rs"]
mod mail_navigation;
#[path = "../src/model_rows.rs"]
mod model_rows;

struct Clock {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}

impl Platform for Clock {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

fn entry(id: i32) -> MailListEntry {
    MailListEntry {
        email_index: id - 1,
        email: EmailRow {
            id,
            sender: format!("Sender {id}").into(),
            subject: format!("Subject {id}").into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Grow or shrink the list in place, as the app reconciles its rows.
fn resize(entries: &VecModel<MailListEntry>, count: i32) {
    let count = count as usize;
    while entries.row_count() > count {
        entries.remove(entries.row_count() - 1);
    }
    while entries.row_count() < count {
        entries.push(entry(entries.row_count() as i32 + 1));
    }
}

struct Harness {
    ui: TabScrollHarness,
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
    entries: Rc<VecModel<MailListEntry>>,
}

impl Harness {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let now = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Clock {
            window: window.clone(),
            now: now.clone(),
        }))
        .unwrap();
        let ui = TabScrollHarness::new().unwrap();
        ui.global::<MailListNavigation>()
            .on_target(mail_navigation::target);
        ui.window().set_size(slint::PhysicalSize::new(400, 480));
        ui.show().unwrap();
        let entries = Rc::new(VecModel::<MailListEntry>::default());
        ui.set_entries(ModelRc::from(entries.clone()));
        Self {
            ui,
            window,
            now,
            entries,
        }
    }

    fn advance(&self, by: Duration) {
        let mut pixels = vec![Rgb8Pixel::default(); 400 * 480];
        for _ in 0..4 {
            self.now.set(self.now.get() + by / 4);
            slint::platform::update_timers_and_animations();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 400);
            });
        }
    }

    /// A restore belongs to the mailbox it was saved for; the list has no
    /// search and shows all mail.
    fn restore(&self, offset: f32) {
        let tabs = self.ui.global::<TabsUi>();
        tabs.set_list_restore(offset);
        tabs.set_list_restore_view(format!("{}\n\nAll mail", self.ui.get_scope()).into());
        tabs.set_list_restore_request(tabs.get_list_restore_request() + 1);
    }
}

#[test]
fn shown_tabs_scroll_the_mail_list_back() {
    let h = Harness::new();
    let (ui, entries) = (&h.ui, &h.entries);
    let tabs = ui.global::<TabsUi>();
    let advance = |by| h.advance(by);
    let restore = |offset| h.restore(offset);

    // Message rows are 96px, so 50 of them reach 4800px.
    resize(entries, 50);
    advance(Duration::from_millis(8));
    restore(1500.0);
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), 1500.0);

    // Showing a tab changes the mailbox, which scrolls the list to the top;
    // the requested position still wins.
    ui.set_scope("Folder:2".into());
    restore(700.0);
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), 700.0);

    // Going to another mailbox drops a position meant for the last one.
    restore(1200.0);
    ui.set_scope("Folder:4".into());
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), 0.0);
    assert!(tabs.get_list_restore() < 0.0);
    ui.set_scope("Folder:2".into());
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), 0.0, "and coming back does not revive it");

    // Once the list settles, ordinary navigation starts at the top again.
    advance(Duration::from_secs(1));
    assert!(tabs.get_list_restore() < 0.0);
    ui.set_scope("Folder:3".into());
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), 0.0);

    // A position past the loaded rows is reached as more rows arrive.
    resize(entries, 20);
    advance(Duration::from_millis(8));
    restore(3000.0);
    advance(Duration::from_millis(8));
    assert!(ui.get_offset() < 3000.0);
    resize(entries, 50);
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), 3000.0);

    // Scrolling by hand ends the restore: rows that arrive later leave the
    // list where the user put it.
    advance(Duration::from_secs(1));
    resize(entries, 20);
    advance(Duration::from_millis(8));
    restore(3000.0);
    advance(Duration::from_millis(8));
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(200.0, 240.0),
        delta_x: 0.0,
        delta_y: 200.0,
    });
    advance(Duration::from_millis(8));
    let scrolled = ui.get_offset();
    assert!(tabs.get_list_restore() < 0.0);
    resize(entries, 50);
    advance(Duration::from_millis(8));
    assert_eq!(ui.get_offset(), scrolled);
}

/// The message in the middle of the window, and where its row starts.
fn in_the_middle(ui: &TabScrollHarness) -> (String, f32) {
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    let found = root.visit_descendants(|item| {
        let top = item.map_to_window(item.geometry().origin).y;
        let rows = top..top + item.geometry().height();
        if item.accessible_role() == AccessibleRole::ListItem && rows.contains(&300.0) {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            std::ops::ControlFlow::Break((label.unwrap_or_default().into(), top))
        } else {
            std::ops::ControlFlow::Continue(())
        }
    });
    found.expect("a message is in the middle")
}

/// A reply takes its conversation to the top of a list, or to the end of one
/// shown oldest first. Whoever has scrolled down goes on where they were.
#[test]
fn a_conversation_that_moves_leaves_the_list_where_it_is() {
    let h = Harness::new();
    for (from, to) in [(39, 0), (24, 0), (3, 0), (3, 49), (3, 24), (39, 45)] {
        h.entries.set_vec((1..=50).map(entry).collect::<Vec<_>>());
        h.advance(Duration::from_millis(8));
        h.restore(1500.0);
        h.advance(Duration::from_millis(8));
        h.advance(Duration::from_secs(1));
        let before = in_the_middle(&h.ui);

        let mut rows = h.entries.iter().collect::<Vec<_>>();
        let moved = rows.remove(from);
        rows.insert(to, moved);
        model_rows::reconcile_model_rows_by(&h.entries, rows, |row| row.email.id, PartialEq::eq);
        h.advance(Duration::from_millis(8));
        assert_eq!(in_the_middle(&h.ui), before, "row {from} moved to {to}");
    }
}

/// A conversation that was alone in its date group moves to a new one, so a
/// heading comes above the rows that show and another goes below them.
#[test]
fn date_headings_that_come_and_go_leave_the_list_where_it_is() {
    let heading = |key: &str| MailListEntry {
        is_header: true,
        group_key: key.into(),
        group_kind: key.into(),
        expanded: true,
        email_index: -1,
        ..Default::default()
    };
    let group = |key: &str, ids: std::ops::RangeInclusive<i32>| {
        let mut rows = vec![heading(key)];
        rows.extend(ids.map(entry));
        rows
    };
    let h = Harness::new();
    let before = [
        group("yesterday", 1..=25),
        group("last-week", 26..=26),
        group("last-month", 27..=50),
    ];
    let after = [
        group("today", 26..=26),
        group("yesterday", 1..=25),
        group("last-month", 27..=50),
    ];
    h.entries.set_vec(before.concat());
    h.advance(Duration::from_millis(8));
    h.restore(1500.0);
    h.advance(Duration::from_millis(8));
    h.advance(Duration::from_secs(1));
    let middle = in_the_middle(&h.ui);
    let key = |row: &MailListEntry| (row.group_key.clone(), row.email.id);
    model_rows::reconcile_model_rows_by(&h.entries, after.concat(), key, PartialEq::eq);
    h.advance(Duration::from_millis(8));
    assert_eq!(in_the_middle(&h.ui), middle);
}

/// Reading on leaves the place the list had. Back at the list, keys act on the
/// message that was read last, so it shows that one.
#[test]
fn a_list_restored_behind_a_message_goes_to_the_open_one() {
    let h = Harness::new();
    resize(&h.entries, 50);
    let mut open = entry(40);
    open.email.selected = true;
    h.entries.set_row_data(39, open);
    // Rows are 96px, so that one starts at 3744px.
    for (behind, saved, place) in [
        (true, 700.0, 3360.0..=3744.0),
        (true, 3600.0, 3600.0..=3600.0),
        (false, 700.0, 700.0..=700.0),
    ] {
        h.ui.set_behind_message(behind);
        h.restore(saved);
        h.advance(Duration::from_millis(8));
        assert_eq!(h.ui.get_offset(), saved);
        h.advance(Duration::from_secs(1));
        h.ui.set_behind_message(false);
        h.advance(Duration::from_millis(8));
        let offset = h.ui.get_offset();
        assert!(place.contains(&offset), "{offset} after {saved}");
    }
}

/// The wait of one tab for its rows can be over just when the next tab shows,
/// which has a place of its own.
#[test]
fn a_tab_keeps_its_place_when_the_last_ones_wait_ends() {
    let h = Harness::new();
    resize(&h.entries, 50);
    h.advance(Duration::from_millis(8));
    h.restore(1500.0);
    h.advance(Duration::from_millis(8));
    assert_eq!(h.ui.get_offset(), 1500.0);
    h.now.set(h.now.get() + Duration::from_secs(1));
    h.restore(700.0);
    h.advance(Duration::from_millis(8));
    assert_eq!(h.ui.get_offset(), 700.0);
    // Its own wait ends as before.
    h.advance(Duration::from_secs(1));
    assert!(h.ui.global::<TabsUi>().get_list_restore() < 0.0);
}
