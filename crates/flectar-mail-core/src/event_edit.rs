//! Who may edit an event here. That follows from the event's calendar and
//! what its server says, not from which client made the event.

use crate::caldav::discovery::Scheduling;
use crate::caldav::rrule::expand;
use crate::calendar::{ScheduleAgent, invitees, parse_ics};
use crate::db::repo::calendar::SyncRow;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::models::{Address, Calendar, CalendarConnectionKind, CalendarEvent};
use chrono::{Local, TimeZone};

/// Whether the user may edit `event` here: one made here, or one in a
/// calendar of its account that the user may write and that isn't an
/// invitation to them.
///
/// That is an appointment no one else is invited to, or a meeting the user
/// organizes, in the user's own calendar on a CalDAV server whose
/// scheduling is known, or on a JMAP server, so that its guests hear of the
/// change from the server or from this app (see
/// [`crate::Core::update_event`]). The user's meetings in another's
/// calendar are that person's copies of them, which only they change. A
/// cancelled event is only taken off the calendar, and one occurrence of a
/// series whose rule isn't here can't be edited apart.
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
    if event.private {
        return false;
    }
    if event.is_local {
        return true;
    }
    let Some(calendar) = calendar.filter(|calendar| {
        matches!(
            calendar.kind,
            CalendarConnectionKind::Generic
                | CalendarConnectionKind::Google
                | CalendarConnectionKind::Jmap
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
    // A JMAP server tells the guests when it schedules for the organizer,
    // and this app does otherwise (see [`server_schedules`]), and the
    // calendars of the account it syncs are the user's own.
    !invites
        || (organizer.is_some()
            && match calendar.kind {
                CalendarConnectionKind::Generic => !calendar.shared_in && scheduling.is_some(),
                CalendarConnectionKind::Jmap => true,
                _ => false,
            })
}

/// Whether `event`, whose calendar is `raw`, is over at `now`, with every
/// occurrence of a series and any further date it names (RDATE). One whose
/// rule isn't read may have more.
pub(crate) fn is_over(event: &CalendarEvent, raw: Option<&str>, now: i64) -> bool {
    let start = event.starts_at;
    let length = event.ends_at.map(|end| end - start).filter(|ms| *ms > 0);
    // An all-day event is stored at midnight UTC of its dates and lasts until
    // midnight where the user is, a day later unless it says when.
    let (length, now) = if event.all_day {
        let here = Local.timestamp_millis_opt(now).single();
        let offset = here.map_or(0, |here| here.offset().local_minus_utc());
        (
            length.unwrap_or(86_400_000),
            now + i64::from(offset) * 1_000,
        )
    } else {
        (length.unwrap_or(0), now)
    };
    let rule = event.rrule.as_deref().unwrap_or("FREQ=DAILY;COUNT=1");
    // `expand` looks a year and a half ahead, and a series may well repeat
    // every other year, or on February 29.
    const YEAR: i64 = 365 * 86_400_000;
    (0..12).all(|years| {
        let from = now + years * YEAR;
        expand(rule, start, length, event.all_day, raw, from, i64::MAX)
            .is_some_and(|left| left.is_empty())
    })
}

/// Whether the JMAP server of `calendar` is to tell the people of the
/// meeting `event` of a change made to it here, rather than this app's
/// mail (sendSchedulingMessages, draft-ietf-jmap-calendars section 5.9.2):
/// the guests when it schedules for the organizer, as `scheduling` says,
/// and, for a deletion, the organizer when it schedules for a guest, who
/// declines (as a CalDAV server does, RFC 6638 §3.2.2.4). A CalDAV server
/// schedules without being asked. It is decided as the change is made and
/// kept with it, so that the guests hear of it once (see
/// [`guests_to_tell`]), whatever the server says of its scheduling by the
/// time the change goes up.
pub(crate) fn server_schedules(
    event: &CalendarEvent,
    calendar: Option<&Calendar>,
    scheduling: Option<&Scheduling>,
    deleting: bool,
) -> bool {
    let (Some(calendar), Some(scheduling)) = (calendar, scheduling) else {
        return false;
    };
    if calendar.kind != CalendarConnectionKind::Jmap {
        return false;
    }
    let organizer = event
        .organizer
        .as_deref()
        .map(str::trim)
        .filter(|organizer| !organizer.is_empty());
    organizer.is_some_and(|organizer| scheduling.answers_for(organizer))
        || (deleting
            && organizer.is_some()
            && event
                .attendees
                .iter()
                .any(|attendee| scheduling.answers_for(&attendee.email)))
}

/// Whether the server of `calendar` tells the guests of the meeting that
/// `organizer` organizes of a change to it: a CalDAV server that schedules
/// for the organizer (RFC 6638 §3.1), as `scheduling` says, and a JMAP
/// server as was decided when the change was made, `jmap_schedules` (see
/// [`server_schedules`]). No server tells of a meeting that isn't on one.
pub(crate) fn server_tells_guests(
    calendar: Option<&Calendar>,
    organizer: &str,
    scheduling: Option<&Scheduling>,
    jmap_schedules: bool,
) -> bool {
    match calendar.map(|calendar| calendar.kind) {
        None => false,
        Some(CalendarConnectionKind::Jmap) => jmap_schedules,
        Some(_) => scheduling.is_some_and(|scheduling| scheduling.answers_for(organizer)),
    }
}

/// The guests that this app tells of a change to a meeting, whose copy here
/// reads `copy`, by mail: those the copy marks for the organizer's app to
/// tell (SCHEDULE-AGENT=CLIENT, RFC 6638 §7.1), and all but those marked
/// for no one when no calendar server tells them, `server_tells` (see
/// [`server_tells_guests`]). Never the user's own addresses, `own` and
/// those the server knows as theirs, as `scheduling` says.
pub(crate) fn guests_to_tell(
    copy: &str,
    server_tells: bool,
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

/// The answers to the meeting `row` heard here, by mail, that its copy on
/// the CalDAV server of `calendar` doesn't have yet. Only those whose
/// answers the server leaves to the organizer's side go up: guests marked
/// for the organizer's app or for no one (RFC 6638 §7.1), and any guest
/// when the server doesn't schedule for the organizer, as `scheduling`
/// says. A server that does may refuse the organizer changing the others'
/// answers (§3.2.1), and takes them in itself, and so may one that hasn't
/// said yet. Each is a guest's address and answer (PARTSTAT).
///
/// None for a meeting the user, `own`, doesn't organize, in a calendar the
/// user may only read, and in a Google or Microsoft 365 calendar, whose
/// servers take their guests' answers in themselves.
pub(crate) fn answers_to_send_up(
    row: &SyncRow,
    calendar: &Calendar,
    scheduling: Option<&Scheduling>,
    own: &OwnAddresses,
) -> Vec<(String, String)> {
    let Some(copy) = row.ical_raw.as_deref().filter(|_| {
        calendar.kind == CalendarConnectionKind::Generic && calendar.enabled && !calendar.read_only
    }) else {
        return Vec::new();
    };
    let Some(organizer) = row
        .event
        .organizer
        .as_deref()
        .map(str::trim)
        .filter(|organizer| !organizer.is_empty())
        .filter(|organizer| row.event.is_local || own.contains(organizer))
    else {
        return Vec::new();
    };
    let server_has = |address: &str| {
        scheduling.is_some_and(|scheduling| {
            scheduling
                .addresses
                .iter()
                .any(|own| own.eq_ignore_ascii_case(address.trim()))
        })
    };
    // Guests the server tells of the meeting answer it there, when it
    // schedules for the organizer, and may when it hasn't said whether it
    // does.
    let server_answers = match scheduling {
        Some(scheduling) => scheduling.auto_schedule && server_has(organizer),
        None => true,
    };
    let invited = invitees(copy);
    let theirs = parse_ics(copy)
        .into_iter()
        .find(|event| event.uid == row.ical_uid && event.recurrence_id_ms.is_none())
        .map(|event| event.attendees)
        .unwrap_or_default();
    row.event
        .attendees
        .iter()
        .filter(|guest| !own.contains_exactly(&guest.email) && !server_has(&guest.email))
        // Heard here: answers this copy only took from its server stay there.
        .filter(|guest| guest.answered_at.is_some())
        .filter_map(|guest| {
            let answer = guest.partstat.as_deref()?;
            let invitee = invited
                .iter()
                .find(|invitee| invitee.address.email.eq_ignore_ascii_case(&guest.email))?;
            if invitee.agent == ScheduleAgent::Server && server_answers {
                return None;
            }
            let had = theirs
                .iter()
                .find(|attendee| attendee.email.eq_ignore_ascii_case(&guest.email))
                .and_then(|attendee| attendee.partstat.as_deref())
                .unwrap_or("NEEDS-ACTION");
            (!answer.eq_ignore_ascii_case(had)).then(|| (guest.email.clone(), answer.to_owned()))
        })
        .collect()
}

#[cfg(test)]
#[path = "event_edit_tests.rs"]
mod tests;
