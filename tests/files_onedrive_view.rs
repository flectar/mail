//! A Microsoft account's OneDrive in the Files view: connecting it, opening
//! folders with a double click, and what its dialogs say and offer.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    import { AppTheme } from "../ui/design-system.slint";
    import { FilesView, FilesUi, FileRow } from "../ui/views/files-view.slint";
    import { AccountRow } from "../ui/models.slint";
    export { FilesUi, FileRow, AccountRow }

    export component OneDriveHarness inherits Window {
        in property <[AccountRow]> accounts;
        in property <string> address;
        in property <bool> phone: false;
        in property <length> wide: 1200px;
        in property <bool> dark: false;
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        background: AppTheme.surface;
        FilesView {
            width: root.phone ? 390px : root.wide;
            height: root.phone ? 780px : 800px;
            available-width: root.phone ? 390px : root.wide;
            compact: root.phone;
            account-model: root.accounts;
            oauth-authorization-url: root.address;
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

struct Stage {
    app: OneDriveHarness,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Stage {
    fn draw(&self) -> Vec<Rgb8Pixel> {
        self.clock.set(self.clock.get() + Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let size = self.app.window().size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }

    /// The visible labels, in the order of the view.
    fn labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && let Some(label) =
                    item.accessible_string_property(AccessibleStringProperty::Label)
                && !label.is_empty()
            {
                labels.push(label.to_string());
            }
            ControlFlow::<()>::Continue(())
        });
        labels
    }

    fn says(&self, text: &str) -> bool {
        self.labels().iter().any(|label| label.contains(text))
    }

    /// The visible buttons whose label `fits`. A text inside one has a label
    /// of its own, so labels alone count twice.
    fn buttons(&self, fits: impl Fn(&str) -> bool) -> Vec<ItemRc> {
        let mut found = Vec::new();
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|text| fits(&text))
                && item.accessible_role() == i_slint_core::items::AccessibleRole::Button
            {
                found.push(item.clone());
            }
            ControlFlow::<()>::Continue(())
        });
        found
    }

    fn protocols(&self) -> ItemRc {
        let mut found = None;
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_role() == i_slint_core::items::AccessibleRole::Combobox
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|label| label == "Server storage")
            {
                found = Some(item.clone());
            }
            ControlFlow::<()>::Continue(())
        });
        found.unwrap()
    }

    /// The protocol the list of them shows.
    fn protocol(&self) -> String {
        self.protocols()
            .accessible_string_property(AccessibleStringProperty::Value)
            .unwrap()
            .to_string()
    }

    /// A screen reader's command to open the list, and to close it.
    fn open_and_close_protocols(&self) {
        for open in ["true", "false"] {
            self.protocols()
                .accessible_action(&AccessibilityAction::Expand);
            self.draw();
            let state = self
                .protocols()
                .accessible_string_property(AccessibleStringProperty::Expanded);
            assert_eq!(state.as_deref(), Some(open));
        }
    }

    /// Opens the list of protocols and takes the one next to the chosen one.
    fn choose_protocol(&self, towards: Key) {
        self.protocols()
            .accessible_action(&AccessibilityAction::Expand);
        self.draw();
        for key in [towards, Key::Return] {
            let text: slint::SharedString = key.into();
            let window = self.app.window();
            window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text });
            self.draw();
        }
    }

    /// The last visible button with this label, which is the one on top.
    fn item(&self, label: &str) -> Option<ItemRc> {
        self.buttons(|text| text == label).pop()
    }

    fn press(&self, label: &str) {
        self.item(label)
            .unwrap_or_else(|| panic!("no “{label}” in {:?}", self.labels()))
            .accessible_action(&AccessibilityAction::Default);
        self.draw();
    }

    fn click(&self, position: LogicalPosition) {
        let button = PointerEventButton::Left;
        self.app
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.app
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    /// The middle and the width of the first box around this text that reaches
    /// the right edge of the window, and the middle of the text.
    fn middles(&self, text: &str) -> (f32, f32, f32) {
        let mut found = None;
        let root = ItemRc::new_root(WindowInner::from_pub(self.app.window()).component());
        root.visit_descendants(|item| {
            if item.is_visible()
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|label| label == text)
            {
                found = Some(item.clone());
            }
            ControlFlow::<()>::Continue(())
        });
        let span = |item: &ItemRc| {
            let area = item.geometry();
            (item.map_to_window(area.origin).x, area.width())
        };
        let title = found.unwrap_or_else(|| panic!("no “{text}” in {:?}", self.labels()));
        let (left, width) = span(&title);
        let edge = self.app.window().size().width as f32;
        let mut parent = title.parent_item(ParentItemTraversalMode::StopAtPopups);
        while let Some(item) = parent {
            let (start, wide) = span(&item);
            if (start + wide - edge).abs() < 1.0 {
                return (start + wide / 2.0, wide, left + width / 2.0);
            }
            parent = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        panic!("nothing around “{text}” reaches the edge");
    }

    /// For a look at the view: FLECTAR_SCREENSHOT_DIR=<folder>.
    fn picture(&self, name: &str) {
        let Some(folder) = std::env::var_os("FLECTAR_SCREENSHOT_DIR") else {
            return;
        };
        for dark in [false, true] {
            self.app.set_dark(dark);
            self.draw();
            let pixels = self.draw();
            let size = self.app.window().size();
            let bytes = pixels
                .iter()
                .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
                .collect::<Vec<_>>();
            let theme = if dark { "dark" } else { "light" };
            image::RgbImage::from_raw(size.width, size.height, bytes)
                .unwrap()
                .save(std::path::Path::new(&folder).join(format!("{name}-{theme}.png")))
                .unwrap();
        }
        self.app.set_dark(false);
        self.draw();
    }
}

#[test]
fn onedrive_is_connected_opened_and_changed() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let app = OneDriveHarness::new().unwrap();
    app.global::<MotionSettings>().set_enabled(false);
    app.window().set_size(slint::PhysicalSize::new(1200, 800));
    let account = |id, email: &str, opened_with: &str| AccountRow {
        id,
        email: email.into(),
        name: email.into(),
        provider: "microsoft".into(),
        opened_with: opened_with.into(),
        ..Default::default()
    };
    app.set_accounts(ModelRc::new(VecModel::from(vec![
        account(1, "ana@outlook.com", ""),
        account(2, "team@example.org", "ana@outlook.com"),
    ])));
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = sent.clone();
    let files = app.global::<FilesUi>();
    files.on_command(move |action, a, b| {
        if action != "progress" {
            log.borrow_mut().push(format!("{action} {a} {b}"));
        }
    });
    files.set_attachments(false);
    files.set_account(1);
    files.set_selected_account_id(1);
    files.set_account_is_microsoft(true);
    app.show().unwrap();
    let stage = Stage {
        app: app.clone_strong(),
        window,
        clock,
    };
    stage.draw();

    // A mailbox shared with the account has no OneDrive of its own.
    let count = |label: &str| stage.buttons(|text| text == label).len();
    assert_eq!((count("OneDrive"), count("Server storage")), (1, 1));

    // Nothing is connected until the user says so.
    assert!(stage.says("Connect OneDrive to browse"));
    stage.picture("unconnected");
    assert_eq!(sent.take(), Vec::<String>::new());
    stage.press("Connect OneDrive");
    assert_eq!(sent.take(), ["connect  onedrive"]);
    files.set_busy(true);
    files.set_signing_in(true);
    stage.draw();
    assert!(!stage.says("Finish signing in in your browser."));
    app.set_address("https://login.example.com/".into());
    stage.draw();
    assert!(stage.item("Connect OneDrive").is_none());
    assert!(stage.says("Finish signing in in your browser."));
    assert!(stage.says("Having trouble with browser sign-in?"));
    stage.picture("signing-in");

    // The dialog offers the same, and a way out of the sign-in.
    files.set_setup_open(true);
    stage.draw();
    stage.picture("dialog-signing-in");
    stage.press("Cancel");
    assert_eq!(sent.take(), ["cancel  "]);
    files.set_busy(false);
    files.set_signing_in(false);
    stage.draw();
    stage.press("Connect OneDrive");
    assert_eq!(sent.take(), ["connect  onedrive"]);
    assert_eq!((count("Sign in again"), count("Disconnect")), (0, 0));

    // Connected, it offers a new sign-in, for when the old one has expired.
    files.set_onedrive(true);
    files.set_connected(true);
    stage.draw();
    assert_eq!((count("Connect OneDrive"), count("Sign in again")), (0, 1));
    assert!(!stage.says("Connect OneDrive to browse"));
    stage.picture("dialog-connected");
    stage.press("Sign in again");
    assert_eq!(sent.take(), ["connect  onedrive"]);
    stage.press("Disconnect");
    assert_eq!(sent.take(), ["disconnect  "]);
    // With changes waiting it is asked first, over the dialog.
    for (waiting, words) in [
        (1, "One waiting change will be dropped."),
        (3, "3 waiting changes will be dropped."),
    ] {
        files.set_waiting(waiting);
        files.set_dialog("disconnect".into());
        stage.draw();
        assert!(stage.says("Disconnect OneDrive?") && stage.says(words));
        stage.picture("disconnect-waiting");
        stage.press("Cancel");
        assert_eq!(sent.take(), Vec::<String>::new());
        assert!(files.get_dialog().is_empty() && files.get_setup_open());
    }
    files.set_dialog("disconnect".into());
    stage.draw();
    stage.press("Disconnect");
    assert_eq!(sent.take(), ["disconnect anyway "]);
    assert!(files.get_dialog().is_empty());
    files.set_setup_open(false);

    let row = |stem: &str, extension: &str| FileRow {
        identity: format!("{stem}{extension}").into(),
        name: format!("{stem}{extension}").into(),
        stem: stem.into(),
        extension: extension.into(),
        directory: extension.is_empty(),
        kind: if extension.is_empty() {
            "folder"
        } else {
            "text"
        }
        .into(),
        readable: true,
        writable: !extension.is_empty(),
        renameable: true,
        deletable: true,
        shareable: true,
        ..Default::default()
    };
    files.set_rows(ModelRc::new(VecModel::from(vec![
        row("Reports", ""),
        row("plan", ".txt"),
    ])));
    stage.draw();

    // The words of the empty preview stand in the middle of its pane.
    for wide in [1500.0, 1200.0] {
        app.set_wide(wide);
        app.window()
            .set_size(slint::PhysicalSize::new(wide as u32, 800));
        stage.draw();
        let (middle, width, text) = stage.middles("Select a file to preview");
        assert!(width > 400.0 && width < wide, "{width}");
        assert!((middle - text).abs() < 1.0, "{middle} {text}");
    }

    // The first click of a double click shows the folder's details, which
    // keeps the view busy, and the second one still opens the folder.
    let place = |label: &str| {
        let item = stage
            .buttons(|text| text.starts_with(label))
            .pop()
            .unwrap_or_else(|| panic!("no “{label}” in {:?}", stage.labels()));
        let area = item.geometry();
        let middle = item.map_to_window(area.origin) + area.size.to_vector() / 2.0;
        LogicalPosition::new(middle.x, middle.y)
    };
    let reports = place("Reports");
    stage.click(reports);
    assert_eq!(sent.take(), ["details 0 "]);
    files.set_busy(true);
    stage.click(reports);
    assert_eq!(sent.take(), ["enter 0 "]);
    // Otherwise a click waits like the rest of the view.
    stage.clock.set(stage.clock.get() + Duration::from_secs(2));
    stage.click(place("plan.txt"));
    assert_eq!(sent.take(), Vec::<String>::new());
    assert_eq!(files.get_selected(), 0);
    files.set_busy(false);

    files.set_dialog("delete".into());
    stage.draw();
    assert!(stage.says("OneDrive recycle bin"));
    assert!(!stage.says("cannot be undone"));
    stage.picture("delete");
    // Neither a shortcut nor what is in someone else's folder goes there.
    let mut shortcut = row("Reports", "");
    shortcut.shortcut = true;
    let mut foreign = row("Reports", "");
    foreign.foreign = true;
    for (row, words) in [
        (shortcut, "What it leads to stays"),
        (foreign, "Only its owner"),
    ] {
        files.get_rows().set_row_data(0, row);
        stage.draw();
        assert!(stage.says(words));
        assert!(!stage.says("recycle bin"));
    }
    files.get_rows().set_row_data(0, row("Reports", ""));
    files.set_dialog("share".into());
    stage.draw();
    assert!(stage.says("anyone can open without signing in until you remove it"));
    stage.picture("share");
    stage.press("Remove link");
    assert_eq!(sent.take(), ["unshare  "]);
    files.set_dialog("share".into());
    stage.draw();
    stage.press("Create link");
    assert_eq!(sent.take(), ["share  "]);
    files.set_dialog("move".into());
    stage.draw();
    stage.picture("move");
    files.set_dialog("".into());

    // The same on a phone.
    app.set_phone(true);
    app.window().set_size(slint::PhysicalSize::new(390, 780));
    files.set_dialog("share".into());
    stage.draw();
    stage.picture("phone-share");
    files.set_dialog("".into());
    files.set_rows(ModelRc::default());
    files.set_connected(false);
    files.set_onedrive(false);
    files.set_preview_open(false);
    stage.draw();
    let height = |label: &str| stage.item(label).unwrap().geometry().height();
    assert!(height("Connect OneDrive") >= 44.0);
    stage.picture("phone-unconnected");
    files.set_onedrive(true);
    files.set_connected(true);
    files.set_setup_open(true);
    stage.draw();
    assert!(height("Disconnect") >= 44.0);
    stage.picture("phone-dialog");

    // Another account's storage has a protocol to choose. The list shows the
    // one in use, also when that changes after a choice.
    files.set_account_is_microsoft(false);
    files.set_onedrive(false);
    stage.draw();
    assert_eq!(stage.protocol(), "JMAP");
    stage.open_and_close_protocols();
    stage.choose_protocol(Key::DownArrow);
    assert!(files.get_webdav());
    assert_eq!(stage.protocol(), "WebDAV");
    files.set_webdav(false);
    stage.draw();
    assert_eq!(stage.protocol(), "JMAP");
    stage.choose_protocol(Key::DownArrow);
    assert!(files.get_webdav());
    stage.choose_protocol(Key::UpArrow);
    assert!(!files.get_webdav());
    files.set_webdav(true);
    stage.draw();
    assert_eq!(stage.protocol(), "WebDAV");
    app.hide().unwrap();
}
