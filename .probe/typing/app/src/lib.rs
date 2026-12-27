//! A window with text fields, or Apple's own in the same places, for a test that types and taps in both.
use i_slint_core::items::{DrawnText, TextCursorAffinity, TextInput};
use i_slint_core::lengths::{LogicalPoint, LogicalRect};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};
use std::rc::Rc;
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../../../src/input_method.rs"]
mod input_method;

slint::slint! {
    import { TextPressArea } from "../../../../ui/components/text-press-area.slint";

    export global State {
        callback report(string, string, int, int);
        callback focused(string);
        // What a finger does over the text that the app draws itself.
        callback pointed(string, float, float);
    }

    component Text inherits TextInput {
        in property <string> name;
        x: 0;
        y: 0;
        font-size: 17px;
        color: black;
        changed has-focus => { if self.has-focus { State.focused(root.name); } }
        Timer {
            interval: 16ms;
            running: root.has-focus;
            triggered => { State.report(root.text, root.preedit-text, root.cursor-position-byte-offset, root.anchor-position-byte-offset); }
        }
    }

    component Field inherits Rectangle {
        in property <string> name;
        in-out property <string> text <=> input.text;
        in property <InputType> input-type <=> input.input-type;
        in property <InputMethodHints> hints <=> input.input-method-hints;
        in property <bool> single-line <=> input.single-line;
        in property <bool> read-only <=> input.read-only;
        out property <string> preedit-text: input.preedit-text;
        public function focus-text() { input.focus(); }
        public function leave() { input.clear-focus(); }
        public function to-end() { input.set-selection-offsets(100000, 100000); }
        x: 20px;
        height: 34px;
        background: #e8eef8;
        input := Text {
            name: root.name;
            width: parent.width;
            height: parent.height;
            wrap: root.single-line ? no-wrap : word-wrap;
        }
    }

    export component Main inherits Window {
        in-out property <string> area-text <=> area.text;
        in property <bool> secret;
        // The last field is under an area that takes its fingers, as a message's text is.
        in property <bool> drawn;
        // As a page that takes the place of the last field.
        in property <bool> hides-area;
        // A page with a field of its own.
        in-out property <bool> has-more;
        public function focus-area() { area.focus-text(); area.to-end(); }
        public function leave-area() { area.leave(); }
        background: white;
        Field { y: 70px; width: root.width - 40px; }
        Field { y: 110px; width: root.width - 40px; input-type: root.secret ? password : text; hints: { capitalization: none, auto-correct: false }; }
        Field { y: 150px; width: root.width - 40px; input-type: number; }
        Field { y: 190px; width: root.width - 40px; hints: { capitalization: none, auto-correct: false }; }
        Field { y: 230px; width: root.width - 40px; input-type: decimal; }
        area := Field { visible: !root.hides-area; y: 270px; width: root.width - 40px; height: 100px; single-line: false; }
        if root.has-more: Field { name: "more"; y: 450px; width: root.width - 40px; init => { self.focus-text(); } }
        if root.drawn: TextPressArea {
            x: 20px;
            y: 270px;
            width: root.width - 40px;
            height: 100px;
            preedit-text: area.preedit-text;
            commit-preedit => {
                area.leave();
                area.focus-text();
            }
            take-focus => { area.focus-text(); }
            pointed(kind, at, event) => { State.pointed(kind, at.x / 1px, at.y / 1px); }
        }
    }

    export component Menus inherits Window {
        in property <string> long-text;
        // Room for a finger that goes far up and down.
        in property <bool> tall;
        in-out property <string> area-text <=> area.text;
        public function focus-field(n: int) {
            if n == 0 { empty.focus-text(); }
            else if n == 1 { line.focus-text(); }
            else if n == 2 { secret.focus-text(); }
            else if n == 3 { area.focus-text(); }
            else if n == 4 { long.focus(); }
            else { empty.focus-text(); empty.leave(); }
        }
        background: white;
        empty := Field { name: "empty"; y: 70px; height: 36px; width: root.width - 40px; }
        line := Field { name: "line"; y: 114px; height: 36px; width: root.width - 40px; text: "alpha beta gamma delta"; }
        secret := Field { name: "secret"; y: 158px; height: 36px; width: root.width - 40px; text: "sesame"; input-type: password; }
        area := Field { name: "area"; y: 202px; height: 84px; width: root.width - 40px; text: "one two three\nfour five six\nseven eight nine"; single-line: false; }
        Rectangle {
            x: 20px;
            y: 294px;
            width: root.width - 40px;
            height: root.tall ? 200px : 110px;
            background: #e8eef8;
            clip: true;
            page := Flickable {
                content-height: long.preferred-height;
                long := Text {
                    name: "long";
                    text: root.long-text;
                    single-line: false;
                    wrap: word-wrap;
                    width: page.width;
                    height: max(page.height, self.preferred-height);
                    cursor-position-changed(at) => {
                        if at.y + page.content-y < 0 {
                            page.content-y = -at.y;
                        } else if at.y + 21px + page.content-y > page.height {
                            page.content-y = page.height - at.y - 21px;
                        }
                    }
                }
            }
        }
        Field { name: "shown"; visible: !root.tall; y: 412px; height: 36px; width: root.width - 40px; text: "only to be read"; read-only: true; }
    }
}

unsafe extern "C" {
    fn typing_prepare();
    fn typing_native();
    fn typing_say(name: *const c_char, line: *const c_char);
    fn typing_focused(name: *const c_char);
}

thread_local! {
    static MAIN: RefCell<Option<slint::Weak<Main>>> = const { RefCell::new(None) };
    static MENUS: RefCell<Option<slint::Weak<Menus>>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
extern "C" fn typing_set_text(text: *const c_char) {
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    MAIN.with_borrow(|main| {
        if let Some(main) = main.as_ref().and_then(slint::Weak::upgrade) {
            main.set_area_text(text.into());
            main.invoke_focus_area();
        }
    });
}

/// What the app itself does while a word is being composed: "word" finishes it as saving does, "leave" takes the
/// cursor away, "close" opens a page with a field, or closes that, and "hide" hides the field for a second.
#[unsafe(no_mangle)]
extern "C" fn typing_finish(way: *const c_char) {
    let way = unsafe { CStr::from_ptr(way) };
    let Some(main) =
        MAIN.with_borrow(|main| main.as_ref().and_then(slint::Weak::upgrade))
    else {
        return;
    };
    if way == c"word" {
        input_method::finish_word(main.window());
    } else if way == c"leave" {
        main.invoke_leave_area();
    } else if way == c"close" {
        main.set_has_more(!main.get_has_more());
    } else {
        main.set_hides_area(true);
        slint::Timer::single_shot(Duration::from_secs(1), move || main.set_hides_area(false));
    }
}

#[unsafe(no_mangle)]
extern "C" fn typing_focus(field: i32) {
    MENUS.with_borrow(|menus| {
        if let Some(menus) = menus.as_ref().and_then(slint::Weak::upgrade) {
            menus.invoke_focus_field(field);
        }
    });
}

/// Stands for the composer, which keeps the formatting of what is pasted. Its letters are where the field has them.
struct Formatted;
impl DrawnText for Formatted {
    fn cursor_and_anchor(&self) -> Option<(LogicalRect, LogicalRect)> {
        None
    }
    fn cursor_rect_for_byte_offset(&self, _: usize, _: TextCursorAffinity) -> Option<LogicalRect> {
        None
    }
    fn byte_offset_for_position(&self, _: LogicalPoint) -> Option<usize> {
        None
    }
    fn pastes_formatting(&self) -> bool {
        true
    }
}
fn keep_formatting() {
    MENUS.with_borrow(|menus| {
        let menus = menus.as_ref().and_then(slint::Weak::upgrade).unwrap();
        let focused = WindowInner::from_pub(menus.window())
            .focus_item
            .borrow()
            .upgrade()
            .unwrap();
        let field = focused.downcast::<TextInput>().unwrap();
        field.as_pin_ref().set_drawn_text(Rc::new(Formatted));
    });
}

/// The text as it shows, with [ and ] around what is being composed, and | or { and } for the selection.
fn shown(text: &str, composed: &str, cursor: i32, anchor: i32) -> String {
    let (from, to) = (cursor.min(anchor) as usize, cursor.max(anchor) as usize);
    let (from, to) = (from.min(text.len()), to.min(text.len()));
    if !composed.is_empty() {
        format!("{}[{composed}]{}", &text[..to], &text[to..])
    } else if from == to {
        format!("{}|{}", &text[..to], &text[to..])
    } else {
        format!("{}{{{}}}{}", &text[..from], &text[from..to], &text[to..])
    }
}

/// As `pointer` in src/composer.rs does it.
fn pointed(kind: &str, x: f32, y: f32) {
    let Some(main) =
        MAIN.with_borrow(|main| main.as_ref().and_then(slint::Weak::upgrade))
    else {
        return;
    };
    let window = WindowInner::from_pub(main.window());
    let focused = window.focus_item.borrow().upgrade();
    if matches!(kind, "down" | "touch")
        && let Some(item) = focused
        && let Some(input) = item.downcast::<TextInput>()
    {
        let (input, adapter) = (input.as_pin_ref(), window.window_adapter());
        let (at, _) = input.byte_offset_for_position(LogicalPoint::new(x, y), &adapter, &item);
        input.set_selection_offsets(&adapter, &item, at as i32, at as i32);
    }
    match kind {
        "land" | "down" | "touch" => input_method::text_pressed(main.window()),
        "up" => input_method::show_keyboard_again(main.window()),
        _ => {}
    }
}

fn watch(state: State<'_>) {
    let last = RefCell::new(String::new());
    state.on_report(move |text, composed, cursor, anchor| {
        let now = shown(&text, &composed, cursor, anchor);
        if *last.borrow() != now {
            let line = CString::new(now.as_str()).unwrap();
            unsafe { typing_say(c"slint".as_ptr(), line.as_ptr()) };
            last.replace(now);
        }
    });
    state.on_pointed(|kind, x, y| pointed(&kind, x, y));
    state.on_focused(|name| {
        if name == "area" && std::env::var_os("RICH").is_some() {
            keep_formatting();
        }
        let name = CString::new(name.as_str()).unwrap();
        unsafe { typing_focused(name.as_ptr()) };
    });
}

#[unsafe(no_mangle)]
extern "C" fn typing_main() {
    std::panic::set_hook(Box::new(|panic| {
        let line = CString::new(format!("A PANIC: {panic}")).unwrap();
        unsafe { typing_say(c"slint".as_ptr(), line.as_ptr()) };
    }));
    unsafe { typing_prepare() };
    if std::env::var("KIND").as_deref() == Ok("native") {
        return unsafe { typing_native() };
    }
    if std::env::var("PAGE").as_deref() == Ok("menu") {
        let menus = Menus::new().unwrap();
        let lines: Vec<String> = (1..=40)
            .map(|n| format!("line {n} of a long text"))
            .collect();
        menus.set_long_text(lines.join("\n").into());
        menus.set_tall(std::env::var_os("TALL").is_some());
        if let Ok(text) = std::env::var("TEXT") {
            menus.set_area_text(text.into());
        }
        MENUS.set(Some(menus.as_weak()));
        watch(menus.global::<State>());
        return menus.run().unwrap();
    }
    let main = Main::new().unwrap();
    main.set_secret(std::env::var_os("SECRET").is_some());
    main.set_drawn(std::env::var_os("DRAWN").is_some());
    MAIN.set(Some(main.as_weak()));
    watch(main.global::<State>());
    main.run().unwrap();
}
