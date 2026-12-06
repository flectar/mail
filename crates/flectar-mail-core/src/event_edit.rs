//! Editing rights are independent of which client created an event.

use crate::db::repo::sender_identities::OwnAddresses;
use crate::models::{Calendar, CalendarConnectionKind, CalendarEvent};

/// Keep incoming invitations read-only, but allow the user's own events on
/// writable CalDAV calendars, including personal appointments without an
/// ORGANIZER. The same check serves the event list and the write API.
pub(crate) fn allowed(
    event: &CalendarEvent,
    calendar: Option<&Calendar>,
    own: Option<&OwnAddresses>,
) -> bool {
    if event.calendar_id.is_some()
        && !calendar.is_some_and(|calendar| {
            calendar.account_id == event.account_id && !calendar.read_only && calendar.enabled
        })
    {
        return false;
    }
    if event.is_local {
        return true;
    }
    if !calendar.is_some_and(|calendar| {
        matches!(
            calendar.kind,
            CalendarConnectionKind::Generic | CalendarConnectionKind::Google
        )
    }) {
        return false;
    }
    match event
        .organizer
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty())
    {
        Some(organizer) => own.is_some_and(|own| own.contains(organizer)),
        None => event.attendees.is_empty(),
    }
}

#[cfg(test)]
#[path = "event_edit_tests.rs"]
mod tests;
