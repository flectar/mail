//! A dialog with fields or a list on a page too low for it, as beside the
//! keyboard of a phone held sideways: it scrolls with its title and its buttons,
//! so the field with the cursor shows above the keyboard and every row and button
//! can be reached.
use i_slint_core::InternalToken;
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::{FocusReason, TouchPhase};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip, Flickable, ScrollBehavior, TextInput};
use i_slint_core::lengths::{LogicalLength, LogicalVector};
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, iter, ops::ControlFlow, ops::Range, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailTemplates } from "../ui/components/email-templates.slint";
    import { ImageAltEditor, LayoutHtmlEditor, LinkEditor } from "../ui/components/composer-actions.slint";
    import { CalendarFilesDialog } from "../ui/dialogs/calendar-files-dialog.slint";
    import { CalendarSubscriptionDialog } from "../ui/dialogs/calendar-subscription-dialog.slint";
    import { CompanyDirectory } from "../ui/company-directory.slint";
    import { CompanyDirectoryDialog } from "../ui/dialogs/company-directory-dialog.slint";
    import { ContactImportDialog } from "../ui/dialogs/contact-import-dialog.slint";
    import { FolderDialog } from "../ui/dialogs/folder-dialog.slint";
    import { AccountImport, ImportAccountRow, ImportDialog, ImportFailureRow, ImportMailRow, ImportProfileRow } from "../ui/dialogs/import-dialog.slint";
    import { OAuthSetupDialog } from "../ui/dialogs/oauth-setup-dialog.slint";
    import { SavedSearchDialog } from "../ui/dialogs/saved-search-dialog.slint";
    import { UnsubscribeDialog } from "../ui/dialogs/unsubscribe-dialog.slint";
    import { WhenChoice, WhenDialog, WhenUi } from "../ui/dialogs/when-dialog.slint";
    import { AddressBookRow, AddressBooksDialog, AddressBooksUi } from "../ui/address-books.slint";
    import { CalendarFiles } from "../ui/calendar-files.slint";
    import { CalendarSubscriptions } from "../ui/calendar-subscriptions.slint";
    import { CalendarColorDialog, CalendarRow, CalendarsDialog, CalendarsUi } from "../ui/calendars.slint";
    import { ContactImport } from "../ui/contact-import.slint";
    import { FolderShownRow, FolderVisibility, FoldersDialog } from "../ui/folder-visibility.slint";
    import { SharedMailboxDialog } from "../ui/shared-mailboxes.slint";
    import { Unsubscribe } from "../ui/unsubscribe.slint";
    import { AppIcon } from "../ui/app-icon.slint";
    import { FilesUi, FilesView } from "../ui/views/files-view.slint";
    export { AddressBookRow, AddressBooksUi, CalendarFiles, CalendarRow, CalendarSubscriptions, CalendarsUi, CompanyDirectory, ContactImport, FolderShownRow, FolderVisibility }
    export { AccountImport, ImportAccountRow, ImportFailureRow, ImportMailRow, ImportProfileRow }
    export { AppIcon, FilesUi, Unsubscribe, WhenChoice, WhenUi }

    export component Forms inherits Window {
        in property <string> form;
        // The app leaves its dialogs this much at the least (ui/app.slint), so the
        // end of a page can lie under the keyboard.
        private property <length> page: max(144px, self.height - self.virtual-keyboard-size.height);

        if root.form == "folder" : FolderDialog { y: 0px; height: root.page; }
        if root.form == "search" : SavedSearchDialog { y: 0px; height: root.page; }
        if root.form == "snooze" : WhenDialog { y: 0px; height: root.page; compact: true; }
        if root.form == "sign-in" : OAuthSetupDialog { y: 0px; height: root.page; open: true; }
        if root.form == "mailbox" : SharedMailboxDialog { y: 0px; height: root.page; compact: true; }
        if root.form == "link" : LinkEditor { y: 0px; height: root.page; compact: true; open: true; }
        if root.form == "alt text" : ImageAltEditor { y: 0px; height: root.page; compact: true; open: true; }
        if root.form == "html" : LayoutHtmlEditor { y: 0px; height: root.page; compact: true; open: true; }
        if root.form == "templates" : EmailTemplates { y: 0px; height: root.page; compact: true; open: true; }
        if root.form == "directory" : CompanyDirectoryDialog { y: 0px; height: root.page; compact: true; settings: true; }
        if root.form == "unsubscribe" : UnsubscribeDialog { y: 0px; height: root.page; }
        if root.form == "contact import" : ContactImportDialog { y: 0px; height: root.page; }
        if root.form == "calendar import" : CalendarFilesDialog { y: 0px; height: root.page; }
        if root.form == "calendar subscription" : CalendarSubscriptionDialog { y: 0px; height: root.page; compact: true; }
        if root.form == "calendar color" : CalendarColorDialog { y: 0px; height: root.page; name: "Family"; }
        if root.form == "import" : ImportDialog { y: 0px; height: root.page; compact: true; }
        if root.form == "import on a computer" : ImportDialog { y: 0px; height: root.page; }
        if root.form == "files" : FilesView {
            y: 0px;
            width: parent.width;
            height: root.page;
            available-width: self.width;
            compact: true;
            navigation-height: 56px;
            navigation-cover: 56px;
            oauth-authorization-url: "https://login.example.com/";
        }
        if root.form == "folders" : FoldersDialog {
            width: min(480px, parent.width - 24px);
            height: min(self.content-height, root.page - 24px);
            y: (root.page - self.height) / 2;
            compact: true;
            account: { id: 1 };
        }
        if root.form == "address books" : AddressBooksDialog {
            width: min(480px, parent.width - 24px);
            height: min(self.content-height, root.page - 24px);
            y: (root.page - self.height) / 2;
            compact: true;
            account: { id: 1 };
        }
        if root.form == "calendars" : CalendarsDialog {
            width: min(480px, parent.width - 24px);
            height: min(self.content-height, root.page - 24px);
            y: (root.page - self.height) / 2;
            compact: true;
            account: { id: 1 };
        }
    }
}

/// Every form, and its last button.
const FORMS: [(&str, &str); 11] = [
    ("folder", "Create folder"),
    ("search", "Save"),
    ("snooze", "Snooze"),
    ("sign-in", "Save settings"),
    ("mailbox", "Cancel"),
    ("link", "Apply"),
    ("alt text", "Apply"),
    ("html", "Save"),
    ("templates", "Save template"),
    ("calendar subscription", "Subscribe"),
    ("directory", "Enable directory search"),
];

/// Every list of an account, its last row's switch, and what is below the list.
const LISTS: [(&str, &str, Option<&str>); 3] = [
    ("folders", "Show Row 20", None),
    ("address books", "Sync Row 20", Some("New address book")),
    ("calendars", "Sync Row 20", Some("New calendar")),
];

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
    ui: Forms,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Phone {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = Forms::new().unwrap();
        ui.global::<CompanyDirectory>().set_ldap(true);
        let when = ui.global::<WhenUi>();
        when.set_choices(ModelRc::new(VecModel::from(vec![
            WhenChoice {
                kind: "tomorrow".into(),
                when: "8:00".into(),
            };
            4
        ])));
        when.set_date("2026-12-25".into());
        when.set_minutes(480);
        when.set_open(true);
        let list = ui.global::<Unsubscribe>();
        list.set_kind("mailto".into());
        list.set_sender("Weekly News".into());
        list.set_to("unsubscribe@lists.example.com".into());
        list.set_from("person@example.com".into());
        list.set_stage("confirm".into());
        let contacts = ui.global::<ContactImport>();
        contacts.set_new_count(12);
        contacts.set_duplicate_count(3);
        contacts.set_unreadable_count(1);
        contacts.set_stage("confirm".into());
        let events = ui.global::<CalendarFiles>();
        events.set_calendars(ModelRc::new(VecModel::from(vec!["Work".into()])));
        events.set_in_outlook(ModelRc::new(VecModel::from(vec![true])));
        events.set_event_count(12);
        events.set_unreadable_count(1);
        events.set_not_in_outlook_count(3);
        events.set_stage("import".into());
        let calendar = ui.global::<CalendarSubscriptions>();
        calendar.set_address("webcal://calendar.example.com/games.ics".into());
        calendar.set_regions(ModelRc::new(VecModel::from(vec!["Austria".into()])));
        calendar.set_asks_login(true);
        calendar.set_form_error("asks_login".into());
        let names = || (1..=20).map(|row| slint::format!("Row {row}"));
        let folders = ui.global::<FolderVisibility>();
        folders.set_account_id(1);
        folders.set_total(20);
        folders.set_matches(20);
        folders.set_rows(ModelRc::new(VecModel::from_iter(names().map(|name| {
            FolderShownRow {
                name,
                ..Default::default()
            }
        }))));
        let books = ui.global::<AddressBooksUi>();
        books.set_account_id(1);
        books.set_may_create(true);
        books.set_rows(ModelRc::new(VecModel::from_iter(names().map(|name| {
            AddressBookRow {
                name,
                ..Default::default()
            }
        }))));
        let calendars = ui.global::<CalendarsUi>();
        calendars.set_account_id(1);
        calendars.set_may_create(true);
        calendars.set_rows(ModelRc::new(VecModel::from_iter(names().map(|name| {
            CalendarRow {
                name,
                ..Default::default()
            }
        }))));
        let import = ui.global::<AccountImport>();
        import.set_has_mail(true);
        import.set_mail_selected_count(20);
        import.set_imported(3);
        import.set_profiles(ModelRc::new(VecModel::from_iter(["home", "work"].map(
            |name| ImportProfileRow {
                name: name.into(),
                ..Default::default()
            },
        ))));
        import.set_accounts(ModelRc::new(VecModel::from_iter(names().map(|email| {
            ImportAccountRow {
                email,
                status: "ready".into(),
                ..Default::default()
            }
        }))));
        import.set_mail_rows(ModelRc::new(VecModel::from_iter(names().map(|name| {
            ImportMailRow {
                name,
                ..Default::default()
            }
        }))));
        import.set_failures(ModelRc::new(VecModel::from_iter(names().map(|email| {
            ImportFailureRow {
                email,
                error: "no server".into(),
            }
        }))));
        ui.show().unwrap();
        Self { ui, window, clock }
    }

    /// Opens a form on a screen this large, with the keyboard closed.
    fn open(&self, form: &str, width: u32, height: u32) {
        self.ui
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        self.keyboard(0);
        self.ui.set_form("".into());
        self.settle();
        self.ui.set_form(form.into());
        self.settle();
        if form == "templates" {
            self.item("New template")
                .accessible_action(&i_slint_core::accessibility::AccessibilityAction::Default);
            self.settle();
        }
    }

    /// The largest text of the system's settings.
    fn enlarge_text(&self) {
        WindowInner::from_pub(self.ui.window())
            .context()
            .set_platform_default_font_size(Some(LogicalLength::new(24.0)));
    }

    fn settle(&self) {
        let size = self.ui.window().size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        for _ in 0..3 {
            self.clock.set(self.clock.get() + Duration::from_secs(1));
            slint::platform::update_timers_and_animations();
            self.ui.window().request_redraw();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
        }
    }

    fn keyboard(&self, height: u32) {
        let size = self.ui.window().size();
        self.ui.window().set_virtual_keyboard(
            LogicalPosition::new(0.0, (size.height - height) as f32),
            LogicalSize::new(size.width as f32, height as f32),
            InternalToken,
        );
        self.settle();
    }

    fn items(&self, wanted: impl Fn(&ItemRc) -> bool) -> Vec<ItemRc> {
        let mut items = Vec::new();
        ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component()).visit_descendants(
            |item| {
                if wanted(item) {
                    items.push(item.clone());
                }
                ControlFlow::<()>::Continue(())
            },
        );
        items
    }

    fn fields(&self) -> Vec<ItemRc> {
        self.items(|item| {
            item.downcast::<TextInput>()
                .is_some_and(|input| input.as_pin_ref().enabled())
        })
    }

    /// The last element on the page with this label, or the button around its own
    /// text.
    fn item(&self, label: &str) -> ItemRc {
        let mut named = self.items(|item| {
            item.accessible_string_property(AccessibleStringProperty::Label)
                .is_some_and(|name| name == label)
                && !hidden(item)
        });
        let button = named
            .iter()
            .rposition(|item| item.accessible_role() == AccessibleRole::Button);
        button
            .map(|button| named.swap_remove(button))
            .or_else(|| named.pop())
            .unwrap_or_else(|| panic!("no {label}"))
    }

    /// A finger comes down on an element, goes down the screen by this much and
    /// leaves it.
    fn drag_down(&self, item: &ItemRc, by: f32) {
        let geometry = item.geometry();
        let from = item.map_to_window(geometry.origin) + geometry.size.to_vector() / 2.0;
        let touch = |step: u8, phase| {
            self.clock.set(self.clock.get() + Duration::from_millis(16));
            self.ui
                .window()
                .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                    id: 0,
                    position: from + LogicalVector::new(0.0, by * f32::from(step) / 10.0),
                    phase,
                    event_time: None,
                    history: Default::default(),
                }));
        };
        touch(0, TouchPhase::Started);
        for step in 1..=10 {
            touch(step, TouchPhase::Moved);
        }
        touch(10, TouchPhase::Ended);
        self.settle();
    }

    /// Scrolls to an element, which then has to show whole above the keyboard.
    #[track_caller]
    fn assert_reaches(&self, label: &str, edge: f32, form: &str) {
        let item = self.item(label);
        item.try_scroll_into_visible(ScrollBehavior::Instant);
        self.settle();
        assert_shows(&item, f32::MAX, edge, &format!("{form}, {label}"));
    }
}

/// An element that some `visible` around it takes off the page.
fn hidden(item: &ItemRc) -> bool {
    iter::successors(Some(item.clone()), |item| {
        item.parent_item(ParentItemTraversalMode::StopAtPopups)
    })
    .filter_map(|item| item.downcast::<Clip>())
    .any(|clip| clip.as_pin_ref().is_visibility_clip() && clip.as_pin_ref().clip())
}

/// From where to where an element is in the window.
fn place(item: &ItemRc) -> Range<f32> {
    let geometry = item.geometry();
    let start = item.map_to_window(geometry.origin).y;
    start..start + geometry.height()
}

/// What scrolls an element, from the inside out.
fn scrolled_by(item: &ItemRc) -> Vec<ItemRc> {
    iter::successors(Some(item.clone()), |item| {
        item.parent_item(ParentItemTraversalMode::StopAtPopups)
    })
    .filter(|item| item.downcast::<Flickable>().is_some())
    .collect()
}

/// How much of a field has to show. Of one with several lines it is the first, which
/// has the cursor.
fn least(field: &ItemRc) -> f32 {
    let input = field.downcast::<TextInput>().unwrap();
    if input.as_pin_ref().single_line() {
        f32::MAX
    } else {
        14.0
    }
}

/// An element, or as much of it as has to show, has to be above the keyboard and in
/// all that scrolls it.
#[track_caller]
fn assert_shows(item: &ItemRc, least: f32, edge: f32, what: &str) {
    let at = place(item);
    let at = at.start..at.end.min(at.start + least);
    for around in scrolled_by(item) {
        let shown = place(&around);
        assert!(
            at.start >= shown.start - 0.5 && at.end <= shown.end + 0.5,
            "{what}: {at:?} is not whole in {shown:?}"
        );
    }
    assert!(at.end <= edge + 0.5, "{what}: {at:?} is under {edge}");
}

#[test]
fn the_field_being_filled_in_shows_above_a_turned_phones_keyboard() {
    let phone = Phone::new();
    // A 360 by 640 dp phone and a 411 by 914 dp one, less the bar at the top.
    for (width, height, keyboard) in [(640, 336, 239), (865, 387, 261)] {
        let edge = (height - keyboard) as f32;
        for (form, last_button) in FORMS {
            phone.open(form, width, height);
            let count = phone.fields().len();
            assert!(count > 0, "{form} has no fields");
            for index in 0..count {
                // As someone reaches it, with the keyboard still closed.
                let field = phone.fields()[index].clone();
                field.try_scroll_into_visible(ScrollBehavior::Instant);
                let inner = WindowInner::from_pub(phone.ui.window());
                inner.set_focus_item(&field, true, FocusReason::PointerClick);
                phone.settle();
                phone.keyboard(keyboard);
                let what = format!("{form}, field {index} on {width} x {height}");
                assert_shows(&field, least(&field), edge, &what);
                phone.keyboard(0);
            }
            phone.keyboard(keyboard);
            phone.assert_reaches(last_button, edge, form);
        }
    }
}

#[test]
fn every_row_of_an_accounts_list_can_be_reached_on_a_turned_phone() {
    let phone = Phone::new();
    for (width, height) in [(640, 336), (865, 387)] {
        for (list, last_row, button) in LISTS {
            phone.open(list, width, height);
            for label in [Some(last_row), button].into_iter().flatten() {
                phone.assert_reaches(label, height as f32, list);
            }
        }
    }
}

#[test]
fn every_step_of_an_import_can_be_answered_on_a_turned_phone() {
    let phone = Phone::new();
    let import = phone.ui.global::<AccountImport>();
    let profile = "Import from Thunderbird profile work";
    let failure = "Row 20 could not be imported: no server";
    for (width, height) in [(640, 336), (865, 387)] {
        for (step, parts) in [
            ("choose", [profile, "Choose file…", "Cancel"]),
            ("review", ["Import Row 20", "Next", "Back"]),
            ("mail", ["Import Row 20", "Import", "Back"]),
            ("done", [failure, "Open accounts", "Close"]),
        ] {
            import.set_stage(step.into());
            phone.open("import", width, height);
            for label in parts {
                phone.assert_reaches(label, height as f32, step);
            }
        }
    }
}

#[test]
fn onedrive_can_be_connected_on_a_turned_phone() {
    let phone = Phone::new();
    let system = phone.ui.global::<AppIcon>();
    let files = phone.ui.global::<FilesUi>();
    files.set_attachments(false);
    files.set_account_is_microsoft(true);
    for (width, height) in [(640, 336), (865, 387)] {
        // Android's browser goes back to the app by itself. HarmonyOS's may not
        // reach it, and the address it shows then can be pasted.
        for (platform, last, fields) in [
            ("android", "Copy sign-in link", 1),
            ("ohos", "Finish sign-in", 2),
        ] {
            system.set_platform(platform.into());
            files.set_busy(false);
            files.set_signing_in(false);
            phone.open("files", width, height);
            // Above the line with the status, which has a button of its own later.
            phone.assert_reaches("Connect OneDrive", height as f32 - 56.0, "files");
            files.set_busy(true);
            files.set_signing_in(true);
            phone.settle();
            phone
                .item("Having trouble with browser sign-in?")
                .accessible_action(&i_slint_core::accessibility::AccessibilityAction::Default);
            phone.settle();
            let edge = place(&phone.item("Cancel")).start;
            phone.assert_reaches(last, edge, platform);
            // The search has a field of its own.
            assert_eq!(phone.fields().len(), fields, "{platform}");
        }
    }
}

/// Only from its top does the page follow a finger down to refresh.
#[test]
fn a_finger_takes_the_empty_file_page_back_to_its_top() {
    let phone = Phone::new();
    phone.ui.global::<AppIcon>().set_platform("android".into());
    let files = phone.ui.global::<FilesUi>();
    files.set_attachments(false);
    files.set_account_is_microsoft(true);
    let refreshed = Rc::new(Cell::new(false));
    files.on_command({
        let refreshed = refreshed.clone();
        move |command, _, _| refreshed.set(refreshed.get() || command == "refresh")
    });
    phone.open("files", 640, 280);
    let title = || place(&phone.item("No files to show")).start;
    let top = title();
    phone.assert_reaches("Connect OneDrive", 224.0, "files");
    let scrolled = top - title();
    assert!(scrolled > 20.0, "the page scrolled by {scrolled}");

    phone.drag_down(&phone.item("No files to show"), 150.0);
    assert_eq!(title(), top);
    assert!(!refreshed.get());
}

#[test]
fn the_folder_being_searched_for_shows_above_a_turned_phones_keyboard() {
    let phone = Phone::new();
    for (width, height, keyboard) in [(640, 336, 239), (865, 387, 261)] {
        phone.open("folders", width, height);
        let field = phone.fields()[0].clone();
        WindowInner::from_pub(phone.ui.window()).set_focus_item(
            &field,
            true,
            FocusReason::PointerClick,
        );
        phone.settle();
        phone.keyboard(keyboard);
        let edge = (height - keyboard) as f32;
        assert_shows(&field, least(&field), edge, &format!("{width} x {height}"));
    }
}

/// The user can choose larger text in the system's settings.
#[test]
fn every_answer_can_be_reached_with_large_text_on_a_turned_phone() {
    let phone = Phone::new();
    phone.enlarge_text();
    for (form, parts) in [
        ("unsubscribe", ["Cancel", "Review email", "Unsubscribe"]),
        ("contact import", ["Import contacts", "Cancel", "Import"]),
        ("calendar import", ["Import events", "Cancel", "Import"]),
        ("calendar color", ["Calendar color", "Cancel", "Save"]),
        (
            "import",
            ["Import accounts and mail", "Choose file…", "Cancel"],
        ),
    ] {
        phone.open(form, 640, 336);
        for label in parts {
            phone.assert_reaches(label, 336.0, form);
        }
    }
}

/// More profiles than show at once take their room from the list, not from the buttons.
#[test]
fn an_import_on_a_computer_shows_its_buttons_with_large_text() {
    let phone = Phone::new();
    phone.enlarge_text();
    let profiles = (1..=5).map(|profile| ImportProfileRow {
        name: slint::format!("Profile {profile}"),
        ..Default::default()
    });
    let import = phone.ui.global::<AccountImport>();
    import.set_profiles(ModelRc::new(VecModel::from_iter(profiles)));
    import.set_folder_supported(true);
    let buttons = ["Choose file…", "Choose folder…", "Cancel"];
    phone.open("import on a computer", 1000, 1200);
    for label in buttons {
        assert_shows(&phone.item(label), f32::MAX, 1200.0, label);
    }
    // In a window too low for the texts the card scrolls whole.
    phone.open("import on a computer", 1000, 720);
    for label in buttons {
        phone.assert_reaches(label, 720.0, "in a low window");
    }
}

/// With room for all of it, a form is as it was: nothing around its fields and its
/// buttons scrolls.
#[test]
fn a_form_with_room_does_not_scroll() {
    let phone = Phone::new();
    let lists = LISTS.map(|(list, _, button)| (list, button.unwrap_or("Search folders")));
    let import = [("import", "Choose file…")];
    for (form, last_button) in FORMS.into_iter().chain(lists).chain(import) {
        phone.open(form, 411, 860);
        for around in scrolled_by(&phone.item(last_button)) {
            let page = around.downcast::<Flickable>().unwrap();
            let all = page.as_pin_ref().content_height().get();
            let shown = around.geometry().height();
            assert!(all <= shown + 0.5, "{form} scrolls {all} px in {shown} px");
        }
    }
}
