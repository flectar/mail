//! A window with text fields, or Apple's own in the same places, for a test that types and taps in both.
use i_slint_core::items::{DrawnText, TextCursorAffinity, TextInput};
use i_slint_core::lengths::{LogicalPoint, LogicalRect};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::ffi::{CStr, c_char};
use std::rc::Rc;
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../../../src/input_method.rs"]
mod input_method;
mod watch;
use watch::{prepare, watch};

slint::slint! {
    import { TextPressArea } from "../../../../ui/components/text-press-area.slint";
    import { State, Text, Field, Form } from "../ui/form.slint";
    export { State, Form }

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
            text-has-focus: area.has-focus;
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
    let Some(main) = MAIN.with_borrow(|main| main.as_ref().and_then(slint::Weak::upgrade)) else {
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

/// As `pointer` in src/composer.rs does it.
fn pointed(kind: &str, x: f32, y: f32) {
    let Some(main) = MAIN.with_borrow(|main| main.as_ref().and_then(slint::Weak::upgrade)) else {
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

#[unsafe(no_mangle)]
extern "C" fn typing_main() {
    prepare();
    if std::env::var("KIND").as_deref() == Ok("native") {
        unsafe extern "C" {
            fn typing_native();
        }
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
        watch(&menus.global::<State>(), |name| {
            if name == "area" && std::env::var_os("RICH").is_some() {
                keep_formatting();
            }
        });
        return menus.run().unwrap();
    }
    if std::env::var("PAGE").as_deref() == Ok("form") {
        let form = Form::new().unwrap();
        watch(&form.global::<State>(), |_| {});
        form.global::<State>()
            .set_strip(std::env::var_os("STRIP").is_some());
        return form.run().unwrap();
    }
    let main = Main::new().unwrap();
    main.set_secret(std::env::var_os("SECRET").is_some());
    main.set_drawn(std::env::var_os("DRAWN").is_some());
    MAIN.set(Some(main.as_weak()));
    let state = main.global::<State>();
    watch(&state, |_| {});
    state.on_pointed(|kind, x, y| pointed(&kind, x, y));
    main.run().unwrap();
}
