"""turn.py CORE UI: for a trial alone, starts everything from right to left. TURNED then names which of a test's own
assumptions go the other way as well: "marks" leaves the direction marks out of texts, "pointer" counts every pointer and
finger from the right, "keys" changes the left and right arrow keys over."""
import sys
core, ui = sys.argv[1:]


def change(path, *pairs):
    text = open(path).read()
    for old, new in pairs:
        assert text.count(old) == 1, (path, text.count(old), old)
        text = text.replace(old, new)
    open(path, 'w').write(text)


change(f'{core}/mirroring.rs',
       # Without this one the next isn't read.
       ('static ANY_RIGHT_TO_LEFT: AtomicBool = AtomicBool::new(false);',
        'static ANY_RIGHT_TO_LEFT: AtomicBool = AtomicBool::new(true);'),
       ('static RIGHT_TO_LEFT: Cell<bool> = const { Cell::new(false) };',
        'static RIGHT_TO_LEFT: Cell<bool> = const { Cell::new(true) };'),
       ('Box::pin(Property::new(false))', 'Box::pin(Property::new(true))'),
       ('/// Whether the interface goes from right to left.\n', '''/// For a trial alone.
pub(crate) fn trial(what: &str) -> bool {
    std::env::var("TURNED").is_ok_and(|list| list.split(',').any(|one| one == what))
}

/// Whether the interface goes from right to left.
'''))
change(f'{core}/translations.rs',
       ("    pub fn isolate(value: &str) -> Cow<'_, str> {\n", """    pub fn isolate(value: &str) -> Cow<'_, str> {
        if crate::mirroring::trial("marks") {
            return Cow::Borrowed(value);
        }
"""),
       ('    pub fn follow_interface(text: SharedString) -> SharedString {\n', '''    pub fn follow_interface(text: SharedString) -> SharedString {
        if crate::mirroring::trial("marks") {
            return text;
        }
'''))
change(f'{core}/api.rs',
       ('''    pub fn dispatch_event_with_result(
        &self,
        event: crate::platform::WindowEvent,
    ) -> Result<WindowEventDispatchResult, PlatformError> {
''', '''    pub fn dispatch_event_with_result(
        &self,
        event: crate::platform::WindowEvent,
    ) -> Result<WindowEventDispatchResult, PlatformError> {
        let event = self.turned_for_a_trial(event);
'''),
       ('''    /// Dispatch a window event to the scene.
    ///
    /// Use this when you're implementing your own backend and want to forward user input events.
    ///
    /// Any position fields in the event must be in the logical pixel coordinate system relative to
    /// the top left corner of the window.
    ///
    /// Returns a [`WindowEventDispatchResult`] indicating how the event was handled.
''', '''    fn turned_for_a_trial(
        &self,
        mut event: crate::platform::WindowEvent,
    ) -> crate::platform::WindowEvent {
        use crate::input::key_codes::Key;
        use crate::platform::{InternalEvent, WindowEvent};
        let [pointer, keys] = ["pointer", "keys"].map(crate::mirroring::trial);
        let width = self.size().to_logical(self.scale_factor()).width;
        let flip = |x: &mut f32| {
            if pointer {
                *x = (width - *x).next_down();
            }
        };
        let swap = |text: &mut crate::SharedString| {
            let [left, right] = [Key::LeftArrow, Key::RightArrow].map(crate::SharedString::from);
            if keys && *text == left {
                *text = right;
            } else if keys && *text == right {
                *text = left;
            }
        };
        match &mut event {
            WindowEvent::PointerPressed { position, .. }
            | WindowEvent::PointerReleased { position, .. }
            | WindowEvent::PointerMoved { position }
            | WindowEvent::PointerScrolled { position, .. } => flip(&mut position.x),
            WindowEvent::KeyPressed { text }
            | WindowEvent::KeyPressRepeated { text }
            | WindowEvent::KeyReleased { text } => swap(text),
            _ => (),
        }
        let WindowEvent::Internal(inner) = event else { return event };
        let mut inner = inner.into_inner();
        match &mut inner {
            InternalEvent::Touch { position, .. }
            | InternalEvent::Mouse(
                BackendMouseEvent::Pressed { position, .. }
                | BackendMouseEvent::Released { position, .. }
                | BackendMouseEvent::Moved { position, .. }
                | BackendMouseEvent::Wheel { position, .. }
                | BackendMouseEvent::PinchGesture { position, .. }
                | BackendMouseEvent::RotationGesture { position, .. },
            ) => flip(&mut position.x),
            InternalEvent::Key(key) => swap(&mut key.key_event.text),
            _ => (),
        }
        WindowEvent::internal(inner)
    }

    /// Dispatch a window event to the scene.
    ///
    /// Use this when you're implementing your own backend and want to forward user input events.
    ///
    /// Any position fields in the event must be in the logical pixel coordinate system relative to
    /// the top left corner of the window.
    ///
    /// Returns a [`WindowEventDispatchResult`] indicating how the event was handled.
'''))
change(f'{ui}/direction.slint', ('<bool> right-to-left: false;', '<bool> right-to-left: true;'))
