//! The name fields of the contact form: which ones a contact shows, in which
//! order, and that they fit on a phone. Rust fills them in (src/contacts.rs).
//!
//! With CONTACT_FORM_PICTURES set to a folder, each state is also written
//! there as a picture.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::Orientation;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MotionSettings } from "../ui/design-system.slint";
    import { AppTheme } from "../ui/design-system.slint";
    import { ContactRow, ContactSyncState, ContactValueRow } from "../ui/models.slint";
    export { ContactEditor, ContactNameForm } from "../ui/contact-editor.slint";
    import { ContactsView } from "../ui/views/contacts-view.slint";

    export component ContactFormHarness inherits Window {
        in property <bool> compact;
        in property <length> text-size;
        default-font-size: root.text-size;
        in property <[ContactRow]> contacts;
        in-out property <bool> detail;
        in-out property <string> name;
        in property <ContactSyncState> sync;
        out property <string> asked;
        in-out property <[ContactValueRow]> emails: [{ value: "anna@example.com" }];
        in-out property <[ContactValueRow]> phones: [{ value: "+49 30 555 0100" }];
        background: AppTheme.surface;

        ContactsView {
            // The window has its own size.
            x: 0px;
            width: 100%;
            height: 100%;
            available-width: root.width;
            compact: root.compact;
            detail-page-visible <=> root.detail;
            contacts: root.contacts;
            sync: root.sync;
            has-selected: true;
            selected-id: 1;
            edit-name <=> root.name;
            email-values <=> root.emails;
            phone-values <=> root.phones;
            edit-initials: "AB";
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            avatar-bg: AppTheme.avatar-bg;
            body-text: AppTheme.body;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            control-bg: AppTheme.control-bg;
            heading: AppTheme.heading;
            muted-control-bg: AppTheme.muted-control-bg;
            muted-text: AppTheme.muted;
            secondary-text: AppTheme.secondary;
            selected-row: AppTheme.selected-row;
            sidebar-bg: AppTheme.sidebar-bg;
            surface: AppTheme.surface;
            surface-raised: AppTheme.surface-raised;
            title-color: AppTheme.title;
            select-contact(id) => { root.asked = "contact " + id; }
            new-contact => { root.asked = "new"; }
            close-contact => { root.asked = "close"; }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The form at this size, and a function that draws it and, with a name,
/// keeps the picture.
fn form(width: u32, height: u32, compact: bool) -> (ContactFormHarness, impl Fn(&str)) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = ContactFormHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.set_compact(compact);
    ui.set_detail(true);
    ui.set_contacts(ModelRc::new(VecModel::from(vec![ContactRow {
        id: 2,
        name: "Bob".into(),
        ..Default::default()
    }])));
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(width, height));
    let draw = move |name: &str| {
        let size = window.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
        }
        if let Some(folder) = std::env::var_os("CONTACT_FORM_PICTURES")
            && !name.is_empty()
        {
            let mut picture = format!("P6 {} {} 255\n", size.width, size.height).into_bytes();
            picture.extend(pixels.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b]));
            let path = std::path::Path::new(&folder).join(format!("{name}.ppm"));
            std::fs::write(path, picture).unwrap();
        }
    };
    draw("");
    (ui, draw)
}

fn labelled(ui: &ContactFormHarness, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let text = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.is_visible() && text.as_deref() == Some(label) {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Left, top, width and height of what is shown under this label.
fn place(ui: &ContactFormHarness, label: &str) -> Option<[f32; 4]> {
    let item = labelled(ui, label)?;
    let rect = item.geometry();
    let origin = item.map_to_native_window(rect.origin);
    Some([origin.x, origin.y, rect.size.width, rect.size.height])
}

/// The width of a label's longest word, and the height it takes at the width
/// it has.
fn needed(ui: &ContactFormHarness, label: &str) -> [f32; 2] {
    let item = labelled(ui, label).unwrap();
    let adapter = WindowInner::from_pub(ui.window()).window_adapter();
    let size = |orientation, across| {
        let info = item
            .borrow()
            .as_ref()
            .layout_info(orientation, across, &adapter, &item);
        info.min
            .max(if across > 0.0 { info.preferred } else { 0.0 })
    };
    [
        size(Orientation::Horizontal, -1.0),
        size(Orientation::Vertical, item.geometry().width()),
    ]
}

fn type_key(ui: &ContactFormHarness, key: impl Into<slint::SharedString>) {
    let text = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn click(ui: &ContactFormHarness, label: &str) {
    let [x, y, width, height] = place(ui, label).unwrap_or_else(|| panic!("no {label}"));
    let position = slint::LogicalPosition::new(x + width / 2.0, y + height / 2.0);
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

const FIELDS: [&str; 6] = [
    "FIRST NAME",
    "LAST NAME",
    "MIDDLE NAME",
    "SECOND LAST NAME",
    "PREFIX",
    "SUFFIX",
];

fn shown(ui: &ContactFormHarness) -> Vec<&'static str> {
    FIELDS
        .into_iter()
        .filter(|label| place(ui, label).is_some())
        .collect()
}

fn anna(ui: &ContactFormHarness) {
    let name = ui.global::<ContactNameForm>();
    name.set_given("Anna".into());
    name.set_surname("Beck".into());
    ui.set_name("Anna Beck".into());
}

#[test]
fn a_contact_shows_the_name_fields_it_uses() {
    let (ui, draw) = form(1280, 1200, false);
    anna(&ui);
    draw("desktop");
    assert_eq!(shown(&ui), FIELDS[..2]);
    let first = place(&ui, "FIRST NAME").unwrap();
    let last = place(&ui, "LAST NAME").unwrap();
    assert!(first[0] < last[0] && first[1] == last[1], "side by side");
    assert!((first[2] - last[2]).abs() < 2.0, "each half of the row");

    // A second last name is never offered, only shown.
    click(&ui, "More name fields");
    draw("desktop-more");
    assert_eq!(
        shown(&ui),
        ["FIRST NAME", "LAST NAME", "MIDDLE NAME", "PREFIX", "SUFFIX"]
    );
    assert!(place(&ui, "Full name").is_some());
    assert!(place(&ui, "More name fields").is_none());
    // The button is gone, so the first field it showed has the focus.
    type_key(&ui, "x");
    assert_eq!(ui.global::<ContactNameForm>().get_middle(), "x");
    ui.global::<ContactNameForm>().set_has_second_surname(true);
    draw("desktop-all");
    assert_eq!(shown(&ui).len(), FIELDS.len());
}

/// A new contact starts with the cursor in its first name, also where it takes
/// the place of one that is scrolled down.
#[test]
fn a_new_contact_starts_in_its_name() {
    let (ui, draw) = form(700, 500, false);
    draw("");
    let name = ui.global::<ContactNameForm>();
    type_key(&ui, "x");
    assert_eq!(name.get_given(), "", "nothing has the cursor before");
    let first = place(&ui, "FIRST NAME");
    // Over the form, as the list of contacts is beside it.
    let [x, y, ..] = first.unwrap();
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(x + 5.0, y + 5.0),
        delta_x: 0.0,
        delta_y: -300.0,
    });
    draw("");
    // The wheel's glide ends first.
    std::thread::sleep(std::time::Duration::from_millis(200));
    draw("");
    assert_ne!(place(&ui, "FIRST NAME"), first, "it is scrolled");
    name.invoke_start();
    draw("new-contact");
    assert_eq!(place(&ui, "FIRST NAME"), first);
    type_key(&ui, "x");
    assert_eq!(name.get_given(), "x");
    // Again, and where the last name comes first.
    name.set_surname_first(true);
    draw("");
    name.invoke_start();
    draw("");
    type_key(&ui, "y");
    assert_eq!(name.get_surname(), "y");
    assert_eq!(name.get_to_focus(), "");
}

#[test]
fn the_last_name_comes_first_where_names_do() {
    let (ui, draw) = form(1280, 900, false);
    ui.global::<ContactNameForm>().set_surname_first(true);
    draw("surname-first");
    let first = place(&ui, "FIRST NAME").unwrap();
    let last = place(&ui, "LAST NAME").unwrap();
    assert!(last[0] < first[0] && first[1] == last[1]);
}

#[test]
fn the_fields_and_their_labels_fit() {
    let (ui, draw) = form(320, 1900, true);
    anna(&ui);
    let name = ui.global::<ContactNameForm>();
    name.invoke_show_all();
    name.set_has_second_surname(true);
    // The largest text the app offers is half as large again.
    for (width, text, compact) in [
        (320, 0.0, true),
        (320, 24.0, true),
        (390, 0.0, true),
        (390, 24.0, true),
        (1024, 24.0, false),
        (1280, 0.0, false),
    ] {
        ui.window().set_size(slint::PhysicalSize::new(width, 1900));
        ui.set_compact(compact);
        ui.set_text_size(text);
        draw(&format!("fields-{width}-{text}"));
        let margin = if compact { 16.0 } else { 28.0 };
        let mut top = 0.0;
        for label in FIELDS {
            let [x, y, field, height] = place(&ui, label).unwrap();
            let at = format!("{label} at {width} px, text {text}");
            assert!(x >= margin, "{at}");
            assert!(x + field <= width as f32 - margin + 1.0, "{at}");
            let [word, lines] = needed(&ui, label);
            assert!(word <= field && lines <= height + 1.0, "{at} is cut off");
            if compact {
                assert!(y > top, "{at} has no row of its own");
                top = y;
            }
        }
    }
}

/// The choice between two versions is at the top, and what was saved may
/// have been further down.
#[test]
fn a_conflict_shows_its_choice() {
    let (ui, draw) = form(390, 700, true);
    anna(&ui);
    draw("");
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(200.0, 400.0),
        delta_x: 0.0,
        delta_y: -400.0,
    });
    draw("");
    let scrolled = place(&ui, "FIRST NAME").is_none_or(|[_, y, ..]| y < 60.0);
    assert!(scrolled, "it is out of sight");
    ui.set_sync(ContactSyncState::Conflict);
    draw("conflict");
    let [_, y, ..] = place(&ui, "Keep my version").unwrap();
    assert!((60.0..700.0).contains(&y), "at {y}");
}

#[test]
fn typing_in_a_part_tells_the_app() {
    let (ui, draw) = form(1280, 900, false);
    anna(&ui);
    draw("");
    let edits = Rc::new(RefCell::new(0));
    let count = edits.clone();
    let name = ui.global::<ContactNameForm>();
    name.on_part_edited(move || *count.borrow_mut() += 1);
    // The field is under its label.
    let [x, y, _, height] = place(&ui, "LAST NAME").unwrap();
    let position = slint::LogicalPosition::new(x + 20.0, y + height + 20.0);
    let button = PointerEventButton::Left;
    for event in [
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        ui.window().dispatch_event(event);
    }
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: "s".into() });
    assert_eq!(*edits.borrow(), 1);
    assert_eq!(name.get_surname().len(), 5);
}

/// The app asks about unsaved changes, so the view only says what was
/// pressed.
#[test]
fn the_view_leaves_the_form_open_until_the_app_closes_it() {
    let (ui, draw) = form(390, 800, true);
    click(&ui, "Back to contacts");
    draw("");
    assert_eq!(ui.get_asked(), "close");
    assert!(ui.get_detail(), "the form stays until the app closes it");
    ui.set_detail(false);
    draw("");
    click(&ui, "Open Bob");
    draw("");
    assert_eq!(ui.get_asked(), "contact 2");
    assert!(!ui.get_detail());
}
