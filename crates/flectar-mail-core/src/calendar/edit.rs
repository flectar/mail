//! The server's copy of an event with the changes made here written into
//! it. Only what changed is rewritten, so what this app doesn't keep stays
//! as the server wrote it: the time zones, the names and roles of the
//! attendees, categories, the properties other calendars keep for
//! themselves, the alarms and the occurrences changed apart from the series.

use std::collections::HashMap;

#[cfg(test)]
use chrono::Utc;
use chrono::{Duration, Local, TimeZone};

use super::alarms::{AlarmKind, kind_of};
use super::{
    CalendarParts, Component, IcsEvent, SeriesClock, TzObservance, cal_address, escape, fmt_utc,
    fmt_utc_date, line_tzid, occurrence_component, own_meeting_link, param, param_value, parse_dt,
    parse_duration, parse_ics, property_is, raw_parts, resolve_dt, split_prop, split_value,
    without_params,
};
use crate::mime::rand_token;
use crate::models::now_ms;

/// The properties a meeting link comes in. An event keeps only the best of
/// them, so the server's copy keeps them all until the link changes.
pub(crate) const MEETING_LINKS: &[&str] = &[
    "CONFERENCE",
    "X-GOOGLE-CONFERENCE",
    "X-MICROSOFT-SKYPETEAMSMEETINGURL",
    "X-MICROSOFT-ONLINEMEETINGEXTERNALLINK",
    "X-MICROSOFT-ONLINEMEETINGCONFLINK",
];

const DAY_MS: i64 = 86_400_000;
const WALL_TIME: &str = "%Y%m%dT%H%M%S";

/// An event as this app has it, to write into the server's copy.
pub(crate) struct EventEdit<'a> {
    pub uid: &'a str,
    pub sequence: i64,
    /// When the change was made.
    pub stamp_ms: i64,
    pub starts_at: i64,
    pub ends_at: Option<i64>,
    pub all_day: bool,
    pub summary: Option<&'a str>,
    pub location: Option<&'a str>,
    pub description: Option<&'a str>,
    /// The event's web page.
    pub url: Option<&'a str>,
    /// Its meeting link.
    pub join_url: Option<&'a str>,
    pub status: Option<&'a str>,
    pub rrule: Option<&'a str>,
    pub organizer: Option<&'a str>,
    /// The copy of an invitation: this app sends its answers by mail, so the
    /// server must not send its own (RFC 6638 §7.1).
    pub client_schedules: bool,
    pub attendees: Vec<EditAttendee<'a>>,
    /// The copy is from a calendar on Google, whose DESCRIPTION may hold
    /// HTML whatever its PRODID says (see [`super::parse_ics_on`]).
    pub google: bool,
}

/// One of the event's attendees.
pub(crate) struct EditAttendee<'a> {
    pub email: &'a str,
    pub name: Option<&'a str>,
    pub partstat: Option<&'a str>,
}

type Zones = HashMap<String, Vec<TzObservance>>;

/// `raw`, the server's copy of an event, with `edit` written into the event
/// itself (its VEVENT without a RECURRENCE-ID). The occurrences of a series
/// changed on their own follow it (see [`follow_series`]). None when the
/// copy doesn't hold that event in a form this app reads.
pub(crate) fn edited(raw: &str, edit: &EventEdit<'_>) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let index = series_index(&parts, edit.uid)?;
    // How the event reads before the edit, to tell what it changed.
    let before = read_alone(&parts, index, edit.google)?;
    let onto = (before.all_day && !edit.all_day)
        .then(|| timed_series_zone(&parts.components[index]))
        .flatten()
        .filter(|id| super::timezones::ensure(&mut parts, id, edit.starts_at).is_ok());
    // The time zone's definition goes before the events.
    let index = series_index(&parts, edit.uid)?;
    let zones = parts.zones();
    let before_component = parts.components[index].clone();
    parts.components[index].lines = edited_lines(
        &parts.components[index].lines,
        &before,
        edit,
        &zones,
        onto.as_deref(),
    );
    follow_series(
        &mut parts,
        index,
        &before_component,
        &before,
        edit,
        &zones,
        onto.as_deref(),
    );
    if edit.client_schedules {
        // Occurrences answered apart from the series too.
        for component in parts
            .components
            .iter_mut()
            .filter(|component| component.kind == "VEVENT")
        {
            schedule_by_client(component);
        }
    }
    as_stored(&mut parts);
    Some(parts.render())
}

/// The time zone a series that was all day goes on as it gets a time of
/// day: this device's, as for a series given its rule here (see
/// [`super::editor::apply_edited`]), so that its occurrences keep their
/// time of day when clocks change, which in UTC they wouldn't. None for an
/// event that doesn't repeat, which goes in UTC, and on a device without a
/// known time zone.
fn timed_series_zone(series: &Component) -> Option<String> {
    if !repeats(series) {
        return None;
    }
    super::timezones::local_zone().ok().map(|(id, _)| id)
}

/// Whether `raw` has the VEVENT of the event `uid` itself, apart from its
/// occurrences, in a form [`edited`] reads: what an edit of the whole event
/// is written into.
pub(crate) fn has_series(raw: &str, uid: &str) -> bool {
    let parts = CalendarParts::parse(raw);
    series_index(&parts, uid).is_some_and(|index| read_alone(&parts, index, false).is_some())
}

/// Whether changing the series' value type can retain its exceptions without
/// discarding their explicit clock times or durations. Check before
/// saving: a failed lossless edit must not fall back to a generated resource.
pub(crate) fn mode_change_preserves_exceptions(raw: &str, uid: &str, all_day: bool) -> bool {
    let parts = CalendarParts::parse(raw);
    let Some(master) = series_index(&parts, uid) else {
        return false;
    };
    let Some(before) = read_alone(&parts, master, false) else {
        return false;
    };
    if before.all_day == all_day {
        return true;
    }
    let zones = parts.zones();
    let clock = SeriesClock::of(&parts.components[master], &zones);
    let length = before.ends_at_ms.map(|end| end - before.starts_at_ms);
    for line in parts.components[master]
        .own_lines()
        .filter(|line| property_is(line, &["EXDATE", "RDATE"]))
    {
        let Some((_, values)) = split_value(line) else {
            return false;
        };
        let tzid = line_tzid(line);
        for value in values.split(',') {
            let Some((at, date)) = resolve_dt(value, tzid.as_deref(), &zones) else {
                return false;
            };
            if date != before.all_day
                || (all_day
                    && clock.wall(at).map(|wall| wall.time())
                        != clock.wall(before.starts_at_ms).map(|wall| wall.time()))
            {
                return false;
            }
        }
    }
    for (index, component) in parts.components.iter().enumerate() {
        let Some(own) = read_alone(&parts, index, false)
            .filter(|event| event.uid == uid && event.recurrence_id_ms.is_some())
        else {
            continue;
        };
        if own.all_day != before.all_day
            || component.own_lines().any(|line| {
                property_is(line, &["RECURRENCE-ID"])
                    && (line_param(line, "RANGE").is_some()
                        || split_value(line)
                            .is_some_and(|(_, value)| value.contains('T') == before.all_day))
            })
        {
            return false;
        }
        if all_day {
            let original = own.recurrence_id_ms.unwrap();
            if clock.wall(own.starts_at_ms).map(|wall| wall.time())
                != clock.wall(original).map(|wall| wall.time())
                || own.ends_at_ms.is_some_and(|end| {
                    let own_length = end - own.starts_at_ms;
                    own_length <= 0 || Some(own_length) != length
                })
            {
                return false;
            }
        }
    }
    true
}

/// The copy of the event `uid` to keep when an edit of it made here over
/// the server's copy `was` meets a newer one, `now`, that the server changed
/// meanwhile only in its guests' answers, as when it took one in (RFC 6638
/// §3.2.10 has a server that keeps a Schedule-Tag merge them itself):
/// `mine`, the copy here, with each guest's line as `now` has it, and `now`
/// itself when `mine` is `was`. The edit then goes up over it. None when the
/// server changed anything else of its events, which the edit would undo:
/// their times, title, place, guests or version, or the occurrences the
/// series leaves out.
pub(crate) fn answered_meanwhile(mine: &str, was: &str, now: &str, uid: &str) -> Option<String> {
    let events = |raw: &str| {
        let mut events: Vec<IcsEvent> = parse_ics(raw)
            .into_iter()
            .filter(|event| event.uid == uid)
            .collect();
        events.sort_by_key(|event| event.recurrence_id_ms);
        events
    };
    let people = |event: &IcsEvent| {
        let mut people: Vec<String> = event
            .attendees
            .iter()
            .map(|attendee| attendee.email.to_ascii_lowercase())
            .collect();
        people.sort();
        people
    };
    let left_out = |raw: &str| {
        let mut dates = super::repetition(raw).1;
        dates.sort_unstable();
        dates
    };
    let (before, after) = (events(was), events(now));
    let answered_only = !before.is_empty()
        && before.len() == after.len()
        && before.iter().zip(&after).all(|(was, now)| {
            was.recurrence_id_ms == now.recurrence_id_ms
                && was.sequence == now.sequence
                && was.summary == now.summary
                && was.description == now.description
                && was.location == now.location
                && was.join_url == now.join_url
                && was.url == now.url
                && was.starts_at_ms == now.starts_at_ms
                && was.ends_at_ms == now.ends_at_ms
                && was.all_day == now.all_day
                && was.rrule == now.rrule
                && was.status == now.status
                && same_name(was.organizer.as_deref(), now.organizer.as_deref())
                && people(was) == people(now)
        })
        && left_out(was) == left_out(now);
    if !answered_only {
        return None;
    }
    if mine == was {
        return Some(now.to_string());
    }
    // Over a copy that holds the edit already, only the guests' lines come
    // from `now`, so nothing else of it may have changed: not even what this
    // app doesn't read, such as alarms another app changed.
    let besides_answers = |raw: &str| {
        let parts = CalendarParts::parse(raw);
        let zones = parts.zones();
        let mut events: Vec<(Option<i64>, Vec<String>)> = parts
            .components
            .iter()
            .filter_map(|component| {
                let key = CalendarParts::event_key(component, &zones)?;
                (key.uid == uid).then(|| {
                    let lines = component
                        .lines
                        .iter()
                        .filter(|line| {
                            !property_is(line, &["ATTENDEE", "DTSTAMP", "LAST-MODIFIED"])
                        })
                        .cloned()
                        .collect();
                    (key.recurrence_id_ms, lines)
                })
            })
            .collect();
        events.sort_by_key(|(occurrence, _)| *occurrence);
        events
    };
    if besides_answers(was) != besides_answers(now) {
        return None;
    }
    // The edit may have moved the series, and the occurrences named by
    // their start in it with it (see `follow_series`).
    let start = |raw: &str| {
        parse_ics(raw)
            .into_iter()
            .find(|event| event.uid == uid && event.recurrence_id_ms.is_none())
            .map(|series| (series.starts_at_ms, series.all_day))
    };
    let moved = match (start(was), start(mine)) {
        (Some((from, _)), Some((to, all_day))) => {
            Some(moved_with_series(was, uid, from, to, all_day))
        }
        _ => None,
    };
    let theirs = CalendarParts::parse(now);
    let their_zones = theirs.zones();
    let mut parts = CalendarParts::parse(mine);
    let zones = parts.zones();
    for component in &mut parts.components {
        let Some(key) = CalendarParts::event_key(component, &zones).filter(|key| key.uid == uid)
        else {
            continue;
        };
        let Some(their) = theirs.components.iter().find(|their| {
            CalendarParts::event_key(their, &their_zones).is_some_and(|their| {
                their.uid == uid
                    && their
                        .recurrence_id_ms
                        .map(|ms| moved.as_ref().map_or(ms, |moved| moved(ms)))
                        == key.recurrence_id_ms
            })
        }) else {
            continue;
        };
        let answers: Vec<&str> = their
            .own_lines()
            .filter(|line| property_is(line, &["ATTENDEE"]))
            .collect();
        let mut depth = 0usize;
        for line in &mut component.lines {
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("BEGIN:") {
                depth += 1;
                continue;
            }
            if upper.starts_with("END:") {
                depth = depth.saturating_sub(1);
                continue;
            }
            if depth != 1 || !property_is(line, &["ATTENDEE"]) {
                continue;
            }
            let address =
                split_value(line).map_or_else(String::new, |(_, value)| cal_address(value));
            if let Some(answer) = answers.iter().find(|answer| {
                split_value(answer)
                    .is_some_and(|(_, value)| cal_address(value).eq_ignore_ascii_case(&address))
            }) {
                *line = (*answer).to_string();
            }
        }
    }
    Some(parts.render())
}

/// What one occurrence of a repeating event changes on its own: only what
/// was changed in it. The rest stays as the occurrence has it, so that it
/// follows the series as that changes meanwhile, here or elsewhere.
pub(crate) struct OccurrenceEdit<'a> {
    /// Its title, or None to keep the one it has.
    pub summary: Option<&'a str>,
    /// Its place: None keeps the one it has, and an empty one removes it.
    pub location: Option<&'a str>,
    /// Its description, as its place.
    pub description: Option<&'a str>,
    /// Its meeting link, as its place.
    pub join_url: Option<&'a str>,
    /// Its start, or None to keep the one it has.
    pub starts_at: Option<i64>,
    /// How long it lasts in ms, or None to keep its length.
    pub length: Option<i64>,
    /// When the change was made.
    pub stamp_ms: i64,
}

/// [`occurrence_edited_on`] for a calendar not on Google.
#[cfg(test)]
pub(crate) fn occurrence_edited(
    raw: &str,
    uid: &str,
    original: i64,
    edit: &OccurrenceEdit<'_>,
) -> Option<String> {
    occurrence_edited_on(raw, uid, original, edit, false)
}

/// `raw`, the server's copy of the repeating event `uid`, with the occurrence
/// `original` names (its start in the series) changed as `edit` says, in a
/// VEVENT of its own (RFC 5545 §3.8.4.4): the one it has, or one made from
/// the series'. Only what changed is rewritten there, and the series and its
/// other occurrences stay as they were. `raw` itself when the occurrence
/// already reads so, as after the change went up. None when the copy has no
/// such occurrence, as when the series moved since.
/// `google`: the copy is from a calendar on Google, which says how its
/// description reads (see [`super::parse_ics_on`]).
pub(crate) fn occurrence_edited_on(
    raw: &str,
    uid: &str,
    original: i64,
    edit: &OccurrenceEdit<'_>,
    google: bool,
) -> Option<String> {
    fn text<'a>(change: Option<&'a str>, now: Option<&'a str>) -> Option<&'a str> {
        match change {
            Some(value) => Some(value).filter(|value| !value.is_empty()),
            None => now,
        }
    }
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let index = occurrence_at(&mut parts, &zones, raw, uid, original, edit.stamp_ms)?;
    let before = read_alone(&parts, index, google)?;
    let join_url = text(edit.join_url, before.join_url.as_deref());
    // A web page that was the meeting link stays it, as an event made here
    // keeps its meeting link there.
    let url = if before.url.is_some() && before.url == before.join_url {
        join_url
    } else {
        before.url.as_deref()
    };
    let starts_at = edit.starts_at.unwrap_or(before.starts_at_ms);
    let ends_at = match edit.length {
        Some(length) => Some(starts_at + length),
        None => before
            .ends_at_ms
            .map(|end| starts_at + end - before.starts_at_ms),
    };
    let mut change = EventEdit {
        uid,
        sequence: before.sequence,
        stamp_ms: edit.stamp_ms,
        starts_at,
        ends_at,
        all_day: before.all_day,
        summary: text(edit.summary, before.summary.as_deref()),
        location: text(edit.location, before.location.as_deref()),
        description: text(edit.description, before.description.as_deref()),
        url,
        join_url,
        status: before.status.as_deref(),
        rrule: None,
        organizer: before.organizer.as_deref(),
        client_schedules: false,
        attendees: kept_attendees(&before),
        google,
    };
    if !Changes::between(&before, &change).any() && before.ends_at_ms == ends_at {
        return Some(raw.to_string());
    }
    if Changes::between(&before, &change).reschedules() || before.ends_at_ms != ends_at {
        change.sequence += 1;
    }
    parts.components[index].lines = edited_lines(
        &parts.components[index].lines,
        &before,
        &change,
        &zones,
        None,
    );
    as_stored(&mut parts);
    Some(parts.render())
}

/// The occurrence `original` names (its start in the series) of the
/// repeating event `uid` in `raw`, as it reads: as its VEVENT of its own
/// has it, or else as the series does. None when the copy has no such
/// occurrence.
pub(crate) fn occurrence_read(raw: &str, uid: &str, original: i64) -> Option<IcsEvent> {
    occurrence_read_on(raw, uid, original, false)
}

/// [`occurrence_read`] for a copy from a calendar on Google (`google`) or
/// another, which says how its description reads.
pub(crate) fn occurrence_read_on(
    raw: &str,
    uid: &str,
    original: i64,
    google: bool,
) -> Option<IcsEvent> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let index = occurrence_at(&mut parts, &zones, raw, uid, original, 0)?;
    read_alone(&parts, index, google)
}

/// The meeting link the event `uid` in `raw`, or with `original` that
/// occurrence of it, has in a line of its own, whatever its texts say.
pub(crate) fn link_beside_text(
    raw: &str,
    uid: &str,
    original: Option<i64>,
    google: bool,
) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let index = match original {
        Some(original) => {
            let zones = parts.zones();
            occurrence_at(&mut parts, &zones, raw, uid, original, 0)?
        }
        None => series_index(&parts, uid)?,
    };
    parts.components[index]
        .lines
        .retain(|line| !property_is(line, &["LOCATION", "DESCRIPTION"]));
    read_alone(&parts, index, google)?.join_url
}

/// The index of the VEVENT of its own of the occurrence `original` names of
/// the repeating event `uid` in `parts`, the calendar `raw`: the one it has,
/// or else one made from the series' at `stamp_ms`, put after it. None when
/// the series has no such occurrence.
fn occurrence_at(
    parts: &mut CalendarParts,
    zones: &Zones,
    raw: &str,
    uid: &str,
    original: i64,
    stamp_ms: i64,
) -> Option<usize> {
    if let Some(index) = occurrence_index(parts, zones, uid, original) {
        return Some(index);
    }
    let master = series_index(parts, uid)?;
    let series = read_alone(parts, master, false)?;
    if !repeats_at(raw, &series, original) {
        return None;
    }
    let own = occurrence_component(&parts.components[master], &series, original, stamp_ms);
    parts.components.insert(master + 1, own);
    Some(master + 1)
}

/// Whether the occurrence `original` names of the repeating event `uid` in
/// `raw` was cancelled by a VEVENT of its own, as an organizer cancels one
/// (RFC 5546 §3.2.5) in a copy that doesn't leave it out, or without one
/// along with the whole series.
pub(crate) fn occurrence_cancelled(raw: &str, uid: &str, original: i64) -> bool {
    let parts = CalendarParts::parse(raw);
    occurrence_index(&parts, &parts.zones(), uid, original)
        .or_else(|| series_index(&parts, uid))
        .is_some_and(|index| parts.components[index].own_lines().any(cancels))
}

fn cancels(line: &str) -> bool {
    raw_parts(line).is_some_and(|(name, _, value)| {
        name.eq_ignore_ascii_case("STATUS") && value.trim().eq_ignore_ascii_case("CANCELLED")
    })
}

/// Whether the repeating event `uid` in `raw` has the occurrence `original`
/// names, and it wasn't cancelled.
pub(crate) fn occurrence_stands(raw: &str, uid: &str, original: i64) -> bool {
    occurrence_read(raw, uid, original).is_some() && !occurrence_cancelled(raw, uid, original)
}

/// Whether the repeating event `uid` in `raw` leaves out the occurrence
/// `original` names (EXDATE) and has no VEVENT of its own for it, as
/// [`without_occurrence`] leaves one that was deleted here.
pub(crate) fn leaves_out(raw: &str, uid: &str, original: i64) -> bool {
    let parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    occurrence_index(&parts, &zones, uid, original).is_none()
        && series_index(&parts, uid).is_some_and(|index| {
            parts.components[index]
                .left_out_dates(&zones)
                .iter()
                .any(|date| (date - original).abs() < 60_000)
        })
}

/// `raw`, a copy of the repeating event `uid` that no longer has the
/// occurrence `original` names, with a VEVENT for it all the same, made from
/// the series' at `stamp_ms`. `whole_day`: whether it was one as the series
/// had it then. None when the series is the other now, as its length and the
/// day it was on in the series' time zone aren't known. When that wasn't
/// noted, only a start that no whole day has tells the two apart.
pub(crate) fn with_lost_occurrence(
    raw: &str,
    uid: &str,
    original: i64,
    whole_day: Option<bool>,
    stamp_ms: i64,
) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    // The one that cancels it.
    if let Some(index) = occurrence_index(&parts, &zones, uid, original) {
        parts.components.remove(index);
    }
    let master = series_index(&parts, uid)?;
    let series = read_alone(&parts, master, false).filter(|now| match whole_day {
        Some(whole_day) => now.all_day == whole_day,
        // Whole days start at midnight UTC here.
        None => !now.all_day || original.rem_euclid(86_400_000) == 0,
    })?;
    let mut own = occurrence_component(&parts.components[master], &series, original, stamp_ms);
    own.lines.retain(|line| !cancels(line));
    parts.components.insert(master + 1, own);
    Some(parts.render())
}

/// The occurrence `original` names of the repeating event `uid` in `raw`,
/// which has a VEVENT of its own there, as an event that doesn't repeat.
pub(crate) fn occurrence_alone(raw: &str, uid: &str, original: i64) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let index = occurrence_index(&parts, &zones, uid, original)?;
    let mut own = parts.components.swap_remove(index);
    own.lines
        .retain(|line| !property_is(line, &["RECURRENCE-ID"]));
    parts
        .components
        .retain(|component| component.kind != "VEVENT");
    parts.components.push(own);
    as_stored(&mut parts);
    Some(parts.render())
}

/// `raw`, the server's copy of the repeating event `uid`, without the
/// occurrence `original` names (its start in the series): the series leaves
/// it out (EXDATE, RFC 5545 §3.8.5.1), written as the series writes its
/// start, and the VEVENT the occurrence had of its own goes. The series'
/// SEQUENCE goes up, as it does for any change to the dates it repeats on
/// (§3.8.7.4). `raw` itself when the series has no such occurrence, as when
/// it leaves it out already. None when the copy has no such series.
pub(crate) fn without_occurrence(
    raw: &str,
    uid: &str,
    original: i64,
    stamp_ms: i64,
) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let master = series_index(&parts, uid)?;
    let series = read_alone(&parts, master, false)?;
    let own = occurrence_index(&parts, &zones, uid, original);
    if own.is_none() && !repeats_at(raw, &series, original) {
        return Some(raw.to_string());
    }
    let left_out = parts.components[master]
        .left_out_dates(&zones)
        .iter()
        .any(|date| (date - original).abs() < 60_000);
    let mut lines = parts.components[master].lines.clone();
    if !left_out {
        let start = parts.components[master]
            .own_lines()
            .find(|line| property_is(line, &["DTSTART"]))?
            .to_string();
        let (name, _, _) = raw_parts(&start)?;
        let exdate = format!("EXDATE{}", &start[name.len()..]);
        let at = new_property_index(&lines);
        lines.insert(
            at,
            time_line(&exdate, original, series.all_day, &zones, None),
        );
    }
    let change = EventEdit {
        sequence: series.sequence + 1,
        stamp_ms,
        ..unchanged(&series)
    };
    parts.components[master].lines = edited_lines(&lines, &series, &change, &zones, None);
    if let Some(index) = own {
        parts.components.remove(index);
    }
    as_stored(&mut parts);
    Some(parts.render())
}

/// Where an instant naming an occurrence of the repeating event `uid` goes
/// when its start moves from `from` to `to`: as far on the clock it repeats
/// on, as its RECURRENCE-IDs go (see [`follow_series`]). Each stays where it
/// is when the copy has no such series.
pub(crate) fn moved_with_series(
    raw: &str,
    uid: &str,
    from: i64,
    to: i64,
    all_day: bool,
) -> impl Fn(i64) -> i64 {
    let parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let shift = series_index(&parts, uid).and_then(|index| {
        let changed_mode =
            read_alone(&parts, index, false).is_some_and(|before| all_day != before.all_day);
        if changed_mode {
            let onto = (!all_day)
                .then(|| timed_series_zone(&parts.components[index]))
                .flatten();
            Shift::converting(&parts.components[index], from, to, &zones, onto.as_deref())
        } else {
            Shift::between(&parts.components[index], from, to, &zones)
        }
    });
    move |ms| shift.as_ref().map_or(ms, |shift| shift.apply(ms))
}

/// `raw` with the occurrences of the series `uid` changed or left out on
/// their own named as much earlier as `off` has it for each name. One still
/// at the time of its name goes along. None when the copy has no such series.
pub(crate) fn renamed_occurrences(
    raw: &str,
    uid: &str,
    off: impl Fn(i64) -> i64,
) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let master = series_index(&parts, uid)?;
    let zones = parts.zones();
    for index in 0..parts.components.len() {
        let own = read_alone(&parts, index, false).filter(|own| index != master && own.uid == uid);
        let own = own.and_then(|own| Some((own.recurrence_id_ms?, own)));
        if own.is_none() && index != master {
            continue;
        }
        let mut depth = 0usize;
        for line in &mut parts.components[index].lines {
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("BEGIN:") {
                depth += 1;
            } else if upper.starts_with("END:") {
                depth = depth.saturating_sub(1);
            } else if depth != 1 {
                continue;
            }
            // A date names the day, whatever the time.
            if !split_value(line).is_some_and(|(_, value)| value.contains('T')) {
                continue;
            }
            let Some((original, own)) = &own else {
                if property_is(line, &["EXDATE"]) {
                    *line = converted_dates(line, &|ms| ms - off(ms), false, &zones, None);
                }
                continue;
            };
            let by = off(*original);
            let at_its_name = !own.all_day && (own.starts_at_ms - original).abs() < 60_000;
            let time = if property_is(line, &["RECURRENCE-ID"]) {
                Some(*original)
            } else if at_its_name && property_is(line, &["DTSTART"]) {
                Some(own.starts_at_ms)
            } else if at_its_name && property_is(line, &["DTEND"]) {
                own.ends_at_ms
            } else {
                None
            };
            if let Some(time) = time.filter(|_| by != 0) {
                *line = time_line(line, time - by, false, &zones, None);
            }
        }
    }
    Some(parts.render())
}

/// Whether the series `series`, of the calendar `raw`, has an occurrence
/// that starts at `original` as the series has it: one its rule makes, and
/// that it doesn't leave out.
fn repeats_at(raw: &str, series: &IcsEvent, original: i64) -> bool {
    has_start(raw, series, original) == Some(true)
}

/// [`repeats_at`], but None when `series` has no rule, or one that this app
/// doesn't read.
fn has_start(raw: &str, series: &IcsEvent, original: i64) -> Option<bool> {
    let rule = series.rrule.as_deref()?;
    let length = series
        .ends_at_ms
        .map_or(0, |end| end - series.starts_at_ms)
        .max(60_000);
    let occurrences = crate::caldav::rrule::expand(
        rule,
        series.starts_at_ms,
        length,
        series.all_day,
        Some(raw),
        original - 60_000,
        original + length + 60_000,
    )?;
    let mut starts = occurrences.iter().map(|occurrence| occurrence.original);
    Some(starts.any(|start| (start - original).abs() < 60_000))
}

/// [`repeats_at`], and also where that can't be told here, as the rule of
/// `series` isn't read or it only lists its dates (RDATE).
pub(super) fn may_repeat_at(raw: &str, series: &IcsEvent, original: i64) -> bool {
    has_start(raw, series, original).unwrap_or_else(|| {
        let parts = CalendarParts::parse(raw);
        series_index(&parts, &series.uid).is_some_and(|index| repeats(&parts.components[index]))
    })
}

/// The occurrences of the series `parts.components[master]` changed on their
/// own follow the change `edit` makes to it, `before` being how the series
/// read: each takes a change where it was as the series had it, and keeps
/// what it changed itself, such as its own title or its own time.
///
/// When the series' start moves, everything that names one of its
/// occurrences by its start moves as far on the clock of the series' time
/// zone: the occurrences' RECURRENCE-IDs, the dates the series leaves out
/// (EXDATE) or adds (RDATE) and its end (UNTIL). Otherwise an occurrence
/// the series left out would come back, and one changed on its own would
/// name none.
fn follow_series(
    parts: &mut CalendarParts,
    master: usize,
    before_component: &Component,
    before: &IcsEvent,
    edit: &EventEdit<'_>,
    zones: &Zones,
    onto: Option<&str>,
) {
    if !repeats(&parts.components[master]) {
        return;
    }
    let mode_changed = edit.all_day != before.all_day;
    // DATE values are civil dates, not midnight in the old time zone.
    // Retain a moved exception's day; its inherited clock follows the master.
    let conversion = mode_changed
        .then(|| {
            Shift::converting(
                before_component,
                before.starts_at_ms,
                edit.starts_at,
                zones,
                onto,
            )
        })
        .flatten();
    let converted = |ms| conversion.as_ref().map_or(ms, |shift| shift.apply(ms));
    let shift = (edit.all_day == before.all_day && edit.starts_at != before.starts_at_ms)
        .then(|| {
            Shift::between(
                &parts.components[master],
                before.starts_at_ms,
                edit.starts_at,
                zones,
            )
        })
        .flatten();
    if mode_changed || shift.is_some() {
        let lines = &mut parts.components[master].lines;
        let mut depth = 0usize;
        for line in lines.iter_mut() {
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("BEGIN:") {
                depth += 1;
            } else if upper.starts_with("END:") {
                depth = depth.saturating_sub(1);
            } else if depth == 1 && property_is(line, &["EXDATE", "RDATE"]) {
                if mode_changed {
                    *line = converted_dates(line, &converted, edit.all_day, zones, onto);
                } else if let Some(shift) = &shift {
                    *line = shifted_dates(line, shift, zones);
                }
            } else if depth == 1
                && property_is(line, &["RRULE"])
                && let Some(shift) = &shift
            {
                *line = shifted_until(line, shift);
            }
        }
    }
    let length = |event: &IcsEvent| event.ends_at_ms.map(|end| end - event.starts_at_ms);
    let (was_length, new_length) = (length(before), edit.ends_at.map(|end| end - edit.starts_at));
    for index in 0..parts.components.len() {
        if index == master {
            continue;
        }
        let Some(own) = read_alone(parts, index, edit.google) else {
            continue;
        };
        let Some(original) = own.recurrence_id_ms.filter(|_| own.uid == edit.uid) else {
            continue;
        };
        let renamed = if mode_changed {
            converted(original)
        } else {
            shift
                .as_ref()
                .map_or(original, |shift| shift.apply(original))
        };
        // One moved on its own keeps its time; the others stay on the
        // series' time.
        let moved_alone = (own.starts_at_ms - original).abs() >= 60_000;
        let starts_at = if moved_alone {
            if mode_changed {
                converted(own.starts_at_ms)
            } else {
                own.starts_at_ms
            }
        } else {
            renamed
        };
        let own_length = length(&own);
        let ends_at = match (own_length, new_length) {
            (Some(own_length), Some(new_length))
                if own_length == was_length.unwrap_or(own_length) =>
            {
                Some(starts_at + new_length)
            }
            (Some(own_length), _) => Some(starts_at + own_length),
            (None, _) => None,
        };
        let follows_people = same_people(&own, before);
        let mut change = EventEdit {
            uid: edit.uid,
            sequence: own.sequence,
            stamp_ms: edit.stamp_ms,
            starts_at,
            ends_at,
            all_day: if mode_changed {
                edit.all_day
            } else {
                own.all_day
            },
            summary: own.summary.as_deref(),
            location: own.location.as_deref(),
            description: own.description.as_deref(),
            url: own.url.as_deref(),
            join_url: own.join_url.as_deref(),
            status: own.status.as_deref(),
            rrule: None,
            organizer: own.organizer.as_deref(),
            client_schedules: edit.client_schedules,
            attendees: kept_attendees(&own),
            google: edit.google,
        };
        if follows(
            own.summary.as_deref(),
            before.summary.as_deref(),
            edit.summary,
        ) {
            change.summary = edit.summary;
        }
        if follows(
            own.location.as_deref(),
            before.location.as_deref(),
            edit.location,
        ) {
            change.location = edit.location;
        }
        if follows(
            own.description.as_deref(),
            before.description.as_deref(),
            edit.description,
        ) {
            change.description = edit.description;
        }
        if follows(own.url.as_deref(), before.url.as_deref(), edit.url) {
            change.url = edit.url;
        }
        if follows(
            own.join_url.as_deref(),
            before.join_url.as_deref(),
            edit.join_url,
        ) {
            change.join_url = edit.join_url;
        }
        if same_name(own.status.as_deref(), before.status.as_deref())
            && !same_name(edit.status, before.status.as_deref())
        {
            change.status = edit.status;
        }
        if same_name(own.organizer.as_deref(), before.organizer.as_deref())
            && !same_name(edit.organizer, before.organizer.as_deref())
        {
            change.organizer = edit.organizer;
        }
        if follows_people {
            // Who comes changes with the series, while each keeps the
            // answers given to this occurrence.
            change.attendees = edit
                .attendees
                .iter()
                .map(|attendee| EditAttendee {
                    partstat: None,
                    ..*attendee
                })
                .collect();
        }
        let fields = Changes::between(&own, &change);
        let reschedules = fields.reschedules()
            || change.ends_at != own.ends_at_ms
            || (follows_people && !same_attendees(&own, &change.attendees));
        let changed = fields.any() || reschedules;
        if reschedules {
            change.sequence = own.sequence.max(edit.sequence - 1) + 1;
        }
        let component = &mut parts.components[index];
        if changed {
            component.lines = edited_lines(&component.lines, &own, &change, zones, onto);
        }
        if mode_changed || renamed != original {
            for line in component.lines.iter_mut() {
                if property_is(line, &["RECURRENCE-ID"]) {
                    *line = time_line(line, renamed, change.all_day, zones, onto);
                    break;
                }
            }
        }
    }
}

/// EXDATE/RDATE lists follow the same clock/date conversion as RECURRENCE-ID.
fn converted_dates(
    line: &str,
    convert: &impl Fn(i64) -> i64,
    all_day: bool,
    zones: &Zones,
    onto: Option<&str>,
) -> String {
    let Some((head, values)) = split_value(line) else {
        return line.to_owned();
    };
    let tzid = line_tzid(line);
    let mut converted = Vec::new();
    let mut new_head = head.to_owned();
    for value in values.split(',') {
        let Some((ms, _)) = resolve_dt(value, tzid.as_deref(), zones) else {
            return line.to_owned();
        };
        let line = time_line(
            &format!("{head}:{value}"),
            convert(ms),
            all_day,
            zones,
            onto,
        );
        let Some((head, value)) = split_value(&line) else {
            return line.to_owned();
        };
        new_head = head.to_owned();
        converted.push(value.to_owned());
    }
    format!("{new_head}:{}", converted.join(","))
}

/// How far a series' start moved, on the clock it repeats on.
struct Shift {
    clock: SeriesClock,
    by: Duration,
    /// A mode conversion maps civil dates onto the new master's time of
    /// day, on the clock it then has.
    time: Option<(chrono::NaiveTime, SeriesClock)>,
}

impl Shift {
    /// The move of the start of `series` from `from` to `to`.
    fn between(series: &Component, from: i64, to: i64, zones: &Zones) -> Option<Self> {
        let clock = SeriesClock::of(series, zones);
        let by = clock.wall(to)? - clock.wall(from)?;
        Some(Self {
            clock,
            by,
            time: None,
        })
    }

    /// The move of the start of `series` from `from` to `to` as it changes
    /// between all day and timed, onto the time zone `onto` names or UTC.
    fn converting(
        series: &Component,
        from: i64,
        to: i64,
        zones: &Zones,
        onto: Option<&str>,
    ) -> Option<Self> {
        let clock = SeriesClock::of(series, zones);
        // time_line writes a new DATE or converts a DATE start to that zone.
        let target_clock = onto.map_or_else(SeriesClock::utc, |id| SeriesClock::named(id, zones));
        let target = target_clock.wall(to)?;
        let by = target.date() - clock.wall(from)?.date();
        Some(Self {
            clock,
            by,
            time: Some((target.time(), target_clock)),
        })
    }

    /// `ms` moved as far.
    fn apply(&self, ms: i64) -> i64 {
        self.clock
            .wall(ms)
            .and_then(|wall| match &self.time {
                Some((time, clock)) => clock.instant((wall.date() + self.by).and_time(*time)),
                None => self.clock.instant(wall + self.by),
            })
            .unwrap_or(ms)
    }
}

/// An EXDATE or RDATE line with each of its dates moved by `shift`, each
/// written as it was. A period of an RDATE stays as it was.
fn shifted_dates(line: &str, shift: &Shift, zones: &Zones) -> String {
    let Some((head, value)) = split_value(line) else {
        return line.to_string();
    };
    let tzid = line_tzid(line);
    let moved: Vec<String> = value
        .split(',')
        .map(|date| {
            moved_value(date, tzid.as_deref(), shift, zones).unwrap_or_else(|| date.to_string())
        })
        .collect();
    format!("{head}:{}", moved.join(","))
}

/// An RRULE with its UNTIL moved by `shift`, written as it was.
fn shifted_until(line: &str, shift: &Shift) -> String {
    let Some((head, value)) = split_value(line) else {
        return line.to_string();
    };
    let parts: Vec<String> = value
        .split(';')
        .map(|part| match part.split_once('=') {
            Some((key, until)) if key.eq_ignore_ascii_case("UNTIL") => {
                match moved_value(until, None, shift, &Zones::new()) {
                    Some(moved) => format!("{key}={moved}"),
                    None => part.to_string(),
                }
            }
            _ => part.to_string(),
        })
        .collect();
    format!("{head}:{}", parts.join(";"))
}

/// A date or date-time value, in the zone `tzid` names when it has no form
/// of its own, moved by `shift` and written in its form: a date, UTC, a time
/// in that zone, or a floating time. None for a value this app doesn't read.
fn moved_value(value: &str, tzid: Option<&str>, shift: &Shift, zones: &Zones) -> Option<String> {
    let value = value.trim();
    let (ms, _) = resolve_dt(value, tzid, zones)?;
    let moved = shift.apply(ms);
    if !value.contains('T') {
        return Some(fmt_utc_date(moved));
    }
    if value.ends_with('Z') {
        return Some(fmt_utc(moved));
    }
    match tzid.and_then(|tzid| zones.get(tzid)) {
        Some(observances) => zone_time(observances, moved),
        None if tzid.is_some() => tzid
            .and_then(|id| super::windows_zones::clock(id).ok())
            .and_then(|zone| super::iana_wall(&zone, moved))
            .map(|wall| wall.format(WALL_TIME).to_string()),
        None => Local
            .timestamp_millis_opt(moved)
            .single()
            .map(|at| at.naive_local().format(WALL_TIME).to_string()),
    }
}

/// Whether an occurrence's `own` text follows the series' change from `was`
/// to `now`: it read as the series did, and the series' changed.
fn follows(own: Option<&str>, was: Option<&str>, now: Option<&str>) -> bool {
    !differs(own, was) && differs(now, was)
}

/// Where a new property of a component goes: before the components it
/// holds, such as its alarms, or else before its END.
fn new_property_index(lines: &[String]) -> usize {
    let mut depth = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            if depth == 1 {
                return index;
            }
            depth += 1;
        } else if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return index;
            }
        }
    }
    lines.len()
}

/// The index of the event `uid` itself, its VEVENT without a RECURRENCE-ID.
fn series_index(parts: &CalendarParts, uid: &str) -> Option<usize> {
    parts.components.iter().position(|component| {
        component.kind == "VEVENT"
            && !component
                .own_lines()
                .any(|line| property_is(line, &["RECURRENCE-ID"]))
            && component.own_lines().any(|line| {
                raw_parts(line).is_some_and(|(name, _, value)| {
                    name.eq_ignore_ascii_case("UID") && value.trim() == uid
                })
            })
    })
}

/// The index of the VEVENT of its own that the occurrence `original` names
/// of the event `uid` has, if it has one.
fn occurrence_index(
    parts: &CalendarParts,
    zones: &Zones,
    uid: &str,
    original: i64,
) -> Option<usize> {
    parts.components.iter().position(|component| {
        CalendarParts::event_key(component, zones).is_some_and(|key| {
            key.uid == uid
                && key
                    .recurrence_id_ms
                    .is_some_and(|id| (id - original).abs() < 60_000)
        })
    })
}

/// The event `parts.components[index]` describes, read with the time zones
/// the calendar defines, in a copy from a calendar on Google (`google`) or
/// another (see [`super::parse_ics_on`]).
pub(super) fn read_alone(parts: &CalendarParts, index: usize, google: bool) -> Option<IcsEvent> {
    let component = parts.components.get(index)?;
    if component.kind != "VEVENT" {
        return None;
    }
    // The PRODID says how its description reads (see
    // `super::description_text`).
    let alone = CalendarParts {
        properties: parts
            .properties
            .iter()
            .filter(|line| property_is(line, &["PRODID"]))
            .cloned()
            .collect(),
        components: parts
            .components
            .iter()
            .filter(|component| component.kind == "VTIMEZONE")
            .chain([component])
            .cloned()
            .collect(),
    };
    super::parse_ics_on(&alone.render(), google)
        .into_iter()
        .next()
}

/// An edit of `event` that changes nothing, which [`edited_lines`] leaves
/// as it was but for when it was written.
fn unchanged(event: &IcsEvent) -> EventEdit<'_> {
    EventEdit {
        uid: &event.uid,
        sequence: event.sequence,
        stamp_ms: event.dtstamp_ms.unwrap_or_default(),
        starts_at: event.starts_at_ms,
        ends_at: event.ends_at_ms,
        all_day: event.all_day,
        summary: event.summary.as_deref(),
        location: event.location.as_deref(),
        description: event.description.as_deref(),
        url: event.url.as_deref(),
        join_url: event.join_url.as_deref(),
        status: event.status.as_deref(),
        rrule: event.rrule.as_deref(),
        organizer: event.organizer.as_deref(),
        client_schedules: false,
        attendees: kept_attendees(event),
        google: false,
    }
}

/// The attendees of `event`, each with the answer its line gives.
fn kept_attendees(event: &IcsEvent) -> Vec<EditAttendee<'_>> {
    event
        .attendees
        .iter()
        .map(|attendee| EditAttendee {
            email: &attendee.email,
            name: attendee.name.as_deref(),
            partstat: None,
        })
        .collect()
}

/// Whether two events invite the same addresses.
fn same_people(event: &IcsEvent, other: &IcsEvent) -> bool {
    event.attendees.len() == other.attendees.len()
        && event.attendees.iter().all(|attendee| {
            other
                .attendees
                .iter()
                .any(|them| them.email.eq_ignore_ascii_case(&attendee.email))
        })
}

/// Whether `event` invites the addresses `attendees` lists, and no other.
fn same_attendees(event: &IcsEvent, attendees: &[EditAttendee<'_>]) -> bool {
    event.attendees.len() == attendees.len()
        && attendees.iter().all(|attendee| {
            event
                .attendees
                .iter()
                .any(|them| them.email.eq_ignore_ascii_case(attendee.email))
        })
}

/// A calendar as a server keeps it: no scheduling message (RFC 4791 §4.1),
/// with its VERSION and PRODID.
fn as_stored(parts: &mut CalendarParts) {
    parts
        .properties
        .retain(|line| !property_is(line, &["METHOD"]));
    if !parts
        .properties
        .iter()
        .any(|line| property_is(line, &["VERSION"]))
    {
        parts.properties.insert(0, "VERSION:2.0".into());
    }
    if !parts
        .properties
        .iter()
        .any(|line| property_is(line, &["PRODID"]))
    {
        parts
            .properties
            .insert(0, "PRODID:-//FlectarMail//FlectarMail Calendar//EN".into());
    }
}

/// `raw`, the server's copy of an event, reminding `minutes` before each
/// occurrence of `uid` starts: the reminders chosen for it, in order. In
/// each of its VEVENTs the alarms that remind by the start, at it or before
/// (see [`Alarm::lead_minutes`]), give way to one for each of `minutes`.
/// Those still chosen stay as they were, with their UID and when they were
/// dismissed (RFC 9074 §4, §6.1). A new one has the same UID in each, as
/// an occurrence's copy of an alarm of the series keeps its UID, and so its
/// id in JSCalendar, where the occurrence then changes nothing of the
/// series' alerts. The other alarms stay too, such as one that sends mail
/// or goes off at a set time, except one that does nothing (ACTION:NONE,
/// Apple's "None") once the event has a reminder. None when the copy holds
/// no VEVENT of `uid` or already reminds so.
///
/// [`Alarm::lead_minutes`]: super::alarms::Alarm::lead_minutes
pub(crate) fn with_reminders(raw: &str, uid: &str, minutes: &[i64]) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let new: Vec<(i64, String)> = minutes
        .iter()
        .map(|&lead| (lead, new_alarm_uid()))
        .collect();
    let mut found = false;
    let mut changed = false;
    for component in parts.components.iter_mut().filter(|component| {
        component.kind == "VEVENT"
            && component.own_lines().any(|line| {
                raw_parts(line).is_some_and(|(name, _, value)| {
                    name.eq_ignore_ascii_case("UID") && value.trim() == uid
                })
            })
    }) {
        found = true;
        changed |= remind_by(component, &new);
    }
    (found && changed).then(|| parts.render())
}

/// The first PUT adds alarms only to the outgoing copy. If another edit
/// overtook it, carry those exact alarms (including their UIDs) forward.
pub(crate) fn with_first_alarms(local: &str, uploaded: &str, uid: &str) -> String {
    let mut parts = CalendarParts::parse(local);
    let zones = parts.zones();
    let sent = CalendarParts::parse(uploaded);
    let sent_zones = sent.zones();
    for event in sent.components {
        let Some(key) = CalendarParts::event_key(&event, &sent_zones).filter(|k| k.uid == uid)
        else {
            continue;
        };
        let index = match key.recurrence_id_ms {
            Some(id) => occurrence_index(&parts, &zones, uid, id),
            None => series_index(&parts, uid),
        };
        let Some(index) = index else { continue };
        let lines = &mut parts.components[index].lines;
        if lines
            .iter()
            .any(|line| line.eq_ignore_ascii_case("BEGIN:VALARM"))
        {
            continue;
        }
        for piece in split_alarms(event.lines) {
            if let Piece::Alarm(block) = piece {
                lines.splice(lines.len() - 1..lines.len() - 1, block);
            }
        }
    }
    parts.render()
}

/// One VEVENT's alarms made to remind as many minutes before it starts as
/// `reminders` give, each with the UID it gives for a new alarm (see
/// [`with_reminders`]). Whether that changed them.
fn remind_by(component: &mut Component, reminders: &[(i64, String)]) -> bool {
    let lines = std::mem::take(&mut component.lines);
    let mut out = Vec::with_capacity(lines.len() + 6 * reminders.len());
    let mut kept: Vec<i64> = Vec::new();
    let mut changed = false;
    let mut depth = 0usize;
    // The VALARM being read, its lines from its BEGIN on.
    let mut alarm: Option<Vec<String>> = None;
    for line in lines {
        let upper = line.trim().to_ascii_uppercase();
        let begins = upper.starts_with("BEGIN:");
        let ends = upper.starts_with("END:");
        if let Some(block) = alarm.as_mut() {
            block.push(line);
            if begins {
                depth += 1;
            } else if ends {
                depth -= 1;
            }
            if depth == 1 {
                let block = alarm.take().unwrap_or_default();
                let keep = match kind_of(&block) {
                    AlarmKind::Reminds(found) => match found.lead_minutes() {
                        Some(lead) if reminders.iter().any(|(minutes, _)| *minutes == lead) => {
                            kept.push(lead);
                            true
                        }
                        Some(_) => false,
                        None => true,
                    },
                    AlarmKind::Nothing => reminders.is_empty(),
                    AlarmKind::Other => true,
                };
                if keep {
                    out.extend(block);
                } else {
                    changed = true;
                }
            }
            continue;
        }
        if begins {
            depth += 1;
            if depth == 2 && upper == "BEGIN:VALARM" {
                alarm = Some(vec![line]);
                continue;
            }
        } else if ends {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                for (lead, uid) in reminders.iter().filter(|(lead, _)| !kept.contains(lead)) {
                    out.extend(reminder_lines(*lead, uid));
                    changed = true;
                }
            }
        }
        out.push(line);
    }
    component.lines = out;
    changed
}

/// A new alarm that shows a reminder `minutes` before the start, with the
/// UID `uid` (RFC 9074 §4).
fn reminder_lines(minutes: i64, uid: &str) -> [String; 6] {
    [
        "BEGIN:VALARM".into(),
        format!("UID:{uid}"),
        "ACTION:DISPLAY".into(),
        "DESCRIPTION:Reminder".into(),
        format!("TRIGGER:{}", lead_trigger(minutes)),
        "END:VALARM".into(),
    ]
}

/// A trigger `minutes` before the start, in the largest unit that holds it
/// whole, as calendars write them: -PT15M, -PT1H, -P1D, -P1W.
fn lead_trigger(minutes: i64) -> String {
    const HOUR: i64 = 60;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;
    match minutes {
        0 => "PT0S".into(),
        m if m % WEEK == 0 => format!("-P{}W", m / WEEK),
        m if m % DAY == 0 => format!("-P{}D", m / DAY),
        m if m % HOUR == 0 => format!("-PT{}H", m / HOUR),
        m => format!("-PT{m}M"),
    }
}

/// A reminder dismissed or snoozed here, as the server's copy of its event
/// tells the user's other devices (see [`acknowledged`]).
pub(crate) struct Acknowledgement {
    /// The occurrence, by its RECURRENCE-ID; None for an event that doesn't
    /// repeat.
    pub occurrence: Option<i64>,
    /// When the user dismissed or snoozed it.
    pub at: i64,
    /// When a snooze brings it back.
    pub until: Option<i64>,
}

/// `raw`, the server's copy of event `uid`, telling the user's other devices
/// that a reminder of one of its occurrences was dismissed or snoozed here,
/// as RFC 9074 writes it and Thunderbird reads it:
/// - The alarms of the occurrence's own VEVENT, or of the series when it
///   has none, are dismissed then (ACKNOWLEDGED, §6), each no earlier than
///   it was. On the series that covers every occurrence whose alarm went
///   off by then. No occurrence gets a VEVENT of its own for it, which some
///   servers take for a change to the meeting.
/// - The snoozes from before are over, and go (§7).
/// - A snooze brings the reminder back by an alarm of its own at that time,
///   tied to the alarm that went off (§7): in the event when it doesn't
///   repeat, or in the occurrence's own VEVENT.
/// - On a series such an alarm would go off for every occurrence in some
///   calendars, so a snooze of an occurrence without a VEVENT of its own
///   goes on the series as Thunderbird writes it
///   (X-MOZ-SNOOZE-TIME-<microseconds>), with Thunderbird's mark, and the
///   series' alarms stay as they are: a server that drops what it doesn't
///   know would otherwise keep the dismissal without the snooze.
/// - Thunderbird's mark goes on the series' VEVENT, where it reads it
///   (X-MOZ-LASTACK), and its own snooze of the occurrence goes, which
///   would bring the reminder back twice.
///
/// Nothing else changes. None when the copy holds no VEVENT of `uid`,
/// already says so, or says a reminder of it was dismissed or snoozed
/// later, as on another device: that covers this one, and stands.
pub(crate) fn acknowledged(raw: &str, uid: &str, ack: &Acknowledgement) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let (mut series, mut own) = (None, None);
    for (index, component) in parts.components.iter().enumerate() {
        let Some(key) = CalendarParts::event_key(component, &zones) else {
            continue;
        };
        if key.uid != uid {
            continue;
        }
        match (key.recurrence_id_ms, ack.occurrence) {
            (None, _) => {
                series.get_or_insert(index);
            }
            (Some(at), Some(original)) if (at - original).abs() < 60_000 => {
                own.get_or_insert(index);
            }
            _ => {}
        }
    }
    let target = own.or(series)?;
    let newest = newest_acknowledgement(&parts.components[target])
        .max(series.and_then(|series| last_ack(&parts.components[series])));
    if newest.is_some_and(|newest| newest > ack.at) {
        return None;
    }
    let mut changed = false;
    let mut series_snooze = None;
    match ack.until {
        Some(until) if own.is_none() && repeats(&parts.components[target]) => {
            series_snooze = Some(until);
        }
        until => {
            let snooze = until.map(|until| Snooze {
                until,
                span: span_of(&parts.components[target], &zones),
            });
            changed |= acknowledge_alarms(&mut parts.components[target], ack.at, snooze);
        }
    }
    if let Some(series) = series {
        changed |= mark_for_thunderbird(&mut parts.components[series], ack, series_snooze);
    }
    changed.then(|| parts.render())
}

/// When a reminder of a VEVENT was dismissed or snoozed last, as its alarms
/// that remind say.
fn newest_acknowledgement(component: &Component) -> Option<i64> {
    split_alarms(component.lines.clone())
        .iter()
        .filter_map(|piece| match piece {
            Piece::Alarm(block) => match kind_of(block) {
                AlarmKind::Reminds(alarm) => alarm.acknowledged,
                _ => None,
            },
            Piece::Line(_) => None,
        })
        .max()
}

/// When Thunderbird says a reminder of a series' VEVENT was dismissed or
/// snoozed last (X-MOZ-LASTACK).
fn last_ack(component: &Component) -> Option<i64> {
    component.own_lines().find_map(|line| {
        let (name, _, value) = split_prop(line)?;
        if name != "X-MOZ-LASTACK" {
            return None;
        }
        parse_dt(value).map(|(at, _)| at)
    })
}

/// A snooze until `until` of a reminder of an occurrence from the start to
/// the end of `span`, when its VEVENT says.
struct Snooze {
    until: i64,
    span: Option<(i64, i64)>,
}

/// Whether a VEVENT is a series: it repeats by a rule or by dates.
fn repeats(component: &Component) -> bool {
    component
        .own_lines()
        .any(|line| property_is(line, &["RRULE", "RDATE"]))
}

/// When a VEVENT starts and ends.
fn span_of(
    component: &Component,
    zones: &HashMap<String, Vec<TzObservance>>,
) -> Option<(i64, i64)> {
    let (mut start, mut end, mut duration) = (None, None, None);
    for line in component.own_lines() {
        let Some((name, params, value)) = split_prop(line) else {
            continue;
        };
        match name.as_str() {
            "DTSTART" => start = resolve_dt(value, param(&params, "TZID"), zones),
            "DTEND" => {
                end = resolve_dt(value, param(&params, "TZID"), zones).map(|(at, _)| at);
            }
            "DURATION" => duration = parse_duration(value),
            _ => {}
        }
    }
    let (start, all_day) = start?;
    let end = end
        .or_else(|| duration.map(|duration| start.saturating_add(duration)))
        .unwrap_or(if all_day { start + DAY_MS } else { start });
    Some((start, end))
}

/// One VEVENT's alarms dismissed at `at` and its snoozes gone, and `snooze`
/// added when given, unless it's there already (see [`acknowledged`]).
/// Whether that changed them.
fn acknowledge_alarms(component: &mut Component, at: i64, snooze: Option<Snooze>) -> bool {
    let mut pieces = Vec::new();
    let mut snoozes = Vec::new();
    for piece in split_alarms(std::mem::take(&mut component.lines)) {
        match piece {
            Piece::Alarm(block) if matches!(kind_of(&block), AlarmKind::Reminds(alarm) if alarm.snooze) =>
            {
                snoozes.push(block);
            }
            piece => pieces.push(piece),
        }
    }
    let mut changed = false;
    // The alarms that remind, by their place among the pieces, with when
    // each first goes off.
    let mut reminding: Vec<(usize, i64)> = Vec::new();
    for (index, piece) in pieces.iter_mut().enumerate() {
        let Piece::Alarm(block) = piece else {
            continue;
        };
        if let AlarmKind::Reminds(alarm) = kind_of(block) {
            changed |= dismiss_alarm(block, at);
            let first = snooze
                .as_ref()
                .and_then(|snooze| snooze.span)
                .map_or(i64::MIN, |(start, end)| alarm.first(start, end));
            reminding.push((index, first));
        }
    }

    if let Some(snooze) = snooze {
        // The alarm that went off last by then, or the first that reminds.
        let fired = reminding
            .iter()
            .filter(|(_, first)| *first <= at)
            .max_by_key(|(_, first)| *first)
            .or(reminding.first())
            .map(|(index, _)| *index);
        if let Some(index) = fired
            && let Piece::Alarm(original) = &mut pieces[index]
        {
            let uid = alarm_uid(original);
            let lines = snooze_lines(original, &uid, snooze.until);
            let without_uid = |block: &[String]| -> Vec<String> {
                block
                    .iter()
                    .filter(|line| !property_is(line, &["UID"]))
                    .cloned()
                    .collect()
            };
            let same = snoozes
                .iter()
                .position(|old| without_uid(old) == without_uid(&lines));
            let block = match same {
                Some(same) => snoozes.swap_remove(same),
                None => {
                    changed = true;
                    lines
                }
            };
            pieces.insert(index + 1, Piece::Alarm(block));
        }
    }
    changed |= !snoozes.is_empty();

    component.lines = pieces
        .into_iter()
        .flat_map(|piece| match piece {
            Piece::Line(line) => vec![line],
            Piece::Alarm(block) => block,
        })
        .collect();
    changed
}

/// A line of a VEVENT's, or one of its VALARMs, as its lines.
enum Piece {
    Line(String),
    Alarm(Vec<String>),
}

/// A VEVENT's `lines`, from its BEGIN to its END, with its VALARMs apart.
fn split_alarms(lines: Vec<String>) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut depth = 0usize;
    let mut in_alarm = false;
    for line in lines {
        let upper = line.trim().to_ascii_uppercase();
        let begins = upper.starts_with("BEGIN:");
        let ends = upper.starts_with("END:");
        if begins {
            depth += 1;
        }
        if in_alarm {
            if let Some(Piece::Alarm(block)) = pieces.last_mut() {
                block.push(line);
            }
            if ends {
                depth = depth.saturating_sub(1);
                in_alarm = depth > 1;
            }
            continue;
        }
        if begins && depth == 2 && upper == "BEGIN:VALARM" {
            in_alarm = true;
            pieces.push(Piece::Alarm(vec![line]));
            continue;
        }
        if ends {
            depth = depth.saturating_sub(1);
        }
        pieces.push(Piece::Line(line));
    }
    pieces
}

/// The index of each line of a component's `block`, from its BEGIN to its
/// END, that is one of its own properties, not one of a component inside
/// it, such as a VALARM's or a place's.
fn own_lines_of(block: &[String]) -> Vec<usize> {
    let mut depth = 0usize;
    let mut own = Vec::new();
    for (index, line) in block.iter().enumerate() {
        let upper = line.trim().to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            depth += 1;
        } else if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
        } else if depth == 1 {
            own.push(index);
        }
    }
    own
}

/// A VALARM `block` dismissed at `at`, unless it was later. Whether that
/// changed it.
fn dismiss_alarm(block: &mut Vec<String>, at: i64) -> bool {
    let line = format!("ACKNOWLEDGED:{}", fmt_utc(at));
    let found = own_lines_of(block)
        .into_iter()
        .find(|&index| property_is(&block[index], &["ACKNOWLEDGED"]));
    match found {
        Some(index) => {
            let earlier = split_prop(&block[index])
                .and_then(|(_, _, value)| parse_dt(value))
                .is_none_or(|(dismissed, _)| dismissed < at);
            if earlier {
                block[index] = line;
            }
            earlier
        }
        None => {
            let end = block.len().saturating_sub(1);
            block.insert(end, line);
            true
        }
    }
}

/// The UID of a VALARM `block`, given one first when it has none, as a
/// snooze must name the alarm it snoozes (RFC 9074 §7).
fn alarm_uid(block: &mut Vec<String>) -> String {
    let found = own_lines_of(block).into_iter().find_map(|index| {
        let (name, _, value) = raw_parts(&block[index])?;
        name.eq_ignore_ascii_case("UID")
            .then(|| value.trim().to_owned())
            .filter(|uid| !uid.is_empty())
    });
    found.unwrap_or_else(|| {
        let uid = new_alarm_uid();
        block.insert(1, format!("UID:{uid}"));
        uid
    })
}

/// A UID for a new alarm (RFC 9074 §4).
fn new_alarm_uid() -> String {
    format!("{}-{}@flectar-mail", now_ms(), rand_token())
}

/// An alarm that brings back at `until` the reminder of `original`, whose
/// UID is `uid` (RFC 9074 §7): it shows or sounds as that one does.
fn snooze_lines(original: &[String], uid: &str, until: i64) -> Vec<String> {
    let own = own_lines_of(original);
    let property = |names: &[&str]| {
        own.iter()
            .map(|&index| &original[index])
            .find(|line| property_is(line, names))
    };
    let action = property(&["ACTION"])
        .and_then(|line| raw_parts(line))
        .map(|(_, _, value)| value.trim().to_ascii_uppercase())
        .filter(|action| action == "AUDIO")
        .unwrap_or_else(|| "DISPLAY".into());
    let mut lines = vec![
        "BEGIN:VALARM".to_owned(),
        format!("UID:{}", new_alarm_uid()),
        format!("ACTION:{action}"),
    ];
    if action == "DISPLAY" {
        lines.push(
            property(&["DESCRIPTION"])
                .cloned()
                .unwrap_or_else(|| "DESCRIPTION:Reminder".into()),
        );
    }
    lines.extend([
        format!("TRIGGER;VALUE=DATE-TIME:{}", fmt_utc(until)),
        format!("RELATED-TO;RELTYPE=SNOOZE:{uid}"),
        "END:VALARM".to_owned(),
    ]);
    lines
}

/// The series' VEVENT with Thunderbird's mark of a reminder dismissed or
/// snoozed at the time of `ack`, no earlier than it was, and Thunderbird's
/// own snooze of that occurrence gone, or until `snooze` when given. Whether
/// that changed it.
fn mark_for_thunderbird(
    component: &mut Component,
    ack: &Acknowledgement,
    snooze: Option<i64>,
) -> bool {
    let snooze_of_occurrence = |name: &str| match name.strip_prefix("X-MOZ-SNOOZE-TIME") {
        Some("") => ack.occurrence.is_none(),
        Some(suffix) => suffix
            .strip_prefix('-')
            .and_then(|micros| micros.parse::<i64>().ok())
            .zip(ack.occurrence)
            .is_some_and(|(micros, original)| (micros / 1_000 - original).abs() < 60_000),
        None => false,
    };
    let lines = &mut component.lines;
    let mark = format!("X-MOZ-LASTACK:{}", fmt_utc(ack.at));
    let mut changed = false;
    let mut marked = false;
    let mut gone = Vec::new();
    for index in own_lines_of(lines) {
        let Some((name, _, value)) = split_prop(&lines[index]) else {
            continue;
        };
        if snooze_of_occurrence(&name) {
            gone.push(index);
        } else if name == "X-MOZ-LASTACK" && !marked {
            marked = true;
            let earlier = parse_dt(value).is_none_or(|(at, _)| at < ack.at);
            if earlier {
                lines[index] = mark.clone();
                changed = true;
            }
        }
    }
    let mut added = Vec::new();
    if !marked {
        added.push(mark);
    }
    if let Some(until) = snooze {
        let name = match ack.occurrence {
            Some(original) => format!("X-MOZ-SNOOZE-TIME-{}", original * 1_000),
            None => "X-MOZ-SNOOZE-TIME".to_owned(),
        };
        let line = format!("{name}:{}", fmt_utc(until));
        if gone.len() == 1 && lines[gone[0]] == line {
            gone.clear();
        } else {
            added.push(line);
        }
    }
    changed |= !gone.is_empty() || !added.is_empty();
    for index in gone.into_iter().rev() {
        lines.remove(index);
    }
    // Last among the VEVENT's own properties: before the first component it
    // holds, else before its END.
    let at = first_inner(lines).unwrap_or(lines.len().saturating_sub(1));
    lines.splice(at..at, added);
    changed
}

/// Where the first component a component's `block` holds begins.
fn first_inner(block: &[String]) -> Option<usize> {
    let mut depth = 0usize;
    for (index, line) in block.iter().enumerate() {
        let upper = line.trim().to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            depth += 1;
            if depth == 2 {
                return Some(index);
            }
        } else if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
        }
    }
    None
}

/// What the edit changed, by what the event's properties read as.
struct Changes {
    start: bool,
    /// Between a timed and an all-day event, whose times are dates.
    all_day: bool,
    summary: bool,
    location: bool,
    description: bool,
    url: bool,
    links: bool,
    status: bool,
    rrule: bool,
    organizer: bool,
}

impl Changes {
    fn between(before: &IcsEvent, edit: &EventEdit<'_>) -> Self {
        let all_day = edit.all_day != before.all_day;
        Self {
            start: all_day || edit.starts_at != before.starts_at_ms,
            all_day,
            summary: differs(edit.summary, before.summary.as_deref()),
            location: differs(edit.location, before.location.as_deref()),
            description: differs(edit.description, before.description.as_deref()),
            url: differs(edit.url, before.url.as_deref()),
            links: differs(edit.join_url, before.join_url.as_deref()),
            status: !same_name(edit.status, before.status.as_deref()),
            rrule: differs(edit.rrule, before.rrule.as_deref()),
            organizer: !same_name(edit.organizer, before.organizer.as_deref()),
        }
    }
}

impl Changes {
    fn any(&self) -> bool {
        self.description || self.reschedules()
    }

    fn reschedules(&self) -> bool {
        self.start
            || self.all_day
            || self.summary
            || self.location
            || self.url
            || self.links
            || self.status
            || self.rrule
            || self.organizer
    }
}

/// Whether two texts differ, an empty one being none.
fn differs(now: Option<&str>, was: Option<&str>) -> bool {
    now.filter(|value| !value.is_empty()) != was.filter(|value| !value.is_empty())
}

/// Whether two names, such as addresses or statuses, are the same but for
/// case.
fn same_name(now: Option<&str>, was: Option<&str>) -> bool {
    match (
        now.filter(|value| !value.is_empty()),
        was.filter(|value| !value.is_empty()),
    ) {
        (Some(now), Some(was)) => now.eq_ignore_ascii_case(was),
        (now, was) => now == was,
    }
}

/// The lines of the event's VEVENT, `before` as they read, with `edit`
/// written into them.
fn edited_lines(
    lines: &[String],
    before: &IcsEvent,
    edit: &EventEdit<'_>,
    zones: &Zones,
    onto: Option<&str>,
) -> Vec<String> {
    let changed = Changes::between(before, edit);
    let ends_at = edit
        .ends_at
        .unwrap_or_else(|| edit.starts_at + if edit.all_day { DAY_MS } else { 1_800_000 });
    let end_moved = changed.all_day
        || edit
            .ends_at
            .is_some_and(|end| Some(end) != before.ends_at_ms);
    let mut out = Vec::with_capacity(lines.len() + 4);
    // The properties met so far, by name: one that may come once is
    // rewritten in place of its first copy, and its others go.
    let mut met: Vec<String> = Vec::new();
    let mut listed: Vec<&str> = Vec::new();
    let mut start_line: Option<String> = None;
    // Where new properties go: before the components the event holds, such
    // as its alarms.
    let mut insert_at = None;
    let mut depth = 0usize;
    for line in lines {
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            if depth == 1 {
                insert_at.get_or_insert(out.len());
            }
            depth += 1;
            out.push(line.clone());
            continue;
        }
        if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                insert_at.get_or_insert(out.len());
            }
            out.push(line.clone());
            continue;
        }
        let Some((name, _, value)) = raw_parts(line).filter(|_| depth == 1) else {
            out.push(line.clone());
            continue;
        };
        let name = name.to_ascii_uppercase();
        let first = !met.contains(&name);
        if first {
            met.push(name.clone());
        }
        let mut put = |changed: bool, replacement: &dyn Fn() -> Option<String>| {
            if !changed {
                out.push(line.clone());
            } else if first && let Some(new) = replacement() {
                out.push(new);
            }
        };
        match name.as_str() {
            "DTSTAMP" | "LAST-MODIFIED" => {
                put(true, &|| Some(format!("{name}:{}", fmt_utc(edit.stamp_ms))));
            }
            "SEQUENCE" => put(true, &|| Some(format!("SEQUENCE:{}", edit.sequence))),
            "DTSTART" => {
                put(changed.start, &|| {
                    Some(time_line(line, edit.starts_at, edit.all_day, zones, onto))
                });
                if first {
                    start_line = out.last().cloned();
                }
            }
            "DTEND" => put(end_moved, &|| {
                Some(time_line(line, ends_at, edit.all_day, zones, onto))
            }),
            // The length of the event, kept that way: unlike an end, it
            // stays right when the event moves.
            "DURATION" => {
                let length = ends_at - edit.starts_at;
                let stretched = changed.all_day
                    || (edit.ends_at.is_some() && parse_duration(value) != Some(length));
                put(stretched, &|| {
                    Some(format!("DURATION:{}", duration_value(length, edit.all_day)))
                });
            }
            "SUMMARY" => put(changed.summary, &|| text_line("SUMMARY", edit.summary)),
            "LOCATION" => put(changed.location, &|| text_line("LOCATION", edit.location)),
            "DESCRIPTION" => put(changed.description, &|| {
                text_line("DESCRIPTION", edit.description)
            }),
            // Other forms of the old description and of the old place.
            "X-ALT-DESC" | "STYLED-DESCRIPTION" => put(changed.description, &|| None),
            "GEO" | "X-APPLE-STRUCTURED-LOCATION" => put(changed.location, &|| None),
            "URL" => put(changed.url, &|| value_line("URL", edit.url)),
            "STATUS" => put(changed.status, &|| value_line("STATUS", edit.status)),
            "RRULE" => put(changed.rrule, &|| value_line("RRULE", edit.rrule)),
            "EXDATE" | "RDATE" if changed.rrule && edit.rrule.is_none_or(str::is_empty) => {}
            "ORGANIZER" => put(changed.organizer, &|| organizer_line(edit.organizer)),
            "ATTENDEE" => {
                let address = cal_address(value);
                let now = edit
                    .attendees
                    .iter()
                    .find(|attendee| attendee.email.eq_ignore_ascii_case(&address));
                match now {
                    Some(attendee) => {
                        listed.push(attendee.email);
                        let answered = attendee.partstat.filter(|partstat| {
                            !line_param(line, "PARTSTAT")
                                .is_some_and(|was| was.eq_ignore_ascii_case(partstat))
                        });
                        out.push(match answered {
                            Some(partstat) => with_param(line, "PARTSTAT", partstat),
                            None => line.clone(),
                        });
                    }
                    // Taken off the event here.
                    None if before
                        .attendees
                        .iter()
                        .any(|attendee| attendee.email.eq_ignore_ascii_case(&address)) => {}
                    // One this app doesn't read, which it leaves alone.
                    None => out.push(line.clone()),
                }
            }
            name if MEETING_LINKS.contains(&name) => put(changed.links, &|| None),
            _ => out.push(line.clone()),
        }
    }

    let absent = |name: &str| !met.iter().any(|met| met == name);
    let mut added = Vec::new();
    if absent("DTSTAMP") {
        added.push(format!("DTSTAMP:{}", fmt_utc(edit.stamp_ms)));
    }
    if absent("SEQUENCE") && edit.sequence != 0 {
        added.push(format!("SEQUENCE:{}", edit.sequence));
    }
    // An end the server's copy didn't give, in the form of the start.
    if absent("DTEND")
        && absent("DURATION")
        && edit.ends_at.is_some()
        && end_moved
        && let Some(start) = start_line.as_deref()
        && let Some((name, _, _)) = raw_parts(start)
    {
        let end = format!("DTEND{}", &start[name.len()..]);
        added.push(time_line(&end, ends_at, edit.all_day, zones, onto));
    }
    let texts = [
        ("SUMMARY", changed.summary, edit.summary),
        ("LOCATION", changed.location, edit.location),
        ("DESCRIPTION", changed.description, edit.description),
    ];
    for (name, changed, value) in texts {
        if changed && absent(name) {
            added.extend(text_line(name, value));
        }
    }
    let values = [
        ("URL", changed.url, edit.url),
        ("STATUS", changed.status, edit.status),
        ("RRULE", changed.rrule, edit.rrule),
    ];
    for (name, changed, value) in values {
        if changed && absent(name) {
            added.extend(value_line(name, value));
        }
    }
    if changed.organizer && absent("ORGANIZER") {
        added.extend(organizer_line(edit.organizer));
    }
    // A meeting link changed here, as a video conference (RFC 7986 §5.11)
    // unless it is the web page or only written in the text.
    if changed.links
        && let Some(join_url) = own_meeting_link(edit.join_url, edit.location, edit.description)
        && edit.url != Some(join_url)
    {
        added.push(format!("CONFERENCE;VALUE=URI;FEATURE=VIDEO:{join_url}"));
    }
    for attendee in &edit.attendees {
        if !listed
            .iter()
            .any(|email| email.eq_ignore_ascii_case(attendee.email))
        {
            added.push(attendee_line(attendee));
        }
    }
    let at = insert_at.unwrap_or(out.len());
    out.splice(at..at, added);
    out
}

/// A text property, escaped (RFC 5545 §3.3.11); none for no text.
fn text_line(name: &str, value: Option<&str>) -> Option<String> {
    value
        .filter(|value| !value.is_empty())
        .map(|value| format!("{name}:{}", escape(value)))
}

/// A property whose value is written as it is, such as a URI; none for no
/// value.
fn value_line(name: &str, value: Option<&str>) -> Option<String> {
    value
        .filter(|value| !value.is_empty())
        .map(|value| format!("{name}:{value}"))
}

fn organizer_line(address: Option<&str>) -> Option<String> {
    address
        .filter(|address| !address.is_empty())
        .map(|address| format!("ORGANIZER:mailto:{address}"))
}

fn attendee_line(attendee: &EditAttendee<'_>) -> String {
    let mut line = String::from("ATTENDEE");
    if let Some(name) = attendee.name.filter(|name| !name.trim().is_empty()) {
        line.push_str(";CN=");
        line.push_str(&param_value(name));
    }
    line.push_str(";PARTSTAT=");
    line.push_str(attendee.partstat.unwrap_or("NEEDS-ACTION"));
    line.push_str(":mailto:");
    line.push_str(attendee.email);
    line
}

/// The value of the parameter `name` on `line`.
fn line_param(line: &str, name: &str) -> Option<String> {
    let (_, params, _) = split_prop(line)?;
    param(&params, name).map(str::to_string)
}

/// `line` with its parameter `name` set to `value`, the others as written.
fn with_param(line: &str, name: &str, value: &str) -> String {
    let kept = without_params(line, |segment| segment.eq_ignore_ascii_case(name));
    match split_value(&kept) {
        Some((head, rest)) => format!("{};{name}={value}:{rest}", head.trim_end_matches(';')),
        None => line.to_string(),
    }
}

/// Mark the organizer of `component` as one whose messages this app sends.
fn schedule_by_client(component: &mut Component) {
    let mut depth = 0usize;
    for line in &mut component.lines {
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            depth += 1;
        } else if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
        } else if depth == 1 && property_is(line, &["ORGANIZER"]) {
            *line = with_param(line, "SCHEDULE-AGENT", "CLIENT");
        }
    }
}

/// `line`, a DTSTART or DTEND, set to `ms`. An all-day event's is a date;
/// else it stays in the time it was in: UTC, a time zone the calendar
/// defines, a known IANA clock, or the local time of a floating one. A date
/// becomes a time in the time zone `onto` names, or else in UTC, as does
/// anything else.
fn time_line(line: &str, ms: i64, all_day: bool, zones: &Zones, onto: Option<&str>) -> String {
    let Some((name, _, value)) = raw_parts(line) else {
        return line.to_string();
    };
    let head = split_value(line).map_or(name, |(head, _)| head);
    let name = name.to_ascii_uppercase();
    let value = value.trim();
    let was_date = !value.contains('T');
    if all_day {
        return if was_date {
            format!("{head}:{}", fmt_utc_date(ms))
        } else {
            format!("{name};VALUE=DATE:{}", fmt_utc_date(ms))
        };
    }
    let utc = || format!("{name}:{}", fmt_utc(ms));
    if was_date {
        return onto
            .and_then(|id| {
                let wall = SeriesClock::named(id, zones).wall(ms)?;
                Some(format!("{name};TZID={id}:{}", wall.format(WALL_TIME)))
            })
            .unwrap_or_else(utc);
    }
    if value.ends_with('Z') {
        return format!("{head}:{}", fmt_utc(ms));
    }
    let wall = match line_tzid(line) {
        Some(tzid) => match zones.get(&tzid) {
            Some(zone) => zone_time(zone, ms),
            None => super::windows_zones::clock(&tzid)
                .ok()
                .and_then(|zone| super::iana_wall(&zone, ms))
                .map(|wall| wall.format(WALL_TIME).to_string()),
        },
        None => Local
            .timestamp_millis_opt(ms)
            .single()
            .map(|local| local.naive_local().format(WALL_TIME).to_string()),
    };
    wall.map_or_else(utc, |wall| format!("{head}:{wall}"))
}

/// The wall-clock time `ms` is in the zone `observances` describe: the one
/// that zone reads back as `ms`.
fn zone_time(observances: &[TzObservance], ms: i64) -> Option<String> {
    super::zone_wall(observances, ms).map(|local| local.format(WALL_TIME).to_string())
}

/// A length of time as a DURATION (RFC 5545 §3.3.6): whole days for an
/// all-day event, else hours, minutes and seconds, which unlike days don't
/// stretch when clocks change.
fn duration_value(ms: i64, all_day: bool) -> String {
    let ms = ms.max(0);
    if all_day {
        let days = ms / DAY_MS + i64::from(ms % DAY_MS != 0);
        return format!("P{days}D");
    }
    let seconds = ms / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut value = String::from("PT");
    if hours > 0 {
        value.push_str(&format!("{hours}H"));
    }
    if minutes > 0 {
        value.push_str(&format!("{minutes}M"));
    }
    if seconds > 0 || (hours == 0 && minutes == 0) {
        value.push_str(&format!("{seconds}S"));
    }
    value
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
