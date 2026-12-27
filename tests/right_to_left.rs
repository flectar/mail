//! An interface that goes from right to left, for what no control's own test
//! covers: what is drawn, the parts that keep their sides, the cursor of a text
//! field, a file's name, a list whose width is changed, and a shortcut, which is
//! the key itself.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty as Property};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{ComplexText, SimpleText};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Global, LogicalPosition, Rgb8Pixel, SharedString};
use std::cell::RefCell;
use std::ops::{ControlFlow, Range};
use std::rc::Rc;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { FileName } from "../ui/components/file-name.slint";
    import { LeftToRight, LeftToRightScope } from "../ui/components/left-to-right.slint";
    import { MotionSettings, UiDirection } from "../ui/design-system.slint";
    import { ShortcutEditor } from "../ui/dialogs/shortcut-editor.slint";
    import { ShortcutCheck, Shortcuts } from "../ui/shortcuts.slint";
    import { ContactsView } from "../ui/views/contacts-view.slint";
    import { FilesUi, FilesView } from "../ui/views/files-view.slint";
    export { FilesUi, MotionSettings, ShortcutCheck, Shortcuts, UiDirection }

    // Drawings in rows of 20px, each at the side where the interface starts.
    export component Drawings inherits Window {
        in property <image> picture;
        width: 100px;
        height: 100px;
        background: white;

        Rectangle {
            x: 10px;
            y: 0px;
            width: 50px;
            height: 20px;
            border-top-left-radius: 16px;
            background: black;
        }
        Rectangle {
            x: 10px;
            y: 20px;
            width: 80px;
            height: 20px;
            background: @linear-gradient(90deg, black, white);
        }
        Image {
            x: 10px;
            y: 40px;
            width: 80px;
            height: 20px;
            source: root.picture;
            image-fit: contain;
            horizontal-alignment: left;
        }
        Text {
            x: 10px;
            y: 60px;
            width: 80px;
            height: 20px;
            text: "OO";
            color: black;
        }
        TextInput {
            x: 10px;
            y: 80px;
            width: 80px;
            height: 20px;
            color: black;
            init => { self.focus(); }
        }
    }

    // What someone wrote, in lines of the same height.
    export component Description inherits Window {
        in property <string> text;
        out property <length> line-height: written.preferred-height / 3;
        width: 200px;
        height: 100px;
        background: white;
        LeftToRight {
            written := Text {
                x: 0px;
                y: 0px;
                width: 100%;
                text: root.text;
                color: black;
                wrap: word-wrap;
            }
        }
    }

    // A box 10px into a part of the window, which tells how far into the box
    // a press was.
    component Box inherits TouchArea {
        in property <string> name;
        x: 10px;
        width: 30px;
        accessible-role: button;
        accessible-label: root.name;
    }

    // Each part twice, of which the second keeps its sides.
    export component Parts inherits Window {
        callback pressed(at: length);
        callback key(text: string);
        public function focus-one(marked: bool) {
            if marked { marked-scope.focus(); } else { scope.focus(); }
        }
        width: 300px;
        height: 100px;

        // They fill the window, so the boxes are over them.
        scope := FocusScope {
            key-pressed(event) => { root.key(event.text); accept }
        }
        marked-scope := LeftToRightScope {
            key-pressed(event) => { root.key(event.text); accept }
        }

        Rectangle {
            x: 20px;
            y: 0px;
            width: 100px;
            height: 40px;
            Box {
                name: "Plain";
                clicked => { root.pressed(self.pressed-x); }
            }
        }
        LeftToRight {
            x: 20px;
            y: 50px;
            width: 100px;
            height: 40px;
            Box {
                name: "Marked";
                clicked => { root.pressed(self.pressed-x); }
            }
        }
    }

    export component Field inherits Window {
        in property <string> text;
        out property <int> cursor: input.cursor-position-byte-offset;
        width: 160px;
        height: 40px;
        input := TextInput {
            text: root.text;
            single-line: true;
            init => { self.focus(); }
        }
    }

    export component Name inherits Window {
        in property <string> stem;
        width: 160px;
        height: 40px;
        FileName {
            x: 0px;
            width: 100%;
            stem: root.stem;
            extension: ".pdf";
            color: black;
            font-size: 13px;
        }
    }

    export component Workspace inherits Window {
        in property <bool> files;
        in property <bool> compact;
        in-out property <length> list-width: 420px;
        in-out property <bool> detail;
        in-out property <int> contact;

        if !root.files : ContactsView {
            x: 0px;
            width: 100%;
            height: 100%;
            available-width: root.width;
            compact: root.compact;
            list-pane-width <=> root.list-width;
            detail-page-visible <=> root.detail;
            contacts: [{ id: 17, name: "Ada", email: "ada@example.com" }];
            has-selected: root.contact == 17;
            selected-id: root.contact;
            select-contact(id) => { root.contact = id; root.detail = true; }
            close-contact => { root.detail = false; }
        }
        if root.files : FilesView {
            x: 0px;
            width: 100%;
            height: 100%;
            available-width: root.width;
            compact: root.compact;
            list-pane-width <=> root.list-width;
        }
    }

    export component Recorder inherits Window {
        width: 420px;
        height: 400px;
        ShortcutEditor { action: "archive"; }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The window a component of this file shows itself in.
fn window(width: u32, height: u32) -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window.set_size(slint::PhysicalSize::new(width, height));
    window
}

/// Turns the interface around, as the app does (src/direction.rs).
fn turn<'a, Ui: ComponentHandle>(ui: &'a Ui, right_to_left: bool)
where
    UiDirection<'a>: Global<'a, Ui>,
{
    i_slint_core::mirroring::set_right_to_left(right_to_left);
    ui.global::<UiDirection>().set_right_to_left(right_to_left);
}

fn draw(window: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    let size = window.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    });
    pixels
}

/// The middle of what is black in these rows, counted from the left.
fn middle(pixels: &[Rgb8Pixel], width: usize, rows: Range<usize>) -> f64 {
    let (mut ink, mut places) = (0.0, 0.0);
    for (index, pixel) in pixels
        .iter()
        .enumerate()
        .take(rows.end * width)
        .skip(rows.start * width)
    {
        let black = f64::from(255 - pixel.g);
        ink += black;
        places += black * ((index % width) as f64 + 0.5);
    }
    places / ink
}

/// What shows and is called `value`.
fn find(ui: &impl ComponentHandle, property: Property, value: &str) -> Option<ItemRc> {
    ItemRc::new_root(WindowInner::from_pub(ui.window()).component()).visit_descendants(|item| {
        // From right to left marks keep a value apart from the words around it.
        let text = item
            .accessible_string_property(property)
            .map(|text| text.replace(['\u{200f}', '\u{2068}', '\u{2069}'], ""));
        let is_it = text.as_deref() == Some(value);
        if is_it && item.is_visible() {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

fn labelled(ui: &impl ComponentHandle, label: &str) -> ItemRc {
    find(ui, Property::Label, label).unwrap_or_else(|| panic!("nothing shown is called {label:?}"))
}

/// From where to where an element goes across the window.
fn across(item: &ItemRc) -> Range<f32> {
    let geometry = item.geometry();
    let start = item.map_to_window(geometry.origin).x;
    start..start + geometry.width()
}

fn center(item: &ItemRc) -> LogicalPosition {
    let geometry = item.geometry();
    let center = item.map_to_window(geometry.center());
    LogicalPosition::new(center.x, center.y)
}

fn drag(ui: &impl ComponentHandle, from: LogicalPosition, by: f32) {
    let button = PointerEventButton::Left;
    let to = LogicalPosition::new(from.x + by, from.y);
    for event in [
        WindowEvent::PointerPressed {
            position: from,
            button,
        },
        WindowEvent::PointerMoved { position: to },
        WindowEvent::PointerReleased {
            position: to,
            button,
        },
    ] {
        ui.window().dispatch_event(event);
    }
}

fn click(ui: &impl ComponentHandle, at: LogicalPosition) {
    drag(ui, at, 0.0);
}

fn press(ui: &impl ComponentHandle, key: Key) {
    let text = SharedString::from(key);
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

/// What an element draws changes sides with it: a corner, a gradient, a picture
/// in its place, a text and the cursor of an empty field.
#[test]
fn drawings_change_sides() {
    const WIDTH: usize = 100;
    let window = window(100, 100);
    let ui = Drawings::new().unwrap();
    let black = slint::SharedPixelBuffer::<Rgb8Pixel>::new(10, 20);
    ui.set_picture(slint::Image::from_rgb8(black));
    ui.show().unwrap();
    let drawn = [false, true].map(|right_to_left| {
        turn(&ui, right_to_left);
        draw(&window)
    });
    for (row, what) in ["corner", "gradient", "picture", "text", "cursor"]
        .into_iter()
        .enumerate()
    {
        let [from_the_left, from_the_right] = drawn
            .each_ref()
            .map(|pixels| middle(pixels, WIDTH, row * 20..(row + 1) * 20));
        assert!(from_the_left < 40.0, "{what} at {from_the_left}");
        let other_side = WIDTH as f64 - from_the_left;
        assert!(
            (from_the_right - other_side).abs() < 1.0,
            "{what} at {from_the_right}, not {other_side}"
        );
    }
    ui.hide().unwrap();
}

/// Each paragraph of what someone wrote is on the side it reads from, whichever
/// way the interface goes. Digits go with the paragraph above them.
#[test]
fn a_written_text_has_its_own_sides() {
    const WIDTH: usize = 200;
    let window = window(200, 100);
    let ui = Description::new().unwrap();
    ui.set_text("Ada\nאבג\n12".into());
    ui.show().unwrap();
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        let pixels = draw(&window);
        let row = |line: usize| (line as f32 * ui.get_line_height()) as usize;
        for (line, on_the_right) in [false, true, true].into_iter().enumerate() {
            let place = middle(&pixels, WIDTH, row(line)..row(line + 1));
            assert_eq!(
                place > 100.0,
                on_the_right,
                "line {line} at {place}, {right_to_left}"
            );
        }
    }
    ui.hide().unwrap();
}

/// A marked part goes to the other side with the rest, and its inside stays
/// as it is, with the pointer's places and the arrow keys.
#[test]
fn a_marked_part_keeps_its_sides() {
    let window = window(300, 100);
    let ui = Parts::new().unwrap();
    let pressed = Rc::new(RefCell::new(Vec::new()));
    let log = pressed.clone();
    ui.on_pressed(move |at| log.borrow_mut().push(at));
    let keys = Rc::new(RefCell::new(Vec::new()));
    let log = keys.clone();
    ui.on_key(move |text| log.borrow_mut().push(text));
    ui.show().unwrap();
    for (right_to_left, plain, marked) in [(false, 30.0, 30.0), (true, 240.0, 190.0)] {
        turn(&ui, right_to_left);
        draw(&window);
        for (name, start) in [("Plain", plain), ("Marked", marked)] {
            let item = labelled(&ui, name);
            assert_eq!(across(&item), start..start + 30.0, "{name}");
            let y = center(&item).y;
            // Its first pixel, one inside, its last one and the one beside it.
            for at in [0.0, 5.0, 29.0, 30.0] {
                click(&ui, LogicalPosition::new(start + at, y));
            }
        }
        // From the side the inside counts from.
        let from_the_right = if right_to_left {
            [30.0, 25.0, 1.0]
        } else {
            [0.0, 5.0, 29.0]
        };
        let pressed = pressed.take();
        let expected = [from_the_right, [0.0, 5.0, 29.0]].concat();
        assert_eq!(pressed.len(), expected.len(), "{pressed:?}");
        for (place, expected) in pressed.iter().zip(expected) {
            assert!((place - expected).abs() < 0.001, "{pressed:?}");
        }

        for part in [false, true] {
            ui.invoke_focus_one(part);
            press(&ui, Key::RightArrow);
        }
        let onward = if right_to_left {
            Key::LeftArrow
        } else {
            Key::RightArrow
        };
        let expected = [onward, Key::RightArrow].map(SharedString::from);
        assert_eq!(keys.take(), expected);
    }
    ui.hide().unwrap();
}

/// An arrow key moves the cursor of a field to its own side, whichever way the
/// text and the interface go.
#[test]
fn an_arrow_key_moves_the_cursor_to_its_own_side() {
    let window = window(160, 40);
    let ui = Field::new().unwrap();
    ui.show().unwrap();
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        for (text, letter, on, back) in [
            ("ab", 1, Key::RightArrow, Key::LeftArrow),
            ("אב", 2, Key::LeftArrow, Key::RightArrow),
        ] {
            ui.set_text(text.into());
            draw(&window);
            let mut places = Vec::new();
            for key in [back, back, on, on, on, back] {
                press(&ui, key);
                places.push(ui.get_cursor() / letter);
            }
            assert_eq!(places[1..], [0, 1, 2, 2, 1], "{text}");
        }
    }
    ui.hide().unwrap();
}

/// A name that is too long gives way at its end, and its type comes right
/// after what shows of it, in every language and with every name.
#[test]
fn a_files_type_comes_after_its_name() {
    let window = window(160, 40);
    let ui = Name::new().unwrap();
    ui.show().unwrap();
    let texts = || {
        let mut found = Vec::new();
        ItemRc::new_root(WindowInner::from_pub(ui.window()).component()).visit_descendants(
            |item| {
                let text = if let Some(text) = item.downcast::<SimpleText>() {
                    text.as_pin_ref().text()
                } else if let Some(text) = item.downcast::<ComplexText>() {
                    text.as_pin_ref().text()
                } else {
                    return ControlFlow::<()>::Continue(());
                };
                found.push((text.to_string(), across(item)));
                ControlFlow::Continue(())
            },
        );
        found
    };
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        for (stem, long) in [
            ("Report", false),
            ("تقرير", false),
            ("The report of the first six months of this year", true),
            ("تقرير الأشهر الستة الأولى من هذا العام مع الملاحق", true),
        ] {
            ui.set_stem(stem.into());
            draw(&window);
            let [(name, start), (kind, end)] = &texts()[..] else {
                panic!("a name has two parts");
            };
            assert_eq!((name.as_str(), kind.as_str()), (stem, ".pdf"));
            assert_eq!(start.end, end.start, "{stem}");
            assert!(end.end > end.start + 10.0, "{stem} shows its type");
            // It stands where the interface starts, and fills a narrow place.
            if long || !right_to_left {
                assert_eq!(start.start, 0.0, "{stem}");
            }
            if long || right_to_left {
                assert_eq!(end.end, 160.0, "{stem}");
            }
        }
    }
    ui.hide().unwrap();
}

/// The divider beside a list follows the pointer on either side, and on a
/// phone the way back is where the interface starts.
#[test]
fn a_list_is_resized_and_left_from_either_side() {
    let window = window(1200, 800);
    let ui = Workspace::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let files = ui.global::<FilesUi>();
    files.set_rows(slint::ModelRc::from([FileRow {
        name: "Report.pdf".into(),
        stem: "Report".into(),
        extension: ".pdf".into(),
        sender: "Ann".into(),
        attachment: true,
        readable: true,
        ..Default::default()
    }]));
    let weak = ui.as_weak();
    files.on_command(move |action, _, _| {
        if action == "preview" {
            weak.unwrap().global::<FilesUi>().set_preview_open(true);
        }
    });
    ui.show().unwrap();
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        for (is_files, divider, row, back) in [
            (false, "Contact list width", "Open Ada", "Back to contacts"),
            (true, "File list width", "Report.pdf, Ann", "Back to files"),
        ] {
            ui.set_files(is_files);
            ui.set_compact(false);
            ui.set_list_width(420.0);
            ui.window().set_size(slint::PhysicalSize::new(1200, 800));
            draw(&window);
            let divider = center(&labelled(&ui, divider));
            let toward_the_detail = if right_to_left { -32.0 } else { 32.0 };
            assert_eq!(center(&labelled(&ui, row)).x > divider.x, right_to_left);
            drag(&ui, divider, toward_the_detail);
            draw(&window);
            assert_eq!(ui.get_list_width(), 452.0);

            ui.set_compact(true);
            ui.window().set_size(slint::PhysicalSize::new(390, 800));
            draw(&window);
            click(&ui, center(&labelled(&ui, row)));
            draw(&window);
            assert!(find(&ui, Property::Label, row).is_none());
            let back = center(&labelled(&ui, back));
            assert_eq!(back.x > 195.0, right_to_left);
            click(&ui, back);
            draw(&window);
            labelled(&ui, row);
        }
    }
    ui.hide().unwrap();
}

/// The arrow keys change places for moving through an interface that goes
/// from right to left. A shortcut is the key the person pressed.
#[test]
fn a_recorded_arrow_is_the_key_that_was_pressed() {
    let window = window(420, 400);
    let ui = Recorder::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    let keys = Rc::new(RefCell::new(Vec::new()));
    let log = keys.clone();
    ui.global::<Shortcuts>()
        .on_check(move |_, text, control, _, _, _| {
            let modifier = text == SharedString::from(Key::Control);
            if !modifier {
                log.borrow_mut().push((text, control));
            }
            ShortcutCheck {
                outcome: if modifier { "waiting" } else { "refused" }.into(),
                ..Default::default()
            }
        });
    ui.show().unwrap();
    for right_to_left in [false, true] {
        turn(&ui, right_to_left);
        draw(&window);
        labelled(&ui, "Add a shortcut").accessible_action(&AccessibilityAction::Default);
        draw(&window);
        let control = SharedString::from(Key::Control);
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: control.clone(),
        });
        press(&ui, Key::RightArrow);
        press(&ui, Key::LeftArrow);
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: control });
        let pressed = [Key::RightArrow, Key::LeftArrow].map(|key| (SharedString::from(key), true));
        assert_eq!(keys.take(), pressed);
        press(&ui, Key::Escape);
    }
    ui.hide().unwrap();
}
