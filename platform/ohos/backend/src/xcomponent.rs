//! XComponent callbacks: surface lifecycle, touch and key input.
//!
//! The callback table is registered from the NAPI module `Init` (see the demo
//! cdylib) and every callback runs on the OHOS main thread. They never touch
//! Slint; they only convert the native input into [`BackendEvent`]s and hand
//! them to the Slint thread through the channel installed by
//! [`crate::start`].

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::event::{BackendEvent, MouseAction, MouseButton, SendPtr, TouchPhase};
use crate::ffi;
use crate::present::SurfaceGate;

static EVENTS: OnceLock<Mutex<Sender<BackendEvent>>> = OnceLock::new();
static GATE: OnceLock<Arc<SurfaceGate>> = OnceLock::new();
/// Whether the window is currently visible. Presenting into a hidden window
/// can block on the compositor's buffer queue, so frames are skipped until
/// the surface is shown again.
static VISIBLE: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Touch diagnostics: log the first few events so input delivery is visible in
/// hilog without flooding it.
static TOUCH_LOGGED: AtomicU32 = AtomicU32::new(0);
const TOUCH_LOG_LIMIT: u32 = 40;

/// Wheel diagnostics: log the first few scroll events with the raw platform
/// value, so the unit and sign can be checked against a device.
static SCROLL_LOGGED: AtomicU32 = AtomicU32::new(0);
const SCROLL_LOG_LIMIT: u32 = 10;

/// Slint scrolls 50 logical pixels per wheel line, matching the desktop
/// backend. OHOS mouse-wheel axis values are in degrees and include the user's
/// scroll-step setting; touchpad axis values are already in pixels, and
/// `GetScrollStep` returns 0 for them.
const LOGICAL_PX_PER_WHEEL_STEP: f32 = 50.0;

/// Modifier state used for character translation: OHOS key events carry only
/// key codes, not text.
static KEY_SHIFT: AtomicBool = AtomicBool::new(false);
static KEY_CAPS_LOCK: AtomicBool = AtomicBool::new(false);

/// The source of the last input event, as an ArkTS
/// `inputMethod.RequestKeyboardReason` value. Slint asks for the input method
/// shortly after the event that focuses a field; passing this source lets the
/// input method decide whether to raise the soft keyboard, as ArkUI's own text
/// fields do.
const INPUT_REASON_NONE: u32 = 0;
const INPUT_REASON_MOUSE: u32 = 1;
const INPUT_REASON_TOUCH: u32 = 2;
static INPUT_REASON: AtomicU32 = AtomicU32::new(INPUT_REASON_NONE);

/// The input source of the event that last reached the window.
pub(crate) fn input_reason() -> i32 {
    INPUT_REASON.load(Ordering::Relaxed) as i32
}

/// The left button of a mouse, by the callback that reported it. ArkUI sends
/// it as a touch and right after as a mouse event, or turns it into a touch
/// alone (`ConvertMouseToTouchIfNeeded`). So the first report counts, and the
/// touch has no further part once the mouse event is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeftButton {
    Up,
    DownByTouch,
    DownByMouse,
}

static LEFT_BUTTON: Mutex<LeftButton> = Mutex::new(LeftButton::Up);

impl LeftButton {
    /// Take in a mouse event. Returns whether the window has it already.
    fn repeats(&mut self, action: MouseAction, button: MouseButton, by_touch: bool) -> bool {
        match action {
            MouseAction::Press | MouseAction::Release if button != MouseButton::Left => false,
            MouseAction::Press if by_touch => {
                *self = Self::DownByTouch;
                false
            }
            MouseAction::Press => std::mem::replace(self, Self::DownByMouse) == Self::DownByTouch,
            _ if by_touch && *self == Self::DownByMouse => true,
            MouseAction::Release => std::mem::replace(self, Self::Up) == Self::Up,
            MouseAction::Cancel => {
                *self = Self::Up;
                false
            }
            MouseAction::Move => false,
        }
    }
}

/// Key codes currently held down, for auto-repeat detection.
static KEYS_DOWN: OnceLock<Mutex<Vec<i32>>> = OnceLock::new();

fn keys_down() -> &'static Mutex<Vec<i32>> {
    KEYS_DOWN.get_or_init(|| Mutex::new(Vec::new()))
}

/// Record a key-down. Returns `true` when the key was already held, i.e. the
/// event is an auto-repeat.
fn mark_key_down(code: i32) -> bool {
    match keys_down().lock() {
        Ok(mut keys) => {
            if keys.contains(&code) {
                true
            } else {
                keys.push(code);
                false
            }
        }
        Err(_) => false,
    }
}

fn mark_key_up(code: i32) {
    if let Ok(mut keys) = keys_down().lock() {
        keys.retain(|held| *held != code);
    }
}

fn any_held(codes: &[i32]) -> bool {
    keys_down()
        .lock()
        .is_ok_and(|keys| keys.iter().any(|held| codes.contains(held)))
}

/// Whether Slint has seen a Ctrl key go down and not come up again.
pub(crate) fn ctrl_held() -> bool {
    any_held(&[ffi::KEY_CTRL_LEFT, ffi::KEY_CTRL_RIGHT])
}

/// Shortcut keys dropped as the echo of an input method's extend action. Their
/// repeats and release are dropped with them.
static ECHOES: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Whether this key event repeats a shortcut that an extend action already
/// performed (see [`crate::ime::shortcut_key`]).
fn is_echo(code: i32, down: bool, repeat: bool) -> bool {
    let Ok(mut echoes) = ECHOES.lock() else {
        return false;
    };
    if let Some(index) = echoes.iter().position(|held| *held == code) {
        if !down {
            echoes.swap_remove(index);
        }
        return true;
    }
    // Only Ctrl alone makes these keys a shortcut.
    if !down
        || repeat
        || !ctrl_held()
        || KEY_SHIFT.load(Ordering::Relaxed)
        || any_held(&[
            ffi::KEY_ALT_LEFT,
            ffi::KEY_ALT_RIGHT,
            ffi::KEY_META_LEFT,
            ffi::KEY_META_RIGHT,
        ])
    {
        return false;
    }
    let Some(shortcut) = crate::ime::ExtendAction::from_key(code) else {
        return false;
    };
    if crate::ime::shortcut_key(shortcut) {
        return false;
    }
    echoes.push(code);
    true
}

/// How long `OnSurfaceDestroyed` may block the OHOS main thread waiting for the
/// Slint thread to acknowledge the teardown (one frame is ~16 ms).
const DESTROY_ACK_TIMEOUT: Duration = Duration::from_millis(500);

/// Install the channel and gate used by the callbacks. Must run on the OHOS
/// main thread before the first surface callback can fire.
pub fn install(tx: Sender<BackendEvent>, gate: Arc<SurfaceGate>, visible: Arc<AtomicBool>) {
    let _ = EVENTS.set(Mutex::new(tx));
    let _ = GATE.set(gate);
    let _ = VISIBLE.set(visible);
}

pub(crate) fn send(event: BackendEvent) {
    if let Some(tx) = EVENTS.get()
        && let Ok(tx) = tx.lock()
    {
        let _ = tx.send(event);
    }
}

/// Register the surface and touch callbacks on one XComponent instance.
/// Returns the OHOS status code (`0` = success).
///
/// # Safety
///
/// `component` must be the live `OH_NativeXComponent` provided by the
/// XComponent loader on the main thread (the NAPI
/// `__NATIVE_XCOMPONENT_OBJ__` external). The callback table is registered
/// for the process lifetime.
pub unsafe fn register(component: *mut ffi::OH_NativeXComponent) -> i32 {
    // The native side keeps the pointer, so the table must live for the process
    // lifetime. Registration happens once per process.
    let callbacks: &'static mut ffi::OH_NativeXComponent_Callback =
        Box::leak(Box::new(ffi::OH_NativeXComponent_Callback {
            OnSurfaceCreated: Some(on_surface_created),
            OnSurfaceChanged: Some(on_surface_changed),
            OnSurfaceDestroyed: Some(on_surface_destroyed),
            DispatchTouchEvent: Some(dispatch_touch_event),
        }));
    // SAFETY: `component` is a live instance provided by the XComponent loader
    // on the main thread; the callback table is `'static`.
    let rc = unsafe { ffi::OH_NativeXComponent_RegisterCallback(component, callbacks) };
    crate::log::info(&format!("register XComponent callbacks: rc={rc}"));
    // SAFETY: same live component; the callback has the required C signature
    // and only reads the key event handed to it by the loader.
    let rc_key =
        unsafe { ffi::OH_NativeXComponent_RegisterKeyEventCallback(component, on_key_event) };
    crate::log::info(&format!("register XComponent key callback: rc={rc_key}"));
    // Right-click and hover reach the native component only through this
    // callback; without it Slint's ContextMenuArea never sees a right button.
    let mouse_callbacks: &'static mut ffi::OH_NativeXComponent_MouseEvent_Callback =
        Box::leak(Box::new(ffi::OH_NativeXComponent_MouseEvent_Callback {
            DispatchMouseEvent: Some(dispatch_mouse_event),
            DispatchHoverEvent: None,
        }));
    let rc_mouse =
        unsafe { ffi::OH_NativeXComponent_RegisterMouseEventCallback(component, mouse_callbacks) };
    crate::log::info(&format!(
        "register XComponent mouse callback: rc={rc_mouse}"
    ));
    // SAFETY: same live component; the callbacks have the required C signature.
    let rc_show =
        unsafe { ffi::OH_NativeXComponent_RegisterSurfaceShowCallback(component, on_surface_show) };
    let rc_hide =
        unsafe { ffi::OH_NativeXComponent_RegisterSurfaceHideCallback(component, on_surface_hide) };
    crate::log::info(&format!(
        "register XComponent surface show/hide callbacks: {rc_show}/{rc_hide}"
    ));
    // Wheel and touchpad scrolling: the XComponent UI input callback is the
    // only native path for axis events (touch reaches DispatchTouchEvent, but
    // axis events do not).
    // SAFETY: same live component; the callback has the required C signature
    // and only reads the axis event handed to it by the loader.
    let rc_axis = unsafe {
        ffi::OH_NativeXComponent_RegisterUIInputEventCallback(
            component,
            on_axis_event,
            ffi::ARKUI_UIINPUTEVENT_TYPE_AXIS,
        )
    };
    crate::log::info(&format!("register XComponent axis callback: rc={rc_axis}"));
    // The XComponent accessibility provider exists since API 13; register it
    // after the input callbacks so the Slint window is ready when queried.
    // SAFETY: `component` is the live XComponent passed by the loader.
    unsafe { crate::accessibility::install(component) };
    rc
}

unsafe extern "C" fn on_surface_created(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    surface_event(component, window);
}

unsafe extern "C" fn on_surface_changed(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    surface_event(component, window);
}

unsafe extern "C" fn on_surface_show(
    _component: *mut ffi::OH_NativeXComponent,
    _window: *mut c_void,
) {
    if let Some(visible) = VISIBLE.get() {
        visible.store(true, Ordering::Relaxed);
    }
    if let Some(gate) = GATE.get() {
        gate.ensure_up();
    }
    send(BackendEvent::SurfaceShown);
}

unsafe extern "C" fn on_surface_hide(
    _component: *mut ffi::OH_NativeXComponent,
    _window: *mut c_void,
) {
    // Only stop *submitting* frames: a hidden window can stop the compositor
    // from consuming buffers, and a blocking buffer request would freeze the
    // render thread. The surface gate is left alone here, so a missed show
    // callback cannot leave the window permanently undrawn.
    if let Some(visible) = VISIBLE.get() {
        visible.store(false, Ordering::Relaxed);
    }
    reset_modifiers();
    send(BackendEvent::SurfaceHidden);
}

/// Forget modifier and auto-repeat state when the window loses focus. A key-up
/// delivered to another window would otherwise leave Shift/CapsLock stuck.
fn reset_modifiers() {
    KEY_SHIFT.store(false, Ordering::Relaxed);
    KEY_CAPS_LOCK.store(false, Ordering::Relaxed);
    if let Ok(mut keys) = keys_down().lock() {
        keys.clear();
    }
    if let Ok(mut echoes) = ECHOES.lock() {
        echoes.clear();
    }
}

fn surface_event(component: *mut ffi::OH_NativeXComponent, window: *mut c_void) {
    if window.is_null() {
        return;
    }
    if let Some(visible) = VISIBLE.get() {
        visible.store(true, Ordering::Relaxed);
    }
    let mut width: u64 = 0;
    let mut height: u64 = 0;
    // SAFETY: both pointers are provided by the XComponent callback contract.
    let rc = unsafe {
        ffi::OH_NativeXComponent_GetXComponentSize(component, window, &mut width, &mut height)
    };
    if rc != 0 || width == 0 || height == 0 {
        return;
    }
    let Some(gate) = GATE.get() else {
        return;
    };
    let epoch = gate.surface_up();
    crate::log::info(&format!("surface {width}x{height} epoch {epoch}"));
    send(BackendEvent::Surface {
        epoch,
        window: SendPtr(window),
        width: width.min(u32::MAX as u64) as u32,
        height: height.min(u32::MAX as u64) as u32,
    });
}

unsafe extern "C" fn on_surface_destroyed(
    _component: *mut ffi::OH_NativeXComponent,
    _window: *mut c_void,
) {
    let Some(gate) = GATE.get().cloned() else {
        return;
    };
    reset_modifiers();
    let epoch = gate.begin_destroy();
    send(BackendEvent::SurfaceDestroyed { epoch });
    if let Some(epoch) = epoch {
        gate.wait_acked(epoch, DESTROY_ACK_TIMEOUT);
    }
}

unsafe extern "C" fn dispatch_touch_event(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    // Any input means the window is interactive again; re-arm presentation in
    // case the surface show callback was missed (modal dialogs, focus moves).
    if let Some(visible) = VISIBLE.get() {
        visible.store(true, Ordering::Relaxed);
    }
    // SAFETY: zeroed is a valid bit pattern for this POD struct.
    let mut touch: ffi::OH_NativeXComponent_TouchEvent = unsafe { core::mem::zeroed() };
    // SAFETY: pointers provided by the callback contract.
    let rc = unsafe { ffi::OH_NativeXComponent_GetTouchEvent(component, window, &mut touch) };
    if rc != 0 {
        return;
    }
    let phase = match touch.type_ {
        ffi::OH_NATIVEXCOMPONENT_DOWN => TouchPhase::Down,
        ffi::OH_NATIVEXCOMPONENT_UP => TouchPhase::Up,
        ffi::OH_NATIVEXCOMPONENT_MOVE => TouchPhase::Move,
        ffi::OH_NATIVEXCOMPONENT_CANCEL => TouchPhase::Cancel,
        _ => return,
    };
    let mut source = 0;
    // SAFETY: pointers provided by the callback contract.
    let rc = unsafe {
        ffi::OH_NativeXComponent_GetTouchEventSourceType(component, touch.id, &mut source)
    };
    if rc == 0 && source == ffi::OH_NATIVEXCOMPONENT_SOURCE_TYPE_MOUSE {
        let action = match phase {
            TouchPhase::Down => MouseAction::Press,
            TouchPhase::Up => MouseAction::Release,
            TouchPhase::Move => MouseAction::Move,
            TouchPhase::Cancel => MouseAction::Cancel,
        };
        send_mouse(touch.x, touch.y, action, MouseButton::Left, true);
        return;
    }
    INPUT_REASON.store(INPUT_REASON_TOUCH, Ordering::Relaxed);
    let seen = TOUCH_LOGGED.fetch_add(1, Ordering::Relaxed);
    let id = touch.id.max(0);
    if seen < TOUCH_LOG_LIMIT {
        crate::log::info(&format!(
            "touch #{seen}: id {id} {phase:?} at ({:.0}, {:.0})",
            touch.x, touch.y
        ));
    }
    send(BackendEvent::Touch {
        id,
        x: touch.x,
        y: touch.y,
        phase,
    });
}

unsafe extern "C" fn dispatch_mouse_event(
    component: *mut ffi::OH_NativeXComponent,
    window: *mut c_void,
) {
    if let Some(visible) = VISIBLE.get() {
        visible.store(true, Ordering::Relaxed);
    }
    let mut mouse: ffi::OH_NativeXComponent_MouseEvent = unsafe { core::mem::zeroed() };
    let rc = unsafe { ffi::OH_NativeXComponent_GetMouseEvent(component, window, &mut mouse) };
    if rc != 0 {
        return;
    }
    let action = match mouse.action {
        ffi::OH_NATIVEXCOMPONENT_MOUSE_PRESS => MouseAction::Press,
        ffi::OH_NATIVEXCOMPONENT_MOUSE_RELEASE => MouseAction::Release,
        ffi::OH_NATIVEXCOMPONENT_MOUSE_MOVE => MouseAction::Move,
        ffi::OH_NATIVEXCOMPONENT_MOUSE_CANCEL => MouseAction::Cancel,
        _ => return,
    };
    let button = match mouse.button {
        ffi::OH_NATIVEXCOMPONENT_LEFT_BUTTON => MouseButton::Left,
        ffi::OH_NATIVEXCOMPONENT_RIGHT_BUTTON => MouseButton::Right,
        ffi::OH_NATIVEXCOMPONENT_MIDDLE_BUTTON => MouseButton::Middle,
        _ => MouseButton::Other,
    };
    send_mouse(mouse.x, mouse.y, action, button, false);
}

/// Pass on a mouse event that the window doesn't have yet.
fn send_mouse(x: f32, y: f32, action: MouseAction, button: MouseButton, by_touch: bool) {
    if LEFT_BUTTON
        .lock()
        .is_ok_and(|mut left| left.repeats(action, button, by_touch))
    {
        return;
    }
    INPUT_REASON.store(INPUT_REASON_MOUSE, Ordering::Relaxed);
    send(BackendEvent::Mouse {
        x,
        y,
        action,
        button,
    });
}

/// Wheel and touchpad scrolling arrives only through the XComponent UI input
/// callback; the touch callback never sees axis events.
unsafe extern "C" fn on_axis_event(
    _component: *mut ffi::OH_NativeXComponent,
    event: *mut ffi::ArkUI_UIInputEvent,
    _type: i32,
) {
    if event.is_null() {
        return;
    }
    // Any input means the window is interactive again (see the touch handler).
    if let Some(visible) = VISIBLE.get() {
        visible.store(true, Ordering::Relaxed);
    }
    // SAFETY: `event` is a live axis event owned by the loader for the
    // duration of this callback.
    let action = unsafe { ffi::OH_ArkUI_AxisEvent_GetAxisAction(event) };
    // BEGIN and UPDATE carry the incremental value; END and CANCEL do not.
    if action != ffi::UI_AXIS_EVENT_ACTION_BEGIN && action != ffi::UI_AXIS_EVENT_ACTION_UPDATE {
        return;
    }
    let vertical = unsafe { ffi::OH_ArkUI_AxisEvent_GetVerticalAxisValue(event) } as f32;
    let horizontal = unsafe { ffi::OH_ArkUI_AxisEvent_GetHorizontalAxisValue(event) } as f32;
    if vertical == 0.0 && horizontal == 0.0 {
        return;
    }
    let scroll_step = unsafe { ffi::OH_ArkUI_AxisEvent_GetScrollStep(event) };
    let logical_per_axis_unit = if scroll_step > 0 {
        // The wheel axis value already includes the user's scroll step; the
        // standard notch is 15 degrees and should scroll 50 logical pixels.
        // Do not divide by GetScrollStep, which cancels the system setting.
        LOGICAL_PX_PER_WHEEL_STEP / 15.0
    } else {
        // Touchpad: the axis value is already a pixel delta.
        1.0
    };
    let x = unsafe { ffi::OH_ArkUI_PointerEvent_GetX(event) };
    let y = unsafe { ffi::OH_ArkUI_PointerEvent_GetY(event) };
    let seen = SCROLL_LOGGED.fetch_add(1, Ordering::Relaxed);
    if seen < SCROLL_LOG_LIMIT {
        crate::log::info(&format!(
            "scroll #{seen}: action={action} step={scroll_step} raw=({horizontal:.2}, {vertical:.2}) at ({x:.0}, {y:.0})"
        ));
    }
    // OHOS reports positive axis values toward the end of the content (wheel
    // down / touchpad swipe up with natural scrolling), the opposite of
    // Slint's positive delta (toward the start), so invert both axes.
    send(BackendEvent::Scroll {
        x,
        y,
        delta_x: -horizontal * logical_per_axis_unit,
        delta_y: -vertical * logical_per_axis_unit,
    });
}

unsafe extern "C" fn on_key_event(component: *mut ffi::OH_NativeXComponent, _window: *mut c_void) {
    if let Some(visible) = VISIBLE.get() {
        visible.store(true, Ordering::Relaxed);
    }
    let mut event: *mut ffi::OH_NativeXComponent_KeyEvent = core::ptr::null_mut();
    // SAFETY: pointers provided by the callback contract.
    if unsafe { ffi::OH_NativeXComponent_GetKeyEvent(component, &mut event) } != 0
        || event.is_null()
    {
        return;
    }
    let mut action: i32 = -1;
    let mut code: i32 = -1;
    // SAFETY: `event` is a live instance owned by the XComponent for the
    // duration of this callback.
    let ok = unsafe {
        ffi::OH_NativeXComponent_GetKeyEventAction(event, &mut action) == 0
            && ffi::OH_NativeXComponent_GetKeyEventCode(event, &mut code) == 0
    };
    if !ok || action < 0 {
        return;
    }
    INPUT_REASON.store(INPUT_REASON_NONE, Ordering::Relaxed);
    let down = action == ffi::OH_NATIVEXCOMPONENT_KEY_ACTION_DOWN;
    match code {
        ffi::KEY_SHIFT_LEFT | ffi::KEY_SHIFT_RIGHT => KEY_SHIFT.store(down, Ordering::Relaxed),
        ffi::KEY_CAPS_LOCK if down => {
            KEY_CAPS_LOCK.fetch_xor(true, Ordering::Relaxed);
        }
        _ => {}
    }
    let repeat = if down {
        mark_key_down(code)
    } else {
        mark_key_up(code);
        false
    };
    if is_echo(code, down, repeat) {
        return;
    }
    let Some(text) = translate_key(code) else {
        return;
    };
    send(BackendEvent::Key { text, down, repeat });
}

/// Translate an OHOS key code into Slint's key-text representation (US
/// layout). Returns `None` for keys the backend does not handle.
fn translate_key(code: i32) -> Option<slint::SharedString> {
    use slint::platform::Key;

    let shift = KEY_SHIFT.load(Ordering::Relaxed);
    let caps = KEY_CAPS_LOCK.load(Ordering::Relaxed);

    let printable = |unshifted: &str, shifted: &str| {
        slint::SharedString::from(if shift { shifted } else { unshifted })
    };

    let text: slint::SharedString = match code {
        ffi::KEY_DIGIT_BASE..=2009 => {
            const UNSHIFTED: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
            const SHIFTED: [&str; 10] = [")", "!", "@", "#", "$", "%", "^", "&", "*", "("];
            let index = (code - ffi::KEY_DIGIT_BASE) as usize;
            printable(UNSHIFTED[index], SHIFTED[index])
        }
        ffi::KEY_A..=ffi::KEY_Z => {
            let ch = (b'a' + (code - ffi::KEY_A) as u8) as char;
            let ch = if shift ^ caps {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            ch.to_string().into()
        }
        ffi::KEY_COMMA => printable(",", "<"),
        ffi::KEY_PERIOD => printable(".", ">"),
        ffi::KEY_GRAVE => printable("`", "~"),
        ffi::KEY_MINUS => printable("-", "_"),
        ffi::KEY_EQUALS => printable("=", "+"),
        ffi::KEY_LEFT_BRACKET => printable("[", "{"),
        ffi::KEY_RIGHT_BRACKET => printable("]", "}"),
        ffi::KEY_BACKSLASH => printable("\\", "|"),
        ffi::KEY_SEMICOLON => printable(";", ":"),
        ffi::KEY_APOSTROPHE => printable("'", "\""),
        ffi::KEY_SLASH => printable("/", "?"),
        ffi::KEY_AT => slint::SharedString::from("@"),
        ffi::KEY_SPACE => Key::Space.into(),
        ffi::KEY_ENTER => Key::Return.into(),
        ffi::KEY_DEL => Key::Backspace.into(),
        ffi::KEY_FORWARD_DEL => Key::Delete.into(),
        ffi::KEY_INSERT => Key::Insert.into(),
        ffi::KEY_TAB => Key::Tab.into(),
        ffi::KEY_ESCAPE => Key::Escape.into(),
        ffi::KEY_DPAD_UP => Key::UpArrow.into(),
        ffi::KEY_DPAD_DOWN => Key::DownArrow.into(),
        ffi::KEY_DPAD_LEFT => Key::LeftArrow.into(),
        ffi::KEY_DPAD_RIGHT => Key::RightArrow.into(),
        ffi::KEY_MOVE_HOME => Key::Home.into(),
        ffi::KEY_MOVE_END => Key::End.into(),
        ffi::KEY_PAGE_UP => Key::PageUp.into(),
        ffi::KEY_PAGE_DOWN => Key::PageDown.into(),
        ffi::KEY_SHIFT_LEFT => Key::Shift.into(),
        ffi::KEY_SHIFT_RIGHT => Key::ShiftR.into(),
        ffi::KEY_CTRL_LEFT => Key::Control.into(),
        ffi::KEY_CTRL_RIGHT => Key::ControlR.into(),
        ffi::KEY_ALT_LEFT => Key::Alt.into(),
        ffi::KEY_ALT_RIGHT => Key::AltGr.into(),
        ffi::KEY_META_LEFT => Key::Meta.into(),
        ffi::KEY_META_RIGHT => Key::MetaR.into(),
        ffi::KEY_CAPS_LOCK => Key::CapsLock.into(),
        _ => return None,
    };
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use MouseAction::{Cancel, Move, Press, Release};

    const TOUCH: bool = true;
    const MOUSE: bool = false;

    /// The left button's reports that reach the window, each by its callback.
    fn passed(reports: &[(MouseAction, bool)]) -> Vec<MouseAction> {
        let mut left = LeftButton::Up;
        let mut passed = reports.to_vec();
        passed.retain(|&(action, by_touch)| !left.repeats(action, MouseButton::Left, by_touch));
        passed.into_iter().map(|(action, _)| action).collect()
    }

    #[test]
    fn a_mouse_reported_as_a_touch_too_counts_once() {
        let both = |action| [(action, TOUCH), (action, MOUSE)];
        let click = [both(Press), both(Release)].concat();
        assert_eq!(passed(&click), [Press, Release]);
        assert_eq!(
            passed(&[click.clone(), click].concat()),
            [Press, Release, Press, Release],
            "a double click is two"
        );
        let drag = [both(Press), both(Move), both(Move), both(Release)].concat();
        assert_eq!(passed(&drag), [Press, Move, Move, Release]);
        let taken = [both(Press), both(Cancel), both(Press), both(Release)].concat();
        assert_eq!(passed(&taken), [Press, Cancel, Press, Release]);
    }

    #[test]
    fn a_mouse_reported_one_way_counts_as_well() {
        for by in [TOUCH, MOUSE] {
            let click = [(Press, by), (Move, by), (Release, by)];
            assert_eq!(passed(&click), [Press, Move, Release]);
            let lost = [(Press, by), (Press, by), (Release, by)];
            assert_eq!(
                passed(&lost),
                [Press, Press, Release],
                "after a lost release"
            );
        }
        assert_eq!(passed(&[(Move, MOUSE)]), [Move], "a hovering mouse");

        let mut left = LeftButton::DownByTouch;
        for action in [Press, Release] {
            assert!(!left.repeats(action, MouseButton::Right, MOUSE));
        }
        assert_eq!(left, LeftButton::DownByTouch, "another button is its own");
    }
}
