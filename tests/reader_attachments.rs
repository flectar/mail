//! A message's files show as one line of cards, below or above its text, with
//! a button for the rest (#1593).
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { EmailReader, MailAttachment, MailAttachments } from "../ui/models.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { ReaderUi } from "../ui/reader-ui.slint";

    export component ReaderAttachmentsHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 1000px;
        in-out property <bool> phone: false;

        init => {
            // Plain text fits its body, the attachments and the actions in
            // the viewport, so the whole section is on screen.
            ReaderUi.text_mode = true;
            ReaderUi.selected_sender = "Sender";
            ReaderUi.selected_subject = "Files";
        }
        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            compact: root.phone;
            compact-page: "message";
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            emails: [{ id: 1, sender: "Sender", subject: "Files", selected: true }];
            list_entries: [
                { email_index: 0, email: { id: 1, sender: "Sender", subject: "Files", selected: true } },
            ];
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            avatar-bg: AppTheme.avatar-bg;
            avatar-selected-bg: AppTheme.avatar-selected-bg;
            body-text: AppTheme.body;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            control-bg: AppTheme.control-bg;
            faint-text: AppTheme.faint;
            heading: AppTheme.heading;
            muted-control-bg: AppTheme.muted-control-bg;
            muted-text: AppTheme.muted;
            secondary-text: AppTheme.secondary;
            selected-row: AppTheme.selected-row;
            surface: AppTheme.surface;
            surface-raised: AppTheme.surface-raised;
            title-color: AppTheme.title;
        }
    }
}

/// One platform serves all the windows of a test.
#[derive(Clone, Default)]
struct Headless {
    newest: Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>,
    clock: Rc<Cell<Duration>>,
}

thread_local! {
    static PLATFORM: Headless = {
        let platform = Headless::default();
        slint::platform::set_platform(Box::new(platform.clone())).unwrap();
        platform
    };
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.newest.borrow_mut() = Some(window.clone());
        Ok(window)
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

const COMPUTER: (u32, u32) = (1200, 1000);
/// Wide and low, where the files' menu is in the bar above the text.
const LOW: (u32, u32) = (1200, 480);
const PHONE: (u32, u32) = (390, 844);
/// High enough to show all the files of a message and its buttons.
const HIGH: u32 = 1800;

/// A message with files, and what is asked for with them.
struct Reader {
    ui: ReaderAttachmentsHarness,
    adapter: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    asked: Rc<RefCell<Vec<(String, String)>>>,
    size: (u32, u32),
}

fn file(id: usize) -> MailAttachment {
    MailAttachment {
        id: id.to_string().into(),
        name: format!("File {id}.pdf").into(),
        format: "PDF".into(),
        size: "1.2 MB".into(),
        kind: "pdf".into(),
        previewable: true,
        openable: true,
        ..Default::default()
    }
}

impl Reader {
    fn new(size: (u32, u32), count: usize) -> Self {
        Self::with((1..=count).map(file).collect(), size)
    }

    fn with(files: Vec<MailAttachment>, size: (u32, u32)) -> Self {
        let platform = PLATFORM.with(Headless::clone);
        let ui = ReaderAttachmentsHarness::new().unwrap();
        let adapter = platform.newest.take().expect("the window has an adapter");
        let clock = platform.clock;
        ui.set_phone(size.0 == PHONE.0);
        ui.window()
            .set_size(slint::PhysicalSize::new(size.0, size.1));
        ui.global::<MotionSettings>().set_enabled(false);
        let asked = Rc::new(RefCell::new(Vec::new()));
        let attachments = ui.global::<MailAttachments>();
        attachments.set_to_folder(true);
        attachments.on_command({
            let asked = asked.clone();
            move |action, id| asked.borrow_mut().push((action.into(), id.into()))
        });
        let reader = Self {
            ui,
            adapter,
            clock,
            asked,
            size,
        };
        reader.show_files(files);
        reader.ui.show().unwrap();
        reader.settle();
        reader
    }

    fn show_files(&self, files: Vec<MailAttachment>) {
        let names: Vec<_> = files.iter().map(|file| file.name.clone()).collect();
        let attachments = self.ui.global::<MailAttachments>();
        attachments.set_names(ModelRc::new(VecModel::from(names)));
        attachments.set_rows(ModelRc::new(VecModel::from(files)));
    }

    fn place_above(&self, above: bool) {
        self.ui.global::<MailAttachments>().set_above(above);
        self.settle();
    }

    fn settle(&self) {
        let (width, height) = self.size;
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        for _ in 0..3 {
            self.clock.set(self.clock.get() + Duration::from_secs(1));
            slint::platform::update_timers_and_animations();
            self.ui.window().request_redraw();
            self.adapter.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, width as usize);
            });
        }
    }

    /// The shown elements of the window and its open menus that `wanted` takes.
    fn all(&self, wanted: impl Fn(&ItemRc) -> bool) -> Vec<ItemRc> {
        self.shown_or_not(|item| item.is_visible() && wanted(item))
    }

    /// The same with those that are scrolled out of sight.
    fn shown_or_not(&self, wanted: impl Fn(&ItemRc) -> bool) -> Vec<ItemRc> {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut roots = vec![ItemRc::new_root(inner.component())];
        roots.extend(
            inner
                .active_popups()
                .iter()
                .map(|popup| ItemRc::new_root(popup.component.clone())),
        );
        let mut found = Vec::new();
        for root in roots {
            let _ = root.visit_descendants(|item| {
                if wanted(item) {
                    found.push(item.clone());
                }
                ControlFlow::<()>::Continue(())
            });
        }
        found
    }

    fn button(&self, label: &str) -> Option<ItemRc> {
        self.all(|item| item.accessible_role() == AccessibleRole::Button && text(item) == label)
            .into_iter()
            .next()
    }

    /// The files whose cards show, in their order.
    fn cards(&self) -> Vec<ItemRc> {
        self.all(|item| {
            item.accessible_role() == AccessibleRole::Button && text(item).starts_with("File ")
        })
    }

    /// Where the message's buttons start, under its text and files.
    fn reply_top(&self) -> f32 {
        let reply = self.shown_or_not(|item| {
            item.accessible_string_property(AccessibleStringProperty::Id)
                .as_deref()
                == Some("message-reply-button")
        });
        vertical_bounds(&reply[0]).0
    }

    /// The menu that is open.
    fn menu(&self) -> Vec<String> {
        ["Open", "Preview", "Save as…", "Save all"]
            .into_iter()
            .filter(|entry| self.button(entry).is_some())
            .map(str::to_owned)
            .collect()
    }

    fn press(&self, item: &ItemRc, button: PointerEventButton) {
        let geometry = item.geometry();
        let middle = item.map_to_window(geometry.origin) + geometry.size.to_vector() / 2.0;
        let position = slint::LogicalPosition::new(middle.x, middle.y);
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }

    fn click(&self, label: &str) {
        let button = self.button(label);
        let button = button.unwrap_or_else(|| panic!("{label} is shown"));
        self.press(&button, PointerEventButton::Left);
    }

    /// Takes an entry of the open menu.
    fn choose(&self, entry: &str) {
        let entry = self.all(|item| text(item) == entry).pop().unwrap();
        entry.accessible_action(&AccessibilityAction::Default);
        self.settle();
    }

    fn keys(&self, keys: &[Key]) {
        let text = |key: &Key| slint::SharedString::from(*key);
        for key in keys {
            let text = text(key);
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text });
        }
        for key in keys.iter().rev() {
            let text = text(key);
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
        self.settle();
    }

    fn asked(&self) -> Vec<(String, String)> {
        self.asked.take()
    }
}

fn text(item: &ItemRc) -> String {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .unwrap_or_default()
        .into()
}

/// Top and bottom edges in the window.
fn vertical_bounds(item: &ItemRc) -> (f32, f32) {
    let geometry = item.geometry();
    let top = item.map_to_window(geometry.origin).y;
    (top, top + geometry.height())
}

fn left(item: &ItemRc) -> f32 {
    item.map_to_window(item.geometry().origin).x
}

fn asks(action: &str, id: &str) -> Vec<(String, String)> {
    vec![(action.to_owned(), id.to_owned())]
}

/// Below the text they end above the message's buttons, however many there
/// are, and above it before the text starts, with room under the zoom.
#[test]
fn the_files_are_one_line_in_both_places() {
    for size in [COMPUTER, PHONE] {
        let reader = Reader::new(size, 1);
        let mut gaps = Vec::new();
        for count in [1, 3, 12] {
            reader.show_files((1..=count).map(file).collect());
            for above in [false, true] {
                reader.place_above(above);
                let cards = reader.cards();
                let what = format!("{count} files at {size:?}, above {above}");
                assert!(!cards.is_empty(), "{what}");
                let (top, bottom) = vertical_bounds(&cards[0]);
                for card in &cards {
                    assert_eq!(vertical_bounds(card), (top, bottom), "{what}");
                    let end = left(card) + card.geometry().width();
                    assert!(end <= size.0 as f32, "{what}, ends at {end}");
                }
                let reply_top = reader.reply_top();
                if above {
                    assert!(bottom + 100.0 < reply_top, "{what}");
                    let zoom = reader.button("Zoom in").expect("the zoom shows");
                    assert!(top - vertical_bounds(&zoom).1 >= 12.0, "{what}");
                } else {
                    gaps.push((what, reply_top - bottom));
                }
            }
        }
        let one = gaps[0].1;
        assert!(one > 0.0, "{gaps:?}");
        assert!(
            gaps.iter().all(|(_, gap)| (gap - one).abs() < 0.5),
            "{gaps:?}"
        );
    }
}

#[test]
fn a_button_opens_the_rest_and_folds_them_again() {
    for width in [COMPUTER.0, PHONE.0] {
        for above in [false, true] {
            let size = (width, HIGH);
            let reader = Reader::new(size, 12);
            reader.place_above(above);
            let folded = reader.cards().len();
            assert!((1..12).contains(&folded), "{folded} at {size:?}");
            let rest = format!("{} more files", 12 - folded);
            reader.click(&rest);

            let cards = reader.cards();
            let names: Vec<_> = cards.iter().map(text).collect();
            let all: Vec<_> = (1..=12).map(|id| format!("File {id}.pdf")).collect();
            assert_eq!(names, all);
            for pair in cards.windows(2) {
                let (before, after) = (vertical_bounds(&pair[0]), vertical_bounds(&pair[1]));
                let beside = before == after && left(&pair[0]) < left(&pair[1]);
                assert!(beside || before.1 < after.0, "two cards overlap");
            }
            assert!(reader.button(&rest).is_none());

            reader.click("Less");
            assert_eq!(reader.cards().len(), folded);

            // Another message starts with one line.
            reader.click(&rest);
            reader.ui.global::<EmailReader>().set_message_id(2);
            reader.settle();
            assert_eq!(reader.cards().len(), folded);
        }
    }
    let reader = Reader::new(COMPUTER, 3);
    assert_eq!(reader.cards().len(), 3);
    assert!(reader.button("Less").is_none());
}

/// Opened above it, the files take nothing from the text's height, and below it
/// they leave some, as the whole message scrolls.
#[test]
fn opened_files_leave_room_for_the_text() {
    for width in [COMPUTER.0, PHONE.0] {
        let reader = Reader::new((width, HIGH), 12);
        reader.place_above(true);
        let cards = reader.cards();
        let (_, end) = vertical_bounds(&cards[0]);
        let room = reader.reply_top() - end;
        reader.click(&format!("{} more files", 12 - cards.len()));
        let less = reader.button("Less").expect("the button folds them");
        let left = reader.reply_top() - vertical_bounds(&less).1;
        assert!((left - room).abs() < 0.5, "{left} of {room} at {width}");
    }

    let reader = Reader::new(PHONE, 12);
    reader.place_above(true);
    let (start, _) = vertical_bounds(&reader.cards()[0]);
    reader.place_above(false);
    reader.click("11 more files");
    let (first, _) = vertical_bounds(&reader.cards()[0]);
    assert!(first >= start + 150.0, "the text has {}", first - start);
}

/// A signature is no file to read, so it doesn't take the place above the text.
#[test]
fn signatures_alone_stay_below_the_text() {
    let reader = Reader::new(COMPUTER, 1);
    reader.place_above(false);
    let below = vertical_bounds(&reader.cards()[0]);
    reader.place_above(true);
    assert!(vertical_bounds(&reader.cards()[0]).1 < below.0);
    let attachments = reader.ui.global::<MailAttachments>();
    attachments.set_only_signatures(true);
    reader.settle();
    assert_eq!(vertical_bounds(&reader.cards()[0]), below);
}

/// A low window shows few files without scrolling, unless they are above the
/// text.
#[test]
fn a_low_window_has_a_menu_for_files_below_the_text() {
    let reader = Reader::new(LOW, 2);
    reader.click("Attachments");
    reader.choose("File 2.pdf");
    assert_eq!(reader.asked(), asks("preview", "2"));
    reader.place_above(true);
    assert!(reader.button("Attachments").is_none());
}

#[test]
fn a_card_previews_saves_and_has_a_menu() {
    let reader = Reader::new(COMPUTER, 3);
    reader.place_above(true);
    reader.click("File 2.pdf");
    assert_eq!(reader.asked(), asks("preview", "2"));
    for key in [Key::Return, Key::Space] {
        reader.keys(&[key]);
        assert_eq!(reader.asked(), asks("preview", "2"));
    }
    // Tab goes from the card to its own button, then to the next card.
    reader.keys(&[Key::Tab]);
    reader.keys(&[Key::Return]);
    assert_eq!(reader.asked(), asks("download", "2"));
    reader.keys(&[Key::Tab]);
    reader.keys(&[Key::Return]);
    assert_eq!(reader.asked(), asks("preview", "3"));

    let every = ["Open", "Preview", "Save as…", "Save all"];
    for open in [&[Key::Menu][..], &[Key::Shift, Key::F10]] {
        reader.keys(open);
        assert_eq!(reader.menu(), every);
        reader.keys(&[Key::Escape]);
        assert!(reader.menu().is_empty());
    }
    for (entry, action) in every
        .into_iter()
        .zip(["open", "preview", "download", "download-all"])
    {
        let card = reader.button("File 1.pdf").unwrap();
        reader.press(&card, PointerEventButton::Right);
        reader.choose(entry);
        assert_eq!(reader.asked(), asks(action, "1"));
    }
    // By the keys alone, the first entry is the marked one.
    reader.click("File 3.pdf");
    reader.asked();
    reader.keys(&[Key::Menu]);
    reader.keys(&[Key::Return]);
    assert_eq!(reader.asked(), asks("open", "3"));
}

/// The menu has only what can be done with the file.
#[test]
fn the_menu_leaves_out_what_a_file_does_not_offer() {
    let archive = MailAttachment {
        name: "File 1.zip".into(),
        previewable: false,
        openable: false,
        ..file(1)
    };
    let reader = Reader::with(vec![archive.clone()], COMPUTER);
    reader.click("File 1.zip");
    assert_eq!(reader.asked(), asks("download", "1"));
    reader.keys(&[Key::Menu]);
    assert_eq!(reader.menu(), ["Save as…"]);
    reader.keys(&[Key::Escape]);

    reader.show_files(vec![archive, file(2)]);
    reader.settle();
    let card = reader.button("File 1.zip").unwrap();
    reader.press(&card, PointerEventButton::Right);
    assert_eq!(reader.menu(), ["Save as…", "Save all"]);
    reader.keys(&[Key::Escape]);
    // A phone asks for one file's place at a time.
    reader.ui.global::<MailAttachments>().set_to_folder(false);
    reader.press(&card, PointerEventButton::Right);
    assert_eq!(reader.menu(), ["Save as…"]);
}

/// A long name is cut on the card, and a screen reader hears all of it, with
/// what the file is.
#[test]
fn a_card_tells_its_whole_name_and_what_it_is() {
    let name = format!(
        "File {}.pdf",
        "about the plans for the next year ".repeat(6)
    );
    let long = MailAttachment {
        name: name.as_str().into(),
        ..file(1)
    };
    let unknown = MailAttachment {
        name: "File 2".into(),
        format: "".into(),
        size: "".into(),
        ..file(2)
    };
    let reader = Reader::with(vec![long, unknown], PHONE);
    let about = |item: &ItemRc| {
        item.accessible_string_property(AccessibleStringProperty::Description)
            .unwrap_or_default()
    };
    reader.click("1 more file");
    let cards = reader.cards();
    assert_eq!(text(&cards[0]), name);
    assert_eq!(about(&cards[0]), "PDF · 1.2 MB");
    assert_eq!(about(&cards[1]), "FILE");
    assert!(cards.iter().all(|card| card.geometry().width() <= 390.0));
}
