//! What the test reads of a page: its text, where it is scrolled to, and who has the cursor.
use crate::State;
use std::cell::RefCell;
use std::ffi::{CString, c_char};

unsafe extern "C" {
    fn typing_prepare();
    fn typing_say(name: *const c_char, line: *const c_char);
    fn typing_tell(line: *const c_char);
    fn typing_focused(name: *const c_char);
}

pub fn prepare() {
    std::panic::set_hook(Box::new(|panic| {
        let line = CString::new(format!("A PANIC: {panic}")).unwrap();
        unsafe { typing_say(c"slint".as_ptr(), line.as_ptr()) };
    }));
    unsafe { typing_prepare() };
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

/// `focused` hears first which field has the cursor now.
pub fn watch(state: &State<'_>, focused: fn(&str)) {
    let last = RefCell::new(String::new());
    state.on_report(move |text, composed, cursor, anchor| {
        let now = shown(&text, &composed, cursor, anchor);
        if *last.borrow() != now {
            let line = CString::new(now.as_str()).unwrap();
            unsafe { typing_say(c"slint".as_ptr(), line.as_ptr()) };
            last.replace(now);
        }
    });
    let last = RefCell::new(String::new());
    state.on_page(move |at, room, edge, width, height| {
        let now = format!(
            "PAGE at {at:.1}, room {room:.1}, keyboard {width:.0} x {height:.1} at {edge:.1}"
        );
        if *last.borrow() != now {
            let line = CString::new(now.as_str()).unwrap();
            unsafe { typing_tell(line.as_ptr()) };
            last.replace(now);
        }
    });
    state.on_focused(move |name| {
        focused(&name);
        let name = CString::new(name.as_str()).unwrap();
        unsafe { typing_focused(name.as_ptr()) };
    });
}
