//! Who may edit an event here. That follows from the event's calendar and
//! what its server says, not from which client made the event.

use crate::caldav::discovery::Scheduling;
use crate::caldav::rrule::expand;
use crate::calendar::{Invitee, ScheduleAgent, invitees, parse_ics};
use crate::db::repo::calendar::SyncRow;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::{CoreError, Result};
use crate::models::{
    Address, Calendar, CalendarConnectionKind, CalendarEvent, CalendarOwner, CancellationNotice,
};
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
/// calendar are that person's copies of them, which only they change. In
/// someone else's calendar on a JMAP server, they are the meetings its owner
/// organizes, and none where the user may write only events without guests
/// (see [`Calendar::plain_events_only`]). A cancelled event is only
/// taken off the calendar, one occurrence of a series whose rule isn't here
/// can't be edited apart, and a private event of someone else's is theirs
/// alone to change (see [`CalendarEvent::private`]).
///
/// `own` are the addresses of whoever the events in the calendar are of (see
/// [`own_in`]) and `scheduling` what its server said of its scheduling, with
/// the addresses it schedules for. The same check serves the event list and
/// the write API.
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
    let organizer = event
        .organizer
        .as_deref()
        .map(str::trim)
        .filter(|organizer| !organizer.is_empty());
    let meeting = !event.attendees.is_empty() || organizer.is_some();
    if meeting && calendar.is_some_and(|calendar| calendar.plain_events_only) {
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
    if cancelled(event) || (event.rrule.is_none() && event.recurrence_id.is_some()) {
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
    if organizer.is_some_and(|organizer| !is_own(organizer)) {
        return false;
    }
    let invites = event
        .attendees
        .iter()
        .any(|attendee| !is_own(&attendee.email));
    // A JMAP server tells the guests when it schedules for the organizer,
    // and this app does otherwise (see [`server_schedules`]). The organizer
    // is whoever the calendar is of there, also in someone else's.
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

fn cancelled(event: &CalendarEvent) -> bool {
    event
        .status
        .as_deref()
        .is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED"))
}

/// Whether the user may take `event` out of `calendar`: one that someone
/// else cancelled, where they may take it out (see [`may_remove`]). Those
/// made here are deleted instead.
pub(crate) fn removable(event: &CalendarEvent, calendar: Option<&Calendar>) -> bool {
    cancelled(event) && !event.is_local && may_remove(event, calendar)
}

/// The right to delete an event made here follows the right to edit it,
/// where the calendar lets events go (see [`Calendar::keeps_events`]).
/// For an event from another client the calendar must also let the user
/// remove events whose creator it doesn't identify (see [`may_remove`]).
pub(crate) fn may_delete(event: &CalendarEvent, calendar: Option<&Calendar>) -> bool {
    if event.is_local {
        allowed(event, calendar, None, None)
            && calendar.is_none_or(|calendar| !calendar.keeps_events)
    } else {
        may_remove(event, calendar)
    }
}

/// Refuses to delete `event`, which `calendar` holds, if any, unless the user
/// may (see [`may_delete`]).
pub(crate) fn check_deletion(event: &CalendarEvent, calendar: Option<&Calendar>) -> Result<()> {
    if !may_delete(event, calendar) {
        return Err(CoreError::Other(
            "you don't have permission to delete this event".into(),
        ));
    }
    Ok(())
}

/// Whether the user may take `event`, which someone else made, out of
/// `calendar`, if one holds it, as only the right to write all events there
/// and to take them out allows (see [`Calendar::keeps_events`]), and not one
/// its owner keeps private (see [`CalendarEvent::private`]).
pub(crate) fn may_remove(event: &CalendarEvent, calendar: Option<&Calendar>) -> bool {
    !event.private
        && calendar.is_none_or(|calendar| {
            !calendar.read_only && !calendar.plain_events_only && !calendar.keeps_events
        })
}

/// Whether `calendar` is someone else's on a JMAP server: a shared
/// mailbox's, or that of an owner whose mailbox isn't open here (see
/// [`Calendar::owner`]). Its meetings are its owner's: the server makes them
/// the organizer of one, whoever adds it there, and knows them by the
/// address it schedules for there (see
/// [`crate::jmap::calendars::scheduling`]). A shared mailbox's is its
/// account's, unless the server has no domains and names it by a login.
fn someone_elses(calendar: &Calendar) -> bool {
    calendar.kind == CalendarConnectionKind::Jmap && calendar.shared_in
}

/// Whether the user may answer `event`, an invitation, in `calendar`, if one
/// holds it: for the owner of someone else's (see [`someone_elses`]) with the
/// right to write all events there, but for those the owner keeps private
/// (see [`CalendarEvent::private`]).
pub(crate) fn may_answer(event: &CalendarEvent, calendar: Option<&Calendar>) -> bool {
    !event.private
        && calendar.is_none_or(|calendar| {
            !someone_elses(calendar) || !(calendar.read_only || calendar.plain_events_only)
        })
}

/// Whether to offer the user to answer `event`: when they may (see
/// [`may_answer`]) and its organizer can hear of it. `alone`: an answer in
/// the event's account needs no calendar server for that (see
/// [`crate::models::AccountConfig::answers_alone`]). One in any other, and
/// one for an owner whose mailbox isn't open here, goes through the JMAP
/// server that has the event in `calendar`, which tells the organizer when
/// it schedules for a guest, as `scheduling` says.
pub(crate) fn answerable(
    event: &CalendarEvent,
    calendar: Option<&Calendar>,
    scheduling: Option<&Scheduling>,
    alone: bool,
) -> bool {
    let alone = alone && calendar.is_none_or(|calendar| calendar.owner.is_none());
    may_answer(event, calendar)
        && (alone
            || (calendar.is_some_and(someone_elses)
                && scheduling.is_some_and(|scheduling| {
                    event
                        .attendees
                        .iter()
                        .any(|attendee| scheduling.answers_for(&attendee.email))
                })))
}

/// Whether `calendar` takes an event, one with guests when `guests`: the
/// user can't invite where they may write only their own events, as a meeting
/// there is its owner's (see [`Calendar::plain_events_only`]).
pub(crate) fn takes_guests(calendar: Option<&Calendar>, guests: bool) -> Result<()> {
    if guests && calendar.is_some_and(|calendar| calendar.plain_events_only) {
        return Err(CoreError::Other(
            "you don't have permission to invite people in this calendar".into(),
        ));
    }
    Ok(())
}

/// Who organizes a new event in `calendar`, one with guests when `guests`:
/// the account, by its address `email`. In someone else's it is that person,
/// by the address its server schedules for, as `scheduling` says (see
/// [`someone_elses`]), and no one while it has no guests: the server takes an
/// event that names its owner for one of theirs, and refuses it from a user
/// who may write only their own. A shared mailbox's is the account's own,
/// when the server says nothing else. For an owner whose mailbox isn't open
/// here, no one could invite then, so an event with guests is refused.
pub(crate) fn organizer_in<'a>(
    calendar: Option<&Calendar>,
    scheduling: Option<&'a Scheduling>,
    email: &'a str,
    guests: bool,
) -> Result<&'a str> {
    let Some(calendar) = calendar.filter(|calendar| someone_elses(calendar)) else {
        return Ok(email);
    };
    if !guests {
        return Ok("");
    }
    let scheduled = scheduling.and_then(|scheduling| scheduling.addresses.first());
    if let Some(owner) = &calendar.owner {
        return scheduled
            .map(String::as_str)
            .ok_or_else(|| no_one_told(owner));
    }
    let named = scheduling.is_some_and(|scheduling| scheduling.answers_for(email));
    Ok(scheduled.filter(|_| !named).map_or(email, String::as_str))
}

/// Why a change to a meeting in the calendar of `owner`, whose mailbox isn't
/// open here, is refused when its server doesn't tell the people of it: by
/// mail from here they would hear of it from the user, and not from `owner`.
pub(crate) fn no_one_told(owner: &CalendarOwner) -> CoreError {
    CoreError::Other(format!(
        "the server doesn't send invitations or answers for {}, so no one would hear of this",
        owner.name
    ))
}

/// Adds the address that the meetings in `calendar` name its owner by to
/// `own`, the addresses of its account, when it is a shared mailbox's (see
/// [`someone_elses`]). Not that of an owner whose mailbox isn't open here:
/// mail to them isn't the user's (see [`owner_in`]).
pub(crate) fn add_owner(own: &mut OwnAddresses, calendar: &Calendar, scheduling: &Scheduling) {
    if someone_elses(calendar) && calendar.owner.is_none() {
        for address in &scheduling.addresses {
            own.insert(address.clone());
        }
    }
}

/// The addresses that the events in `calendar` name its owner by, when that
/// is someone whose mailbox isn't open here: the one its server schedules
/// for, as `scheduling` says, and theirs. The events there are of them, and
/// the user is a guest like any other. None in every other calendar, whose
/// events are of the account it is in.
pub(crate) fn owner_in(
    calendar: &Calendar,
    scheduling: Option<&Scheduling>,
) -> Option<OwnAddresses> {
    let owner = calendar.owner.as_ref()?;
    let mut addresses = OwnAddresses::default();
    for address in scheduling
        .into_iter()
        .flat_map(|scheduling| &scheduling.addresses)
        .chain(&owner.address)
    {
        addresses.insert(address.clone());
    }
    Some(addresses)
}

/// The addresses of whoever the events in `calendar` are of: `own`, the
/// account's, but those of its owner in someone else's (see [`owner_in`]).
pub(crate) fn own_in(
    own: OwnAddresses,
    calendar: Option<&Calendar>,
    scheduling: Option<&Scheduling>,
) -> OwnAddresses {
    calendar
        .and_then(|calendar| owner_in(calendar, scheduling))
        .unwrap_or(own)
}

/// Whether the JMAP server of `calendar` is to tell the people of the
/// meeting `event` of a change made to it here, rather than this app's
/// mail (sendSchedulingMessages, draft-ietf-jmap-calendars section 5.9.2):
/// the guests when it schedules for the organizer, as `scheduling` says,
/// and, with `decline_as_guest`, the organizer when it schedules for a guest, who
/// declines (as a CalDAV server does, RFC 6638 §3.2.2.4). A CalDAV server
/// schedules without being asked. It is decided as the change is made and
/// kept with it, so that the guests hear of it once (see
/// [`guests_to_tell`]), whatever the server says of its scheduling by the
/// time the change goes up.
pub(crate) fn server_schedules(
    event: &CalendarEvent,
    calendar: Option<&Calendar>,
    scheduling: Option<&Scheduling>,
    decline_as_guest: bool,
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
        || (decline_as_guest
            && organizer.is_some()
            && event
                .attendees
                .iter()
                .any(|attendee| scheduling.answers_for(&attendee.email)))
}

/// Whether the JMAP server of `calendar` is to tell the guests of the meeting
/// `event`, whose calendar is `raw`, that it is deleted at `now`, when nobody
/// asked for a mail to them: as [`server_schedules`] says, but not of a
/// meeting that is over (see [`is_over`]) or that its organizer cancelled.
pub(crate) fn server_cancels(
    event: &CalendarEvent,
    calendar: Option<&Calendar>,
    scheduling: Option<&Scheduling>,
    raw: Option<&str>,
    now: i64,
) -> bool {
    server_schedules(event, calendar, scheduling, false)
        && !cancelled(event)
        && !is_over(event, raw, now)
}

/// A meeting as its server has it, or as it would go there.
pub(crate) struct ServerCopy<'a> {
    pub ics: &'a str,
    /// Also in a JMAP server's calendar that this app can't take it out of.
    pub elsewhere: bool,
}

/// Whether the guests of the meeting `row` hear that it is deleted at `now`
/// without a mail from here, for the question before it. `copy` is the
/// meeting on its server, and `own` are the addresses of whoever the events in
/// `calendar` are of (see [`own_in`]).
///
/// With `date`, one date of a series, the question offers that date and the
/// whole series. Where the two differ, the guests may hear of it. They may,
/// too, where only the server knows: a CalDAV server that hasn't said yet how
/// it schedules, another's calendar, and what is over, which servers leave
/// out as they like.
pub(crate) fn cancellation_notice(
    row: &SyncRow,
    date: Option<&CalendarEvent>,
    copy: &ServerCopy,
    calendar: Option<&Calendar>,
    scheduling: Option<&Scheduling>,
    own: &OwnAddresses,
    now: i64,
) -> CancellationNotice {
    let event = &row.event;
    let guests = guests_but(copy.ics, scheduling, own);
    if guests.is_empty() {
        return CancellationNotice::NoGuests;
    }
    let organizer = event.organizer.as_deref().unwrap_or_default().trim();
    let anothers = !organizer.is_empty()
        && !own.contains(organizer)
        && !scheduling.is_some_and(|scheduling| scheduling.knows(organizer));
    let unsaid = scheduling
        .is_none_or(|scheduling| scheduling.auto_schedule && scheduling.addresses.is_empty());
    // Only its organizer's deletion cancels a meeting. The owner of a shared
    // calendar may be the one, and so may the user, by an address that isn't
    // known here as long as the server hasn't named theirs. A JMAP server
    // tells the guests only when asked to.
    let may_be_theirs = |calendar: &Calendar| {
        calendar.shared_in || (unsaid && calendar.kind != CalendarConnectionKind::Jmap)
    };
    if anothers && !calendar.is_some_and(may_be_theirs) {
        return CancellationNotice::NoGuests;
    }
    let Some(calendar) = calendar else {
        return CancellationNotice::NotTold;
    };
    let over = is_over(event, row.ical_raw.as_deref(), now);
    let date_over = date.is_some_and(|date| is_over(date, None, now));
    let told = |tells: bool, unsure: bool| match (tells, unsure) {
        (false, _) => CancellationNotice::NotTold,
        (true, false) => CancellationNotice::Told,
        (true, true) => CancellationNotice::MayBeTold,
    };
    let (whole, one) = match calendar.kind {
        CalendarConnectionKind::Jmap => {
            let raw = row.ical_raw.as_deref();
            // The server isn't asked to tell of one that stays there.
            let whole =
                !copy.elsewhere && server_cancels(event, Some(calendar), scheduling, raw, now);
            let one = server_schedules(event, Some(calendar), scheduling, false);
            // One not known to be there, as an event from a file, may be.
            let unsure = row.caldav_href.is_none();
            (told(whole, unsure), told(one, unsure || date_over))
        }
        // The server never had it, so no one was invited by it.
        _ if row.caldav_href.is_none() => return CancellationNotice::NotTold,
        // Deleting a meeting in its organizer's calendar cancels it for its
        // guests (Microsoft Graph, "Delete event").
        CalendarConnectionKind::Microsoft => (
            told(true, over || anothers),
            told(true, date_over || anothers),
        ),
        _ => {
            if unsaid || calendar.shared_in {
                return CancellationNotice::MayBeTold;
            }
            let tells = server_tells_guests(Some(calendar), organizer, scheduling, false);
            (told(tells, over), told(tells, date_over))
        }
    };
    let notice = if date.is_none() || whole == one {
        whole
    } else {
        CancellationNotice::MayBeTold
    };
    // A guest marked for the organizer's app or for no one hears nothing from
    // the server (SCHEDULE-AGENT, RFC 6638 section 7.1).
    let from_server = guests
        .iter()
        .filter(|guest| guest.agent == ScheduleAgent::Server)
        .count();
    match notice {
        CancellationNotice::NotTold => notice,
        _ if from_server == 0 => CancellationNotice::NotTold,
        _ if from_server < guests.len() => CancellationNotice::MayBeTold,
        _ => notice,
    }
}

/// The guests of the meeting `copy` but the one it is of: not one of `own` (see
/// [`own_in`]) nor of the addresses the server knows as theirs, as `scheduling`
/// says.
fn guests_but(copy: &str, scheduling: Option<&Scheduling>, own: &OwnAddresses) -> Vec<Invitee> {
    let server_has = |address: &str| scheduling.is_some_and(|server| server.knows(address));
    invitees(copy)
        .into_iter()
        .filter(|guest| {
            let email = &guest.address.email;
            !own.contains_exactly(email) && !server_has(email)
        })
        .collect()
}

/// Whom a copy of a meeting invites, of its `attendees`: those who aren't the
/// user, as `own` and `scheduling` know them, when they organize it. A copy of
/// someone else's invites nobody.
pub(crate) fn guests_for_copy(
    organizer: Option<&str>,
    attendees: Vec<Address>,
    scheduling: Option<&Scheduling>,
    own: &OwnAddresses,
) -> Vec<Address> {
    // The addresses themselves: a wildcard identity covers colleagues too.
    let is_own = |address: &str| {
        own.contains_exactly(address) || scheduling.is_some_and(|server| server.knows(address))
    };
    let organizer = organizer.map(str::trim).unwrap_or_default();
    if !organizer.is_empty() && !is_own(organizer) {
        return Vec::new();
    }
    attendees
        .into_iter()
        .filter(|guest| !is_own(&guest.email))
        .collect()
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
    guests_but(copy, scheduling, own)
        .into_iter()
        .filter(|invitee| match invitee.agent {
            ScheduleAgent::Client => true,
            ScheduleAgent::Server => !server_tells,
            ScheduleAgent::None => false,
        })
        .map(|invitee| invitee.address)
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
