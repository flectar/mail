//! The server's copy of an event with the changes made here written into
//! it. Only what changed is rewritten, so what this app doesn't keep stays
//! as the server wrote it: the time zones, the names and roles of the
//! attendees, categories, the properties other calendars keep for
//! themselves, the alarms and the occurrences changed apart from the series.

use std::collections::HashMap;

use chrono::{Duration, Local, TimeZone, Utc};

use super::alarms::{AlarmKind, kind_of};
use super::{
    CalendarParts, Component, IcsEvent, TzObservance, cal_address, escape, fmt_utc, fmt_utc_date,
    line_tzid, offset_for, param, param_value, parse_dt, parse_duration, parse_ics, property_is,
    raw_parts, resolve_dt, split_prop, split_value, without_params,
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
}

/// One of the event's attendees.
pub(crate) struct EditAttendee<'a> {
    pub email: &'a str,
    pub name: Option<&'a str>,
    pub partstat: Option<&'a str>,
}

type Zones = HashMap<String, Vec<TzObservance>>;

/// `raw`, the server's copy of an event, with `edit` written into the event
/// itself (its VEVENT without a RECURRENCE-ID). None when the copy doesn't
/// hold that event in a form this app reads.
pub(crate) fn edited(raw: &str, edit: &EventEdit<'_>) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let index = parts.components.iter().position(|component| {
        component.kind == "VEVENT"
            && !component
                .own_lines()
                .any(|line| property_is(line, &["RECURRENCE-ID"]))
            && component.own_lines().any(|line| {
                raw_parts(line).is_some_and(|(name, _, value)| {
                    name.eq_ignore_ascii_case("UID") && value.trim() == edit.uid
                })
            })
    })?;
    // How the event reads before the edit, to tell what it changed.
    let alone = CalendarParts {
        properties: Vec::new(),
        components: parts
            .components
            .iter()
            .filter(|component| component.kind == "VTIMEZONE")
            .chain([&parts.components[index]])
            .cloned()
            .collect(),
    };
    let before = parse_ics(&alone.render()).into_iter().next()?;
    parts.components[index].lines =
        edited_lines(&parts.components[index].lines, &before, edit, &zones);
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
    // A calendar on a server is no scheduling message (RFC 4791 §4.1).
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
    Some(parts.render())
}

/// `raw`, the server's copy of an event, reminding `minutes` before each
/// occurrence of `uid` starts: the reminders chosen for it, in order. In
/// each of its VEVENTs the alarms that remind by the start, at it or before
/// (see [`Alarm::lead_minutes`]), give way to one for each of `minutes`.
/// Those still chosen stay as they were, with their UID and when they were
/// dismissed (RFC 9074 §4, §6.1). The other alarms stay too, such as one
/// that sends mail or goes off at a set time, except one that does nothing
/// (ACTION:NONE, Apple's "None") once the event has a reminder. None when
/// the copy holds no VEVENT of `uid` or already reminds so.
///
/// [`Alarm::lead_minutes`]: super::alarms::Alarm::lead_minutes
pub(crate) fn with_reminders(raw: &str, uid: &str, minutes: &[i64]) -> Option<String> {
    let mut parts = CalendarParts::parse(raw);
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
        changed |= remind_by(component, minutes);
    }
    (found && changed).then(|| parts.render())
}

/// One VEVENT's alarms made to remind `minutes` before it starts (see
/// [`with_reminders`]). Whether that changed them.
fn remind_by(component: &mut Component, minutes: &[i64]) -> bool {
    let lines = std::mem::take(&mut component.lines);
    let mut out = Vec::with_capacity(lines.len() + 6 * minutes.len());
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
                        Some(lead) if minutes.contains(&lead) => {
                            kept.push(lead);
                            true
                        }
                        Some(_) => false,
                        None => true,
                    },
                    AlarmKind::Nothing => minutes.is_empty(),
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
                for &lead in minutes.iter().filter(|lead| !kept.contains(lead)) {
                    out.extend(reminder_lines(lead));
                    changed = true;
                }
            }
        }
        out.push(line);
    }
    component.lines = out;
    changed
}

/// A new alarm that shows a reminder `minutes` before the start, with a UID
/// of its own (RFC 9074 §4).
fn reminder_lines(minutes: i64) -> [String; 6] {
    [
        "BEGIN:VALARM".into(),
        format!("UID:{}", new_alarm_uid()),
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
                    Some(time_line(line, edit.starts_at, edit.all_day, zones))
                });
                if first {
                    start_line = out.last().cloned();
                }
            }
            "DTEND" => put(end_moved, &|| {
                Some(time_line(line, ends_at, edit.all_day, zones))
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
        added.push(time_line(&end, ends_at, edit.all_day, zones));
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
    // unless it is the web page.
    if changed.links
        && let Some(join_url) = edit.join_url.filter(|url| !url.is_empty())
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
    if let Some(name) = attendee.name.filter(|name| !name.is_empty()) {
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
/// defines, or the local time of a floating one. Anything else becomes UTC.
fn time_line(line: &str, ms: i64, all_day: bool, zones: &Zones) -> String {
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
        return utc();
    }
    if value.ends_with('Z') {
        return format!("{head}:{}", fmt_utc(ms));
    }
    let wall = match line_tzid(line) {
        Some(tzid) => zones.get(&tzid).and_then(|zone| zone_time(zone, ms)),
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
    let utc = Utc.timestamp_millis_opt(ms).single()?.naive_utc();
    observances.iter().find_map(|observance| {
        let offset = observance.offset_to;
        let local = utc + Duration::seconds(offset.into());
        (offset_for(observances, local) == Some(offset))
            .then(|| local.format(WALL_TIME).to_string())
    })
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
