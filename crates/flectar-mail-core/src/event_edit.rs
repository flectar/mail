//! Who may edit an event here. That follows from the event's calendar and
//! what its server says, not from which client made the event.

use crate::caldav::discovery::Scheduling;
use crate::calendar::{ScheduleAgent, invitees};
use crate::db::repo::sender_identities::OwnAddresses;
use crate::models::{Address, Calendar, CalendarConnectionKind, CalendarEvent};

/// Whether the user may edit `event` here: one made here, or one in a
/// calendar of its account that the user may write and that isn't an
/// invitation to them.
///
/// That is an appointment no one else is invited to, or a meeting the user
/// organizes, in the user's own calendar on a CalDAV server whose
/// scheduling is known, so that its guests hear of the change from the
/// server or from this app (see [`crate::Core::update_event`]). The user's
/// meetings in another's calendar are that person's copies of them, which
/// only they change. A cancelled event is only taken off the calendar, and
/// one occurrence of a series whose rule isn't here can't be edited apart.
///
/// `own` are the account's addresses and `scheduling` what the calendar's
/// server said of its scheduling, with the addresses it schedules for. The
/// same check serves the event list and the write API.
pub(crate) fn allowed(
    event: &CalendarEvent,
    calendar: Option<&Calendar>,
    own: Option<&OwnAddresses>,
    scheduling: Option<&Scheduling>,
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
    let Some(calendar) = calendar.filter(|calendar| {
        matches!(
            calendar.kind,
            CalendarConnectionKind::Generic | CalendarConnectionKind::Google
        )
    }) else {
        return false;
    };
    if event
        .status
        .as_deref()
        .is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED"))
        || (event.rrule.is_none() && event.recurrence_id.is_some())
    {
        return false;
    }
    // The addresses themselves: a wildcard identity covers colleagues too.
    let is_own = |address: &str| {
        own.is_some_and(|own| own.contains_exactly(address))
            || scheduling.is_some_and(|scheduling| {
                scheduling
                    .addresses
                    .iter()
                    .any(|own| own.eq_ignore_ascii_case(address.trim()))
            })
    };
    let organizer = event
        .organizer
        .as_deref()
        .map(str::trim)
        .filter(|organizer| !organizer.is_empty());
    if organizer.is_some_and(|organizer| !is_own(organizer)) {
        return false;
    }
    let invites = event
        .attendees
        .iter()
        .any(|attendee| !is_own(&attendee.email));
    !invites
        || (organizer.is_some()
            && calendar.kind == CalendarConnectionKind::Generic
            && !calendar.shared_in
            && scheduling.is_some())
}

/// The guests that this app tells of a change to the meeting `organizer`
/// organizes, whose copy here reads `copy`, by mail: those the copy marks
/// for the organizer's app to tell (SCHEDULE-AGENT=CLIENT, RFC 6638 §7.1),
/// and all but those marked for no one when no calendar server tells them.
/// That is when the meeting isn't on one (`on_server`), or the server
/// doesn't schedule for its organizer (RFC 6638 §3.1), as `scheduling`
/// says. Never the user's own addresses, `own` and those the server knows.
pub(crate) fn guests_to_tell(
    copy: &str,
    organizer: &str,
    on_server: bool,
    scheduling: Option<&Scheduling>,
    own: &OwnAddresses,
) -> Vec<Address> {
    let server_has = |address: &str| {
        scheduling.is_some_and(|scheduling| {
            scheduling
                .addresses
                .iter()
                .any(|own| own.eq_ignore_ascii_case(address.trim()))
        })
    };
    let server_tells = on_server
        && scheduling.is_some_and(|scheduling| scheduling.auto_schedule)
        && server_has(organizer);
    invitees(copy)
        .into_iter()
        .filter(|invitee| match invitee.agent {
            ScheduleAgent::Client => true,
            ScheduleAgent::Server => !server_tells,
            ScheduleAgent::None => false,
        })
        .map(|invitee| invitee.address)
        .filter(|guest| !own.contains_exactly(&guest.email) && !server_has(&guest.email))
        .collect()
}

#[cfg(test)]
#[path = "event_edit_tests.rs"]
mod tests;
