use super::TouchPhase;

/// The phase of a scroll event, and in `kept` that of the swipe on a touchpad.
///
/// A wheel only moves, and never ends. The next swipe still starts, so `kept` leaves it out.
pub(super) fn scroll_phase(kept: &mut TouchPhase, stop: bool, wheel: bool) -> TouchPhase {
    let phase = if stop {
        TouchPhase::Ended
    } else {
        match kept {
            _ if wheel => return TouchPhase::Moved,
            TouchPhase::Started | TouchPhase::Moved => TouchPhase::Moved,
            _ => TouchPhase::Started,
        }
    };
    *kept = phase;
    phase
}
