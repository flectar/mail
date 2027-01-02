//! A phone's pages go on behind the system's own bars in their own colors, a
//! question dims those parts with the rest, and what a page or a form ends
//! with stays above the on-screen keyboard. A message can be written above it
//! on a phone held sideways too.

use flectar_mail::{
    AccountImport, AccountRow, AppWindow, AutoReplies, CalendarEventRow, CompanyDirectory,
    ComposerUi, ContactRow, ContactValueRow, DirectoryRow, DirectoryStatus, EmailRow, FileRow,
    FilesUi, ImportAccountRow, MailAttachment, MailAttachments, MailLabelRow, MailListEntry,
    MailboxRow, MotionSettings, MovePickerUi, MoveTargetRow, OperationRow, ReaderUi, SavedSearchUi,
    SidebarRow, SidebarRowKind, TabRow, TabsUi, WindowChrome,
};
use i_slint_core::InternalToken;
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::input::{FocusReason, TouchPhase};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{Flickable, ScrollBehavior, TextInput};
use i_slint_core::lengths::{LogicalEdges, LogicalPoint, LogicalRect};
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{
    ComponentHandle, Image, LogicalPosition, LogicalSize, ModelRc, Rgb8Pixel, SharedPixelBuffer,
    SharedString, VecModel,
};
use std::{
    cell::Cell,
    ops::{ControlFlow, Range},
    rc::Rc,
};

const WIDTH: u32 = 390;
const HEIGHT: u32 = 844;
/// What an iPhone's status bar takes, and the bar at the end of its screen.
const TOP: u32 = 59;
const END: u32 = 34;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The app on a phone's screen, with one account.
struct Phone {
    app: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    width: u32,
    height: u32,
}

impl Phone {
    /// An iPhone held upright.
    fn new() -> Self {
        let system = LogicalEdges::new(TOP as f32, END as f32, 0.0, 0.0);
        Self::of_size(WIDTH, HEIGHT, system)
    }

    /// A small Android phone held sideways, with a line for gestures.
    fn small_and_turned() -> Self {
        Self::of_size(640, 360, LogicalEdges::new(24.0, 24.0, 0.0, 0.0))
    }

    /// `system` is what the system's own bars and the screen's corners take.
    fn of_size(width: u32, height: u32, system: LogicalEdges) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.global::<MotionSettings>().set_enabled(false);
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
            id: 1,
            email: "person@example.com".into(),
            ..Default::default()
        }])));
        app.set_active_view("mail".into());
        app.show().unwrap();
        WindowInner::from_pub(app.window()).set_window_item_safe_area(system);
        Self {
            app,
            window,
            width,
            height,
        }
    }

    /// What is on the screen. A view tells the window what it shows a frame
    /// after it shows it.
    fn picture(&self) -> Picture {
        let mut pixels = vec![Rgb8Pixel::default(); (self.width * self.height) as usize];
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, self.width as usize);
            });
        }
        Picture(pixels)
    }

    /// Opens a keyboard of that height, or closes it with 0, and waits until
    /// the page has scrolled to the field with the cursor.
    fn keyboard(&self, height: u32) {
        self.app.window().set_virtual_keyboard(
            LogicalPosition::new(0.0, (self.height - height) as f32),
            LogicalSize::new(self.width as f32, height as f32),
            InternalToken,
        );
        self.settle();
    }

    /// Draws until nothing on the page moves by itself any more.
    fn settle(&self) {
        for _ in 0..100 {
            self.picture();
            if !self.app.window().has_active_animations() {
                break;
            }
        }
    }

    /// Opens Android's own keyboard as high as it is on a small phone held
    /// sideways, and says where it starts.
    fn keyboard_of_android(&self) -> f32 {
        const HEIGHT: u32 = 239;
        self.keyboard(HEIGHT);
        (self.height - HEIGHT) as f32
    }

    /// Opens a reply, which starts with the cursor in its text.
    fn reply(&self) -> ComposerUi<'_> {
        let composer = self.app.global::<ComposerUi>();
        composer.set_mode("reply".into());
        composer.set_to("Ann <ann@example.com>".into());
        composer.set_openings(composer.get_openings().wrapping_add(1));
        composer.set_open(true);
        self.picture();
        composer
    }

    /// Types a key where the cursor is.
    fn type_key(&self, key: &str) {
        let text = SharedString::from(key);
        let window = self.app.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.picture();
    }

    /// Shows that many messages, from "Sender 0" on.
    fn show_messages(&self, count: i32) {
        let emails: Vec<_> = (0..count)
            .map(|id| EmailRow {
                id,
                sender: format!("Sender {id}").into(),
                subject: "Subject".into(),
                ..Default::default()
            })
            .collect();
        let entries: Vec<_> = emails
            .iter()
            .map(|email| MailListEntry {
                email_index: email.id,
                email: email.clone(),
                ..Default::default()
            })
            .collect();
        // Mail of one account, whose name no row tells.
        self.app.set_mail_spans_accounts(false);
        self.app.set_emails(ModelRc::new(VecModel::from(emails)));
        self.app
            .set_mail_list_entries(ModelRc::new(VecModel::from(entries)));
        self.picture();
    }

    /// The first element that shows and whose accessible label is `wanted`.
    fn item_with(&self, wanted: impl FnMut(&str) -> bool) -> Option<ItemRc> {
        self.shown(AccessibleStringProperty::Label, wanted)
    }

    /// The first element that shows and whose accessible `property` is `wanted`.
    fn shown(
        &self,
        property: AccessibleStringProperty,
        mut wanted: impl FnMut(&str) -> bool,
    ) -> Option<ItemRc> {
        let inner = WindowInner::from_pub(self.app.window());
        ItemRc::new_root(inner.component()).visit_descendants(|item| {
            let value = item.accessible_string_property(property);
            if item.is_visible() && value.is_some_and(|value| wanted(&value)) {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
    }

    /// The element with this accessible label. Fails with what shows instead.
    fn item(&self, label: &str) -> ItemRc {
        self.item_with(|shown| shown == label).unwrap_or_else(|| {
            let mut labels = Vec::new();
            self.item_with(|shown| {
                labels.push(shown.to_owned());
                false
            });
            panic!("nothing shown is called {label:?}, but there are {labels:?}")
        })
    }

    /// The text field with this accessible label, which the text above it has too.
    /// It can be scrolled out of view.
    fn field(&self, label: &str) -> ItemRc {
        let inner = WindowInner::from_pub(self.app.window());
        ItemRc::new_root(inner.component())
            .visit_descendants(|item| {
                let name = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.downcast::<TextInput>().is_some() && name.is_some_and(|name| name == label)
                {
                    ControlFlow::Break(item.clone())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_or_else(|| panic!("no field called {label:?}"))
    }

    /// The part of the screen that the scroll view takes which has the element
    /// with this accessible label in it.
    fn scrolls_in(&self, label: &str) -> LogicalRect {
        scroll_view_of(&self.item(label)).unwrap_or_else(|| panic!("{label:?} doesn't scroll"))
    }

    /// From which side to which that is.
    fn scrolls_across(&self, label: &str) -> Range<f32> {
        let place = self.scrolls_in(label);
        place.min_x()..place.max_x()
    }

    /// What is called `label` goes along with a finger that comes down at
    /// `from` and moves up by `by`. The finger takes it back too.
    fn assert_scrolls(&self, from: (f32, f32), by: f32, label: &str) {
        let before = self.place_of(label).start;
        let touch = |moved: f32, phase| {
            self.app
                .window()
                .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                    id: 0,
                    position: LogicalPoint::new(from.0, from.1 - moved),
                    phase,
                    event_time: None,
                    history: Default::default(),
                }));
        };
        touch(0.0, TouchPhase::Started);
        for step in 1..=10 {
            touch(by * step as f32 / 10.0, TouchPhase::Moved);
        }
        let after = self.place_of(label).start;
        touch(0.0, TouchPhase::Moved);
        touch(0.0, TouchPhase::Cancelled);
        assert!(
            after < before - by / 2.0,
            "with a finger at {from:?} {label:?} went from {before} to {after}"
        );
    }

    /// The scroll view that `label` is in and that has more than shows.
    fn scrolling_with(&self, label: &str) -> ItemRc {
        self.settle();
        scrolling_around(&self.item(label))
            .unwrap_or_else(|| panic!("all of the page with {label:?} shows"))
    }

    /// The scroll view in what is called `label` that has more than shows.
    fn scrolling_in(&self, label: &str) -> ItemRc {
        self.settle();
        self.item(label)
            .visit_descendants(|item| match item.is_visible() && has_more(item) {
                true => ControlFlow::Break(item.clone()),
                false => ControlFlow::Continue(()),
            })
            .unwrap_or_else(|| panic!("all of {label:?} shows"))
    }

    /// Scrolls that view so far down from its top.
    fn scroll_to(&self, view: &ItemRc, down: f32) {
        let to = LogicalPosition::new(0.0, down);
        let scroll = view.downcast::<Flickable>().unwrap();
        scroll
            .as_pin_ref()
            .scroll_to(view, to, ScrollBehavior::Instant);
        self.settle();
    }

    fn scroll_away(&self, view: &ItemRc) {
        self.scroll_to(view, 150.0);
        let away = scrolled(view);
        assert!(away < -40.0, "a page scrolls to {away}");
    }

    /// Scrolls what `label` is in away from its top, and where it is after `asked`.
    fn scrolled_after(&self, label: &str, asked: impl FnOnce()) -> f32 {
        let view = self.scrolling_with(label);
        self.scroll_away(&view);
        asked();
        self.settle();
        scrolled(&view)
    }

    /// From where to where the element with this accessible label goes.
    fn place_of(&self, label: &str) -> Range<f32> {
        place(&self.item(label))
    }

    fn end_of(&self, label: &str) -> f32 {
        self.place_of(label).end
    }
}

/// From where to where an element goes.
fn place(item: &ItemRc) -> Range<f32> {
    let geometry = item.geometry();
    let start = item.map_to_window(geometry.origin).y;
    start..start + geometry.height()
}

/// Where the outermost scroll view around an element is.
fn scroll_view_of(item: &ItemRc) -> Option<LogicalRect> {
    let mut item = Some(item.clone());
    let mut place = None;
    while let Some(around) = item {
        if around.downcast::<Flickable>().is_some() {
            let geometry = around.geometry();
            place = Some(LogicalRect::new(
                around.map_to_window(geometry.origin),
                geometry.size,
            ));
        }
        item = around.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    place
}

/// Whether an element is a scroll view that has more than shows.
fn has_more(item: &ItemRc) -> bool {
    item.downcast::<Flickable>().is_some_and(|view| {
        view.as_pin_ref().content_height().get() > item.geometry().height() + 1.0
    })
}

/// The innermost scroll view around an element that has more than shows.
fn scrolling_around(item: &ItemRc) -> Option<ItemRc> {
    let mut item = Some(item.clone());
    while let Some(around) = item {
        if has_more(&around) {
            return Some(around);
        }
        item = around.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    None
}

/// Where a scroll view has its content, from 0 at its top.
fn scrolled(view: &ItemRc) -> f32 {
    let view = view.downcast::<Flickable>().unwrap();
    view.as_pin_ref().content_y().get()
}

struct Picture(Vec<Rgb8Pixel>);

impl Picture {
    /// The page's own ground at the screen's edge.
    fn at(&self, y: u32) -> Rgb8Pixel {
        self.0[(y * WIDTH + 2) as usize]
    }

    /// The page has one ground on both sides of where the system's bars end.
    fn assert_goes_on(&self, page: &str) {
        assert_eq!(
            self.at(TOP - 2),
            self.at(TOP + 2),
            "{page}, behind the status bar"
        );
        assert_eq!(
            self.at(HEIGHT - 2),
            self.at(HEIGHT - END - 4),
            "{page}, behind the bar at the screen's end"
        );
    }

    /// How much of the page shows behind the bar at the screen's end.
    fn behind_the_bar(&self) -> u8 {
        let ground = self.at(HEIGHT - 2);
        let bar = &self.0[((HEIGHT - END) * WIDTH) as usize..];
        bar.iter().map(|shown| apart(*shown, ground)).max().unwrap()
    }
}

fn apart(one: Rgb8Pixel, other: Rgb8Pixel) -> u8 {
    let [red, green, blue] = [
        one.r.abs_diff(other.r),
        one.g.abs_diff(other.g),
        one.b.abs_diff(other.b),
    ];
    red.max(green).max(blue)
}

#[test]
fn a_page_goes_on_behind_the_systems_bars() {
    let phone = Phone::new();
    for view in ["mail", "calendar", "files", "contacts", "settings"] {
        phone.app.set_active_view(view.into());
        phone.picture().assert_goes_on(view);
    }

    phone.app.set_active_view("mail".into());
    let composer = phone.app.global::<ComposerUi>();
    composer.set_open(true);
    let page = phone.picture();
    page.assert_goes_on("the composer");

    composer.set_send_check("subject".into());
    composer.set_send_check_open(true);
    let asked = phone.picture();
    asked.assert_goes_on("a question in the composer");
    assert_ne!(
        asked.at(TOP - 2),
        page.at(TOP - 2),
        "a question dims the strip behind the status bar"
    );
    assert_ne!(
        asked.at(HEIGHT - 2),
        page.at(HEIGHT - 2),
        "and the one at the screen's end"
    );
    phone.app.hide().unwrap();
}

/// The bar at the screen's end has buttons on many Android phones. The page
/// fades behind them, and all of it shows behind a line for gestures.
#[test]
fn a_page_fades_behind_androids_buttons() {
    let phone = Phone::new();
    let app = &phone.app;
    app.set_active_view("settings".into());
    let everywhere_else = phone.picture().behind_the_bar();
    assert!(everywhere_else > 100, "the page shows by {everywhere_else}");

    let has_buttons = Rc::new(Cell::new(false));
    let shown = has_buttons.clone();
    app.global::<WindowChrome>()
        .on_end_has_buttons(move || shown.get());
    // Android's bar has another height with buttons than with gestures, and
    // the window asks as it changes.
    let bar_of = |height: u32| {
        let system = LogicalEdges::new(TOP as f32, height as f32, 0.0, 0.0);
        WindowInner::from_pub(app.window()).set_window_item_safe_area(system);
        phone.picture()
    };
    bar_of(END - 10);
    assert_eq!(bar_of(END).behind_the_bar(), everywhere_else);
    has_buttons.set(true);
    bar_of(END - 10);
    let page = bar_of(END);
    let buttons = page.behind_the_bar();
    assert!(
        (everywhere_else / 10..=everywhere_else / 4).contains(&buttons),
        "the page shows by {buttons} behind buttons, and by {everywhere_else} without them"
    );

    app.invoke_swiped_from_edge();
    let dimmed = phone.picture();
    let beside = |picture: &Picture, y: u32| picture.0[(y * WIDTH + WIDTH - 2) as usize];
    let above = HEIGHT - END - 4;
    assert_ne!(
        beside(&page, above),
        beside(&dimmed, above),
        "an open drawer dims the page beside it"
    );
    for picture in [page, dimmed] {
        let (page, ground) = (beside(&picture, above), beside(&picture, HEIGHT - 2));
        assert!(
            apart(page, ground) <= 2,
            "the page is {page:?}, and its buttons stand on {ground:?}"
        );
    }
    app.hide().unwrap();
}

/// A tablet held upright has a phone's drawer, and none when it is turned.
#[test]
fn a_turned_tablets_buttons_stand_on_a_page_that_isnt_dimmed() {
    const SHORT: u32 = 800;
    const LONG: u32 = 1280;
    let tablet = Phone::of_size(SHORT, LONG, LogicalEdges::new(24.0, 48.0, 0.0, 0.0));
    let app = &tablet.app;
    app.global::<WindowChrome>().on_end_has_buttons(|| true);
    // The bar, and the page above it, at the screen's other side.
    let end_of_page = |tablet: &Phone| {
        let Picture(shown) = tablet.picture();
        let row = |up: u32| shown[((tablet.height - up) * tablet.width - 2) as usize];
        (row(1), row(60))
    };
    let (_, page) = end_of_page(&tablet);
    app.invoke_swiped_from_edge();
    let (bar, dimmed) = end_of_page(&tablet);
    assert!(
        apart(page, dimmed) > 40 && apart(bar, dimmed) <= 16,
        "beside its drawer the page goes from {page:?} to {dimmed:?}, over {bar:?}"
    );

    app.window().set_size(slint::PhysicalSize::new(LONG, SHORT));
    let turned = Phone {
        width: LONG,
        height: SHORT,
        ..tablet
    };
    let (bar, page) = end_of_page(&turned);
    assert!(
        apart(bar, page) <= 16,
        "the page is {page:?}, and its buttons stand on {bar:?}"
    );
    turned.app.hide().unwrap();
}

#[test]
fn send_and_a_forms_buttons_stay_above_the_keyboard() {
    const KEYBOARD: u32 = 301;
    let above = (HEIGHT - KEYBOARD) as f32;
    let phone = Phone::new();

    let composer = phone.app.global::<ComposerUi>();
    composer.set_open(true);
    phone.picture();
    let at_rest = phone.end_of("Send");
    assert!(
        at_rest > above && at_rest <= (HEIGHT - END) as f32,
        "Send stands at the page's end, at {at_rest}"
    );
    phone.keyboard(KEYBOARD);
    let typing = phone.end_of("Send");
    assert!(
        typing <= above,
        "Send ends at {typing}, under a keyboard from {above}"
    );
    phone.keyboard(0);
    assert_eq!(phone.end_of("Send"), at_rest);
    composer.set_open(false);

    let search = phone.app.global::<SavedSearchUi>();
    search.set_stage("save".into());
    phone.keyboard(KEYBOARD);
    let save = phone.end_of("Save");
    assert!(
        save <= above,
        "Save ends at {save}, under a keyboard from {above}"
    );
    phone.app.hide().unwrap();
}

/// A phone held sideways has room for little more than its keyboard, and a
/// field without any room loses the cursor.
#[test]
fn a_message_can_be_written_on_a_phone_held_sideways() {
    const TEXT: &str = "Write your message…";
    let phone = Phone::of_size(HEIGHT, WIDTH, LogicalEdges::new(0.0, 21.0, 59.0, 59.0));
    let composer = phone.reply();
    let at_rest = phone.end_of("Send");
    phone.place_of("Close");

    phone.keyboard(200);
    phone.type_key("a");
    assert_eq!(composer.get_body(), "a");
    let (subject, text, send) = (
        phone.place_of("Subject"),
        phone.place_of(TEXT),
        phone.place_of("Send"),
    );
    assert!(
        subject.start >= 0.0 && subject.end <= text.start,
        "the last row shows above the text, at {subject:?} over {text:?}"
    );
    assert!(
        text.start + 40.0 <= send.start && send.end <= (phone.height - 200) as f32,
        "two lines of text at {text:?} and Send at {send:?} show above the keyboard"
    );
    let above = phone.item_with(|label| label == "Close");
    assert!(above.is_none(), "the rows above are out of view");

    phone.keyboard(0);
    assert_eq!(phone.end_of("Send"), at_rest);
    phone.place_of("Close");
    phone.app.hide().unwrap();
}

/// A small Android phone held sideways has less than 100 px left beside its
/// keyboard.
#[test]
fn send_stays_above_a_small_phones_keyboard() {
    let phone = Phone::small_and_turned();
    let composer = phone.reply();
    let above = phone.keyboard_of_android();
    phone.type_key("a");
    assert_eq!(composer.get_body(), "a");
    let (text, send) = (
        phone.place_of("Write your message…"),
        phone.place_of("Send"),
    );
    assert!(
        text.start + 36.0 <= send.start && send.end <= above,
        "a line of the text at {text:?} and Send at {send:?} show above {above}"
    );
    phone.app.hide().unwrap();
}

#[test]
fn an_events_field_stays_above_a_small_phones_keyboard() {
    let phone = Phone::small_and_turned();
    phone.app.set_active_view("calendar".into());
    phone.app.set_calendar_editor_open(true);
    phone.picture();
    let above = phone.keyboard_of_android();
    phone.type_key("a");
    assert_eq!(phone.app.get_calendar_event_title(), "a");
    let title = phone.place_of("Event title");
    let shown = phone.scrolls_in("Event title");
    assert!(
        title.start >= shown.min_y() && title.end <= shown.max_y().min(above),
        "the title at {title:?} is in view in {shown:?} and above {above}"
    );
    phone.app.hide().unwrap();
}

/// The forms of Settings and of Files scroll with their title and their buttons,
/// so the field being filled in has room.
#[test]
fn a_forms_field_stays_above_a_small_phones_keyboard() {
    let phone = Phone::small_and_turned();
    let stays_above = |label: &str| {
        phone.picture();
        let field = phone.field(label);
        field.try_scroll_into_visible(ScrollBehavior::Instant);
        WindowInner::from_pub(phone.app.window()).set_focus_item(
            &field,
            true,
            FocusReason::PointerClick,
        );
        phone.picture();
        let above = phone.keyboard_of_android();
        let at = place(&phone.field(label));
        let shown = scroll_view_of(&phone.field(label)).expect("the form scrolls");
        assert!(
            at.start >= shown.min_y() && at.end <= shown.max_y().min(above),
            "{label} at {at:?} is in view in {shown:?} and above {above}"
        );
        phone.type_key("a");
    };

    phone.app.set_active_view("files".into());
    phone.app.global::<FilesUi>().set_setup_open(true);
    stays_above("Storage URL");
    assert_eq!(phone.app.global::<FilesUi>().get_endpoint(), "a");
    phone.app.global::<FilesUi>().set_setup_open(false);
    phone.keyboard(0);

    phone.app.invoke_open_settings();
    phone.app.set_account_form_open(true);
    stays_above("Password or app password");
    assert_eq!(phone.app.get_account_password(), "a");
    phone.app.set_account_form_open(false);
    phone.keyboard(0);

    phone.app.set_settings_tab("Accounts".into());
    phone.picture();
    // It is further down the page than such a screen shows.
    let inner = WindowInner::from_pub(phone.app.window());
    let _ = ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if label.as_deref() != Some("Add Gmail") {
            return ControlFlow::Continue(());
        }
        item.accessible_action(&AccessibilityAction::Default);
        ControlFlow::Break(())
    });
    phone.picture();
    let link = phone.place_of("How to get an app password");
    let field = phone.place_of("Email address");
    assert!(
        link.end <= field.start,
        "the link at {link:?} is above the first field at {field:?}"
    );
    stays_above("Google app password");
    assert_eq!(phone.app.get_account_password(), "a");
    phone.app.hide().unwrap();
}

/// What a search finds first shows beside the field, so it can be chosen
/// without closing the keyboard.
#[test]
fn a_searchs_first_match_stays_above_a_small_phones_keyboard() {
    let phone = Phone::small_and_turned();
    // `name_end` is how far down in its row the name ends.
    let shows = |label: &str, name_end: f32, above: f32| {
        let (row, list) = (phone.place_of(label), phone.scrolls_in(label));
        let end = row.start + name_end;
        assert!(
            row.start >= list.min_y() && end <= list.max_y().min(above),
            "the name in {row:?} ends at {end}, in view in {list:?} and above {above}"
        );
    };

    let folders = phone.app.global::<MovePickerUi>();
    folders.set_rows(ModelRc::new(VecModel::from(vec![MoveTargetRow {
        key: 1,
        kind: "folder".into(),
        label: "Receipts".into(),
        ..Default::default()
    }])));
    folders.set_open(true);
    phone.picture();
    let above = phone.keyboard_of_android();
    phone.type_key("r");
    assert_eq!(folders.get_query(), "r");
    shows("Receipts", 31.0, above);
    folders.set_open(false);
    phone.keyboard(0);

    phone.app.on_search_mail_labels({
        let app = phone.app.as_weak();
        move |_| {
            let trips = MailLabelRow {
                name: "Trips".into(),
                account_name: "person@example.com".into(),
                ..Default::default()
            };
            app.unwrap()
                .global::<ReaderUi>()
                .set_mail_label_results(ModelRc::new(VecModel::from(vec![trips])));
        }
    });
    phone.show_messages(1);
    for button in ["Sender 0, Subject", "Manage labels"] {
        phone
            .item(button)
            .accessible_action(&AccessibilityAction::Default);
        phone.picture();
    }
    phone.keyboard_of_android();
    phone.type_key("t");
    shows("Trips, person@example.com", 24.0, above);
    phone.type_key(&SharedString::from(Key::Escape));
    phone.keyboard(0);

    let people = phone.app.global::<CompanyDirectory>();
    people.set_accounts(ModelRc::new(VecModel::from(vec![
        "one@example.com".into(),
        "two@example.com".into(),
    ])));
    people.set_connected(true);
    people.set_status(DirectoryStatus::Ready);
    people.set_rows(ModelRc::new(VecModel::from(vec![DirectoryRow {
        name: "Ann".into(),
        email: "ann@example.com".into(),
        detail: "Sales".into(),
        ..Default::default()
    }])));
    people.set_account_id(1);
    phone.picture();
    phone.keyboard_of_android();
    phone.type_key("a");
    assert_eq!(people.get_query(), "a");
    shows("Ann, ann@example.com, Sales", 26.0, above);
    phone.app.hide().unwrap();
}

/// A label's row has its name and its account in it, one under the other, and
/// it grows with the text.
#[test]
fn a_labels_row_is_as_high_as_its_two_lines() {
    let phone = Phone::new();
    let trips = MailLabelRow {
        name: "Trips".into(),
        account_name: "Ann's work".into(),
        ..Default::default()
    };
    phone
        .app
        .global::<ReaderUi>()
        .set_mail_label_results(ModelRc::new(VecModel::from(vec![trips])));
    phone.show_messages(1);
    for button in ["Sender 0, Subject", "Manage labels"] {
        phone
            .item(button)
            .accessible_action(&AccessibilityAction::Default);
        phone.picture();
    }
    // An iPhone's own size, and the largest that Settings makes of it.
    for size in [17.0, 17.0 * 1.5] {
        phone.app.set_interface_text_size(size);
        phone.picture();
        let row = phone.place_of("Trips, Ann's work");
        let (name, account) = (phone.place_of("Trips"), phone.place_of("Ann's work"));
        assert!(
            name.start >= row.start + 4.0 && account.end <= row.end - 4.0,
            "{name:?} and {account:?} have room in {row:?} at {size} px"
        );
    }
    phone.app.hide().unwrap();
}

/// A message's menu fills a small phone's screen. Three buttons are at the
/// screen's end there, which take the presses.
#[test]
fn a_menus_last_entry_stays_above_androids_buttons() {
    let phone = Phone::of_size(360, 640, LogicalEdges::new(24.0, 48.0, 0.0, 0.0));
    phone.show_messages(1);
    for button in ["Sender 0, Subject", "More message actions"] {
        phone
            .item(button)
            .accessible_action(&AccessibilityAction::Default);
        phone.picture();
    }
    let inner = WindowInner::from_pub(phone.app.window());
    let popups = inner.active_popups();
    let menu = popups.last().expect("the menu is open");
    let PopupWindowLocation::ChildWindow(origin) = menu.location else {
        panic!("it is a window of its own");
    };
    let height = ItemRc::new_root(menu.component.clone()).geometry().height();
    let end = origin.y + height;
    assert!(
        height > 300.0 && origin.y >= 24.0 && end <= 592.0,
        "the menu goes from {} to {end}",
        origin.y
    );
    drop(popups);
    phone.app.hide().unwrap();
}

/// The rows and the fields stand in from the screen's sides. A finger that
/// comes down beside them scrolls them too.
#[test]
fn a_page_scrolls_from_the_screens_very_side() {
    const ACROSS: Range<f32> = 0.0..WIDTH as f32;
    const SIDES: [f32; 2] = [2.0, WIDTH as f32 - 2.0];
    let phone = Phone::new();
    let app = &phone.app;
    let from_the_side = |label: &str| {
        phone.picture();
        let across = phone.scrolls_across(label);
        assert_eq!(across.start, 0.0, "{label}");
        across.end
    };

    phone.show_messages(40);
    assert_eq!(phone.scrolls_across("Sender 1, Subject"), ACROSS);
    for side in SIDES {
        phone.assert_scrolls((side, 600.0), 200.0, "Sender 6, Subject");
    }

    // The drawers, which leave some of the page beside them.
    let drawer = |label: &str| {
        app.invoke_swiped_from_edge();
        let end = from_the_side(label);
        assert!(
            end > 200.0 && end < ACROSS.end,
            "{label} scrolls up to {end}"
        );
    };
    app.set_sidebar_rows(ModelRc::new(VecModel::from(vec![SidebarRow {
        kind: SidebarRowKind::Folder,
        mailbox: MailboxRow {
            label: "Trips".into(),
            is_selectable: true,
            ..Default::default()
        },
        show_row: true,
        ..Default::default()
    }])));
    drawer("Trips");

    let files = app.global::<FilesUi>();
    app.set_active_view("files".into());
    files.set_rows(ModelRc::new(VecModel::from(vec![FileRow {
        name: "Plan.pdf".into(),
        detail: "Ann".into(),
        attachment: true,
        ..Default::default()
    }])));
    assert_eq!(from_the_side("Plan.pdf, Ann"), ACROSS.end);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        name: "Work".into(),
        email: "person@example.com".into(),
        ..Default::default()
    }])));
    drawer("Work");
    files.set_navigation_open(false);

    app.set_active_view("contacts".into());
    app.set_contacts(ModelRc::new(VecModel::from(vec![ContactRow {
        id: 1,
        name: "Ann".into(),
        ..Default::default()
    }])));
    assert_eq!(from_the_side("Open Ann"), ACROSS.end);

    let lunch = CalendarEventRow {
        id: 1,
        title: "Lunch".into(),
        account: "person@example.com".into(),
        description: "Bring a map.\n".repeat(80).into(),
        ..Default::default()
    };
    app.set_active_view("calendar".into());
    app.set_calendar_view_mode("month".into());
    app.set_calendar_selected_day_events(ModelRc::new(VecModel::from(vec![lunch.clone()])));
    assert_eq!(from_the_side("View details for Lunch"), ACROSS.end);
    app.set_calendar_editor_open(true);
    phone.keyboard(301);
    assert_eq!(from_the_side("LOCATION"), ACROSS.end);
    for side in SIDES {
        phone.assert_scrolls((side, 350.0), 60.0, "LOCATION");
    }
    phone.keyboard(0);
    app.set_calendar_editor_open(false);
    app.set_calendar_reveal_event(lunch);
    app.set_calendar_reveal_request(1);
    assert_eq!(from_the_side("ACCOUNT"), ACROSS.end);
    for side in SIDES {
        phone.assert_scrolls((side, 600.0), 60.0, "ACCOUNT");
    }

    let import = app.global::<AccountImport>();
    import.set_accounts(ModelRc::new(VecModel::from(vec![ImportAccountRow {
        email: "ann@example.com".into(),
        ..Default::default()
    }])));
    import.set_stage("review".into());
    import.set_open(true);
    assert_eq!(from_the_side("Import ann@example.com"), ACROSS.end);
    phone.app.hide().unwrap();
}

/// A tap on the tab that is open takes its page back to its top, and so does one
/// on an iPhone's status bar. That one also does it for a page that lies over the tabs.
#[test]
fn a_tap_takes_a_page_back_to_its_top() {
    let phone = Phone::new();
    let app = &phone.app;
    let status_bar = || app.invoke_status_bar_tapped(22.0);
    let goes_up = |label: &str| {
        let place = phone.scrolled_after(label, status_bar);
        assert_eq!(place, 0.0, "the page with {label:?} after a tap at the top");
    };
    let tab = |name: &str, label: &str| {
        let place = phone.scrolled_after(label, || {
            let tab = phone.shown(AccessibleStringProperty::Id, |id| id == name);
            let tab = tab.unwrap_or_else(|| panic!("no tab called {name}"));
            tab.accessible_action(&AccessibilityAction::Default);
        });
        assert_eq!(place, 0.0, "the page with {label:?} after a tap on {name}");
        goes_up(label);
    };

    phone.show_messages(40);
    tab("mobile-nav-mail", "Sender 0, Subject");

    app.set_active_view("files".into());
    let files = (0..40).map(|id| FileRow {
        name: format!("Plan {id}.pdf").into(),
        detail: "Ann".into(),
        attachment: true,
        ..Default::default()
    });
    app.global::<FilesUi>()
        .set_rows(ModelRc::new(VecModel::from_iter(files)));
    tab("mobile-nav-files", "Plan 0.pdf, Ann");
    let transfers = app.global::<FilesUi>();
    transfers.set_operations(ModelRc::new(VecModel::from_iter((0..40).map(|id| {
        OperationRow {
            id: id.to_string().into(),
            action: "upload".into(),
            name: format!("Photo {id}.jpg").into(),
            state: "completed".into(),
            ..Default::default()
        }
    }))));
    transfers.set_transfers_open(true);
    tab("mobile-nav-files", "Photo 0.jpg");
    transfers.set_transfers_open(false);

    app.set_active_view("contacts".into());
    let people = (0..40).map(|id| ContactRow {
        id: id + 1,
        name: format!("Ann {id}").into(),
        ..Default::default()
    });
    app.set_contacts(ModelRc::new(VecModel::from_iter(people)));
    tab("mobile-nav-contacts", "Open Ann 0");
    let addresses = vec![ContactValueRow::default(); 10];
    app.set_contact_emails(ModelRc::new(VecModel::from(addresses)));
    app.set_contact_has_selection(true);
    app.invoke_show_contact_editor();
    goes_up("FIRST NAME");

    let lunch = |id: i32| CalendarEventRow {
        id: id + 1,
        title: format!("Lunch {id}").into(),
        account: "person@example.com".into(),
        description: "Bring a map.\n".repeat(80).into(),
        ..Default::default()
    };
    app.set_active_view("calendar".into());
    app.set_calendar_view_mode("month".into());
    let day = VecModel::from_iter((0..20).map(lunch));
    app.set_calendar_selected_day_events(ModelRc::new(day));
    tab("mobile-nav-calendar", "View details for Lunch 0");
    app.set_calendar_reveal_event(lunch(0));
    app.set_calendar_reveal_request(1);
    goes_up("ACCOUNT");
    phone.type_key(&SharedString::from(Key::Escape));
    app.set_calendar_editor_open(true);
    phone.keyboard(301);
    goes_up("LOCATION");
    phone.keyboard(0);
    app.set_calendar_editor_open(false);

    app.invoke_open_settings();
    let settings = "Manage appearance, privacy, and synchronization.";
    goes_up(settings);
    // A question lies over the page, which stays as it is until it is answered.
    app.global::<AutoReplies>().set_question_open(true);
    let place = phone.scrolled_after(settings, status_bar);
    assert!(place < -40.0, "the page under a question went to {place}");
    app.global::<AutoReplies>().set_question_open(false);
    // Its other pages that don't show stay where they are.
    app.set_settings_tab("Accounts".into());
    let accounts = phone.scrolling_with(
        "Manage connected mailboxes and add providers. Drag an account to change its order everywhere.",
    );
    phone.scroll_away(&accounts);
    app.set_settings_tab("General".into());
    goes_up(settings);
    assert!(scrolled(&accounts) < -40.0, "a page that doesn't show");

    app.set_active_view("mail".into());
    phone.settle();
    let tabs = app.global::<TabsUi>();
    tabs.set_rows(ModelRc::new(VecModel::from_iter((0..20).map(|id| {
        TabRow {
            id,
            workspace: "mail".into(),
            title: format!("Trip {id}").into(),
            ..Default::default()
        }
    }))));
    tabs.set_enabled(true);
    tabs.set_compact(true);
    tabs.set_overview_open(true);
    goes_up("Trip 0");
    tabs.set_overview_open(false);
    tabs.set_enabled(false);
    let folders = app.global::<MovePickerUi>();
    folders.set_rows(ModelRc::new(VecModel::from_iter((0..40).map(|key| {
        MoveTargetRow {
            key,
            kind: "folder".into(),
            label: format!("Receipts {key}").into(),
            ..Default::default()
        }
    }))));
    folders.set_open(true);
    goes_up("Receipts 0");
    folders.set_open(false);
    phone.settle();

    app.global::<ReaderUi>().set_text_mode(true);
    phone
        .item("Sender 0, Subject")
        .accessible_action(&AccessibilityAction::Default);
    let attached = (0..30).map(|id| MailAttachment {
        id: id.to_string().into(),
        name: format!("File {id}.pdf").into(),
        detail: "PDF".into(),
        kind: "pdf".into(),
        ..Default::default()
    });
    let attachments = app.global::<MailAttachments>();
    attachments.set_rows(ModelRc::new(VecModel::from_iter(attached)));
    goes_up("File 0.pdf");

    // A preview lies over the message, which stays as it is.
    let message = phone.scrolling_with("File 0.pdf");
    phone.scroll_away(&message);
    let text = "Bring a map.\n".repeat(80);
    attachments.set_name("Map".into());
    attachments.set_text(text.clone().into());
    attachments.set_open(true);
    goes_up(&text);
    let page = SharedPixelBuffer::<Rgb8Pixel>::new(100, 600);
    attachments.set_image(Image::from_rgb8(page));
    attachments.set_pages(1);
    attachments.set_is_image(true);
    let document = phone.scrolling_in("Map");
    phone.scroll_away(&document);
    status_bar();
    phone.settle();
    assert_eq!(scrolled(&document), 0.0, "the page of a document");
    attachments.set_open(false);
    assert!(scrolled(&message) < -40.0, "the message under a preview");

    let composer = phone.reply();
    composer.set_editor_content_height(2000.0);
    let written = "Write your message…";
    goes_up(written);
    composer.set_send_check("subject".into());
    composer.set_send_check_open(true);
    let place = phone.scrolled_after(written, status_bar);
    assert!(
        place < -40.0,
        "the message under a question went to {place}"
    );
    app.hide().unwrap();
}

/// An iPad shows a list beside what is open from it, and a tap on its status bar means
/// the one below it. A message being written lies over all of them.
#[test]
fn a_tap_on_an_ipads_status_bar_means_what_is_below_it() {
    let pad = Phone::of_size(1376, 1032, LogicalEdges::new(32.0, 20.0, 0.0, 0.0));
    let app = &pad.app;
    // Taps above each of them, and only that one goes to its top.
    let each_alone = |labels: &[&str]| {
        let views: Vec<_> = labels
            .iter()
            .map(|label| pad.scrolling_with(label))
            .collect();
        for (below, wanted) in views.iter().zip(labels) {
            for view in &views {
                pad.scroll_away(view);
            }
            let left = below.map_to_window(below.geometry().origin).x;
            let middle = left + below.geometry().width() / 2.0;
            app.invoke_status_bar_tapped(middle);
            pad.settle();
            for (view, label) in views.iter().zip(labels) {
                let place = scrolled(view);
                assert_eq!(
                    place == 0.0,
                    label == wanted,
                    "{label:?} is at {place} after a tap above {wanted:?}, at {middle}"
                );
            }
        }
        for view in &views {
            pad.scroll_to(view, 0.0);
        }
    };

    app.set_sidebar_rows(ModelRc::new(VecModel::from_iter((0..60).map(|id| {
        SidebarRow {
            kind: SidebarRowKind::Folder,
            mailbox: MailboxRow {
                label: format!("Trip {id}").into(),
                is_selectable: true,
                ..Default::default()
            },
            show_row: true,
            ..Default::default()
        }
    }))));
    pad.show_messages(40);
    each_alone(&["Trip 0", "Sender 0, Subject"]);
    app.global::<ReaderUi>().set_text_mode(true);
    app.set_has_selected(true);
    let attached = (0..60).map(|id| MailAttachment {
        id: id.to_string().into(),
        name: format!("File {id}.pdf").into(),
        detail: "PDF".into(),
        kind: "pdf".into(),
        ..Default::default()
    });
    app.global::<MailAttachments>()
        .set_rows(ModelRc::new(VecModel::from_iter(attached)));
    let mail = ["Trip 0", "Sender 0, Subject", "File 0.pdf"];
    each_alone(&mail);

    let covered = mail.map(|label| pad.scrolling_with(label));
    let composer = pad.reply();
    composer.set_editor_content_height(2000.0);
    let written = pad.scrolling_with("Write your message…");
    for view in covered.iter().chain([&written]) {
        pad.scroll_away(view);
    }
    app.invoke_status_bar_tapped(22.0);
    pad.settle();
    assert_eq!(scrolled(&written), 0.0, "the message being written");
    for (view, label) in covered.iter().zip(mail) {
        assert!(scrolled(view) < -40.0, "{label:?} is behind it");
        pad.scroll_to(view, 0.0);
    }
    composer.set_open(false);

    // Here a message takes the place of its list, which stays where it was scrolled to.
    app.set_workspace_layout("minimal".into());
    app.set_has_selected(false);
    each_alone(&["Trip 0", "Sender 0, Subject"]);
    let list = pad.scrolling_with("Sender 0, Subject");
    pad.item("Sender 0, Subject")
        .accessible_action(&AccessibilityAction::Default);
    app.set_has_selected(true);
    pad.scroll_away(&list);
    each_alone(&["Trip 0", "File 0.pdf"]);
    assert!(scrolled(&list) < -40.0, "the list behind the message");
    app.set_workspace_layout("default".into());

    app.set_active_view("contacts".into());
    let people = (0..40).map(|id| ContactRow {
        id: id + 1,
        name: format!("Ann {id}").into(),
        ..Default::default()
    });
    app.set_contacts(ModelRc::new(VecModel::from_iter(people)));
    let addresses = vec![ContactValueRow::default(); 20];
    app.set_contact_emails(ModelRc::new(VecModel::from(addresses)));
    app.set_contact_has_selection(true);
    app.invoke_show_contact_editor();
    each_alone(&["Open Ann 0", "FIRST NAME"]);

    app.set_active_view("files".into());
    let accounts = (0..60).map(|id| AccountRow {
        id,
        name: format!("Work {id}").into(),
        email: "person@example.com".into(),
        ..Default::default()
    });
    app.set_connected_accounts(ModelRc::new(VecModel::from_iter(accounts)));
    let files = app.global::<FilesUi>();
    files.set_rows(ModelRc::new(VecModel::from_iter((0..40).map(|id| {
        FileRow {
            name: format!("Plan {id}.txt").into(),
            detail: "Ann".into(),
            attachment: true,
            ..Default::default()
        }
    }))));
    let text = "Bring a map.\n".repeat(80);
    files.set_preview_text(text.clone().into());
    files.set_preview_open(true);
    each_alone(&["Work 0", "Plan 0.txt, Ann", text.as_str()]);

    // A week starts in the morning, and goes to its first hour.
    app.set_active_view("calendar".into());
    app.set_calendar_view_mode("week".into());
    each_alone(&["09:00"]);
    app.hide().unwrap();
}

/// Beside the open message, as on a tablet, the list has no navigation below
/// it, only the bar at the screen's end.
#[test]
fn a_tablets_last_message_stays_above_the_screens_end() {
    let tablet = Phone::of_size(1032, 1376, LogicalEdges::new(32.0, 20.0, 0.0, 0.0));
    tablet.show_messages(40);

    let first = tablet.place_of("Sender 0, Subject");
    // Slint moves the list to where the wheel takes it in a moment.
    for _ in 0..4 {
        tablet
            .app
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(420.0, first.start + 10.0),
                delta_x: 0.0,
                delta_y: -5000.0,
            });
        std::thread::sleep(std::time::Duration::from_millis(200));
        tablet.picture();
    }
    let last = tablet.end_of("Sender 39, Subject");
    assert!(
        last > 1200.0 && last <= 1356.0,
        "the last message ends at {last}, under the bar at the screen's end from 1356"
    );
    tablet.app.hide().unwrap();
}

/// With a hardware keyboard attached, Android's own on-screen keyboard can
/// report the whole screen as its place while it shows nothing.
#[test]
fn a_keyboard_as_high_as_the_screen_takes_nothing_from_a_page() {
    let phone = Phone::new();
    let composer = phone.reply();
    let at_rest = phone.end_of("Send");
    phone.keyboard(HEIGHT);
    assert_eq!(phone.end_of("Send"), at_rest);
    phone.type_key("a");
    assert_eq!(composer.get_body(), "a");
    phone.app.hide().unwrap();
}

/// A notice can stay until it is closed, and leaves the button for something
/// new free meanwhile, as Material asks.
fn assert_notice_clears(phone: &Phone, buttons: &[(&str, &str)]) {
    let notice = phone.app.global::<flectar_mail::Notice>();
    notice.set_message(flectar_mail::LocalizedMessage {
        key: "The message you were writing was saved to Drafts.".into(),
        ..Default::default()
    });
    notice.set_shown(true);
    for (view, button) in buttons {
        phone.app.set_active_view((*view).into());
        phone.picture();
        // The notice goes on for 8 px below its own button.
        let end = phone.end_of("Close") + 8.0;
        let start = phone.place_of(button).start;
        assert!(
            end <= start,
            "in {view} the notice goes to {end}, over {button:?} from {start}"
        );
    }
    phone.app.hide().unwrap();
}

/// In Files that button is above a line that tells what goes on.
#[test]
fn a_notice_stands_above_a_pages_button() {
    let phone = Phone::new();
    let files = phone.app.global::<FilesUi>();
    files.set_attachments(false);
    files.set_connected(true);
    assert_notice_clears(
        &phone,
        &[
            ("mail", "New email"),
            ("calendar", "New event"),
            ("contacts", "New contact"),
            ("files", "Upload or create a folder"),
        ],
    );
}

/// On a wide screen the button shows while the sidebar is hidden.
#[test]
fn a_notice_stands_above_the_button_beside_a_hidden_sidebar() {
    let tablet = Phone::of_size(1200, 800, LogicalEdges::default());
    tablet.app.set_mail_sidebar_collapsed(true);
    tablet.app.set_calendar_sidebar_collapsed(true);
    tablet.app.set_contacts_sidebar_collapsed(true);
    assert_notice_clears(
        &tablet,
        &[
            ("mail", "New email"),
            ("calendar", "New event"),
            ("contacts", "New contact"),
        ],
    );
}
