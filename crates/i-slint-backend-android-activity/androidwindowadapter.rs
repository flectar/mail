// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell:ignore Eisu Endcall Hankaku Headsethook Henkan luma Muhenkan Numpad Pictsymbols Sysrq teriary Thumbl Thumbr Zenkaku

use super::*;
use crate::javahelper::{JavaHelper, print_jni_error};
use android_activity::input::{
    Axis, ButtonState, InputEvent, KeyAction, KeyMapChar, Keycode, MotionAction, MotionEvent,
};
use android_activity::{InputStatus, MainEvent, PollEvent};
use i_slint_core::SharedString;
use i_slint_core::animations::Instant;
use i_slint_core::api::{
    LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, PlatformError, Window,
};
use i_slint_core::input::{
    BackendMouseEvent, InternalKeyEvent, KeyEvent, KeyEventType, TouchHistory, TouchPhase,
};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::PopupClosePolicy;
use i_slint_core::lengths::{LogicalPoint, PhysicalEdges, logical_point_from_api};
use i_slint_core::platform::{
    InternalEvent, Key, PointerEventButton, WindowAdapter, WindowEvent, WindowEventDispatchResult,
    WindowProperties,
};
use i_slint_core::timers::{Timer, TimerMode};
use i_slint_core::window::{InputMethodRequest, PopupWindowLocation, WindowInner};
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

struct LongPressDetection {
    timer: Timer,
    position: LogicalPosition,
    /// Whether the text has taken the press, so that its cursor is there.
    reached_text: Cell<bool>,
    /// Whether the finger has rested for long enough, but the text hadn't taken the press yet.
    waits_for_text: Cell<bool>,
}

/// A finger that went down outside the open popup, where its press would close
/// the popup, held back from the window until it lifts. See `press_closes_popup`.
#[derive(Clone, Copy)]
struct HeldTouch {
    id: i32,
    position: LogicalPoint,
    event_time: Instant,
}

pub struct AndroidWindowAdapter {
    app: AndroidApp,
    pub(crate) window: Window,
    pub(crate) renderer: i_slint_renderer_skia::SkiaRenderer,
    requested_graphics_api: RefCell<Option<i_slint_core::graphics::RequestedGraphicsAPI>>,
    pub(crate) event_queue: EventQueue,
    pub(crate) pending_redraw: Cell<bool>,
    pub(super) java_helper: JavaHelper,
    pub(crate) fullscreen: Cell<bool>,
    light_system_bars: Cell<Option<bool>>,
    /// The offset at which the Slint view is drawn in the native window (account for status bar)
    pub offset: Cell<PhysicalPosition>,

    /// Whether the cursor handle should be shown.
    /// They are shown when taping, but hidden whenever keys are pressed
    /// The cursor's own waits for a tap on the text, see `show_cursor_handle`.
    pub(crate) show_cursor_handles: Cell<bool>,
    /// The color last given to the handles.
    #[cfg(feature = "native-activity")]
    handle_color: Cell<Option<i_slint_core::graphics::Color>>,
    /// Whether the last update came from read-only text without a selection.
    #[cfg(feature = "native-activity")]
    read_only_idle: Cell<bool>,

    long_press: RefCell<Option<LongPressDetection>>,
    /// Whether a long press selected text and the text selection menu waits for the finger to lift.
    show_menu_on_release: Cell<bool>,
    last_pressed_state: Cell<ButtonState>,
    /// The mouse or touchpad whose button is down. See `mouse_button_event`.
    pressed_mouse: Cell<Option<i32>>,
    /// A touch held back from the window until it ends. See `press_closes_popup`.
    held_touch: Cell<Option<HeldTouch>>,

    /// Pending dead-key accent from `KeyMapChar::CombiningAccent`, composed with
    /// the next Unicode key.
    pending_dead_key: Cell<Option<char>>,

    /// The focused text input and whether it only supplies a selection for the text menu.
    #[cfg(feature = "native-activity")]
    ime_client: RefCell<Option<(i_slint_core::item_tree::ItemWeak, bool)>>,
    /// The latest input method update, sent once the current events are processed so the input
    /// method never sees the intermediate states of an edit.
    #[cfg(feature = "native-activity")]
    pending_ime_update: RefCell<Option<i_slint_core::window::InputMethodProperties>>,
    /// Whether the window is losing the focus or getting it back, and the text input with it.
    #[cfg(feature = "native-activity")]
    window_focus_changes: Cell<bool>,
    /// Whether the keyboard was open when the window lost the focus, while the text input that
    /// had it waits to get it back.
    #[cfg(feature = "native-activity")]
    keyboard_was_open: Cell<Option<bool>>,
    /// When the keyboard last left the screen.
    #[cfg(feature = "native-activity")]
    keyboard_closed_at: Cell<Option<std::time::Instant>>,
}

impl WindowAdapter for AndroidWindowAdapter {
    fn window(&self) -> &Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        self.app.native_window().map_or_else(Default::default, |w| PhysicalSize {
            width: w.width() as u32,
            height: w.height() as u32,
        })
    }
    fn renderer(&self) -> &dyn i_slint_core::platform::Renderer {
        &self.renderer
    }

    fn request_redraw(&self) {
        self.pending_redraw.set(true);
    }

    fn update_window_properties(&self, properties: WindowProperties<'_>) {
        let f = properties.is_fullscreen();
        if self.fullscreen.replace(f) != f {
            self.resize().unwrap();
        }

        // The system bars are drawn over the window, so give their icons a color that
        // contrasts with the window background.
        let background = properties.background().color();
        // The perceived brightness (luma) as defined by ITU-R BT.601:
        // https://en.wikipedia.org/wiki/Luma_(video)
        let luma = 0.299 * background.red() as f32
            + 0.587 * background.green() as f32
            + 0.114 * background.blue() as f32;
        let light = luma > 127.5;
        if self.light_system_bars.replace(Some(light)) != Some(light) {
            self.java_helper
                .set_light_system_bars(light)
                .unwrap_or_else(|e| print_jni_error(&self.app, e));
        }
    }

    fn internal(
        &self,
        _: i_slint_core::InternalToken,
    ) -> Option<&dyn i_slint_core::window::WindowAdapterInternal> {
        Some(self)
    }
}

impl i_slint_core::window::WindowAdapterInternal for AndroidWindowAdapter {
    fn text_pressed(&self) {
        if let Some(press) = &*self.long_press.borrow() {
            press.reached_text.set(true);
            if press.waits_for_text.get() {
                press.timer.start(TimerMode::SingleShot, Duration::ZERO, long_press_timeout);
            }
        }
    }

    fn text_held(&self) {
        // A mouse gets the menu at once.
        if self.pressed_mouse.get().is_none() {
            self.long_press.take();
            self.request_menu_on_release();
        }
    }

    #[cfg(feature = "native-activity")]
    fn input_method_request(&self, request: InputMethodRequest) {
        let set_client = |props: &i_slint_core::window::InputMethodProperties| {
            self.pending_ime_update.take();
            let focus_item = WindowInner::from_pub(&self.window).focus_item.borrow().clone();
            let client = Some((focus_item, props.read_only));
            let new_client = self.ime_client.replace(client.clone()) != client;
            self.java_helper
                .set_imm_data(
                    props,
                    self.window.scale_factor(),
                    self.show_cursor_handles.get(),
                    new_client,
                )
                .unwrap_or_else(|e| print_jni_error(&self.app, e));
            new_client
        };
        match request {
            InputMethodRequest::Enable(props) => {
                self.read_only_idle.set(false);
                let new_client = set_client(&props);
                // A keyboard that the user put away before the window lost the focus stays away.
                if new_client || self.keyboard_was_open.get() != Some(false) {
                    self.java_helper.show_or_hide_soft_input(true)
                } else {
                    self.java_helper.focus_input_view()
                }
                .unwrap_or_else(|e| print_jni_error(&self.app, e));
                self.keyboard_was_open.set(None);
                self.set_focus_handle_color();
            }
            InputMethodRequest::Update(props) if props.read_only => {
                // Read-only text sends updates but never an Enable. Without a selection it has
                // nothing to place, and a scrolled text sends an update for every move, so only
                // the first of these goes through.
                let idle = props.anchor_position.is_none();
                if idle && self.read_only_idle.get() {
                    return;
                }
                self.read_only_idle.set(idle);
                self.set_focus_handle_color();
                set_client(&props);
            }
            InputMethodRequest::Update(props) => {
                if self.pending_ime_update.replace(Some(props)).is_none() {
                    let _ = i_slint_core::api::invoke_from_event_loop(|| {
                        if let Some(adaptor) = CURRENT_WINDOW.with_borrow(|x| x.upgrade()) {
                            adaptor.flush_ime_update();
                        }
                    });
                }
            }
            // Android keeps the keyboard and the connection to it for a window that gets the focus
            // back with a text input in it. Without one it hides the keyboard, sometimes only after
            // the request to show it again. Turning the device does this to the window's focus.
            InputMethodRequest::Disable
                if self.window_focus_changes.get()
                    && matches!(*self.ime_client.borrow(), Some((_, false))) =>
            {
                // Android 11 may take the keyboard from the window just before the focus.
                let open = self.window.virtual_keyboard(i_slint_core::InternalToken).is_some()
                    || self
                        .keyboard_closed_at
                        .get()
                        .is_some_and(|closed| closed.elapsed() < std::time::Duration::from_secs(1));
                self.keyboard_was_open.set(Some(open));
                self.flush_ime_update();
                self.java_helper
                    .hide_cursor_handles()
                    .unwrap_or_else(|e| print_jni_error(&self.app, e));
            }
            InputMethodRequest::Disable => {
                self.keyboard_was_open.set(None);
                self.read_only_idle.set(false);
                self.pending_ime_update.take();
                self.ime_client.take();
                self.java_helper
                    .clear_text_input_client()
                    .unwrap_or_else(|e| print_jni_error(&self.app, e));
                self.java_helper
                    .show_or_hide_soft_input(false)
                    .unwrap_or_else(|e| print_jni_error(&self.app, e));
            }
            _ => (),
        };
    }

    #[cfg(not(feature = "native-activity"))]
    fn input_method_request(&self, request: InputMethodRequest) {
        use android_activity::input::{TextInputState, TextSpan};

        let props = match request {
            InputMethodRequest::Enable(props) => {
                self.app.show_soft_input(true);
                props
            }
            InputMethodRequest::Update(props) => props,
            InputMethodRequest::Disable => {
                self.app.hide_soft_input(true);
                return;
            }
            _ => return,
        };
        let mut text = props.text.to_string();
        if !props.preedit_text.is_empty() {
            text.insert_str(props.preedit_offset, props.preedit_text.as_str());
        }
        self.app.set_text_input_state(TextInputState {
            text,
            selection: TextSpan {
                start: props.anchor_position.unwrap_or(props.cursor_position),
                end: props.cursor_position,
            },
            compose_region: (!props.preedit_text.is_empty()).then_some(TextSpan {
                start: props.preedit_offset,
                end: props.preedit_offset + props.preedit_text.len(),
            }),
        });
    }

    fn safe_area_inset(&self) -> PhysicalEdges {
        if self.fullscreen.get() {
            Default::default()
        } else {
            self.java_helper.get_safe_area().unwrap_or_else(|e| print_jni_error(&self.app, e))
        }
    }
}

impl AndroidWindowAdapter {
    /// Gives the handles the selection color of the focused `TextInput`.
    #[cfg(feature = "native-activity")]
    fn set_focus_handle_color(&self) {
        let Some(focus_item) = WindowInner::from_pub(&self.window).focus_item.borrow().upgrade()
        else {
            return;
        };
        let Some(text_input) = focus_item.downcast::<i_slint_core::items::TextInput>() else {
            return;
        };
        let color = text_input.as_pin_ref().selection_background_color().with_alpha(1.);
        // Read-only text calls this with every update, so only a new color goes to Java.
        if self.handle_color.replace(Some(color)) != Some(color) {
            self.java_helper
                .set_handle_color(color)
                .unwrap_or_else(|e| print_jni_error(&self.app, e));
        }
    }

    /// As in native text fields, the finger feels that it has held the text, and the menu shows
    /// once it lifts.
    fn request_menu_on_release(&self) {
        // The handles show for a selection made by touch, even if the input method moved the
        // cursor and hid them since the finger went down.
        self.show_cursor_handles.set(true);
        self.show_menu_on_release.set(true);
        self.java_helper.defer_action_menu(true).unwrap_or_else(|e| print_jni_error(&self.app, e));
    }

    fn cancel_menu_on_release(&self) {
        if self.show_menu_on_release.take() {
            self.java_helper
                .defer_action_menu(false)
                .unwrap_or_else(|e| print_jni_error(&self.app, e));
        }
    }

    #[cfg(feature = "native-activity")]
    fn flush_ime_update(&self) {
        if let Some(props) = self.pending_ime_update.take() {
            self.java_helper
                .set_imm_data(
                    &props,
                    self.window.scale_factor(),
                    self.show_cursor_handles.get(),
                    false,
                )
                .unwrap_or_else(|e| print_jni_error(&self.app, e));
        }
    }

    /// Passes on that the window got or lost the focus.
    fn set_window_active(&self, active: bool) -> Result<(), PlatformError> {
        // Android tells only the last of several quick changes. Without the loss before it, a
        // return would open a keyboard that was put away.
        if WindowInner::from_pub(&self.window).active() == active {
            if !active {
                return Ok(());
            }
            self.set_window_active(false)?;
        }
        #[cfg(feature = "native-activity")]
        self.window_focus_changes.set(true);
        let result =
            self.window.dispatch_event_with_result(WindowEvent::WindowActiveChanged(active));
        #[cfg(feature = "native-activity")]
        {
            self.window_focus_changes.set(false);
            // The text input went away while the window didn't have the focus.
            if active && self.keyboard_was_open.get().is_some() {
                i_slint_core::window::WindowAdapterInternal::input_method_request(
                    self,
                    InputMethodRequest::Disable,
                );
            }
        }
        result.map(drop)
    }

    pub fn new(app: AndroidApp) -> Rc<Self> {
        // GameActivity only reports the axes that are enabled, which by default are X and Y.
        app.enable_motion_axis(Axis::Vscroll);
        app.enable_motion_axis(Axis::Hscroll);
        let java_helper = JavaHelper::new(&app).unwrap_or_else(|e| print_jni_error(&app, e));
        Rc::<Self>::new_cyclic(|w| Self {
            app,
            window: Window::new(w.clone()),
            #[cfg(not(any(feature = "unstable-wgpu-29", feature = "unstable-wgpu-30")))]
            renderer: SkiaRenderer::default(&SkiaSharedContext::default()),
            #[cfg(all(feature = "unstable-wgpu-29", not(feature = "unstable-wgpu-30")))]
            renderer: SkiaRenderer::default_wgpu_29(&SkiaSharedContext::default()),
            #[cfg(feature = "unstable-wgpu-30")]
            renderer: SkiaRenderer::default_wgpu_30(&SkiaSharedContext::default()),
            requested_graphics_api: RefCell::new(None),
            event_queue: Default::default(),
            pending_redraw: Default::default(),
            java_helper,
            fullscreen: Cell::new(false),
            light_system_bars: Cell::new(None),
            offset: Default::default(),
            show_cursor_handles: Cell::new(false),
            #[cfg(feature = "native-activity")]
            handle_color: Cell::new(None),
            #[cfg(feature = "native-activity")]
            read_only_idle: Cell::new(false),
            long_press: RefCell::default(),
            show_menu_on_release: Cell::new(false),
            last_pressed_state: Cell::new(ButtonState(0)),
            pressed_mouse: Cell::new(None),
            held_touch: Cell::new(None),
            pending_dead_key: Cell::new(None),
            #[cfg(feature = "native-activity")]
            ime_client: Default::default(),
            #[cfg(feature = "native-activity")]
            pending_ime_update: Default::default(),
            #[cfg(feature = "native-activity")]
            window_focus_changes: Cell::new(false),
            #[cfg(feature = "native-activity")]
            keyboard_was_open: Cell::new(None),
            #[cfg(feature = "native-activity")]
            keyboard_closed_at: Cell::new(None),
        })
    }

    pub fn process_event(&self, event: &PollEvent<'_>) -> Result<ControlFlow<()>, PlatformError> {
        let queue = std::mem::take(&mut *self.event_queue.lock().unwrap());
        for e in queue {
            match e {
                Event::Quit => return Ok(ControlFlow::Break(())),
                Event::Other(o) => o(),
            }
        }
        #[cfg_attr(slint_nightly_test, allow(non_exhaustive_omitted_patterns))]
        match event {
            PollEvent::Main(MainEvent::InputAvailable) => self.process_inputs()?,
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                if let Some(w) = self.app.native_window() {
                    let size = PhysicalSize { width: w.width() as u32, height: w.height() as u32 };

                    let scale_factor =
                        self.app.config().density().map(|dpi| dpi as f32 / 160.0).unwrap_or(1.0);

                    if (scale_factor - self.window.scale_factor()).abs() > f32::EPSILON {
                        self.window.dispatch_event_with_result(
                            WindowEvent::ScaleFactorChanged { scale_factor },
                        )?;
                    }

                    self.renderer.set_window_handle(
                        Arc::new(w),
                        Arc::new(DummyDisplayHandle),
                        size,
                        self.requested_graphics_api.borrow().clone(),
                        false,
                    )?;
                    self.resize()?;
                    self.request_redraw();

                    // Fixes a problem for old Android versions: the soft input always prompt out on startup.
                    // A window that comes back with a text input in it keeps the keyboard that
                    // Android gives back to it, unless the user had put it away.
                    #[cfg(feature = "native-activity")]
                    if !matches!(*self.ime_client.borrow(), Some((_, false)))
                        || self.keyboard_was_open.get() == Some(false)
                    {
                        self.java_helper
                            .show_or_hide_soft_input(false)
                            .unwrap_or_else(|e| print_jni_error(&self.app, e));
                    }
                }
            }
            PollEvent::Main(MainEvent::LowMemory) => self.renderer.free_gpu_resources(),
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                // The window, and with it the context that a rendering notifier's resources belong
                // to, is only valid until this callback returns.
                self.renderer.suspend()?;
                // Android can open a keyboard that was put away for a text editor that still has
                // the focus as the window comes back from the launcher.
                #[cfg(feature = "native-activity")]
                if self.keyboard_was_open.get() == Some(false) {
                    self.java_helper
                        .show_or_hide_soft_input(false)
                        .unwrap_or_else(|e| print_jni_error(&self.app, e));
                }
            }
            PollEvent::Main(
                MainEvent::WindowResized { .. } | MainEvent::ContentRectChanged { .. },
            ) => self.resize()?,
            PollEvent::Main(MainEvent::RedrawNeeded { .. }) => {
                self.pending_redraw.set(false);
                self.do_render()?;
            }
            PollEvent::Main(MainEvent::GainedFocus) => {
                self.java_helper
                    .set_motion_preference(WindowInner::from_pub(&self.window).context());
                self.set_window_active(true)?;
            }
            PollEvent::Main(MainEvent::LostFocus) => self.set_window_active(false)?,
            PollEvent::Main(MainEvent::ConfigChanged { .. }) => {
                let scale_factor =
                    self.app.config().density().map(|dpi| dpi as f32 / 160.0).unwrap_or(1.0);

                if (scale_factor - self.window.scale_factor()).abs() > f32::EPSILON {
                    self.window.dispatch_event_with_result(WindowEvent::ScaleFactorChanged {
                        scale_factor,
                    })?;
                    self.window.dispatch_event_with_result(WindowEvent::Resized {
                        size: self.size().to_logical(scale_factor),
                    })?;
                    WindowInner::from_pub(&self.window).set_window_item_safe_area(
                        self.internal(i_slint_core::InternalToken)
                            .map(|internal| internal.safe_area_inset().to_logical(scale_factor))
                            .unwrap_or_default(),
                    );
                }
            }
            PollEvent::Main(MainEvent::Destroy) => {
                return Ok(ControlFlow::Break(()));
            }
            _ => (),
        }
        Ok(ControlFlow::Continue(()))
    }

    fn process_inputs(&self) -> Result<(), PlatformError> {
        let mut iter =
            self.app.input_events_iter().map_err(|e| PlatformError::Other(e.to_string()))?;
        loop {
            let mut result = Ok(());
            let read_input = iter.next(|event| match event {
                InputEvent::KeyEvent(key_event) => match self.map_key_event(key_event) {
                    Some(ev) => match self.window.dispatch_event_with_result(ev) {
                        Ok(WindowEventDispatchResult::Accepted) => {
                            // Like an input method's edits, keys hide the handles.
                            self.show_cursor_handles.set(false);
                            InputStatus::Handled
                        }
                        Ok(_) if key_event.key_code() == Keycode::Back => {
                            self.unhandled_back(key_event.action())
                        }
                        Ok(_) => InputStatus::Unhandled,
                        Err(e) => {
                            result = Err(e);
                            InputStatus::Unhandled
                        }
                    },
                    None => InputStatus::Unhandled,
                },
                InputEvent::MotionEvent(motion_event) => {
                    let offset = self.offset.get();
                    let scale = self.window.scale_factor();
                    let touch_pos = |x: f32, y: f32| {
                        logical_point_from_api(pointer_logical_position(x, y, offset, scale))
                    };
                    let touch_pos_pointer =
                        |p: &android_activity::input::Pointer<'_>| touch_pos(p.x(), p.y());
                    // android-activity 0.5's native-activity backend has no API for coalesced
                    // touch samples, so there's nothing to map for `aa-05`.
                    #[cfg(feature = "aa-06")]
                    let touch_pos_hist_pointer =
                        |p: &android_activity::input::HistoricalPointer<'_>| {
                            touch_pos(p.x(), p.y())
                        };

                    let from_pressed_mouse =
                        self.pressed_mouse.get() == Some(motion_event.device_id());

                    match motion_event.action() {
                        MotionAction::ButtonPress | MotionAction::ButtonRelease => {
                            let position = position_for_event(motion_event, offset, scale);
                            result = self.mouse_button_event(motion_event, position);
                            InputStatus::Handled
                        }
                        MotionAction::Down => {
                            let position = position_for_event(motion_event, offset, scale);

                            // A tap dismisses the text selection menu, like in native text fields.
                            // The menu and the handles are separate windows, so touches on them
                            // don't get here.
                            self.java_helper
                                .hide_action_menu()
                                .unwrap_or_else(|e| print_jni_error(&self.app, e));
                            self.cancel_menu_on_release();
                            self.show_cursor_handles.set(true);
                            if motion_event.button_state().0 & TOUCH_BUTTONS != 0 {
                                self.pressed_mouse.set(Some(motion_event.device_id()));
                                result = self.mouse_button_event(motion_event, position);
                                return InputStatus::Handled;
                            }
                            if from_pressed_mouse {
                                // Its release got lost.
                                self.pressed_mouse.set(None);
                            }
                            let touch = motion_event.pointers().next().map(|p| HeldTouch {
                                id: p.pointer_id(),
                                position: touch_pos_pointer(&p),
                                event_time: self
                                    .java_helper
                                    .input_timestamp(motion_event.event_time(), &self.window),
                            });
                            match touch {
                                Some(touch) if self.press_closes_popup(touch.position) => {
                                    self.held_touch.set(Some(touch));
                                }
                                touch => {
                                    self.held_touch.set(None);
                                    // A busy app gets to a finger that has rested for a while. A
                                    // text in a page that scrolls has the press 100 ms later, which
                                    // must be before it counts as held.
                                    let rested = touch.map_or(Duration::ZERO, |touch| {
                                        let ctx = WindowInner::from_pub(&self.window).context();
                                        Instant::now(ctx).duration_since(touch.event_time)
                                    });
                                    let timer = Timer::default();
                                    timer.start(
                                        TimerMode::SingleShot,
                                        self.java_helper
                                            .long_press_timeout()
                                            .unwrap_or_else(|e| print_jni_error(&self.app, e))
                                            .saturating_sub(rested)
                                            .max(Duration::from_millis(150)),
                                        long_press_timeout,
                                    );
                                    self.long_press.replace(Some(LongPressDetection {
                                        timer,
                                        position,
                                        reached_text: Cell::new(false),
                                        waits_for_text: Cell::new(false),
                                    }));
                                    if let Some(touch) = touch {
                                        self.touch_started(touch);
                                    }
                                }
                            }
                            InputStatus::Handled
                        }
                        MotionAction::Up if from_pressed_mouse => {
                            self.pressed_mouse.set(None);
                            let position = position_for_event(motion_event, offset, scale);
                            result = self.mouse_button_event(motion_event, position);
                            InputStatus::Handled
                        }
                        MotionAction::Up => {
                            let held = self.held_touch.take();
                            if let Some(p) = motion_event.pointers().next() {
                                // A touch held back comes as the tap it was, if a popup is
                                // still there for it to close.
                                let started = match held {
                                    Some(held) if held.id == p.pointer_id() => {
                                        let closes = self.press_closes_popup(held.position);
                                        if closes {
                                            self.touch_started(held);
                                        }
                                        closes
                                    }
                                    _ => true,
                                };
                                if started {
                                    self.window.dispatch_event(WindowEvent::internal(
                                        InternalEvent::Touch {
                                            id: p.pointer_id(),
                                            position: touch_pos_pointer(&p),
                                            phase: TouchPhase::Ended,
                                            event_time: Some(self.java_helper.input_timestamp(
                                                motion_event.event_time(),
                                                &self.window,
                                            )),
                                            history: Default::default(),
                                        },
                                    ));
                                }
                            }
                            // A held press that the text has only got now.
                            if self
                                .long_press
                                .borrow()
                                .as_ref()
                                .is_some_and(|press| press.waits_for_text.get())
                            {
                                long_press_timeout();
                            }
                            let menu = self.show_menu_on_release.get();
                            #[cfg(feature = "native-activity")]
                            let on_text = menu
                                || self
                                    .long_press
                                    .borrow()
                                    .as_ref()
                                    .is_some_and(|press| press.reached_text.get());
                            // A quick tap has only got to the text now that the finger lifted. The menu
                            // is filled from what Android knows of that, so it comes after it.
                            #[cfg(feature = "native-activity")]
                            if on_text {
                                self.flush_ime_update();
                            }
                            if menu {
                                self.cancel_menu_on_release();
                                self.java_helper
                                    .show_action_menu()
                                    .unwrap_or_else(|e| print_jni_error(&self.app, e));
                            }
                            #[cfg(feature = "native-activity")]
                            if on_text {
                                self.java_helper
                                    .show_cursor_handle()
                                    .unwrap_or_else(|e| print_jni_error(&self.app, e));
                            }
                            self.long_press.take();
                            InputStatus::Handled
                        }
                        MotionAction::Move if !from_pressed_mouse => {
                            let position = position_for_event(motion_event, offset, scale);

                            // Slint scrolls from 8px on, as Android's own views do.
                            let mut lp = self.long_press.borrow_mut();
                            let sq = |x| x * x;
                            if lp.as_ref().map_or(false, |lp| {
                                sq(lp.position.x - position.x) + sq(lp.position.y - position.y)
                                    > 64.
                            }) {
                                *lp = None;
                            }
                            drop(lp);

                            // Get high frequency move samples
                            let now_event_time = motion_event.event_time();
                            let held = self.held_touch.get().map(|touch| touch.id);
                            for p in motion_event.pointers() {
                                let id = p.pointer_id();
                                if held == Some(id) {
                                    continue;
                                }
                                let event_pos = touch_pos_pointer(&p);
                                let event_time =
                                    self.java_helper.input_timestamp(now_event_time, &self.window);
                                #[cfg(feature = "aa-06")]
                                let history = TouchHistory {
                                    history: p
                                        .history()
                                        .map(|sample| {
                                            (
                                                touch_pos_hist_pointer(&sample),
                                                self.java_helper.input_timestamp(
                                                    sample.event_time(),
                                                    &self.window,
                                                ),
                                            )
                                        })
                                        .collect(),
                                };
                                #[cfg(not(feature = "aa-06"))]
                                let history = TouchHistory::default();
                                self.window.dispatch_event(WindowEvent::internal(
                                    InternalEvent::Touch {
                                        id,
                                        position: event_pos,
                                        phase: TouchPhase::Moved,
                                        event_time: Some(event_time),
                                        history,
                                    },
                                ));
                            }
                            InputStatus::Handled
                        }
                        MotionAction::PointerDown => {
                            // A second finger means no long-press.
                            self.long_press.take();
                            self.cancel_menu_on_release();
                            // Nor a back gesture: a touch held back comes first, if it
                            // still closes a popup.
                            if let Some(held) = self.held_touch.take()
                                && self.press_closes_popup(held.position)
                            {
                                self.touch_started(held);
                            }
                            let idx = motion_event.pointer_index();
                            if let Some(p) = motion_event.pointers().nth(idx) {
                                self.window.dispatch_event(WindowEvent::internal(
                                    InternalEvent::Touch {
                                        id: p.pointer_id(),
                                        position: touch_pos_pointer(&p),
                                        phase: TouchPhase::Started,
                                        event_time: Some(self.java_helper.input_timestamp(
                                            motion_event.event_time(),
                                            &self.window,
                                        )),
                                        history: Default::default(),
                                    },
                                ));
                            }
                            InputStatus::Handled
                        }
                        MotionAction::PointerUp => {
                            let idx = motion_event.pointer_index();
                            if let Some(p) = motion_event.pointers().nth(idx) {
                                self.window.dispatch_event(WindowEvent::internal(
                                    InternalEvent::Touch {
                                        id: p.pointer_id(),
                                        position: touch_pos_pointer(&p),
                                        phase: TouchPhase::Ended,
                                        event_time: Some(self.java_helper.input_timestamp(
                                            motion_event.event_time(),
                                            &self.window,
                                        )),
                                        history: Default::default(),
                                    },
                                ));
                            }
                            InputStatus::Handled
                        }
                        MotionAction::HoverMove | MotionAction::Move => {
                            let position = position_for_event(motion_event, offset, scale);
                            let event = BackendMouseEvent::Moved {
                                position: logical_point_from_api(position),
                                touch_finger_id: 0,
                            };
                            result = self.dispatch_mouse_event(motion_event, event);
                            InputStatus::Handled
                        }
                        MotionAction::Cancel if from_pressed_mouse => {
                            self.pressed_mouse.set(None);
                            self.last_pressed_state.set(ButtonState(0));
                            result = self
                                .window
                                .dispatch_event_with_result(WindowEvent::PointerExited)
                                .map(|_| ());
                            InputStatus::Handled
                        }
                        MotionAction::Cancel | MotionAction::Outside => {
                            self.long_press.take();
                            self.cancel_menu_on_release();
                            // Android took a touch held back for its back gesture, so the
                            // window never sees it.
                            let held = self.held_touch.take().map(|touch| touch.id);
                            for p in motion_event.pointers() {
                                if held == Some(p.pointer_id()) {
                                    continue;
                                }
                                self.window.dispatch_event(WindowEvent::internal(
                                    InternalEvent::Touch {
                                        id: p.pointer_id(),
                                        position: touch_pos_pointer(&p),
                                        phase: TouchPhase::Cancelled,
                                        event_time: Some(self.java_helper.input_timestamp(
                                            motion_event.event_time(),
                                            &self.window,
                                        )),
                                        history: Default::default(),
                                    },
                                ));
                            }
                            InputStatus::Handled
                        }
                        MotionAction::Scroll => {
                            let scroll_factors = self
                                .java_helper
                                .scroll_factors()
                                .unwrap_or_else(|e| print_jni_error(&self.app, e));
                            let (delta_x, delta_y) =
                                scroll_delta_for_event(motion_event, scroll_factors, scale);
                            if delta_x == 0. && delta_y == 0. {
                                InputStatus::Unhandled
                            } else {
                                result = self
                                    .window
                                    .dispatch_event_with_result(WindowEvent::PointerScrolled {
                                        position: position_for_event(motion_event, offset, scale),
                                        delta_x,
                                        delta_y,
                                    })
                                    .map(|_| ());
                                InputStatus::Handled
                            }
                        }
                        MotionAction::HoverEnter | MotionAction::HoverExit => {
                            InputStatus::Unhandled
                        }
                        _ => InputStatus::Unhandled,
                    }
                }
                InputEvent::TextEvent(state) => {
                    self.show_cursor_handles.set(false);
                    // remove the pre_edit
                    let event = if let Some(r) = state.compose_region {
                        let adjust =
                            |pos| if pos > r.start { pos - r.start + r.end } else { pos } as i32;
                        let mut key_event = KeyEvent::default();
                        key_event.text = i_slint_core::format!(
                            "{}{}",
                            &state.text[..r.start],
                            &state.text[r.end..]
                        );

                        InternalKeyEvent {
                            event_type: KeyEventType::UpdateComposition,
                            preedit_text: state.text[r.start..r.end].into(),
                            preedit_selection: Some(0..(r.end - r.start) as i32),
                            replacement_range: Some(i32::MIN..i32::MAX),
                            cursor_position: Some(adjust(state.selection.end)),
                            anchor_position: Some(adjust(state.selection.start)),
                            key_event,
                            ..Default::default()
                        }
                    } else {
                        let mut key_event = KeyEvent::default();
                        key_event.text = state.text.as_str().into();
                        InternalKeyEvent {
                            event_type: KeyEventType::CommitComposition,
                            replacement_range: Some(i32::MIN..i32::MAX),
                            cursor_position: Some(state.selection.end as _),
                            anchor_position: Some(state.selection.start as _),
                            key_event,
                            ..Default::default()
                        }
                    };
                    self.window.dispatch_event(WindowEvent::internal(event));
                    InputStatus::Handled
                }
                _ => InputStatus::Unhandled,
            });

            result?;

            if !read_input {
                return Ok(());
            }
        }
    }

    fn resize(&self) -> Result<(), PlatformError> {
        let Some(win) = self.app.native_window() else { return Ok(()) };
        let size = PhysicalSize { width: win.width() as u32, height: win.height() as u32 };

        let scale_factor = self.window.scale_factor();
        self.window.dispatch_event_with_result(WindowEvent::Resized {
            size: size.to_logical(scale_factor),
        })?;
        WindowInner::from_pub(&self.window).set_window_item_safe_area(
            self.internal(i_slint_core::InternalToken)
                .map(|internal| internal.safe_area_inset().to_logical(scale_factor))
                .unwrap_or_default(),
        );
        self.offset.set(Default::default());
        Ok(())
    }

    pub fn do_render(&self) -> Result<(), PlatformError> {
        if let Some(win) = self.app.native_window() {
            let o = self.offset.get();
            let _ = self.renderer.render_transformed(
                0.,
                (o.x as f32, o.y as f32),
                PhysicalSize { width: win.width() as _, height: win.height() as _ },
            )?;
        }
        Ok(())
    }

    pub fn set_requested_graphics_api(
        &self,
        requested_graphics_api: Option<i_slint_core::graphics::RequestedGraphicsAPI>,
    ) {
        *self.requested_graphics_api.borrow_mut() = requested_graphics_api;
    }

    pub(super) fn update_window_insets(
        &self,
        window_origin: PhysicalPosition,
        window_size: PhysicalSize,
        safe_area: PhysicalEdges,
        keyboard: PhysicalEdges,
    ) {
        let scale_factor = self.window.scale_factor();
        WindowInner::from_pub(&self.window)
            .set_window_item_safe_area(safe_area.to_logical(scale_factor));

        let window_origin = window_origin.to_logical(scale_factor);
        let window_size = window_size.to_logical(scale_factor);
        let keyboard = keyboard.to_logical(scale_factor);

        // Assume that the keyboard is only on one side.
        let rect = if keyboard.bottom > (0 as i_slint_core::Coord) {
            (
                LogicalPosition::new(
                    window_origin.x,
                    window_origin.y + window_size.height - keyboard.bottom as i_slint_core::Coord,
                ),
                LogicalSize::new(window_size.width, keyboard.bottom as _),
            )
        } else if keyboard.top > (0 as i_slint_core::Coord) {
            (
                LogicalPosition::new(window_origin.x, window_origin.y),
                LogicalSize::new(window_size.width, keyboard.top as _),
            )
        } else if keyboard.left > (0 as i_slint_core::Coord) {
            (
                LogicalPosition::new(window_origin.x, window_origin.y),
                LogicalSize::new(keyboard.left as _, window_size.height),
            )
        } else if keyboard.right > (0 as i_slint_core::Coord) {
            (
                LogicalPosition::new(
                    window_origin.x + window_size.width - keyboard.right as i_slint_core::Coord,
                    window_origin.y,
                ),
                LogicalSize::new(keyboard.right as _, window_size.height),
            )
        } else {
            Default::default()
        };

        #[cfg(feature = "native-activity")]
        if self.window.virtual_keyboard(i_slint_core::InternalToken).is_some()
            && rect.1 == LogicalSize::default()
        {
            self.keyboard_closed_at.set(Some(std::time::Instant::now()));
        }
        self.window.set_virtual_keyboard(rect.0, rect.1, i_slint_core::InternalToken);
    }
}

fn long_press_timeout() {
    let Some(adaptor) = CURRENT_WINDOW.with_borrow(|x| x.upgrade()) else { return };
    let Some(press) = adaptor.long_press.take() else { return };
    let window = WindowInner::from_pub(&adaptor.window);
    // The word to select is the one at the cursor, which the press moves there, also in a text
    // input that only gets the focus as the finger lifts.
    let item = if press.reached_text.get() {
        window.focus_item.borrow().upgrade()
    } else {
        let pressed = window.pressed_text_input();
        if pressed.is_none() {
            press.waits_for_text.set(true);
            adaptor.long_press.replace(Some(press));
        }
        pressed
    };
    let Some(item) = item else { return };
    let Some(text_input) = item.downcast::<i_slint_core::items::TextInput>() else { return };
    adaptor.request_menu_on_release();
    let text_input = text_input.as_pin_ref();
    text_input.select_word_on_long_press(&(adaptor.clone() as Rc<dyn WindowAdapter>), &item);
}

/// Convert raw pointer coordinates to a LogicalPosition, applying the
/// display offset and scale factor.
fn pointer_logical_position(
    x: f32,
    y: f32,
    offset: PhysicalPosition,
    scale_factor: f32,
) -> LogicalPosition {
    PhysicalPosition::new(x as i32 - offset.x, y as i32 - offset.y).to_logical(scale_factor)
}

/// Convert the scroll axes of a mouse wheel event to the content displacement in logical pixels.
/// `scroll_factors` are the horizontal and vertical distance per wheel notch, in physical pixels.
fn scroll_delta_for_event(
    motion_event: &MotionEvent,
    (factor_x, factor_y): (f32, f32),
    scale: f32,
) -> (f32, f32) {
    // Android reports a wheel that turns up or tilts right as positive.
    // Its views then move their content down or to the left.
    motion_event.pointers().next().map_or((0., 0.), |p| {
        (
            -p.axis_value(Axis::Hscroll) * factor_x / scale,
            p.axis_value(Axis::Vscroll) * factor_y / scale,
        )
    })
}

fn position_for_event(
    motion_event: &MotionEvent,
    offset: PhysicalPosition,
    scale: f32,
) -> LogicalPosition {
    motion_event
        .pointers()
        .next()
        .map_or_else(Default::default, |p| pointer_logical_position(p.x(), p.y(), offset, scale))
}

/// The left, right and middle button of a mouse or a touchpad, which Android reports in a touch as
/// well. A finger or a stylus never sets these.
const TOUCH_BUTTONS: u32 = 0b111;

/// The button that this event presses or releases, or `None` if an earlier event did already.
fn button_for_event(
    motion_event: &MotionEvent,
    last_pressed_cell: &Cell<ButtonState>,
) -> Option<PointerEventButton> {
    //
    // The motion_event API has a method called action_button() which can be used to directly
    // determine the button associated with the event. However, the disadvantage of using the
    // action_button() API is that it relies on NDK 33 or higher, which implies that the output
    // application will only run on Android 13 or higher.
    //
    // This functionally equivalent method of computing the action button relies on the
    // button_state() call from the motion event, rather than action_button(). It is a bit more
    // complex than using action_button() directly, since the previous button state must be
    // tracked and used in the calculation for computing which button was toggled. However, this
    // will run on Android 12 (and possibly lower).
    //
    // See here for further discussion:
    //
    // https://stackoverflow.com/questions/75718566/amotionevent-getbuttonstate-returns-0-for-every-button-during-mouse-button-relea
    //
    let cur_pressed_state = motion_event.button_state();
    let last_pressed_state = last_pressed_cell.get();
    #[cfg_attr(slint_nightly_test, allow(non_exhaustive_omitted_patterns))]
    let toggled = match motion_event.action() {
        // The first button goes down. Another that does at the same time has an event of its own.
        MotionAction::Down => {
            let pressed = cur_pressed_state.0 & TOUCH_BUTTONS;
            let first = pressed & pressed.wrapping_neg();
            last_pressed_cell.set(ButtonState(last_pressed_state.0 & !TOUCH_BUTTONS | first));
            ButtonState(first)
        }
        MotionAction::ButtonPress => {
            last_pressed_cell.set(ButtonState(last_pressed_state.0 | cur_pressed_state.0));
            ButtonState((last_pressed_state.0 ^ cur_pressed_state.0) & cur_pressed_state.0)
        }
        MotionAction::ButtonRelease => {
            last_pressed_cell.set(cur_pressed_state);
            ButtonState((last_pressed_state.0 ^ cur_pressed_state.0) & last_pressed_state.0)
        }
        // The last button goes up, even if the state still has it.
        MotionAction::Up => {
            last_pressed_cell.set(ButtonState(last_pressed_state.0 & !TOUCH_BUTTONS));
            ButtonState(last_pressed_state.0 & TOUCH_BUTTONS)
        }
        _ => ButtonState(0),
    };
    if toggled == ButtonState(0) {
        return None;
    }

    // if multiple buttons toggled, primary takes precedence, then secondary, etc.
    if toggled.primary() {
        return Some(PointerEventButton::Left);
    }
    if toggled.secondary() {
        return Some(PointerEventButton::Right);
    }
    if toggled.teriary() {
        return Some(PointerEventButton::Middle);
    }
    if toggled.back() {
        return Some(PointerEventButton::Back);
    }
    if toggled.forward() {
        return Some(PointerEventButton::Forward);
    }
    return Some(PointerEventButton::Other);
}

impl AndroidWindowAdapter {
    /// Passes on the mouse button that the event presses or releases. Android reports it in a
    /// touch, which has the button in its state, and in an event of its own. Touchpads before
    /// Android 14 send only the touch, so whichever comes first counts.
    fn mouse_button_event(
        &self,
        motion_event: &MotionEvent,
        position: LogicalPosition,
    ) -> Result<(), PlatformError> {
        let Some(button) = button_for_event(motion_event, &self.last_pressed_state) else {
            return Ok(());
        };
        let position = logical_point_from_api(position);
        let (click_count, touch_finger_id) = (0, 0);
        let event = match motion_event.action() {
            MotionAction::Down | MotionAction::ButtonPress => {
                BackendMouseEvent::Pressed { position, button, click_count, touch_finger_id }
            }
            _ => BackendMouseEvent::Released { position, button, click_count, touch_finger_id },
        };
        self.dispatch_mouse_event(motion_event, event)
    }

    /// Passes on what a mouse did and when, as a busy application gets to it later.
    fn dispatch_mouse_event(
        &self,
        motion_event: &MotionEvent,
        event: BackendMouseEvent,
    ) -> Result<(), PlatformError> {
        let event_time = self.java_helper.input_timestamp(motion_event.event_time(), &self.window);
        let event = InternalEvent::Mouse { event, event_time: Some(event_time) };
        self.window.dispatch_event_with_result(WindowEvent::internal(event)).map(|_| ())
    }

    /// Whether a press at `position` closes the popup on top, as a tap outside
    /// it does. Android's back gesture begins as a touch at the edge of the
    /// screen, which Android cancels once it takes the swipe for Back. Passed on
    /// at once, that touch closed the popup, and the Back that followed then
    /// stepped back past it. So such a touch waits until it ends: lifted, it
    /// comes as the tap it was, and cancelled, it never comes, so Back closes the
    /// popup.
    fn press_closes_popup(&self, position: LogicalPoint) -> bool {
        let inner = WindowInner::from_pub(&self.window);
        let popups = inner.active_popups();
        let Some(popup) = popups.last() else {
            return false;
        };
        matches!(
            popup.close_policy,
            PopupClosePolicy::CloseOnClick | PopupClosePolicy::CloseOnClickOutside
        ) && match &popup.location {
            PopupWindowLocation::ChildWindow(coordinates) => {
                !ItemRc::new_root(popup.component.clone())
                    .geometry()
                    .contains(position - coordinates.to_vector())
            }
            PopupWindowLocation::TopLevel(_) => false,
        }
    }

    /// Passes on the start of a touch held back.
    fn touch_started(&self, touch: HeldTouch) {
        self.window.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
            id: touch.id,
            position: touch.position,
            phase: TouchPhase::Started,
            event_time: Some(touch.event_time),
            history: Default::default(),
        }));
    }

    /// Back that no element took, which comes as a key while Android's
    /// OnBackInvokedCallback is off, as Flectar Mail's manifest sets it. The app
    /// gets it as a close request when it's released, as before Slint 1.18, and
    /// keeps the window by refusing it. The press waits for that, so Android
    /// doesn't act on it.
    fn unhandled_back(&self, action: KeyAction) -> InputStatus {
        if action == KeyAction::Up
            && WindowInner::from_pub(&self.window).request_close()
            && let Err(e) = self.java_helper.finish_activity()
        {
            i_slint_core::debug_log!("finish_activity failed: {e:#?}");
        }
        InputStatus::Handled
    }

    fn map_key_event(&self, key_event: &android_activity::input::KeyEvent) -> Option<WindowEvent> {
        let text = match self.layout_aware_text(key_event) {
            LayoutKey::Text(t) => t,
            // Dead-key press/release: the accent is stashed until the next key.
            // Swallow the event so nothing gets typed in the meantime.
            LayoutKey::Consumed => return None,
            LayoutKey::Fallback => map_key_code(key_event.key_code())?,
        };
        key_window_event(text, key_event.action(), key_event.repeat_count() > 0)
    }

    /// Dispatches a key that the input method sent through `InputConnection.sendKeyEvent()`.
    /// `unicode_char` is `KeyEvent.getUnicodeChar()`, which already honors the meta state
    /// (so Shift+A gives "A"), or 0 if the key produces no character.
    pub(crate) fn dispatch_input_method_key(
        &self,
        key_code: u32,
        unicode_char: u32,
        action: u32,
        repeat: bool,
    ) {
        let text = char::from_u32(unicode_char)
            .filter(|c| *c != '\0' && (!c.is_control() || matches!(c, '\t' | '\n' | '\r')))
            .map(SharedString::from)
            .or_else(|| map_key_code(Keycode::from(key_code)));
        let Some(event) =
            text.and_then(|text| key_window_event(text, KeyAction::from(action), repeat))
        else {
            return;
        };
        if let Ok(WindowEventDispatchResult::Accepted) =
            self.window.dispatch_event_with_result(event)
        {
            self.show_cursor_handles.set(false);
        }
    }

    /// Translate the key event into the Unicode character actually produced by the
    /// device's keyboard layout, honoring the active meta state (Shift, AltGr, …)
    /// and composing pending dead-key accents. Returns [`LayoutKey::Fallback`] for
    /// keys that don't produce Unicode (arrows, function keys, modifiers, …), so
    /// the caller can fall back to [`map_key_code`] for the special-key mapping.
    fn layout_aware_text(&self, key_event: &android_activity::input::KeyEvent) -> LayoutKey {
        let device_id = key_event.device_id();
        // Virtual devices (soft keyboard, injected events) have device_id == 0
        // and no character map — let the caller handle them via `map_key_code`.
        if device_id == 0 {
            return LayoutKey::Fallback;
        }
        let map = match self.app.device_key_character_map(device_id) {
            Ok(m) => m,
            Err(_) => return LayoutKey::Fallback,
        };
        let is_down = matches!(key_event.action(), KeyAction::Down | KeyAction::Multiple);
        match map.get(key_event.key_code(), key_event.meta_state()) {
            Ok(KeyMapChar::Unicode(c)) => {
                let composed = if let Some(accent) = self.pending_dead_key.get() {
                    if is_down {
                        self.pending_dead_key.set(None);
                    }
                    map.get_dead_char(accent, c).ok().flatten().unwrap_or(c)
                } else {
                    c
                };
                // Non-printable control chars (aside from Tab/CR/LF) are better
                // handled through `map_key_code`, which turns e.g. Backspace into
                // Key::Backspace rather than U+0008.
                if composed.is_control() && !matches!(composed, '\t' | '\n' | '\r') {
                    LayoutKey::Fallback
                } else {
                    LayoutKey::Text(SharedString::from(composed))
                }
            }
            Ok(KeyMapChar::CombiningAccent(a)) => {
                if is_down {
                    self.pending_dead_key.set(Some(a));
                }
                LayoutKey::Consumed
            }
            Ok(KeyMapChar::None) => LayoutKey::Fallback,
            Err(_) => LayoutKey::Fallback,
        }
    }
}

/// Outcome of [`AndroidWindowAdapter::layout_aware_text`].
enum LayoutKey {
    /// The layout produced a Unicode character (possibly the result of composing
    /// a pending dead-key accent with this key).
    Text(SharedString),
    /// The event was a dead-key press/release; the accent is being held for the
    /// next key. No event should be dispatched.
    Consumed,
    /// The layout has no Unicode for this key; use [`map_key_code`] instead.
    Fallback,
}

fn key_window_event(text: SharedString, action: KeyAction, repeat: bool) -> Option<WindowEvent> {
    match action {
        KeyAction::Down if repeat => Some(WindowEvent::KeyPressRepeated { text }),
        KeyAction::Down => Some(WindowEvent::KeyPressed { text }),
        KeyAction::Up => Some(WindowEvent::KeyReleased { text }),
        KeyAction::Multiple if repeat => Some(WindowEvent::KeyPressRepeated { text }),
        KeyAction::Multiple => Some(WindowEvent::KeyPressed { text }),
        _ => None,
    }
}

fn map_key_code(code: android_activity::input::Keycode) -> Option<SharedString> {
    match code {
        Keycode::Unknown => None,
        Keycode::SoftLeft => None,
        Keycode::SoftRight => None,
        Keycode::Home => None,
        Keycode::Back => Some(Key::Back.into()),
        Keycode::Call => None,
        Keycode::Endcall => None,
        Keycode::Keycode0 => Some("0".into()),
        Keycode::Keycode1 => Some("1".into()),
        Keycode::Keycode2 => Some("2".into()),
        Keycode::Keycode3 => Some("3".into()),
        Keycode::Keycode4 => Some("4".into()),
        Keycode::Keycode5 => Some("5".into()),
        Keycode::Keycode6 => Some("6".into()),
        Keycode::Keycode7 => Some("7".into()),
        Keycode::Keycode8 => Some("8".into()),
        Keycode::Keycode9 => Some("9".into()),
        Keycode::Star => Some("*".into()),
        Keycode::Pound => Some("#".into()),
        Keycode::DpadUp => Some(Key::UpArrow.into()),
        Keycode::DpadDown => Some(Key::DownArrow.into()),
        Keycode::DpadLeft => Some(Key::LeftArrow.into()),
        Keycode::DpadRight => Some(Key::RightArrow.into()),
        Keycode::DpadCenter => Some(Key::Return.into()),
        Keycode::VolumeUp => None,
        Keycode::VolumeDown => None,
        Keycode::Power => None,
        Keycode::Camera => None,
        Keycode::Clear => None,
        Keycode::A => Some("a".into()),
        Keycode::B => Some("b".into()),
        Keycode::C => Some("c".into()),
        Keycode::D => Some("d".into()),
        Keycode::E => Some("e".into()),
        Keycode::F => Some("f".into()),
        Keycode::G => Some("g".into()),
        Keycode::H => Some("h".into()),
        Keycode::I => Some("i".into()),
        Keycode::J => Some("j".into()),
        Keycode::K => Some("k".into()),
        Keycode::L => Some("l".into()),
        Keycode::M => Some("m".into()),
        Keycode::N => Some("n".into()),
        Keycode::O => Some("o".into()),
        Keycode::P => Some("p".into()),
        Keycode::Q => Some("q".into()),
        Keycode::R => Some("r".into()),
        Keycode::S => Some("s".into()),
        Keycode::T => Some("t".into()),
        Keycode::U => Some("u".into()),
        Keycode::V => Some("v".into()),
        Keycode::W => Some("w".into()),
        Keycode::X => Some("x".into()),
        Keycode::Y => Some("y".into()),
        Keycode::Z => Some("z".into()),
        Keycode::Comma => Some(",".into()),
        Keycode::Period => Some(".".into()),
        Keycode::AltLeft => Some(Key::Alt.into()),
        Keycode::AltRight => Some(Key::AltGr.into()),
        Keycode::ShiftLeft => Some(Key::Shift.into()),
        Keycode::ShiftRight => Some(Key::ShiftR.into()),
        Keycode::Tab => Some("\t".into()),
        Keycode::Space => Some(" ".into()),
        Keycode::Sym => None,
        Keycode::Explorer => None,
        Keycode::Envelope => None,
        Keycode::Enter => Some(Key::Return.into()),
        Keycode::Del => Some(Key::Backspace.into()),
        Keycode::Grave => Some("`".into()),
        Keycode::Minus => Some("-".into()),
        Keycode::Equals => Some("=".into()),
        Keycode::LeftBracket => Some("[".into()),
        Keycode::RightBracket => Some("]".into()),
        Keycode::Backslash => Some("\\".into()),
        Keycode::Semicolon => Some(";".into()),
        Keycode::Apostrophe => Some("'".into()),
        Keycode::Slash => Some("/".into()),
        Keycode::At => Some("@".into()),
        Keycode::Num => None,
        Keycode::Headsethook => None,
        Keycode::Focus => None,
        Keycode::Plus => Some("+".into()),
        Keycode::Menu => Some(Key::Menu.into()),
        Keycode::Notification => None,
        Keycode::Search => None,
        Keycode::MediaPlayPause => None,
        Keycode::MediaStop => None,
        Keycode::MediaNext => None,
        Keycode::MediaPrevious => None,
        Keycode::MediaRewind => None,
        Keycode::MediaFastForward => None,
        Keycode::Mute => None,
        Keycode::PageUp => Some(Key::PageUp.into()),
        Keycode::PageDown => Some(Key::PageDown.into()),
        Keycode::Pictsymbols => None,
        Keycode::SwitchCharset => None,
        Keycode::ButtonA => None,
        Keycode::ButtonB => None,
        Keycode::ButtonC => None,
        Keycode::ButtonX => None,
        Keycode::ButtonY => None,
        Keycode::ButtonZ => None,
        Keycode::ButtonL1 => None,
        Keycode::ButtonR1 => None,
        Keycode::ButtonL2 => None,
        Keycode::ButtonR2 => None,
        Keycode::ButtonThumbl => None,
        Keycode::ButtonThumbr => None,
        Keycode::ButtonStart => None,
        Keycode::ButtonSelect => None,
        Keycode::ButtonMode => None,
        Keycode::Escape => Some(Key::Escape.into()),
        Keycode::ForwardDel => Some(Key::Delete.into()),
        Keycode::CtrlLeft => Some(Key::Control.into()),
        Keycode::CtrlRight => Some(Key::ControlR.into()),
        Keycode::CapsLock => None,
        Keycode::ScrollLock => Some(Key::ScrollLock.into()),
        Keycode::MetaLeft => Some(Key::Meta.into()),
        Keycode::MetaRight => Some(Key::MetaR.into()),
        Keycode::Function => None,
        Keycode::Sysrq => Some(Key::SysReq.into()),
        Keycode::Break => None,
        Keycode::MoveHome => Some(Key::Home.into()),
        Keycode::MoveEnd => Some(Key::End.into()),
        Keycode::Insert => Some(Key::Insert.into()),
        Keycode::Forward => None,
        Keycode::MediaPlay => None,
        Keycode::MediaPause => None,
        Keycode::MediaClose => None,
        Keycode::MediaEject => None,
        Keycode::MediaRecord => None,
        Keycode::F1 => Some(Key::F1.into()),
        Keycode::F2 => Some(Key::F2.into()),
        Keycode::F3 => Some(Key::F3.into()),
        Keycode::F4 => Some(Key::F4.into()),
        Keycode::F5 => Some(Key::F5.into()),
        Keycode::F6 => Some(Key::F6.into()),
        Keycode::F7 => Some(Key::F7.into()),
        Keycode::F8 => Some(Key::F8.into()),
        Keycode::F9 => Some(Key::F9.into()),
        Keycode::F10 => Some(Key::F10.into()),
        Keycode::F11 => Some(Key::F11.into()),
        Keycode::F12 => Some(Key::F12.into()),
        Keycode::NumLock => None,
        Keycode::Numpad0 => Some("0".into()),
        Keycode::Numpad1 => Some("1".into()),
        Keycode::Numpad2 => Some("2".into()),
        Keycode::Numpad3 => Some("3".into()),
        Keycode::Numpad4 => Some("4".into()),
        Keycode::Numpad5 => Some("5".into()),
        Keycode::Numpad6 => Some("6".into()),
        Keycode::Numpad7 => Some("7".into()),
        Keycode::Numpad8 => Some("8".into()),
        Keycode::Numpad9 => Some("9".into()),
        Keycode::NumpadDivide => Some("/".into()),
        Keycode::NumpadMultiply => Some("*".into()),
        Keycode::NumpadSubtract => Some("-".into()),
        Keycode::NumpadAdd => Some("+".into()),
        Keycode::NumpadDot => Some(".".into()),
        Keycode::NumpadComma => Some(",".into()),
        Keycode::NumpadEnter => Some("\n".into()),
        Keycode::NumpadEquals => Some("=".into()),
        Keycode::NumpadLeftParen => Some("(".into()),
        Keycode::NumpadRightParen => Some(")".into()),
        Keycode::VolumeMute => None,
        Keycode::Info => None,
        Keycode::ChannelUp => None,
        Keycode::ChannelDown => None,
        Keycode::ZoomIn => None,
        Keycode::ZoomOut => None,
        Keycode::Tv => None,
        Keycode::Window => None,
        Keycode::Guide => None,
        Keycode::Dvr => None,
        Keycode::Bookmark => None,
        Keycode::Captions => None,
        Keycode::Settings => None,
        Keycode::TvPower => None,
        Keycode::TvInput => None,
        Keycode::StbPower => None,
        Keycode::StbInput => None,
        Keycode::AvrPower => None,
        Keycode::AvrInput => None,
        Keycode::ProgRed => None,
        Keycode::ProgGreen => None,
        Keycode::ProgYellow => None,
        Keycode::ProgBlue => None,
        Keycode::AppSwitch => None,
        Keycode::Button1 => None,
        Keycode::Button2 => None,
        Keycode::Button3 => None,
        Keycode::Button4 => None,
        Keycode::Button5 => None,
        Keycode::Button6 => None,
        Keycode::Button7 => None,
        Keycode::Button8 => None,
        Keycode::Button9 => None,
        Keycode::Button10 => None,
        Keycode::Button11 => None,
        Keycode::Button12 => None,
        Keycode::Button13 => None,
        Keycode::Button14 => None,
        Keycode::Button15 => None,
        Keycode::Button16 => None,
        Keycode::LanguageSwitch => None,
        Keycode::MannerMode => None,
        Keycode::Keycode3dMode => None,
        Keycode::Contacts => None,
        Keycode::Calendar => None,
        Keycode::Music => None,
        Keycode::Calculator => None,
        Keycode::ZenkakuHankaku => None,
        Keycode::Eisu => None,
        Keycode::Muhenkan => None,
        Keycode::Henkan => None,
        Keycode::KatakanaHiragana => None,
        Keycode::Yen => None,
        Keycode::Ro => None,
        Keycode::Kana => None,
        Keycode::Assist => None,
        Keycode::BrightnessDown => None,
        Keycode::BrightnessUp => None,
        Keycode::MediaAudioTrack => None,
        Keycode::Sleep => None,
        Keycode::Wakeup => None,
        Keycode::Pairing => None,
        Keycode::MediaTopMenu => None,
        Keycode::Keycode11 => None,
        Keycode::Keycode12 => None,
        Keycode::LastChannel => None,
        Keycode::TvDataService => None,
        Keycode::VoiceAssist => None,
        Keycode::TvRadioService => None,
        Keycode::TvTeletext => None,
        Keycode::TvNumberEntry => None,
        Keycode::TvTerrestrialAnalog => None,
        Keycode::TvTerrestrialDigital => None,
        Keycode::TvSatellite => None,
        Keycode::TvSatelliteBs => None,
        Keycode::TvSatelliteCs => None,
        Keycode::TvSatelliteService => None,
        Keycode::TvNetwork => None,
        Keycode::TvAntennaCable => None,
        Keycode::TvInputHdmi1 => None,
        Keycode::TvInputHdmi2 => None,
        Keycode::TvInputHdmi3 => None,
        Keycode::TvInputHdmi4 => None,
        Keycode::TvInputComposite1 => None,
        Keycode::TvInputComposite2 => None,
        Keycode::TvInputComponent1 => None,
        Keycode::TvInputComponent2 => None,
        Keycode::TvInputVga1 => None,
        Keycode::TvAudioDescription => None,
        Keycode::TvAudioDescriptionMixUp => None,
        Keycode::TvAudioDescriptionMixDown => None,
        Keycode::TvZoomMode => None,
        Keycode::TvContentsMenu => None,
        Keycode::TvMediaContextMenu => None,
        Keycode::TvTimerProgramming => None,
        Keycode::Help => None,
        Keycode::NavigatePrevious => None,
        Keycode::NavigateNext => None,
        Keycode::NavigateIn => None,
        Keycode::NavigateOut => None,
        Keycode::StemPrimary => None,
        Keycode::Stem1 => None,
        Keycode::Stem2 => None,
        Keycode::Stem3 => None,
        Keycode::DpadUpLeft => None,
        Keycode::DpadDownLeft => None,
        Keycode::DpadUpRight => None,
        Keycode::DpadDownRight => None,
        Keycode::MediaSkipForward => None,
        Keycode::MediaSkipBackward => None,
        Keycode::MediaStepForward => None,
        Keycode::MediaStepBackward => None,
        Keycode::SoftSleep => None,
        Keycode::Cut => None,
        Keycode::Copy => None,
        Keycode::Paste => None,
        Keycode::SystemNavigationUp => None,
        Keycode::SystemNavigationDown => None,
        Keycode::SystemNavigationLeft => None,
        Keycode::SystemNavigationRight => None,
        Keycode::AllApps => None,
        Keycode::Refresh => None,
        Keycode::ThumbsUp => None,
        Keycode::ThumbsDown => None,
        Keycode::ProfileSwitch => None,
        _ => None,
    }
}

/// A dummy display handle that's Send + Sync. Required by wgpu, but harmless as
/// raw_window_handel::AndroidDisplayHandle is an empty struct.
struct DummyDisplayHandle;
impl raw_window_handle::HasDisplayHandle for DummyDisplayHandle {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::android())
    }
}
