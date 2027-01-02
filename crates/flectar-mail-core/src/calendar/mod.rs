//! Minimal iCalendar (RFC 5545) parsing and generation - enough for meeting
//! invites carried in text/calendar MIME parts: VEVENT with UID/SUMMARY/
//! DTSTART/DTEND/LOCATION/ORGANIZER/STATUS/DESCRIPTION/ATTENDEE plus the
//! calendar-level METHOD, and building REQUEST (new invite) / REPLY (RSVP)
//! calendars for outbound mail.

use crate::models::{Address, EventAttendee};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

pub mod alarms;
pub(crate) mod collection;
pub(crate) mod edit;
pub mod editor;
pub mod event_zones;
pub(crate) mod file;
pub(crate) mod lone_occurrence;
pub(crate) mod stored_times;
mod timezones;
pub use timezones::{WrittenZone, written_zone};
pub(crate) use timezones::{local_zone, vtimezone};
pub(crate) mod windows_zones;

#[cfg(test)]
pub(crate) use timezones::test_zone;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IcsAttendee {
    pub email: String,
    pub name: Option<String>,
    /// NEEDS-ACTION | ACCEPTED | TENTATIVE | DECLINED
    pub partstat: Option<String>,
    /// The organizer asked this attendee to reply (RSVP=TRUE). RFC 5545
    /// makes FALSE the default.
    pub rsvp: bool,
    /// REQ-PARTICIPANT, OPT-PARTICIPANT, NON-PARTICIPANT or CHAIR.
    pub role: Option<String>,
    /// INDIVIDUAL, GROUP, RESOURCE, ROOM or UNKNOWN.
    pub cutype: Option<String>,
}

impl From<&IcsAttendee> for EventAttendee {
    /// The guest as the calendar keeps them. A role and type that are RFC
    /// 5545's defaults, REQ-PARTICIPANT and INDIVIDUAL, are left out.
    fn from(attendee: &IcsAttendee) -> Self {
        Self {
            email: attendee.email.clone(),
            name: attendee.name.clone(),
            partstat: attendee.partstat.clone(),
            answered_at: None,
            role: attendee
                .role
                .clone()
                .filter(|role| !role.eq_ignore_ascii_case("REQ-PARTICIPANT")),
            cutype: attendee
                .cutype
                .clone()
                .filter(|cutype| !cutype.eq_ignore_ascii_case("INDIVIDUAL")),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IcsEvent {
    pub uid: String,
    pub method: Option<String>,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
    /// The organizer's display name (CN).
    pub organizer_name: Option<String>,
    /// When this version of the event was written (DTSTAMP). It orders two
    /// versions with the same SEQUENCE (RFC 5546 §2.1.5).
    pub dtstamp_ms: Option<i64>,
    pub description: Option<String>,
    pub attendees: Vec<IcsAttendee>,
    /// The link that joins the event's video call: from its CONFERENCE
    /// property (RFC 7986 §5.11) or a meeting service's own property, else
    /// the first link to a meeting found in its URL, location or
    /// description.
    pub join_url: Option<String>,
    /// The event's web page (URL, RFC 5545 §3.8.4.6), when it is one.
    pub url: Option<String>,
    pub sequence: i64,
    /// Raw RRULE value (e.g. "FREQ=WEEKLY;BYDAY=MO"); None = one-off event.
    pub rrule: Option<String>,
    /// TZID parameter of DTSTART, informational.
    pub tzid: Option<String>,
    /// For recurrence overrides: the original occurrence start this VEVENT
    /// replaces (RECURRENCE-ID).
    pub recurrence_id_ms: Option<i64>,
    /// That RECURRENCE-ID as it is written.
    pub recurrence_id: Option<String>,
    pub starts_at_ms: i64,
    pub ends_at_ms: Option<i64>,
    pub all_day: bool,
    pub status: Option<String>,
    /// It takes no time of whoever has it (TRANSP, RFC 5545 section 3.8.2.7).
    pub transparent: bool,
    /// The one reminder Microsoft Graph gives an event, in minutes before
    /// it starts; `None` when it has none. iCalendar text keeps its
    /// reminders in VALARMs instead (see [`alarms`]).
    pub reminder_minutes: Option<i64>,
}

impl IcsEvent {
    /// Whether this is the VEVENT of the occurrence that `original` names
    /// (its RECURRENCE-ID), as one of a repeating event changed on its own
    /// has. It describes that occurrence wholly (RFC 5545 section 3.8.4.4).
    pub fn is_occurrence(&self, original: i64) -> bool {
        self.recurrence_id_ms
            .is_some_and(|id| (id - original).abs() < 60_000)
    }
}

/// Unfold RFC 5545 folded lines (continuations start with space or tab).
fn unfold(text: &str) -> Vec<Cow<'_, str>> {
    let mut out: Vec<Cow<'_, str>> = Vec::new();
    for raw in text.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let cont = &line[1..];
            if let Some(previous) = out.last_mut() {
                previous.to_mut().push_str(cont);
            }
        } else {
            out.push(Cow::Borrowed(line));
        }
    }
    out
}

/// "KEY;PARAM=X;PARAM="Y":VALUE" -> (KEY, [(PARAM, X)…], VALUE). The name/
/// param section ends at the first ':' outside double quotes.
type ParsedProperty<'a> = (String, Vec<(String, Cow<'a, str>)>, &'a str);

fn split_prop(line: &str) -> Option<ParsedProperty<'_>> {
    let mut in_quotes = false;
    let mut colon = None;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (lhs, value) = (&line[..colon], &line[colon + 1..]);
    // Split the name/param section on ';' outside double quotes.
    let mut parts: Vec<Cow<'_, str>> = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (byte, ch) in lhs.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(parameter_segment(&lhs[start..byte]));
                start = byte + 1;
            }
            _ => {}
        }
    }
    parts.push(parameter_segment(&lhs[start..]));
    let mut parts = parts.into_iter();
    let key = parts.next()?.to_ascii_uppercase();
    let params = parts
        .filter_map(|part| match part {
            Cow::Borrowed(part) => {
                let (key, value) = part.split_once('=')?;
                Some((
                    key.to_ascii_uppercase(),
                    Cow::Borrowed(value.trim_matches('"')),
                ))
            }
            Cow::Owned(part) => {
                let (key, value) = part.split_once('=')?;
                Some((
                    key.to_ascii_uppercase(),
                    Cow::Owned(value.trim_matches('"').to_owned()),
                ))
            }
        })
        .collect();
    Some((key, params, value))
}

fn parameter_segment(segment: &str) -> Cow<'_, str> {
    if segment.contains('"') {
        Cow::Owned(segment.replace('"', ""))
    } else {
        Cow::Borrowed(segment)
    }
}

fn param<'a>(params: &'a [(String, Cow<'_, str>)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_ref())
}

/// Parse "20260711", "20260711T130000", "20260711T130000Z" to (ms, all_day).
/// A bare naive datetime is treated as machine-local; callers with a TZID and a
/// VTIMEZONE table use [`resolve_dt`] instead so the invite's own zone wins.
pub(crate) fn parse_dt(value: &str) -> Option<(i64, bool)> {
    let v = value.trim();
    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y%m%d") {
        let dt = d.and_hms_opt(0, 0, 0)?;
        // RFC 5545 DATE values are civil dates, not instants. The database
        // stores them at UTC midnight as a timezone-neutral sentinel so an
        // all-day event cannot move to the previous day in positive UTC
        // offsets (or change dates when the user travels).
        let ms = Utc.from_utc_datetime(&dt).timestamp_millis();
        return Some((ms, true));
    }
    if let Some(stripped) = v.strip_suffix('Z') {
        let dt = NaiveDateTime::parse_from_str(stripped, "%Y%m%dT%H%M%S").ok()?;
        return Some((Utc.from_utc_datetime(&dt).timestamp_millis(), false));
    }
    let dt = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()?;
    Some((
        chrono::Local
            .from_local_datetime(&dt)
            .earliest()?
            .timestamp_millis(),
        false,
    ))
}

/// One STANDARD/DAYLIGHT observance from a VTIMEZONE: its initial transition,
/// explicit RDATE transitions and optional yearly transition rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TzObservance {
    offset_from: Option<i32>,
    /// Offset from UTC in seconds (TZOFFSETTO). Wall clock = UTC + this.
    offset_to: i32,
    /// Transition month (BYMONTH), 1-12. None when it has no yearly rule.
    month: Option<u32>,
    /// Nth weekday of the month (BYDAY): 1..=5, or -1 for "last".
    nth: i32,
    weekday: Option<Weekday>,
    /// Seconds past midnight the switch happens (from the observance DTSTART).
    time_sec: u32,
    start: Option<NaiveDateTime>,
    rdates: Vec<NaiveDateTime>,
    until: Option<NaiveDateTime>,
    monthdays: Vec<i32>,
}

/// Parse "+0700" / "-0430" (±HHMM) to an offset in seconds.
fn parse_offset(v: &str) -> Option<i32> {
    let v = v.trim();
    let (sign, rest) = match v.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, v.strip_prefix('+').unwrap_or(v)),
    };
    if !matches!(rest.len(), 4 | 6) || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i32 = rest[0..2].parse().ok()?;
    let m: i32 = rest[2..4].parse().ok()?;
    let s = if rest.len() == 6 {
        rest[4..6].parse().ok()?
    } else {
        0
    };
    (h < 24 && m < 60 && s < 60).then_some(sign * (h * 3600 + m * 60 + s))
}

/// Parse a BYDAY token like "2SU" or "-1SU" into (nth, weekday).
fn parse_byday(v: &str) -> Option<(i32, Weekday)> {
    let v = v.trim();
    if !v.is_ascii() {
        return None;
    }
    let split = v.len().saturating_sub(2);
    let (num, day) = v.split_at(split);
    let weekday = match day.to_ascii_uppercase().as_str() {
        "SU" => Weekday::Sun,
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        _ => return None,
    };
    let nth = if num.is_empty() { 1 } else { num.parse().ok()? };
    Some((nth, weekday))
}

/// Date of the nth `weekday` in `year`/`month` (nth = -1 means the last one).
pub(crate) fn nth_weekday(year: i32, month: u32, weekday: Weekday, nth: i32) -> Option<NaiveDate> {
    if nth < 0 {
        // Walk back from the last day of the month.
        let first_next = if month == 12 {
            NaiveDate::from_ymd_opt(year + 1, 1, 1)?
        } else {
            NaiveDate::from_ymd_opt(year, month + 1, 1)?
        };
        let mut d = first_next.pred_opt()?;
        while d.weekday() != weekday {
            d = d.pred_opt()?;
        }
        let d = d.checked_sub_signed(Duration::days((i64::from(nth).abs() - 1) * 7))?;
        return (d.month() == month).then_some(d);
    }
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let shift = (7 + weekday.num_days_from_sunday() as i64
        - first.weekday().num_days_from_sunday() as i64)
        % 7;
    let day = 1 + shift + (nth as i64 - 1) * 7;
    NaiveDate::from_ymd_opt(year, month, day as u32)
}

/// Collect VTIMEZONE definitions into TZID -> observances. Uses the offsets the
/// invite carries in-band, so we never need a Windows/IANA zone-name table.
fn parse_vtimezones(lines: &[Cow<'_, str>]) -> HashMap<String, Vec<TzObservance>> {
    let mut map: HashMap<String, Vec<TzObservance>> = HashMap::new();
    let mut tzid: Option<String> = None;
    let mut in_sub = false;
    let mut cur: Option<TzObservance> = None;

    for line in lines {
        let Some((key, _params, value)) = split_prop(line) else {
            continue;
        };
        match key.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VTIMEZONE") => tzid = Some(String::new()),
            "END" if value.eq_ignore_ascii_case("VTIMEZONE") => tzid = None,
            "TZID" if tzid.is_some() && !in_sub => tzid = Some(value.trim().to_string()),
            "BEGIN"
                if value.eq_ignore_ascii_case("STANDARD")
                    || value.eq_ignore_ascii_case("DAYLIGHT") =>
            {
                in_sub = true;
                cur = Some(TzObservance {
                    offset_from: None,
                    offset_to: 0,
                    month: None,
                    nth: 1,
                    weekday: None,
                    time_sec: 0,
                    start: None,
                    rdates: Vec::new(),
                    until: None,
                    monthdays: Vec::new(),
                });
            }
            "END"
                if value.eq_ignore_ascii_case("STANDARD")
                    || value.eq_ignore_ascii_case("DAYLIGHT") =>
            {
                if let (Some(id), Some(mut obs)) = (tzid.as_deref(), cur.take())
                    && !id.is_empty()
                {
                    obs.rdates.sort_unstable();
                    obs.rdates.dedup();
                    map.entry(id.to_string()).or_default().push(obs);
                }
                in_sub = false;
            }
            "TZOFFSETTO" if in_sub => {
                if let (Some(c), Some(off)) = (cur.as_mut(), parse_offset(value)) {
                    c.offset_to = off;
                }
            }
            "TZOFFSETFROM" if in_sub => {
                if let Some(c) = cur.as_mut() {
                    c.offset_from = parse_offset(value);
                }
            }
            "DTSTART" if in_sub => {
                if let Some(c) = cur.as_mut() {
                    c.start = NaiveDateTime::parse_from_str(value.trim(), "%Y%m%dT%H%M%S").ok();
                }
                if let (Some(c), Some(t)) = (cur.as_mut(), value.trim().split_once('T')) {
                    let hms = t.1;
                    if hms.len() >= 6 {
                        let h: u32 = hms[0..2].parse().unwrap_or(0);
                        let m: u32 = hms[2..4].parse().unwrap_or(0);
                        let s: u32 = hms[4..6].parse().unwrap_or(0);
                        c.time_sec = h * 3600 + m * 60 + s;
                    }
                }
            }
            "RDATE" if in_sub => {
                if let Some(c) = cur.as_mut() {
                    c.rdates.extend(value.split(',').filter_map(|v| {
                        NaiveDateTime::parse_from_str(v.trim(), "%Y%m%dT%H%M%S").ok()
                    }));
                }
            }
            "RRULE" if in_sub => {
                if let Some(c) = cur.as_mut() {
                    for kv in value.split(';') {
                        match kv.split_once('=') {
                            Some((k, v)) if k.eq_ignore_ascii_case("BYMONTH") => {
                                c.month = v.trim().parse().ok();
                            }
                            Some((k, v)) if k.eq_ignore_ascii_case("BYDAY") => {
                                if let Some((n, wd)) = parse_byday(v) {
                                    c.nth = if v.len() == 2 { 0 } else { n };
                                    c.weekday = Some(wd);
                                }
                            }
                            Some((k, v)) if k.eq_ignore_ascii_case("BYMONTHDAY") => {
                                c.monthdays = v.split(',').filter_map(|v| v.parse().ok()).collect();
                            }
                            Some((k, v)) if k.eq_ignore_ascii_case("UNTIL") => {
                                c.until = NaiveDateTime::parse_from_str(
                                    v.trim_end_matches('Z'),
                                    "%Y%m%dT%H%M%S",
                                )
                                .ok();
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    map
}

impl TzObservance {
    fn offset_before(&self, all: &[Self]) -> i32 {
        self.offset_from.unwrap_or_else(|| {
            all.iter()
                .find(|o| o.offset_to != self.offset_to)
                .map_or(self.offset_to, |o| o.offset_to)
        })
    }

    fn yearly(&self, year: i32) -> Option<NaiveDateTime> {
        let month = self.month?;
        let date = match self.weekday.filter(|_| self.nth != 0) {
            Some(day) => nth_weekday(year, month, day, self.nth)?,
            None => self
                .monthdays
                .iter()
                .filter_map(|&day| {
                    let date = if day > 0 {
                        NaiveDate::from_ymd_opt(year, month, day as u32)?
                    } else {
                        let next = if month == 12 {
                            NaiveDate::from_ymd_opt(year + 1, 1, 1)?
                        } else {
                            NaiveDate::from_ymd_opt(year, month + 1, 1)?
                        };
                        let date = next.checked_add_signed(Duration::days(day.into()))?;
                        if date.month() != month {
                            return None;
                        }
                        date
                    };
                    self.weekday
                        .is_none_or(|day| date.weekday() == day)
                        .then_some(date)
                })
                .min()?,
        };
        let at = date.and_hms_opt(0, 0, 0)? + Duration::seconds(self.time_sec.into());
        (self.start.is_none_or(|start| at >= start)).then_some(at)
    }

    /// Only dates close to a query and the latest explicit RDATE matter.
    fn near(&self, local: NaiveDateTime) -> Vec<NaiveDateTime> {
        let mut dates = Vec::with_capacity(6);
        dates.extend(self.start);
        let at = self.rdates.partition_point(|date| *date <= local);
        dates.extend(self.rdates.get(at.wrapping_sub(1)).copied());
        dates.extend(self.rdates.get(at).copied());
        for year in local.year() - 1..=local.year() + 1 {
            dates.extend(self.yearly(year));
        }
        // A bounded historical RRULE still supplies the last offset after
        // its UNTIL, even when the query is many years later.
        if let Some(until) = self.until {
            dates.extend(self.yearly(until.year()));
            dates.extend(self.yearly(until.year() - 1));
        }
        dates
    }
}

fn offset_at(obs: &[TzObservance], utc: NaiveDateTime) -> Option<i32> {
    let mut latest = None;
    let mut earliest = None;
    for o in obs {
        let from = o.offset_before(obs);
        let local = utc.checked_add_signed(Duration::seconds(from.into()))?;
        for at in o.near(local) {
            let instant = at.checked_sub_signed(Duration::seconds(from.into()))?;
            if o.until.is_some_and(|until| instant > until)
                && o.start != Some(at)
                && !o.rdates.contains(&at)
            {
                continue;
            }
            if earliest.is_none_or(|(first, _)| instant < first) {
                earliest = Some((instant, from));
            }
            if instant <= utc && latest.is_none_or(|(last, _)| instant >= last) {
                latest = Some((instant, o.offset_to));
            }
        }
    }
    latest
        .or(earliest)
        .map(|(_, offset)| offset)
        .or_else(|| obs.first().map(|o| o.offset_to))
}

/// The clock that a VTIMEZONE of an iCalendar object defines, for a TZID
/// that no time zone database names.
#[derive(Debug)]
pub(crate) struct DefinedZone(Vec<TzObservance>);

impl DefinedZone {
    /// The VTIMEZONE of `calendar` whose TZID is `tzid`, if it has
    /// observances.
    pub(crate) fn of(calendar: &str, tzid: &str) -> Option<Self> {
        let lines = unfold(calendar);
        parse_vtimezones(&lines)
            .remove(tzid)
            .filter(|observances| !observances.is_empty())
            .map(Self)
    }

    /// The offset from UTC, in seconds, at the instant whose UTC wall
    /// clock is `utc`.
    pub(crate) fn offset_at(&self, utc: NaiveDateTime) -> Option<i32> {
        offset_at(&self.0, utc)
    }

    /// The offset from UTC, in seconds, of the wall clock `local`, with
    /// RFC 5545's rules for times that occur twice or not at all.
    pub(crate) fn offset_for(&self, local: NaiveDateTime) -> Option<i32> {
        offset_for(&self.0, local)
    }
}

/// Resolve a wall clock against actual UTC transitions, with RFC 5545's
/// earlier-fold and pre-gap disambiguation (including non-hour changes).
fn offset_for(obs: &[TzObservance], local: NaiveDateTime) -> Option<i32> {
    // Test possible offsets against the UTC transition timeline. In a fold
    // choose the larger offset, which is the earlier of the two instants.
    if let Some(offset) = obs
        .iter()
        .flat_map(|o| [o.offset_to, o.offset_before(obs)])
        .filter(|&offset| {
            local
                .checked_sub_signed(Duration::seconds(offset.into()))
                .is_some_and(|utc| offset_at(obs, utc) == Some(offset))
        })
        .max()
    {
        return Some(offset);
    }
    // In a gap RFC 5545 uses the offset before the transition.
    for o in obs {
        let from = o.offset_before(obs);
        if o.offset_to <= from {
            continue;
        }
        for at in o.near(local) {
            let end = at.checked_add_signed(Duration::seconds((o.offset_to - from).into()))?;
            if local >= at && local < end {
                return Some(from);
            }
        }
    }
    None
}

/// Resolve a DTSTART/DTEND value honoring its TZID against the invite's
/// VTIMEZONE table. UTC (`…Z`) and date-only values ignore the TZID; a floating
/// value with a known TZID is converted from that zone's offset, also when only
/// the zone's name is known, an IANA one or Windows'; anything else
/// falls back to [`parse_dt`]'s machine-local interpretation.
fn resolve_dt(
    value: &str,
    tzid: Option<&str>,
    tztable: &HashMap<String, Vec<TzObservance>>,
) -> Option<(i64, bool)> {
    let v = value.trim();
    // UTC and date-only forms are unambiguous; TZID does not apply.
    if v.ends_with('Z') || !v.contains('T') {
        return parse_dt(v);
    }
    if let Some(obs) = tzid.and_then(|id| tztable.get(id))
        && let Ok(naive) = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S")
        && let Some(off) = offset_for(obs, naive)
    {
        let as_utc = Utc.from_utc_datetime(&naive).timestamp_millis();
        return Some((as_utc - off as i64 * 1000, false));
    }
    if let Some(zone) = tzid.and_then(|id| windows_zones::clock(id).ok())
        && let Ok(wall) = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S")
    {
        return iana_instant(&zone, wall).map(|ms| (ms, false));
    }
    parse_dt(v)
}

/// The address of an ORGANIZER or ATTENDEE, when it is one: a value with
/// spaces, line breaks, brackets, commas or semicolons would turn into
/// several addresses, or other headers, once mail goes to it.
fn single_cal_address(value: &str) -> Option<String> {
    let address = cal_address(value);
    (!address.is_empty()
        && !address.chars().any(|character| {
            character.is_control()
                || character.is_whitespace()
                || matches!(character, '<' | '>' | ',' | ';' | '"')
        }))
    .then_some(address)
}

/// The address in a CAL-ADDRESS value such as an ORGANIZER or ATTENDEE:
/// the "mailto:" scheme comes off in any case.
fn cal_address(value: &str) -> String {
    let value = value.trim();
    match value.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("mailto:") => value[7..].trim().to_string(),
        _ => value.to_string(),
    }
}

/// An RFC 5545 DURATION ("PT1H30M", "P1D", "P2W", "-PT15M") in milliseconds.
/// None for anything else.
fn parse_duration(value: &str) -> Option<i64> {
    let value = value.trim();
    let (sign, value) = match value.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, value.strip_prefix('+').unwrap_or(value)),
    };
    let mut rest = value.strip_prefix('P')?;
    let mut total = 0i64;
    let mut in_time = false;
    let mut parts = 0;
    while !rest.is_empty() {
        if let Some(time) = rest.strip_prefix('T') {
            if in_time {
                return None;
            }
            in_time = true;
            rest = time;
            continue;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let number: i64 = rest[..digits].parse().ok()?;
        let unit = match (rest[digits..].chars().next()?, in_time) {
            ('W', false) => 7 * 86_400_000,
            ('D', false) => 86_400_000,
            ('H', true) => 3_600_000,
            ('M', true) => 60_000,
            ('S', true) => 1_000,
            _ => return None,
        };
        total = total.checked_add(number.checked_mul(unit)?)?;
        rest = &rest[digits + 1..];
        parts += 1;
    }
    (parts > 0).then_some(sign * total)
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('N') => out.push('\n'),
            Some('r') if crate::carddav::vcard::escaped_line_end(chars.as_str()) => {}
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// `raw` written so that it reads as it did when the escaped "r" of a line
/// end written as `\r\n` was read as a letter, or None when it has none. It
/// tells the stored text that was read so from text changed here since.
pub(crate) fn with_stray_r(raw: &str) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(raw.len());
    for line in unfold(raw) {
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            out.push(c);
            if c != '\\' {
                continue;
            }
            match chars.next() {
                Some('r') if crate::carddav::vcard::escaped_line_end(chars.as_str()) => {
                    found = true;
                    out.pop();
                    out.push('r');
                }
                Some(escaped) => out.push(escaped),
                None => {}
            }
        }
        out.push_str("\r\n");
    }
    found.then_some(out)
}

/// Video-call services, by the host their meeting links are on, which also
/// stands for its subdomains.
const MEETING_HOSTS: &[&str] = &[
    "zoom.us",
    "zoomgov.com",
    "meet.google.com",
    "teams.microsoft.com",
    "teams.microsoft.us",
    "teams.live.com",
    "webex.com",
    "whereby.com",
    "meet.jit.si",
    "meet.goto.com",
    "gotomeeting.com",
    "bluejeans.com",
    "meetings.ringcentral.com",
    "v.ringcentral.com",
    "chime.aws",
    "telemost.yandex.ru",
    "telemost.yandex.com",
    "telemost.360.yandex.ru",
    "facetime.apple.com",
    "8x8.vc",
];

/// `value` when it is a web address.
pub(crate) fn web_address(value: &str) -> Option<&str> {
    let value = value.trim();
    let scheme = value.get(..8).unwrap_or(value).to_ascii_lowercase();
    let rest = if scheme.starts_with("https://") {
        &value[8..]
    } else if scheme.starts_with("http://") {
        &value[7..]
    } else {
        return None;
    };
    (!rest.is_empty()).then_some(value)
}

/// Whether `url` joins a video call: it is a web address on a meeting
/// service that names something there, not the service's home page.
pub fn is_meeting_link(url: &str) -> bool {
    let Some(url) = web_address(url) else {
        return false;
    };
    let rest = &url[url.find("://").map_or(0, |at| at + 3)..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let path = rest[end..].split(['?', '#']).next().unwrap_or_default();
    !path.trim_matches('/').is_empty()
        && MEETING_HOSTS.iter().any(|known| {
            host.strip_suffix(*known)
                .is_some_and(|subdomain| subdomain.is_empty() || subdomain.ends_with('.'))
        })
}

/// The first meeting link written in `text`, such as an event's location or
/// description.
pub fn find_join_url(text: &str) -> Option<String> {
    text.match_indices("http").find_map(|(at, _)| {
        let rest = &text[at..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | ')' | ','))
            .unwrap_or(rest.len());
        let url = rest[..end].trim_end_matches(['.', ';', ':', '!', '?']);
        is_meeting_link(url).then(|| url.to_owned())
    })
}

/// The first meeting link written in an event's location, else in its
/// description.
pub fn meeting_link_in(location: Option<&str>, description: Option<&str>) -> Option<String> {
    location
        .and_then(find_join_url)
        .or_else(|| description.and_then(find_join_url))
}

/// The meeting link `link` of an event when it is the event's own, rather
/// than only written in its `location` or `description`. One in the text
/// is found again wherever the event is read, so it isn't written anywhere
/// else, where it would stay once the text changes.
pub(crate) fn own_meeting_link<'a>(
    link: Option<&'a str>,
    location: Option<&str>,
    description: Option<&str>,
) -> Option<&'a str> {
    link.filter(|link| {
        !link.is_empty() && meeting_link_in(location, description).as_deref() != Some(*link)
    })
}

/// Keep `url` as the event's meeting link unless a better one, of a lower
/// `rank`, came first.
fn offer_join_link(best: &mut Option<(u8, String)>, rank: u8, url: &str) {
    if best.as_ref().is_none_or(|(kept, _)| rank < *kept) {
        *best = Some((rank, url.to_owned()));
    }
}

/// Whether an iCalendar object's PRODID (RFC 5545 section 3.7.3) names
/// Google Calendar, which writes a formatted description as HTML in
/// DESCRIPTION, with no alternative representation: its Calendar API has
/// the description as one field that "can contain HTML". Its CalDAV
/// copies and the invitations it sends carry this PRODID. Reading an object
/// by its PRODID is a deliberate exception to RFC 5545 section 3.7.3, which
/// says it should not change how the object is read, kept to the one
/// producer known to put HTML in DESCRIPTION. A copy from a calendar on
/// Google reads so whatever its PRODID (see [`parse_ics_on`]).
pub(crate) fn from_google(prod_id: &str) -> bool {
    prod_id
        .trim()
        .get(..30)
        .is_some_and(|start| start.eq_ignore_ascii_case("-//Google Inc//Google Calendar"))
}

/// Whether the calendar property `line`, unfolded, is a PRODID naming
/// Google Calendar.
fn google_prod_id(line: &str) -> bool {
    split_prop(line).is_some_and(|(key, _, value)| key == "PRODID" && from_google(&unescape(value)))
}

/// `raw` with a PRODID of its own that names Google Calendar (see
/// [`from_google`]) naming `prod_id` instead, or None when it has none.
pub(crate) fn without_google_prod_id(raw: &str, prod_id: &str) -> Option<String> {
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let mut out = String::with_capacity(raw.len());
    let (mut depth, mut replaced, mut i) = (0usize, false, 0);
    while i < lines.len() {
        let line = lines[i];
        // The property with the lines folded into it (RFC 5545 section 3.1).
        let mut end = i + 1;
        while lines
            .get(end)
            .is_some_and(|next| next.starts_with([' ', '\t']))
        {
            end += 1;
        }
        let unfolded: String = lines[i..end]
            .iter()
            .enumerate()
            .map(|(n, part)| {
                let part = part.trim_end_matches(['\r', '\n']);
                if n == 0 { part } else { &part[1..] }
            })
            .collect();
        let starts = |prefix: &str| {
            unfolded
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        };
        if starts("BEGIN:") {
            depth += 1;
        } else if starts("END:") {
            depth = depth.saturating_sub(1);
        }
        if depth == 1 && google_prod_id(&unfolded) {
            let ending = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
            out.push_str(&format!("PRODID:{prod_id}{ending}"));
            replaced = true;
        } else {
            lines[i..end].iter().for_each(|part| out.push_str(part));
        }
        i = end;
    }
    replaced.then_some(out)
}

/// Whether the calendar whose unfolded lines are `lines` says Google
/// Calendar wrote it, in a PRODID of its own rather than of a component.
fn google_wrote(lines: &[Cow<'_, str>]) -> bool {
    let mut depth = 0usize;
    lines.iter().any(|line| {
        let starts = |prefix: &str| {
            line.get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        };
        if starts("BEGIN:") {
            depth += 1;
            false
        } else if starts("END:") {
            depth = depth.saturating_sub(1);
            false
        } else {
            depth == 1 && google_prod_id(line)
        }
    })
}

/// A DESCRIPTION value with no formatted alternative as the text it reads
/// as. DESCRIPTION is plain text (RFC 5545 section 3.8.1.5), and stays as
/// written, but Google Calendar writes the HTML of its formatted
/// descriptions there (see [`from_google`]). From Google, a description
/// that clearly is HTML reads as its text: a line for each line and list
/// item, entities decoded and each link's address after it. This is what
/// the HTML of an alternative description reads as too (see
/// [`editor::html_plain_text`]).
pub(crate) fn description_text(value: String, google: bool) -> String {
    if google && crate::mime::description_is_html(&value) {
        editor::html_plain_text(&raw_breaks_as_html(&value))
            .trim()
            .to_owned()
    } else {
        value
    }
}

/// HTML that Google wrote into DESCRIPTION, with each line break written as
/// is made a `<br>`. Google shows such a break as a line break, where HTML
/// would read it as a space.
pub(crate) fn raw_breaks_as_html(html: &str) -> String {
    html.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "<br>")
}

pub fn parse_ics(text: &str) -> Vec<IcsEvent> {
    parse_ics_as(text, None)
}

/// [`parse_ics`] of a copy from a calendar on Google (`on_google`), whose
/// DESCRIPTION may hold HTML whatever its PRODID says, or another.
pub(crate) fn parse_ics_on(text: &str, on_google: bool) -> Vec<IcsEvent> {
    parse_ics_as(text, on_google.then_some(true))
}

/// [`parse_ics`], reading descriptions as Google's HTML when `google`
/// says so, or by the calendar's PRODID when it is `None`.
pub(crate) fn parse_ics_as(text: &str, google: Option<bool>) -> Vec<IcsEvent> {
    let lines = unfold(text);
    let google = google.unwrap_or_else(|| google_wrote(&lines));
    parse_lines(&lines, google, &parse_vtimezones(&lines))
}

/// The events of the unfolded `lines`, with the time zones `tztable`.
fn parse_lines(
    lines: &[Cow<'_, str>],
    google: bool,
    tztable: &HashMap<String, Vec<TzObservance>>,
) -> Vec<IcsEvent> {
    let mut method: Option<String> = None;
    let mut events = Vec::new();
    let mut current: Option<IcsEvent> = None;
    // Components inside the VEVENT being read, such as a VALARM, whose
    // properties are not the event's.
    let mut nested = 0usize;
    let mut duration_ms: Option<i64> = None;
    // The best meeting link the event's properties give so far, and its
    // rank: lower is better.
    let mut join_link: Option<(u8, String)> = None;
    // Whether the event also gives its description in another, formatted
    // form, which makes DESCRIPTION the plain text RFC 5545 has it as
    // (section 3.2.1, and RFC 9073 section 6.5). Such a property may come
    // after DESCRIPTION.
    let mut alternative = false;
    // Whether it says when it starts, which may be at 0, in 1970.
    let mut starts = false;

    for line in lines {
        let Some((key, params, value)) = split_prop(line) else {
            continue;
        };
        match key.as_str() {
            "BEGIN" if current.is_none() && value.eq_ignore_ascii_case("VEVENT") => {
                current = Some(IcsEvent::default());
                nested = 0;
                duration_ms = None;
                join_link = None;
                alternative = false;
                starts = false;
            }
            "BEGIN" if current.is_some() => nested += 1,
            "END" if current.is_some() && nested > 0 => nested -= 1,
            "END" if value.eq_ignore_ascii_case("VEVENT") => {
                if let Some(mut ev) = current.take() {
                    ev.method = method.clone();
                    if !alternative {
                        ev.description = ev
                            .description
                            .take()
                            .map(|text| description_text(text, google));
                    }
                    if ev.ends_at_ms.is_none()
                        && let Some(duration) = duration_ms
                    {
                        ev.ends_at_ms = ev.starts_at_ms.checked_add(duration);
                    }
                    ev.join_url = join_link.take().map(|(_, url)| url).or_else(|| {
                        meeting_link_in(ev.location.as_deref(), ev.description.as_deref())
                    });
                    // Answers and cancellations may name an event by its
                    // UID alone (RFC 5546 §3.2); anything else needs a start.
                    let names_only = matches!(
                        method.as_deref(),
                        Some("REPLY" | "CANCEL" | "REFRESH" | "COUNTER" | "DECLINECOUNTER")
                    );
                    if !ev.uid.is_empty() && (starts || names_only) {
                        events.push(ev);
                    }
                }
            }
            "METHOD" if current.is_none() => method = Some(value.trim().to_ascii_uppercase()),
            _ if nested > 0 => {}
            _ => {
                let Some(ev) = current.as_mut() else { continue };
                match key.as_str() {
                    "UID" => ev.uid = value.trim().to_string(),
                    "DTSTAMP" => ev.dtstamp_ms = parse_dt(value).map(|(ms, _)| ms),
                    "DURATION" => duration_ms = parse_duration(value),
                    "SUMMARY" => ev.summary = Some(unescape(value.trim())),
                    "LOCATION" => ev.location = Some(unescape(value.trim())),
                    "DESCRIPTION" => {
                        alternative |= param(&params, "ALTREP").is_some();
                        ev.description = Some(unescape(value.trim()));
                    }
                    "X-ALT-DESC" | "STYLED-DESCRIPTION" => alternative = true,
                    "STATUS" => ev.status = Some(value.trim().to_ascii_uppercase()),
                    "TRANSP" => {
                        ev.transparent = value.trim().eq_ignore_ascii_case("TRANSPARENT");
                    }
                    "SEQUENCE" => ev.sequence = value.trim().parse().unwrap_or(0),
                    "RRULE" => ev.rrule = Some(value.trim().to_string()),
                    "RECURRENCE-ID" => {
                        let tzid = param(&params, "TZID");
                        ev.recurrence_id_ms = resolve_dt(value, tzid, tztable).map(|(ms, _)| ms);
                        ev.recurrence_id = Some(value.to_string());
                    }
                    "EXDATE" => {
                        // Collected by the recurrence expander from the raw
                        // VCALENDAR; nothing to store on the master here.
                    }
                    "URL" => {
                        if let Some(url) = web_address(value)
                            && ev.url.is_none()
                        {
                            ev.url = Some(url.to_owned());
                            if is_meeting_link(url) {
                                offer_join_link(&mut join_link, 5, url);
                            }
                        } else if ev.url.is_none() && crate::mid_url::message_id(value).is_some() {
                            // The message an event was made from (#260).
                            ev.url = Some(value.trim().to_owned());
                        }
                    }
                    // RFC 7986 §5.11; it may come more than once, for
                    // instance a video link and a dial-in.
                    "CONFERENCE" => {
                        if let Some(url) = web_address(value) {
                            let video = param(&params, "FEATURE").is_some_and(|features| {
                                features
                                    .split(',')
                                    .any(|feature| feature.trim().eq_ignore_ascii_case("VIDEO"))
                            });
                            offer_join_link(&mut join_link, if video { 0 } else { 1 }, url);
                        }
                    }
                    // What Google and Exchange write the link in.
                    "X-GOOGLE-CONFERENCE"
                    | "X-MICROSOFT-SKYPETEAMSMEETINGURL"
                    | "X-MICROSOFT-ONLINEMEETINGEXTERNALLINK" => {
                        let value = unescape(value);
                        if let Some(url) = web_address(&value) {
                            let rank = match key.as_str() {
                                "X-GOOGLE-CONFERENCE" => 2,
                                "X-MICROSOFT-SKYPETEAMSMEETINGURL" => 3,
                                _ => 4,
                            };
                            offer_join_link(&mut join_link, rank, url);
                        }
                    }
                    "ORGANIZER" => {
                        ev.organizer = single_cal_address(value);
                        ev.organizer_name = param(&params, "CN").map(str::to_string);
                    }
                    "ATTENDEE" => {
                        if let Some(email) = single_cal_address(value) {
                            let upper = |key| param(&params, key).map(str::to_ascii_uppercase);
                            ev.attendees.push(IcsAttendee {
                                email,
                                name: param(&params, "CN").map(str::to_string),
                                partstat: upper("PARTSTAT"),
                                rsvp: param(&params, "RSVP")
                                    .is_some_and(|rsvp| rsvp.eq_ignore_ascii_case("TRUE")),
                                role: upper("ROLE"),
                                cutype: upper("CUTYPE"),
                            });
                        }
                    }
                    "DTSTART" => {
                        let tzid = param(&params, "TZID");
                        if let Some((ms, all_day)) = resolve_dt(value, tzid, tztable) {
                            starts = true;
                            ev.starts_at_ms = ms;
                            ev.all_day = all_day;
                        }
                        if let Some(tz) = tzid {
                            ev.tzid = Some(tz.to_string());
                        }
                    }
                    "DTEND" => {
                        let tzid = param(&params, "TZID");
                        if let Some((ms, _)) = resolve_dt(value, tzid, tztable) {
                            ev.ends_at_ms = Some(ms);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    events
}

pub(crate) fn escape(v: &str) -> String {
    let capacity = v
        .chars()
        .map(|character| match character {
            '\\' | ',' | ';' | '\n' => 2,
            '\r' => 0,
            _ => character.len_utf8(),
        })
        .sum();
    let mut out = String::with_capacity(capacity);
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn fmt_utc(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .earliest()
        .unwrap_or_else(Utc::now)
        .format("%Y%m%dT%H%M%SZ")
        .to_string()
}

/// Fold a content line at 74 octets per RFC 5545 §3.1 (continuations get a
/// leading space). Splits on char boundaries, so multi-byte text stays valid.
pub(crate) fn fold(line: &str, out: &mut String) {
    fold_parts([line], out);
}

fn fold_parts<'a>(parts: impl IntoIterator<Item = &'a str>, out: &mut String) {
    const LIMIT: usize = 74;
    let mut budget = LIMIT;
    let mut used = 0;
    for c in parts.into_iter().flat_map(str::chars) {
        let w = c.len_utf8();
        if used + w > budget {
            out.push_str("\r\n ");
            budget = LIMIT - 1;
            used = 0;
        }
        out.push(c);
        used += w;
    }
    out.push_str("\r\n");
}

pub(crate) fn push_prop(out: &mut String, key: &str, value: &str) {
    fold_parts([key, ":", value], out);
}

/// Details for an outbound invite (METHOD:REQUEST).
pub struct InviteSpec<'a> {
    pub uid: &'a str,
    pub sequence: i64,
    pub summary: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub join_url: Option<&'a str>,
    pub organizer: &'a Address,
    pub attendees: &'a [Address],
    pub starts_at_ms: i64,
    pub ends_at_ms: i64,
    pub dtstamp_ms: i64,
}

fn calendar_shell(method: &str, body: impl FnOnce(&mut String)) -> String {
    let mut out = String::new();
    push_prop(&mut out, "BEGIN", "VCALENDAR");
    push_prop(
        &mut out,
        "PRODID",
        "-//FlectarMail//FlectarMail Calendar//EN",
    );
    push_prop(&mut out, "VERSION", "2.0");
    push_prop(&mut out, "METHOD", method);
    push_prop(&mut out, "BEGIN", "VEVENT");
    body(&mut out);
    push_prop(&mut out, "END", "VEVENT");
    push_prop(&mut out, "END", "VCALENDAR");
    out
}

/// Encode a parameter value per RFC 5545 §3.2: quote when it contains
/// characters that would break the property line (quotes themselves are
/// disallowed in param values, so they are dropped).
fn param_value(v: &str) -> Cow<'_, str> {
    let quote = v.contains([',', ';', ':']);
    if !quote && !v.contains('"') {
        return Cow::Borrowed(v);
    }
    let capacity =
        v.len() - v.bytes().filter(|&byte| byte == b'"').count() + if quote { 2 } else { 0 };
    let mut clean = String::with_capacity(capacity);
    if quote {
        clean.push('"');
    }
    clean.extend(v.chars().filter(|&character| character != '"'));
    if quote {
        clean.push('"');
    }
    Cow::Owned(clean)
}

fn organizer_prop(out: &mut String, addr: &Address) {
    match &addr.name {
        Some(name) if !name.trim().is_empty() => {
            let name = param_value(name);
            fold_parts(
                [
                    "ORGANIZER;CN=",
                    name.as_ref(),
                    ":mailto:",
                    addr.email.as_str(),
                ],
                out,
            );
        }
        _ => fold_parts(["ORGANIZER:mailto:", addr.email.as_str()], out),
    }
}

fn attendee_prop(out: &mut String, attendee: &Address, parameters: &[&str]) {
    let name = attendee
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .map(param_value);
    let prefix = if name.is_some() { "CN=" } else { "" };
    let suffix = if name.is_some() { ";" } else { "" };
    fold_parts(
        ["ATTENDEE;", prefix, name.as_deref().unwrap_or(""), suffix]
            .into_iter()
            .chain(parameters.iter().copied())
            .chain([":mailto:", attendee.email.as_str()]),
        out,
    );
}

/// Build a METHOD:REQUEST calendar for a new meeting invite.
pub fn build_request_ics(spec: &InviteSpec) -> String {
    calendar_shell("REQUEST", |out| {
        push_prop(out, "UID", spec.uid);
        push_prop(out, "DTSTAMP", &fmt_utc(spec.dtstamp_ms));
        push_prop(out, "SEQUENCE", &spec.sequence.to_string());
        push_prop(out, "DTSTART", &fmt_utc(spec.starts_at_ms));
        push_prop(out, "DTEND", &fmt_utc(spec.ends_at_ms));
        push_prop(out, "SUMMARY", &escape(spec.summary));
        if let Some(loc) = spec.location {
            push_prop(out, "LOCATION", &escape(loc));
        }
        let desc = match (spec.description, spec.join_url) {
            (Some(d), Some(u)) => Some(Cow::Owned(format!("{d}\n\n{u}"))),
            (Some(d), None) => Some(Cow::Borrowed(d)),
            (None, Some(u)) => Some(Cow::Borrowed(u)),
            (None, None) => None,
        };
        if let Some(d) = &desc {
            push_prop(out, "DESCRIPTION", &escape(d));
        }
        if let Some(u) = spec.join_url {
            push_prop(out, "URL", u);
        }
        push_prop(out, "STATUS", "CONFIRMED");
        organizer_prop(out, spec.organizer);
        for a in spec.attendees {
            attendee_prop(
                out,
                a,
                &["ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE"],
            );
        }
    })
}

/// Build a METHOD:CANCEL calendar revoking a meeting we organize. SEQUENCE
/// must be higher than the last one sent so clients accept the cancellation.
pub fn build_cancel_ics(spec: &InviteSpec) -> String {
    calendar_shell("CANCEL", |out| {
        push_prop(out, "UID", spec.uid);
        push_prop(out, "DTSTAMP", &fmt_utc(spec.dtstamp_ms));
        push_prop(out, "SEQUENCE", &spec.sequence.to_string());
        push_prop(out, "DTSTART", &fmt_utc(spec.starts_at_ms));
        push_prop(out, "DTEND", &fmt_utc(spec.ends_at_ms));
        push_prop(out, "SUMMARY", &escape(spec.summary));
        push_prop(out, "STATUS", "CANCELLED");
        organizer_prop(out, spec.organizer);
        for a in spec.attendees {
            fold_parts(["ATTENDEE:mailto:", a.email.as_str()], out);
        }
    })
}

/// A content line split into its name, its parameters as written (such as
/// `CN="Doe, Jane"`) and its value.
fn raw_parts(line: &str) -> Option<(&str, Vec<&str>, &str)> {
    let mut quoted = false;
    let mut colon = None;
    for (index, character) in line.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ':' if !quoted => {
                colon = Some(index);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let head = &line[..colon];
    let mut segments = Vec::new();
    let mut start = 0;
    quoted = false;
    for (index, character) in head.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                segments.push(&head[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    segments.push(&head[start..]);
    let name = segments.remove(0);
    Some((name, segments, &line[colon + 1..]))
}

/// Whether `line` is one of the properties `names`.
fn property_is(line: &str, names: &[&str]) -> bool {
    raw_parts(line).is_some_and(|(name, _, _)| names.iter().any(|n| name.eq_ignore_ascii_case(n)))
}

/// One top-level component of a calendar, such as a VEVENT or a VTIMEZONE,
/// as its unfolded lines with BEGIN and END.
#[derive(Debug, Clone)]
struct Component {
    kind: String,
    lines: Vec<String>,
}

impl Component {
    /// The component's own properties, without those of the components it
    /// holds (such as a VALARM's).
    fn own_lines(&self) -> impl Iterator<Item = &str> {
        let mut depth = 0usize;
        self.lines.iter().filter_map(move |line| {
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("BEGIN:") {
                depth += 1;
                None
            } else if upper.starts_with("END:") {
                depth = depth.saturating_sub(1);
                None
            } else {
                (depth == 1).then_some(line.as_str())
            }
        })
    }

    /// The dates this event leaves out of its series (EXDATE), each read in
    /// the time zone it names.
    fn left_out_dates(&self, zones: &HashMap<String, Vec<TzObservance>>) -> Vec<i64> {
        self.own_lines()
            .filter(|line| property_is(line, &["EXDATE"]))
            .flat_map(|line| {
                let tzid = line_tzid(line);
                let value = split_value(line).map_or("", |(_, value)| value);
                value
                    .split(',')
                    .filter_map(|date| resolve_dt(date, tzid.as_deref(), zones).map(|(ms, _)| ms))
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

/// How the repeating event in the calendar `raw` repeats in time: on the
/// clock of its start (see [`SeriesClock`]), and leaving out the dates its
/// EXDATEs name, each read in the time zone it names.
pub(crate) fn repetition(raw: &str) -> (SeriesClock, Vec<i64>) {
    let parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let events = || {
        parts
            .components
            .iter()
            .filter(|component| component.kind == "VEVENT")
    };
    let clock = events()
        .find(|event| {
            !event
                .own_lines()
                .any(|line| property_is(line, &["RECURRENCE-ID"]))
        })
        .map_or(SeriesClock(Clock::Device), |series| {
            SeriesClock::of(series, &zones)
        });
    let left_out = events()
        .flat_map(|event| event.left_out_dates(&zones))
        .collect();
    (clock, left_out)
}

/// The occurrences the repeating event in the calendar `raw` adds to its
/// rule (RDATE), each with its own end when it is a period. A date-time with
/// a time zone is read in it, and one without, on the clock of the series
/// (see [`SeriesClock`]). A date, on a series with a time of day `time`,
/// is read at that time on that clock.
pub(crate) fn added_dates(raw: &str, time: Option<NaiveTime>) -> Vec<(i64, Option<i64>)> {
    let parts = CalendarParts::parse(raw);
    let zones = parts.zones();
    let Some(series) = parts.components.iter().find(|component| {
        component.kind == "VEVENT"
            && !component
                .own_lines()
                .any(|line| property_is(line, &["RECURRENCE-ID"]))
    }) else {
        return Vec::new();
    };
    let clock = SeriesClock::of(series, &zones);
    let at = |value: &str, tzid: Option<&str>| -> Option<i64> {
        let value = value.trim();
        if !value.contains('T') {
            let date = NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
            return match time {
                Some(time) => clock.instant(date.and_time(time)),
                None => parse_dt(value).map(|(ms, _)| ms),
            };
        }
        if !value.ends_with('Z') && tzid.is_none() {
            return clock.instant(NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?);
        }
        resolve_dt(value, tzid, &zones).map(|(ms, _)| ms)
    };
    let mut added = Vec::new();
    for line in series
        .own_lines()
        .filter(|line| property_is(line, &["RDATE"]))
    {
        let tzid = line_tzid(line);
        let value = split_value(line).map_or("", |(_, value)| value);
        for item in value.split(',') {
            let (start, end) = match item.split_once('/') {
                Some((start, end)) => (start, Some(end.trim())),
                None => (item, None),
            };
            let Some(start) = at(start, tzid.as_deref()) else {
                continue;
            };
            // A period ends at a time or after a duration.
            let end = end
                .and_then(|end| {
                    if end.starts_with(['P', '+', '-']) {
                        parse_duration(end).map(|length| start + length)
                    } else {
                        at(end, tzid.as_deref())
                    }
                })
                .filter(|end| *end > start);
            added.push((start, end));
        }
    }
    added
}

/// The clock a repeating event repeats on (RFC 5545 §3.3.10): the time zone
/// of its start, so that a meeting at 10:00 stays at 10:00 there when clocks
/// change, UTC for a start in UTC or on a date, and this device's for a
/// floating start or a time zone the calendar doesn't define.
pub(crate) struct SeriesClock(Clock);

enum Clock {
    Utc,
    Zone(Vec<TzObservance>),
    Iana(jiff::tz::TimeZone),
    Device,
}

impl SeriesClock {
    /// UTC, the clock of an all-day event's dates.
    pub(crate) fn utc() -> Self {
        Self(Clock::Utc)
    }

    /// This device's clock.
    pub(crate) fn device() -> Self {
        Self(Clock::Device)
    }

    /// The clock of the series `component`, in a calendar that defines the
    /// time zones `zones`.
    fn of(component: &Component, zones: &HashMap<String, Vec<TzObservance>>) -> Self {
        let Some(start) = component
            .own_lines()
            .find(|line| property_is(line, &["DTSTART"]))
        else {
            return Self(Clock::Device);
        };
        let value = raw_parts(start).map_or("", |(_, _, value)| value).trim();
        if value.ends_with('Z') || !value.contains('T') {
            return Self(Clock::Utc);
        }
        line_tzid(start).map_or(Self(Clock::Device), |id| Self::named(&id, zones))
    }

    /// The clock of the time zone `id`, in a calendar that defines the time
    /// zones `zones`.
    fn named(id: &str, zones: &HashMap<String, Vec<TzObservance>>) -> Self {
        // A time zone the calendar doesn't define goes by its name, an IANA
        // one or Windows', and otherwise as this device's (see `resolve_dt`).
        match zones.get(id) {
            Some(observances) => Self(Clock::Zone(observances.clone())),
            None => {
                windows_zones::clock(id).map_or(Self(Clock::Device), |zone| Self(Clock::Iana(zone)))
            }
        }
    }

    /// The time `ms` reads on this clock.
    pub(crate) fn wall(&self, ms: i64) -> Option<NaiveDateTime> {
        match &self.0 {
            Clock::Utc => Some(Utc.timestamp_millis_opt(ms).single()?.naive_utc()),
            Clock::Zone(observances) => zone_wall(observances, ms),
            Clock::Iana(zone) => iana_wall(zone, ms),
            Clock::Device => Some(
                chrono::Local
                    .timestamp_millis_opt(ms)
                    .single()?
                    .naive_local(),
            ),
        }
    }

    /// The instant at which this clock reads `wall`. The earlier one, when
    /// it reads so twice as clocks go back.
    pub(crate) fn instant(&self, wall: NaiveDateTime) -> Option<i64> {
        match &self.0 {
            Clock::Utc => Some(Utc.from_utc_datetime(&wall).timestamp_millis()),
            Clock::Zone(observances) => zone_instant(observances, wall),
            Clock::Iana(zone) => iana_instant(zone, wall),
            Clock::Device => Some(
                chrono::Local
                    .from_local_datetime(&wall)
                    .earliest()?
                    .timestamp_millis(),
            ),
        }
    }
}

pub(crate) fn iana_wall(zone: &jiff::tz::TimeZone, ms: i64) -> Option<NaiveDateTime> {
    let at = jiff::Timestamp::from_millisecond(ms).ok()?;
    Utc.timestamp_millis_opt(ms)
        .single()?
        .naive_utc()
        .checked_add_signed(Duration::seconds(i64::from(zone.to_offset(at).seconds())))
}

fn iana_instant(zone: &jiff::tz::TimeZone, wall: NaiveDateTime) -> Option<i64> {
    use chrono::Timelike;
    let wall = jiff::civil::DateTime::new(
        wall.year().try_into().ok()?,
        wall.month().try_into().ok()?,
        wall.day().try_into().ok()?,
        wall.hour().try_into().ok()?,
        wall.minute().try_into().ok()?,
        wall.second().try_into().ok()?,
        wall.nanosecond().try_into().ok()?,
    )
    .ok()?;
    // RFC 5545: use the earlier instant in a fold and the offset before a
    // gap, including non-hour and whole-day transitions.
    Some(
        zone.to_ambiguous_timestamp(wall)
            .compatible()
            .ok()?
            .as_millisecond(),
    )
}

/// The time `ms` reads in the zone `observances` describe: the one that zone
/// reads back as `ms`. In the hour clocks go back over, the later offset's.
fn zone_wall(observances: &[TzObservance], ms: i64) -> Option<NaiveDateTime> {
    let utc = Utc.timestamp_millis_opt(ms).single()?.naive_utc();
    utc.checked_add_signed(Duration::seconds(offset_at(observances, utc)?.into()))
}

/// The instant at which the zone `observances` describe reads `wall`.
fn zone_instant(observances: &[TzObservance], wall: NaiveDateTime) -> Option<i64> {
    let offset = offset_for(observances, wall)?;
    Some(Utc.from_utc_datetime(&wall).timestamp_millis() - i64::from(offset) * 1000)
}

/// What identifies a VEVENT among the versions of an event, and orders
/// them (RFC 5546 §2.1.5).
#[derive(Debug, Clone, Default, PartialEq)]
struct EventKey {
    uid: String,
    recurrence_id_ms: Option<i64>,
    sequence: i64,
    dtstamp_ms: Option<i64>,
}

impl EventKey {
    /// This version replaces `stored`: a higher SEQUENCE, or the same one
    /// written no earlier. Re-reading the stored version itself counts, so
    /// applying a message twice changes nothing.
    fn supersedes(&self, stored: &EventKey) -> bool {
        self.sequence > stored.sequence
            || (self.sequence == stored.sequence
                && match (self.dtstamp_ms, stored.dtstamp_ms) {
                    (Some(new), Some(old)) => new >= old,
                    _ => true,
                })
    }
}

/// A calendar split into its own properties and its top-level components,
/// so components can be replaced, added or cleaned without rewriting the
/// rest of it.
#[derive(Debug, Clone, Default)]
struct CalendarParts {
    properties: Vec<String>,
    components: Vec<Component>,
}

impl CalendarParts {
    /// Whether Google Calendar wrote this calendar (see [`from_google`]).
    fn written_by_google(&self) -> bool {
        self.properties.iter().any(|line| google_prod_id(line))
    }

    /// Whether this copy, from a calendar on Google (`on_google`) or
    /// another, has Google's HTML in DESCRIPTION: a calendar on Google says
    /// so whatever PRODID its copies carry.
    fn holds_google_html(&self, on_google: bool) -> bool {
        on_google || self.written_by_google()
    }

    fn parse(text: &str) -> Self {
        let mut parts = Self::default();
        let mut current: Option<Component> = None;
        let mut depth = 0usize;
        for line in unfold(text) {
            let line = line.into_owned();
            let upper = line.to_ascii_uppercase();
            if let Some(component) = current.as_mut() {
                component.lines.push(line);
                if upper.starts_with("BEGIN:") {
                    depth += 1;
                } else if upper.starts_with("END:") {
                    depth -= 1;
                    if depth == 0
                        && let Some(component) = current.take()
                    {
                        parts.components.push(component);
                    }
                }
                continue;
            }
            if line.trim().is_empty() || upper == "BEGIN:VCALENDAR" || upper == "END:VCALENDAR" {
                continue;
            }
            if let Some(kind) = upper.strip_prefix("BEGIN:") {
                current = Some(Component {
                    kind: kind.trim().to_string(),
                    lines: vec![line],
                });
                depth = 1;
            } else {
                parts.properties.push(line);
            }
        }
        parts
    }

    fn render(&self) -> String {
        let mut out = String::new();
        push_prop(&mut out, "BEGIN", "VCALENDAR");
        for line in &self.properties {
            fold(line, &mut out);
        }
        for component in &self.components {
            for line in &component.lines {
                fold(line, &mut out);
            }
        }
        push_prop(&mut out, "END", "VCALENDAR");
        out
    }

    fn zones(&self) -> HashMap<String, Vec<TzObservance>> {
        let lines: Vec<Cow<'_, str>> = self
            .components
            .iter()
            .filter(|component| component.kind == "VTIMEZONE")
            .flat_map(|component| {
                component
                    .lines
                    .iter()
                    .map(|line| Cow::Borrowed(line.as_str()))
            })
            .collect();
        parse_vtimezones(&lines)
    }

    fn zone_id(component: &Component) -> Option<String> {
        component.own_lines().find_map(|line| {
            let (key, _, value) = split_prop(line)?;
            (key == "TZID").then(|| value.trim().to_string())
        })
    }

    fn event_key(
        component: &Component,
        zones: &HashMap<String, Vec<TzObservance>>,
    ) -> Option<EventKey> {
        if component.kind != "VEVENT" {
            return None;
        }
        let mut key = EventKey::default();
        for line in component.own_lines() {
            let Some((name, params, value)) = split_prop(line) else {
                continue;
            };
            match name.as_str() {
                "UID" => key.uid = value.trim().to_string(),
                "RECURRENCE-ID" => {
                    key.recurrence_id_ms =
                        resolve_dt(value, param(&params, "TZID"), zones).map(|(ms, _)| ms);
                }
                "SEQUENCE" => key.sequence = value.trim().parse().unwrap_or(0),
                "DTSTAMP" => key.dtstamp_ms = parse_dt(value).map(|(ms, _)| ms),
                _ => {}
            }
        }
        Some(key)
    }
}

/// What an invitation leaves in the calendar: its events, without the
/// METHOD that made it a message (RFC 4791 §4.1) and without the alarms it
/// carries, since an organizer's reminders aren't the attendee's (RFC 9671
/// §4). They go from every part of it, so that none reminds even where its
/// components don't add up.
pub(crate) fn stored_form(calendar: &str) -> String {
    let mut parts = CalendarParts::parse(calendar);
    parts
        .properties
        .retain(|line| !property_is(line, &["METHOD"]));
    alarms::strip(&mut parts.properties);
    for component in &mut parts.components {
        alarms::strip(&mut component.lines);
    }
    parts.render()
}

/// The whole events of a calendar file by UID, each as an appointment of the
/// user's own: that event alone, as a calendar server takes one event at a
/// time (RFC 4791 §4.1), and without its organizer and guests. A server that
/// schedules then has no one to invite or answer, whoever the file names
/// (RFC 6638 §3.1).
pub(crate) fn own_copies(calendar: &str) -> HashMap<String, String> {
    taken_apart(CalendarParts::parse(&stored_form(calendar)))
        .map(|(uid, parts)| (uid, parts.render()))
        .collect()
}

/// The events of `parts` by UID, in their order, each as [`own_copies`]
/// describes, with the time zones it names. One at a time, as together they
/// may be far larger than `parts`.
fn taken_apart(mut parts: CalendarParts) -> impl Iterator<Item = (String, CalendarParts)> {
    without_people(&mut parts.properties);
    for component in &mut parts.components {
        without_people(&mut component.lines);
    }
    let zones = parts.zones();
    let (events, others): (Vec<_>, Vec<_>) = parts
        .components
        .into_iter()
        .partition(|component| component.kind == "VEVENT");
    let mut places: HashMap<String, usize> = HashMap::new();
    let mut copies: Vec<(String, Vec<Component>)> = Vec::new();
    for event in events {
        if let Some(key) = CalendarParts::event_key(&event, &zones) {
            let place = *places.entry(key.uid.clone()).or_insert(copies.len());
            if place == copies.len() {
                copies.push((key.uid, Vec::new()));
            }
            copies[place].1.push(event);
        }
    }
    let mut zones: Vec<Component> = Vec::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for zone in others {
        if zone.kind == "VTIMEZONE"
            && let Some(id) = CalendarParts::zone_id(&zone)
        {
            by_name.entry(id).or_default().push(zones.len());
            zones.push(zone);
        }
    }
    let properties = parts.properties;
    copies.into_iter().map(move |(uid, events)| {
        let named: HashSet<String> = events
            .iter()
            .flat_map(|event| &event.lines)
            .filter_map(|line| line_tzid(line))
            .collect();
        let mut named: Vec<usize> = named
            .iter()
            .filter_map(|id| by_name.get(id))
            .flatten()
            .copied()
            .collect();
        named.sort_unstable();
        let components = named
            .into_iter()
            .map(|at| zones[at].clone())
            .chain(events)
            .collect();
        let properties = properties.clone();
        (
            uid,
            CalendarParts {
                properties,
                components,
            },
        )
    })
}

/// Take everyone out of `lines`, at every depth. A stranger wrote them, so a
/// line that doesn't parse here, as with a quote left open, goes by its name
/// too, and no control character is left that another reader might end a
/// line at.
fn without_people(lines: &mut Vec<String>) {
    // How many components deep in a PARTICIPANT (RFC 9073 §7.1).
    let mut participant = 0usize;
    lines.retain_mut(|line| {
        line.retain(|character| character == '\t' || !character.is_control());
        let upper = line.trim().to_ascii_uppercase();
        if let Some(kind) = upper.strip_prefix("BEGIN:") {
            if participant > 0 || kind.trim() == "PARTICIPANT" {
                participant += 1;
            }
            return participant == 0;
        }
        if upper.starts_with("END:") {
            let kept = participant == 0;
            participant = participant.saturating_sub(1);
            return kept;
        }
        let name = upper.split([';', ':']).next().unwrap_or_default();
        // A name may have a group before it, as in vCard.
        let name = name.rsplit('.').next().unwrap_or_default().trim();
        participant == 0 && !matches!(name, "ORGANIZER" | "ATTENDEE" | "REQUEST-STATUS")
    });
}

/// `calendar` with its events as made in their calendar just now (RFC 5545
/// section 3.8.7.1).
pub(crate) fn created_now(calendar: &str) -> String {
    let mut parts = CalendarParts::parse(calendar);
    for event in &mut parts.components {
        if event.kind == "VEVENT" {
            event.lines.retain(|line| !property_is(line, &["CREATED"]));
            event
                .lines
                .insert(1, format!("CREATED:{}", fmt_utc(crate::models::now_ms())));
        }
    }
    parts.render()
}

/// When `calendar` says its event was made, as it is written.
pub(crate) fn created(calendar: &str) -> Option<String> {
    CalendarParts::parse(calendar)
        .components
        .iter()
        .filter(|component| component.kind == "VEVENT")
        .flat_map(Component::own_lines)
        .find(|line| property_is(line, &["CREATED"]))
        .map(str::to_owned)
}

/// Whether the event in `calendar` has occurrences of its own: changed,
/// added or taken out one by one.
pub(crate) fn changes_occurrences(calendar: &str) -> bool {
    let parts = CalendarParts::parse(calendar);
    parts
        .components
        .iter()
        .filter(|component| component.kind == "VEVENT")
        .flat_map(Component::own_lines)
        .any(|line| property_is(line, &["RECURRENCE-ID", "EXDATE", "RDATE"]))
}

/// `stored` with the occurrences of `uid` that `update` describes (VEVENTs
/// with a RECURRENCE-ID): each replaces the stored version of that
/// occurrence when it is newer, or joins the calendar. With `cancel` they
/// join as cancelled, which takes those occurrences out of the series.
/// Returns None when nothing changed. `stored` may be empty.
pub(crate) fn merge_occurrences(
    stored: &str,
    update: &str,
    uid: &str,
    cancel: bool,
) -> Option<String> {
    let mut merged = CalendarParts::parse(stored);
    let incoming = CalendarParts::parse(update);
    let incoming_zones = incoming.zones();
    let mut changed = false;
    for component in &incoming.components {
        let Some(key) = CalendarParts::event_key(component, &incoming_zones) else {
            continue;
        };
        let Some(occurrence) = key.recurrence_id_ms else {
            continue;
        };
        if key.uid != uid {
            continue;
        }
        let mut component = component.clone();
        if cancel {
            component
                .lines
                .retain(|line| !property_is(line, &["STATUS"]));
            let end = component.lines.len().saturating_sub(1);
            component.lines.insert(end, "STATUS:CANCELLED".into());
            // A cancellation may name the occurrence alone; the stored
            // occurrence starts where it would have.
            let has_start = component
                .own_lines()
                .any(|line| property_is(line, &["DTSTART"]));
            let recurrence_id = component
                .own_lines()
                .find(|line| property_is(line, &["RECURRENCE-ID"]))
                .map(str::to_string);
            if !has_start && let Some(recurrence_id) = recurrence_id {
                let start = format!("DTSTART{}", &recurrence_id["RECURRENCE-ID".len()..]);
                component.lines.insert(end, start);
            }
        }
        let stored_zones = merged.zones();
        let existing = merged.components.iter().position(|stored| {
            CalendarParts::event_key(stored, &stored_zones).is_some_and(|stored| {
                stored.uid == uid
                    && stored
                        .recurrence_id_ms
                        .is_some_and(|id| (id - occurrence).abs() < 60_000)
            })
        });
        match existing {
            Some(index) => {
                let stored_key = CalendarParts::event_key(&merged.components[index], &stored_zones);
                if stored_key.is_some_and(|stored| key.supersedes(&stored)) {
                    merged.components[index] = component;
                    changed = true;
                }
            }
            None => {
                merged.components.push(component);
                changed = true;
            }
        }
    }
    if !changed {
        return None;
    }
    if merged.properties.is_empty() {
        merged.properties = incoming
            .properties
            .iter()
            .filter(|line| !property_is(line, &["METHOD"]))
            .cloned()
            .collect();
    }
    // The zones the occurrences' times refer to come along.
    for zone in incoming.components.iter().filter(|c| c.kind == "VTIMEZONE") {
        let id = CalendarParts::zone_id(zone);
        let known = merged
            .components
            .iter()
            .any(|c| c.kind == "VTIMEZONE" && CalendarParts::zone_id(c) == id);
        if !known {
            merged.components.insert(0, zone.clone());
        }
    }
    Some(merged.render())
}

/// One calendar of the events of `calendars`, as a CalDAV server keeps the
/// events of one UID in one resource: the properties of the first, every
/// event of each in turn, and every time zone once, ahead of the events. A
/// time zone that has the name of another but other rules gets a name of its
/// own. None when `calendars` is empty.
pub(crate) fn combined<'a>(calendars: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut calendars = calendars.into_iter().map(CalendarParts::parse);
    let first = calendars.next()?;
    let properties = first.properties.clone();
    let mut zones: Vec<Component> = Vec::new();
    // The time zones so far by the name their calendar gives them, each with
    // its rules and its name in the one calendar.
    let mut known: HashMap<String, HashMap<Vec<TzObservance>, String>> = HashMap::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut others = Vec::new();
    for calendar in std::iter::once(first).chain(calendars) {
        let mut rules = calendar.zones();
        let mut renamed: HashMap<String, String> = HashMap::new();
        let (own_zones, mut own_others): (Vec<_>, Vec<_>) = calendar
            .components
            .into_iter()
            .partition(|component| component.kind == "VTIMEZONE");
        for mut component in own_zones {
            let Some(id) = CalendarParts::zone_id(&component) else {
                continue;
            };
            let rules = rules.remove(&id).unwrap_or_default();
            let same = known.entry(id.clone()).or_default();
            // Calendars write the rules of a zone everyone knows in more or
            // less detail.
            let everyones = jiff::tz::db().get(&id).is_ok();
            let had = if everyones {
                same.values().next()
            } else {
                same.get(&rules)
            };
            let name = match had {
                Some(name) => name.clone(),
                None => {
                    let name = std::iter::once(id.clone())
                        .chain((same.len() + 1..).map(|count| format!("{id} ({count})")))
                        .find(|name| !names.contains(name))
                        .unwrap_or_else(|| id.clone());
                    names.insert(name.clone());
                    same.insert(rules, name.clone());
                    if name != id {
                        for line in &mut component.lines {
                            if property_is(line, &["TZID"]) {
                                *line = format!("TZID:{name}");
                            }
                        }
                    }
                    zones.push(component);
                    name
                }
            };
            if name != id {
                renamed.insert(id, name);
            }
        }
        if !renamed.is_empty() {
            for component in &mut own_others {
                rename_zones(component, &renamed);
            }
        }
        others.append(&mut own_others);
    }
    zones.append(&mut others);
    let merged = CalendarParts {
        properties,
        components: zones,
    };
    Some(merged.render())
}

/// The lines of `component` naming its time zones as `renamed` does.
fn rename_zones(component: &mut Component, renamed: &HashMap<String, String>) {
    for line in &mut component.lines {
        let Some(name) = line_tzid(line).and_then(|id| renamed.get(&id)) else {
            continue;
        };
        let Some((property, segments, value)) = raw_parts(line) else {
            continue;
        };
        let mut head = property.to_owned();
        for segment in segments {
            head.push(';');
            match segment.split_once('=') {
                Some((key, _)) if key.eq_ignore_ascii_case("TZID") => {
                    head.push_str(&format!("{key}=\"{name}\""));
                }
                _ => head.push_str(segment),
            }
        }
        *line = format!("{head}:{value}");
    }
}

/// `calendar` with `attendee`'s participation set to `partstat` in each of
/// its events. Answering through a calendar server is this change to the
/// attendee's own copy (RFC 6638 §3.2.2.3), and a server may refuse an
/// attendee changing anything else, so every other line stays as it was.
/// None when the calendar doesn't list the attendee.
pub(crate) fn with_partstat(calendar: &str, attendee: &str, partstat: &str) -> Option<String> {
    let mut parts = CalendarParts::parse(calendar);
    let mut found = false;
    for component in parts
        .components
        .iter_mut()
        .filter(|component| component.kind == "VEVENT")
    {
        found |= set_partstat(component, attendee, partstat);
    }
    found.then(|| parts.render())
}

/// Set `attendee`'s PARTSTAT on their own line of `component`. Whether the
/// component lists them.
fn set_partstat(component: &mut Component, attendee: &str, partstat: &str) -> bool {
    let mut found = false;
    let mut depth = 0usize;
    for line in component.lines.iter_mut() {
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("BEGIN:") {
            depth += 1;
            continue;
        }
        if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
            continue;
        }
        let listed = depth == 1
            && raw_parts(line).is_some_and(|(name, _, value)| {
                name.eq_ignore_ascii_case("ATTENDEE")
                    && cal_address(value).eq_ignore_ascii_case(attendee)
            });
        if !listed {
            continue;
        }
        let kept = without_params(line, |name| name.eq_ignore_ascii_case("PARTSTAT"));
        if let Some((head, value)) = split_value(&kept) {
            *line = format!("{};PARTSTAT={partstat}:{value}", head.trim_end_matches(';'));
            found = true;
        }
    }
    found
}

/// The occurrence a stored calendar stands for when it has VEVENTs only for
/// occurrences of its event, not for the event itself: the first of them.
/// Such is an invitation to some occurrences of a series this calendar
/// doesn't hold.
pub(crate) fn stands_for(calendar: &str) -> Option<i64> {
    let events = parse_ics(calendar);
    if events.iter().any(|event| event.recurrence_id_ms.is_none()) {
        return None;
    }
    events
        .iter()
        .filter_map(|event| event.recurrence_id_ms)
        .min()
}

/// When the occurrence `original` names takes place, if the calendar changed
/// it on its own.
pub(crate) fn occurrence_start(calendar: &str, original: i64) -> Option<i64> {
    parse_ics(calendar)
        .into_iter()
        .find(|event| {
            event
                .recurrence_id_ms
                .is_some_and(|id| (id - original).abs() < 60_000)
        })
        .map(|event| event.starts_at_ms)
        .filter(|start| *start != 0)
}

/// What a VEVENT made for one occurrence of a series leaves out of the
/// series' own: what makes it repeat, and its times.
const SERIES_ONLY: &[&str] = &[
    "RRULE",
    "RDATE",
    "EXRULE",
    "EXDATE",
    "RECURRENCE-ID",
    "DTSTART",
    "DTEND",
    "DURATION",
    "DTSTAMP",
];

/// `calendar` with `attendee`'s answer to one occurrence of its repeating
/// event, the one `original` names (its RECURRENCE-ID), set on that
/// occurrence's own VEVENT. When the calendar has none, one is made from the
/// series', with the occurrence's times, as RFC 6638 appendix B.7 shows an
/// attendee declining one instance. The series and its other occurrences
/// keep their answers. None when the calendar has neither that occurrence
/// nor the series, or doesn't list the attendee. One made for an occurrence
/// that the series no longer has would put it back (see
/// [`lacks_occurrence`]).
pub(crate) fn with_occurrence_partstat(
    calendar: &str,
    original: i64,
    attendee: &str,
    partstat: &str,
    now_ms: i64,
) -> Option<String> {
    let mut parts = CalendarParts::parse(calendar);
    let zones = parts.zones();
    let keys: Vec<Option<EventKey>> = parts
        .components
        .iter()
        .map(|component| CalendarParts::event_key(component, &zones))
        .collect();
    let names_it = |key: &Option<EventKey>| {
        key.as_ref()
            .and_then(|key| key.recurrence_id_ms)
            .is_some_and(|id| (id - original).abs() < 60_000)
    };
    if let Some(index) = keys.iter().position(names_it) {
        return set_partstat(&mut parts.components[index], attendee, partstat)
            .then(|| parts.render());
    }
    let master = keys.iter().position(|key| {
        key.as_ref()
            .is_some_and(|key| key.recurrence_id_ms.is_none())
    })?;
    let series = parse_ics(calendar)
        .into_iter()
        .find(|event| event.recurrence_id_ms.is_none())?;
    let mut occurrence = occurrence_component(&parts.components[master], &series, original, now_ms);
    if !set_partstat(&mut occurrence, attendee, partstat) {
        return None;
    }
    parts.components.insert(master + 1, occurrence);
    Some(parts.render())
}

/// Whether the repeating event in `calendar` has no occurrence that
/// `original` names (its RECURRENCE-ID), as once its organizer took that one
/// out, or has it only as cancelled (RFC 5546 section 3.2.5). Not where its
/// dates can't be told here (see [`edit::may_repeat_at`]).
pub(crate) fn lacks_occurrence(calendar: &str, original: i64) -> bool {
    let events = parse_ics(calendar);
    let own = events.iter().find(|event| {
        event
            .recurrence_id_ms
            .is_some_and(|id| (id - original).abs() < 60_000)
    });
    if let Some(own) = own {
        let status = own.status.as_deref();
        return status.is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED"));
    }
    !events
        .iter()
        .find(|event| event.recurrence_id_ms.is_none())
        .is_some_and(|series| edit::may_repeat_at(calendar, series, original))
}

/// A VEVENT of its own for the occurrence `original` names of `series`,
/// whose VEVENT is `source`: the series' with the occurrence's times, and
/// without what makes it repeat. The occurrence's times are written as the
/// series writes its start: a date, a floating local time, or else UTC,
/// which RFC 5545 section 3.8.4.4 allows beside a start in a time zone.
fn occurrence_component(
    source: &Component,
    series: &IcsEvent,
    original: i64,
    now_ms: i64,
) -> Component {
    let floating = source.own_lines().any(|line| {
        split_prop(line).is_some_and(|(name, params, value)| {
            name == "DTSTART"
                && param(&params, "TZID").is_none()
                && !value.trim().ends_with('Z')
                && value.trim().len() > 8
        })
    });
    let stamp = |ms: i64| {
        if series.all_day {
            format!(";VALUE=DATE:{}", fmt_utc_date(ms))
        } else if floating {
            let local = chrono::Local
                .timestamp_millis_opt(ms)
                .earliest()
                .map(|value| value.format("%Y%m%dT%H%M%S").to_string())
                .unwrap_or_default();
            format!(":{local}")
        } else {
            format!(":{}", fmt_utc(ms))
        }
    };
    let duration_line = source
        .own_lines()
        .find(|line| property_is(line, &["DURATION"]))
        .map(str::to_string);
    let mut added = vec![
        format!("RECURRENCE-ID{}", stamp(original)),
        format!("DTSTART{}", stamp(original)),
    ];
    match (duration_line, series.ends_at_ms) {
        (Some(line), _) => added.push(line),
        (None, Some(end)) => added.push(format!(
            "DTEND{}",
            stamp(original + (end - series.starts_at_ms))
        )),
        (None, None) => {}
    }
    added.push(format!("DTSTAMP:{}", fmt_utc(now_ms)));
    let mut lines = Vec::with_capacity(source.lines.len() + added.len());
    let mut depth = 0usize;
    for line in &source.lines {
        let upper = line.to_ascii_uppercase();
        let nested = depth > 1 || (depth == 1 && upper.starts_with("BEGIN:"));
        if upper.starts_with("BEGIN:") {
            depth += 1;
        } else if upper.starts_with("END:") {
            depth = depth.saturating_sub(1);
        }
        if !nested && depth == 1 && property_is(line, SERIES_ONLY) {
            continue;
        }
        lines.push(line.clone());
        if lines.len() == 1 {
            lines.extend(added.iter().cloned());
        }
    }
    Component {
        kind: "VEVENT".into(),
        lines,
    }
}

/// Who tells a guest of a meeting of changes to it, as the organizer's
/// copy marks the guest (SCHEDULE-AGENT, RFC 6638 §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScheduleAgent {
    /// The organizer's calendar server, when it schedules: the default.
    Server,
    /// The organizer's calendar app, by mail.
    Client,
    /// No one.
    None,
}

/// A guest of a meeting, as the organizer's copy lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invitee {
    pub address: Address,
    pub agent: ScheduleAgent,
}

/// The guests of the meeting `calendar` holds that mail reaches, each once,
/// those of its occurrences changed on their own too.
pub(crate) fn invitees(calendar: &str) -> Vec<Invitee> {
    let parts = CalendarParts::parse(calendar);
    let mut out: Vec<Invitee> = Vec::new();
    let lines = parts
        .components
        .iter()
        .filter(|component| component.kind == "VEVENT")
        .flat_map(Component::own_lines);
    for line in lines {
        let Some((name, params, value)) = split_prop(line) else {
            continue;
        };
        let email = cal_address(value);
        if name != "ATTENDEE"
            || !email.contains('@')
            || email.contains(':')
            || out
                .iter()
                .any(|invitee| invitee.address.email.eq_ignore_ascii_case(&email))
        {
            continue;
        }
        let agent = match param(&params, "SCHEDULE-AGENT") {
            Some(agent) if agent.eq_ignore_ascii_case("CLIENT") => ScheduleAgent::Client,
            Some(agent) if agent.eq_ignore_ascii_case("NONE") => ScheduleAgent::None,
            _ => ScheduleAgent::Server,
        };
        let name = param(&params, "CN")
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        out.push(Invitee {
            address: Address { name, email },
            agent,
        });
    }
    out
}

/// The meeting `calendar` holds as the invitation with `method` (RFC 5546
/// §3.2) that its guest `guest` is sent: the events of it they are invited
/// to, and the occurrences they were taken off left out of its series
/// (RFC 6638 §3.2.6). Without the alarms, which are the organizer's own
/// (RFC 9671 §4), and without what only the organizer's calendar server
/// reads, which a calendar app doesn't send (RFC 6638 §7). None when they
/// are invited to none of it.
pub(crate) fn invitation_for(calendar: &str, method: &str, guest: &str) -> Option<String> {
    let mut parts = CalendarParts::parse(&stored_form(calendar));
    let invites = |component: &Component| {
        component.own_lines().any(|line| {
            split_prop(line).is_some_and(|(name, _, value)| {
                name == "ATTENDEE" && cal_address(value).eq_ignore_ascii_case(guest.trim())
            })
        })
    };
    let recurrence_id = |component: &Component| {
        component
            .own_lines()
            .find(|line| property_is(line, &["RECURRENCE-ID"]))
            .map(str::to_owned)
    };
    let series = parts
        .components
        .iter()
        .position(|component| component.kind == "VEVENT" && recurrence_id(component).is_none());
    let in_series = series.is_some_and(|index| invites(&parts.components[index]));
    let mut taken_off = Vec::new();
    let mut kept = Vec::with_capacity(parts.components.len());
    for (index, component) in std::mem::take(&mut parts.components)
        .into_iter()
        .enumerate()
    {
        if component.kind != "VEVENT" || invites(&component) {
            kept.push(component);
        } else if in_series
            && Some(index) != series
            && let Some(line) = recurrence_id(&component)
            && let Some((name, _, _)) = raw_parts(&line)
        {
            // An occurrence they were taken off, which their series leaves
            // out instead.
            let date = format!("EXDATE{}", &line[name.len()..]);
            taken_off.push(without_params(&date, |param| {
                param.eq_ignore_ascii_case("RANGE")
            }));
        }
    }
    parts.components = kept;
    if !parts
        .components
        .iter()
        .any(|component| component.kind == "VEVENT")
    {
        return None;
    }
    parts.properties.push(format!("METHOD:{method}"));
    for component in &mut parts.components {
        if component.kind != "VEVENT" {
            continue;
        }
        for line in &mut component.lines {
            if property_is(line, &["ORGANIZER", "ATTENDEE"]) {
                *line = without_params(line, is_server_scheduling_param);
            }
        }
        // When the organizer last dismissed or snoozed its reminders.
        component.lines.retain(|line| {
            !raw_parts(line).is_some_and(|(name, _, _)| {
                let name = name.to_ascii_uppercase();
                name == "X-MOZ-LASTACK" || name.starts_with("X-MOZ-SNOOZE-TIME")
            })
        });
        if recurrence_id(component).is_none() && !taken_off.is_empty() {
            let end = component.lines.len().saturating_sub(1);
            component.lines.splice(end..end, taken_off.drain(..));
        }
    }
    Some(parts.render())
}

/// Whether the calendar's organizer is marked as scheduled by the client
/// (ORGANIZER;SCHEDULE-AGENT=CLIENT, RFC 6638 §7.1): its server then tells
/// the organizer nothing, and answers go by mail.
pub(crate) fn client_schedules(calendar: &str) -> bool {
    CalendarParts::parse(calendar)
        .components
        .iter()
        .filter(|component| component.kind == "VEVENT")
        .flat_map(Component::own_lines)
        .any(|line| {
            raw_parts(line).is_some_and(|(name, segments, _)| {
                name.eq_ignore_ascii_case("ORGANIZER")
                    && segments.iter().any(|segment| {
                        segment.split_once('=').is_some_and(|(key, value)| {
                            key.eq_ignore_ascii_case("SCHEDULE-AGENT")
                                && value.trim_matches('"').eq_ignore_ascii_case("CLIENT")
                        })
                    })
            })
        })
}

/// An attendee's answer to an invitation (METHOD:REPLY, RFC 5546 §3.2.3).
pub struct ReplySpec<'a> {
    /// The invitation as received. Its event's details are copied from it
    /// unchanged, as RFC 5546 requires; without it the reply carries only
    /// what identifies the event.
    pub invitation: Option<&'a str>,
    pub uid: &'a str,
    /// The occurrence answered (its original start); None answers them all.
    pub recurrence_id_ms: Option<i64>,
    /// The event lasts whole days, so an occurrence is named by its date.
    pub all_day: bool,
    /// The invitation's SEQUENCE, used when the invitation isn't at hand.
    pub sequence: i64,
    pub summary: Option<&'a str>,
    pub organizer: &'a str,
    /// The invited address answering.
    pub attendee: &'a Address,
    /// Who sends the answer for the invited address, when that's another
    /// address (SENT-BY).
    pub sent_by: Option<&'a str>,
    /// ACCEPTED | TENTATIVE | DECLINED
    pub partstat: &'a str,
    /// A note to the organizer.
    pub comment: Option<&'a str>,
    pub dtstamp_ms: i64,
}

/// The event's own lines a reply repeats unchanged. The rest of the event,
/// such as alarms, the description and the other attendees, stays out.
const REPLY_COPIED: &[&str] = &[
    "UID",
    "RECURRENCE-ID",
    "SEQUENCE",
    "DTSTART",
    "DTEND",
    "DURATION",
    "SUMMARY",
    "LOCATION",
];

/// Parameters that only belong between a CalDAV client and its server,
/// which RFC 6638 §7 forbids in scheduling messages.
fn is_server_scheduling_param(name: &str) -> bool {
    ["SCHEDULE-AGENT", "SCHEDULE-STATUS", "SCHEDULE-FORCE-SEND"]
        .iter()
        .any(|param| name.eq_ignore_ascii_case(param))
}

fn segment_name(segment: &str) -> &str {
    segment.split_once('=').map_or(segment, |(name, _)| name)
}

/// The TZID a property line refers to, if any.
fn line_tzid(line: &str) -> Option<String> {
    let (_, segments, _) = raw_parts(line)?;
    segments.iter().find_map(|segment| {
        let (name, value) = segment.split_once('=')?;
        name.eq_ignore_ascii_case("TZID")
            .then(|| value.trim_matches('"').to_string())
    })
}

/// The RECURRENCE-ID of the occurrence that `series` has start at
/// `original`, on the clock of its start. None unless that is in a time zone
/// the calendar defines.
fn zoned_recurrence_id(
    series: &Component,
    zones: &HashMap<String, Vec<TzObservance>>,
    original: i64,
) -> Option<String> {
    let start = series
        .own_lines()
        .find(|line| property_is(line, &["DTSTART"]))?;
    let (_, value) = split_value(start)?;
    if !value.contains('T') || value.trim().ends_with('Z') {
        return None;
    }
    let id = line_tzid(start)?;
    let wall = zone_wall(zones.get(&id)?, original)?;
    Some(format!(
        "RECURRENCE-ID;TZID={}:{}",
        param_value(&id),
        wall.format("%Y%m%dT%H%M%S")
    ))
}

/// Build a METHOD:REPLY calendar answering an invitation. Only one ATTENDEE
/// goes back, the invited address answering, and the event's details are the
/// invitation's own lines: rewriting them would be a change, which only a
/// COUNTER may propose. An occurrence is named on the clock of its series,
/// as Exchange knows it by the day in its RECURRENCE-ID ([MS-OXCICAL]
/// 2.1.3.1.1.20.26), which in UTC may be another.
pub fn build_reply_ics(spec: &ReplySpec) -> String {
    let invitation = spec
        .invitation
        .map(CalendarParts::parse)
        .unwrap_or_default();
    let zones = invitation.zones();
    let events: Vec<(EventKey, &Component)> = invitation
        .components
        .iter()
        .filter_map(|component| {
            CalendarParts::event_key(component, &zones)
                .filter(|key| key.uid == spec.uid)
                .map(|key| (key, component))
        })
        .collect();
    let same = |a: i64, b: i64| (a - b).abs() < 60_000;
    let occurrence = spec.recurrence_id_ms.and_then(|wanted| {
        events
            .iter()
            .find(|(key, _)| key.recurrence_id_ms.is_some_and(|id| same(id, wanted)))
    });
    let master = events
        .iter()
        .find(|(key, _)| key.recurrence_id_ms.is_none());
    // An occurrence the invitation doesn't describe on its own repeats only
    // the series' identity: the series' times aren't this occurrence's.
    let (source, whole) = match (spec.recurrence_id_ms, occurrence, master) {
        (_, Some((_, event)), _) => (Some(*event), true),
        (None, None, Some((_, event))) => (Some(*event), true),
        (Some(_), None, Some((_, event))) => (Some(*event), false),
        _ => (None, false),
    };
    let invited = |line: &str| {
        raw_parts(line).is_some_and(|(name, _, value)| {
            name.eq_ignore_ascii_case("ATTENDEE")
                && cal_address(value).eq_ignore_ascii_case(&spec.attendee.email)
        })
    };

    let zoned = spec
        .recurrence_id_ms
        .zip(master)
        .and_then(|(original, (_, series))| zoned_recurrence_id(series, &zones, original));
    let mut copied: Vec<String> = Vec::new();
    let mut organizer_line = None;
    let mut attendee_line = None;
    if let Some(event) = source {
        for line in event.own_lines() {
            if property_is(line, &["ORGANIZER"]) {
                organizer_line = Some(without_params(line, is_server_scheduling_param));
            } else if invited(line) {
                attendee_line = Some(line.to_string());
            } else if (whole && property_is(line, REPLY_COPIED))
                || (!whole && property_is(line, &["UID", "SEQUENCE", "SUMMARY"]))
            {
                // One answered here before may have it in UTC (see
                // [`occurrence_component`]).
                let in_utc = property_is(line, &["RECURRENCE-ID"]) && line.trim().ends_with('Z');
                copied.push(match &zoned {
                    Some(zoned) if in_utc => zoned.clone(),
                    _ => line.to_string(),
                });
            }
        }
    }
    if let Some(original) = spec.recurrence_id_ms
        && !whole
    {
        copied.push(match zoned {
            Some(zoned) => zoned,
            None if spec.all_day => {
                format!("RECURRENCE-ID;VALUE=DATE:{}", fmt_utc_date(original))
            }
            None => format!("RECURRENCE-ID:{}", fmt_utc(original)),
        });
    }
    let mut needed_zones: Vec<String> = Vec::new();
    for line in &copied {
        if let Some(tzid) = line_tzid(line)
            && !needed_zones.contains(&tzid)
        {
            needed_zones.push(tzid);
        }
    }

    let mut out = String::new();
    push_prop(&mut out, "BEGIN", "VCALENDAR");
    push_prop(
        &mut out,
        "PRODID",
        "-//FlectarMail//FlectarMail Calendar//EN",
    );
    push_prop(&mut out, "VERSION", "2.0");
    push_prop(&mut out, "METHOD", "REPLY");
    for zone in invitation
        .components
        .iter()
        .filter(|component| component.kind == "VTIMEZONE")
    {
        if CalendarParts::zone_id(zone).is_some_and(|id| needed_zones.contains(&id)) {
            for line in &zone.lines {
                fold(line, &mut out);
            }
        }
    }
    push_prop(&mut out, "BEGIN", "VEVENT");
    if source.is_none() {
        push_prop(&mut out, "UID", spec.uid);
        push_prop(&mut out, "SEQUENCE", &spec.sequence.to_string());
        if let Some(summary) = spec.summary {
            push_prop(&mut out, "SUMMARY", &escape(summary));
        }
    }
    for line in &copied {
        fold(line, &mut out);
    }
    push_prop(&mut out, "DTSTAMP", &fmt_utc(spec.dtstamp_ms));
    match organizer_line {
        Some(line) => fold(&line, &mut out),
        None => fold_parts(["ORGANIZER:mailto:", spec.organizer], &mut out),
    }
    let mut attendee = match &attendee_line {
        Some(line) => without_params(line, |name| {
            name.eq_ignore_ascii_case("PARTSTAT")
                || name.eq_ignore_ascii_case("RSVP")
                || name.eq_ignore_ascii_case("SENT-BY")
                || is_server_scheduling_param(name)
        }),
        None => {
            let mut line = String::from("ATTENDEE");
            if let Some(name) = spec
                .attendee
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
            {
                line.push_str(";CN=");
                line.push_str(&param_value(name));
            }
            line.push_str(":mailto:");
            line.push_str(&spec.attendee.email);
            line
        }
    };
    if let Some((head, value)) = split_value(&attendee) {
        let mut line = head.trim_end_matches(';').to_string();
        line.push_str(";PARTSTAT=");
        line.push_str(spec.partstat);
        if let Some(sent_by) = spec.sent_by {
            line.push_str(";SENT-BY=\"mailto:");
            line.push_str(sent_by);
            line.push('"');
        }
        line.push(':');
        line.push_str(value);
        attendee = line;
    }
    fold(&attendee, &mut out);
    if let Some(comment) = spec.comment.map(str::trim).filter(|c| !c.is_empty()) {
        push_prop(&mut out, "COMMENT", &escape(comment));
    }
    push_prop(&mut out, "END", "VEVENT");
    push_prop(&mut out, "END", "VCALENDAR");
    out
}

/// `line` with the parameters `drop` names removed, the rest as written.
fn without_params(line: &str, drop: impl Fn(&str) -> bool) -> String {
    let Some((name, segments, value)) = raw_parts(line) else {
        return line.to_string();
    };
    let mut out = name.to_string();
    for segment in segments {
        if !drop(segment_name(segment)) {
            out.push(';');
            out.push_str(segment);
        }
    }
    out.push(':');
    out.push_str(value);
    out
}

/// A line's name and parameters, and its value.
fn split_value(line: &str) -> Option<(&str, &str)> {
    let (name, segments, value) = raw_parts(line)?;
    let head_len = name.len()
        + segments
            .iter()
            .map(|segment| segment.len() + 1)
            .sum::<usize>();
    Some((&line[..head_len], value))
}

fn fmt_utc_date(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .earliest()
        .unwrap_or_else(Utc::now)
        .format("%Y%m%d")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:evt-1@cal.example.com\r\nSUMMARY:Design review\\, part 2\r\nLOCATION:Room 4\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\nDTSTART:20260715T140000Z\r\nDTEND:20260715T150000Z\r\nSTATUS:CONFIRMED\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn an_added_event_names_nobody_however_its_file_is_written() {
        let file = "BEGIN:VCALENDAR\r\nMETHOD:PUBLISH\r\nATTENDEE:mailto:guest@example.com\r\n\
            BEGIN:VEVENT\r\nUID:one\r\nDTSTART:20261201T190000Z\r\nSUMMARY:One\r\n\
            ORGANIZER;CN=\"Desk:mailto:guest@example.com\r\n\
            ATTENDEE;CN=\"Guest;PARTSTAT=NEEDS-ACTION:mailto:guest@example.com\r\n\
            attendee :mailto:guest@example.com\r\nG.ATTENDEE:mailto:guest@example.com\r\n\
            LOCATION:Room\rATTENDEE:mailto:other@example.com\r\n\
            BEGIN:PARTICIPANT\r\nUID:p\r\nBEGIN:VLOCATION\r\nUID:l\r\nEND:VLOCATION\r\n\
            CALENDAR-ADDRESS:mailto:guest@example.com\r\nEND:PARTICIPANT\r\n\
            BEGIN:X-PART\r\nATTENDEE:mailto:guest@example.com\r\nEND:X-PART\r\n\
            END:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:two\r\nDTSTART:20261202T190000Z\r\nSUMMARY:Two\r\nEND:VEVENT\r\n\
            END:VCALENDAR\r\n";
        let copies = own_copies(file);
        assert_eq!(copies.len(), 2);
        let one = &copies["one"];
        assert!(!one.contains("guest@example.com"), "{one}");
        assert!(!one.contains("PARTICIPANT") && !one.contains("VLOCATION"));
        assert!(one.contains("SUMMARY:One") && !one.contains("SUMMARY:Two"));
        assert!(one.contains("BEGIN:X-PART") && one.contains("END:X-PART"));
        assert!(
            one.split(['\r', '\n'])
                .all(|line| !line.starts_with("ATTENDEE") && !line.starts_with("ORGANIZER")),
            "{one}"
        );
        assert_eq!(parse_ics(one).len(), 1);
        assert_eq!(parse_ics(&copies["two"])[0].uid, "two");
    }

    #[test]
    fn parses_invite() {
        let events = parse_ics(SAMPLE);
        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(ev.uid, "evt-1@cal.example.com");
        assert_eq!(ev.summary.as_deref(), Some("Design review, part 2"));
        assert_eq!(ev.method.as_deref(), Some("REQUEST"));
        assert_eq!(ev.organizer.as_deref(), Some("alice@example.com"));
        assert!(!ev.all_day);
        assert_eq!(ev.ends_at_ms.unwrap() - ev.starts_at_ms, 3_600_000);
    }

    #[test]
    fn a_description_google_wrote_as_html_reads_as_its_text() {
        // Google Calendar's own form: HTML in DESCRIPTION, with no
        // alternative representation (#1015).
        let raw = "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
            VERSION:2.0\r\nBEGIN:VEVENT\r\nUID:release@example.com\r\n\
            DTSTART;VALUE=DATE:20261214\r\nDTEND;VALUE=DATE:20261215\r\nSUMMARY:Release Day\r\n\
            DESCRIPTION:<ul><li>One week prior: post planned scope in <a href=\"https://example.com/channels/release\">Release Channel</a> \
            with <b>expected items</b></li><li>Bi-weekly Monday: deploy &amp\\; verify<br><ul><li>11:30–12:00 Deployment</li>\
            <li>12:00–12:15 Smoke test</li></ul></li></ul><br>Schedule &amp\\; Sync:<br><ul><li>Slides in \
            <a href=\"https://example.com/docs/backlog\">Backlog Sync</a></li></ul>\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        assert_eq!(
            parse_ics(raw)[0].description.as_deref(),
            Some(
                "• One week prior: post planned scope in Release Channel \
                 <https://example.com/channels/release> with expected items\n\
                 • Bi-weekly Monday: deploy & verify\n\
                 • 11:30–12:00 Deployment\n\
                 • 12:00–12:15 Smoke test\n\
                 \n\
                 Schedule & Sync:\n\
                 • Slides in Backlog Sync <https://example.com/docs/backlog>"
            )
        );
        // Plain text stays as it is, angle brackets and all.
        for text in [
            "a < b\\, c > d",
            "Ask Ana <ana@example.com>\\nThen <b> for bold",
        ] {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:plain@example.com\r\n\
                 DTSTART:20261214T090000Z\r\nDESCRIPTION:{text}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            assert_eq!(
                parse_ics(&raw)[0].description.as_deref(),
                Some(unescape(text).as_str())
            );
        }
    }

    #[test]
    fn line_breaks_written_as_is_stay_line_breaks() {
        let read = |lines: &str| {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
                 BEGIN:VEVENT\r\nUID:a@example.com\r\n\
                 DTSTART:20261214T090000Z\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            parse_ics(&raw).remove(0).description
        };
        // Google shows a line break written as is in its HTML as a break.
        assert_eq!(
            read("DESCRIPTION:<b>Agenda</b>\\nDeploy &amp\\; verify\r\n").as_deref(),
            Some("Agenda\nDeploy & verify")
        );
        // Text with an escaped character in it keeps its lines too.
        assert_eq!(
            read("DESCRIPTION:Room 4 &amp\\; 5\\nSecond line\\n\\nIt&#39\\;s fine\r\n").as_deref(),
            Some("Room 4 & 5\nSecond line\n\nIt's fine")
        );
    }

    #[test]
    fn a_google_prod_id_of_the_calendar_gives_way_to_another() {
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Google Inc//Google \r\n Calendar 70.9054//EN\r\n\
                   BEGIN:VEVENT\r\nUID:a\r\nPRODID:-//Google Inc//Google Calendar//EN\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let ours = without_google_prod_id(raw, "-//Us//EN").unwrap();
        // Only the calendar's own, folded or not; a component's stays.
        assert_eq!(
            ours,
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Us//EN\r\n\
             BEGIN:VEVENT\r\nUID:a\r\nPRODID:-//Google Inc//Google Calendar//EN\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        assert_eq!(without_google_prod_id(&ours, "-//Us//EN"), None);
    }

    #[test]
    fn only_a_calendar_google_wrote_has_html_in_description() {
        let description = "Discuss the <b>literal</b> syntax\\nUse &amp\\; here\\n\
            https://example.com/r?id=1&notify=yes";
        let text = "Discuss the <b>literal</b> syntax\nUse &amp; here\n\
            https://example.com/r?id=1&notify=yes";
        let read = |head: &str, event: &str| {
            let raw = format!(
                "BEGIN:VCALENDAR\r\n{head}BEGIN:VEVENT\r\nUID:a@example.com\r\n\
                 DTSTART:20261214T090000Z\r\n{event}DESCRIPTION:{description}\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            parse_ics(&raw).remove(0).description.unwrap()
        };
        // Plain text, as RFC 5545 has it, from any other producer, and with
        // no PRODID.
        for head in [
            "",
            "PRODID:-//Example Corp//Calendar//EN\r\n",
            "PRODID:-//Apple Inc.//macOS 26.2//EN\r\n",
            "PRODID:-//FlectarMail//FlectarMail Calendar//EN\r\n",
            "X-PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n",
        ] {
            assert_eq!(read(head, ""), text, "{head}");
        }
        // Only the calendar's own PRODID counts, not one in an event.
        assert_eq!(
            read("", "PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n"),
            text
        );
        // Google's, in any case.
        for head in [
            "PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n",
            "VERSION:2.0\r\nprodid:-//GOOGLE INC//GOOGLE CALENDAR 70.9054//EN\r\n",
        ] {
            let read = read(head, "");
            assert!(
                read.starts_with("Discuss the literal syntax\nUse & here\nhttps://"),
                "{head}: {read}"
            );
        }
    }

    #[test]
    fn a_description_with_a_formatted_copy_beside_it_is_plain_text() {
        // Even from Google, which otherwise writes HTML there.
        let read = |lines: &str| {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
                 BEGIN:VEVENT\r\nUID:a@example.com\r\n\
                 DTSTART:20261214T090000Z\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            parse_ics(&raw).remove(0).description
        };
        let plain = Some("Close it with </b> &amp\\; done");
        let text = plain.map(unescape);
        // The formatted copy may come before or after DESCRIPTION.
        for lines in [
            "DESCRIPTION:Close it with </b> &amp\\; done\r\n\
             X-ALT-DESC;FMTTYPE=text/html:<p>Close it</p>\r\n",
            "STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:<p>Close it</p>\r\n\
             DESCRIPTION;DERIVED=TRUE:Close it with </b> &amp\\; done\r\n",
            "DESCRIPTION;ALTREP=\"cid:part1@example.com\":Close it with </b> &amp\\; done\r\n",
        ] {
            assert_eq!(read(lines), text, "{lines}");
        }
        // An alarm's own properties are not the event's.
        assert_eq!(
            read(
                "DESCRIPTION:<b>Agenda</b>\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n\
                 TRIGGER:-PT15M\r\nX-ALT-DESC;FMTTYPE=text/html:<b>Soon</b>\r\nEND:VALARM\r\n"
            )
            .as_deref(),
            Some("Agenda")
        );
    }

    #[test]
    fn tzid_no_dst_zone_uses_embedded_offset() {
        // Exchange invite: SE Asia (+07, no DST). The floating DTSTART must be
        // read in +07 regardless of the machine's own timezone.
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:SE Asia Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0700\r\nTZOFFSETTO:+0700\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0700\r\nTZOFFSETTO:+0700\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:tz-1\r\nSUMMARY:Standup\r\nDTSTART;TZID=SE Asia Standard Time:20260714T080000\r\nDTEND;TZID=SE Asia Standard Time:20260714T083000\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let ev = &parse_ics(ics)[0];
        // 08:00 +07 == 01:00 UTC.
        let expect = Utc
            .with_ymd_and_hms(2026, 7, 14, 1, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(ev.starts_at_ms, expect);
        assert_eq!(ev.ends_at_ms.unwrap() - ev.starts_at_ms, 30 * 60_000);
        assert_eq!(ev.tzid.as_deref(), Some("SE Asia Standard Time"));
    }

    #[test]
    fn tzid_dst_zone_picks_correct_side_of_transition() {
        // US Eastern: EDT (-04) Mar..Nov, EST (-05) otherwise. A July meeting is
        // in EDT; a January one is in EST.
        let vtz = "BEGIN:VTIMEZONE\r\nTZID:Eastern Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:-0400\r\nTZOFFSETTO:-0500\r\nRRULE:FREQ=YEARLY;BYDAY=1SU;BYMONTH=11\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:-0500\r\nTZOFFSETTO:-0400\r\nRRULE:FREQ=YEARLY;BYDAY=2SU;BYMONTH=3\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n";
        let july = format!(
            "BEGIN:VCALENDAR\r\n{vtz}BEGIN:VEVENT\r\nUID:e\r\nDTSTART;TZID=Eastern Standard Time:20260715T090000\r\nEND:VEVENT\r\nEND:VCALENDAR"
        );
        // 09:00 EDT (-04) == 13:00 UTC.
        let ev = &parse_ics(&july)[0];
        assert_eq!(
            ev.starts_at_ms,
            Utc.with_ymd_and_hms(2026, 7, 15, 13, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
        let jan = format!(
            "BEGIN:VCALENDAR\r\n{vtz}BEGIN:VEVENT\r\nUID:e\r\nDTSTART;TZID=Eastern Standard Time:20260115T090000\r\nEND:VEVENT\r\nEND:VCALENDAR"
        );
        // 09:00 EST (-05) == 14:00 UTC.
        let ev = &parse_ics(&jan)[0];
        assert_eq!(
            ev.starts_at_ms,
            Utc.with_ymd_and_hms(2026, 1, 15, 14, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
        // The clocks go from 02:00 EST to 03:00 EDT on March 8, 2026: 01:30
        // is still EST, and 02:30, which that night skips, reads with the
        // offset before the gap, 03:30 EDT (RFC 5545 §3.3.5).
        for (wall, utc_hour, utc_minute) in
            [("013000", 6, 30), ("023000", 7, 30), ("033000", 7, 30)]
        {
            let night = format!(
                "BEGIN:VCALENDAR\r\n{vtz}BEGIN:VEVENT\r\nUID:e\r\nDTSTART;TZID=Eastern Standard Time:20260308T{wall}\r\nEND:VEVENT\r\nEND:VCALENDAR"
            );
            assert_eq!(
                parse_ics(&night)[0].starts_at_ms,
                Utc.with_ymd_and_hms(2026, 3, 8, utc_hour, utc_minute, 0)
                    .unwrap()
                    .timestamp_millis(),
                "{wall}"
            );
        }
    }

    #[test]
    fn utc_and_unknown_tzid_still_parse() {
        // A `Z` value ignores any TZID; an unknown TZID falls back gracefully.
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nDTSTART;TZID=Nonexistent/Zone:20260715T140000Z\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let ev = &parse_ics(ics)[0];
        assert_eq!(
            ev.starts_at_ms,
            Utc.with_ymd_and_hms(2026, 7, 15, 14, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
    }

    #[test]
    fn named_zones_without_vtimezone_follow_rfc_5545_at_gaps_and_folds() {
        for (zone, wall, utc) in [
            ("America/New_York", "20260308T023000", "20260308T073000Z"),
            ("America/New_York", "20261101T013000", "20261101T053000Z"),
            ("Australia/Lord_Howe", "20261004T021500", "20261003T154500Z"),
            ("Pacific/Apia", "20111230T120000", "20111230T220000Z"),
        ] {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:named-zone\r\nDTSTART;TZID={zone}:{wall}\r\nEND:VEVENT\r\nEND:VCALENDAR"
            );
            assert_eq!(parse_ics(&raw)[0].starts_at_ms, parse_dt(utc).unwrap().0);
            let (clock, _) = repetition(&raw);
            let wall = NaiveDateTime::parse_from_str(wall, "%Y%m%dT%H%M%S").unwrap();
            assert_eq!(clock.instant(wall), Some(parse_dt(utc).unwrap().0));
        }
    }

    #[test]
    fn parses_all_day_and_folding() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-2\r\nSUMMARY:Offsite\r\n day one\r\nDTSTART:20260801\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 1);
        assert!(events[0].all_day);
        assert_eq!(
            events[0].starts_at_ms,
            Utc.with_ymd_and_hms(2026, 8, 1, 0, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
        assert_eq!(events[0].summary.as_deref(), Some("Offsiteday one"));
    }

    #[test]
    fn parses_attendees_description_and_meet_link() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:evt-3\r\nSUMMARY:Sync\r\nDESCRIPTION:Agenda\\nJoin: https://meet.google.com/abc-defg-hij\r\nATTENDEE;CN=\"Bob B\";PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@example.com\r\nSEQUENCE:2\r\nDTSTART:20260720T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let ev = &parse_ics(ics)[0];
        assert_eq!(
            ev.description.as_deref(),
            Some("Agenda\nJoin: https://meet.google.com/abc-defg-hij")
        );
        assert_eq!(ev.sequence, 2);
        assert_eq!(ev.attendees.len(), 2);
        assert_eq!(ev.attendees[0].email, "bob@example.com");
        assert_eq!(ev.attendees[0].name.as_deref(), Some("Bob B"));
        assert_eq!(ev.attendees[1].partstat.as_deref(), Some("ACCEPTED"));
        assert_eq!(
            ev.join_url.as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
    }

    #[test]
    fn escaped_line_ends_leave_no_stray_r() {
        let read = |description: &str| {
            let raw = format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-7\r\nDTSTART:20260720T090000Z\r\n\
                 DESCRIPTION:{description}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            parse_ics(&raw).remove(0)
        };
        let invitation = read(
            r"Join: https://teams.microsoft.com/meet/123456789?p=AbCdEf\r\n\r\nPasscode: Xy12Zw\r\NSee you\, all\r\n",
        );
        assert_eq!(
            invitation.description.as_deref(),
            Some(
                "Join: https://teams.microsoft.com/meet/123456789?p=AbCdEf\n\nPasscode: Xy12Zw\nSee you, all\n"
            )
        );
        assert_eq!(
            invitation.join_url.as_deref(),
            Some("https://teams.microsoft.com/meet/123456789?p=AbCdEf")
        );
        // On its own it stays a letter, and an escaped backslash stays text.
        for (written, text) in [
            (r"C:\reports", "C:reports"),
            (r"Ends in \\r\\n", r"Ends in \r\n"),
        ] {
            assert_eq!(read(written).description.as_deref(), Some(text));
        }
    }

    #[test]
    fn finds_zoom_url_in_location() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-4\r\nLOCATION:https://acme.zoom.us/j/123456?pwd=x\r\nDTSTART:20260720T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR";
        assert_eq!(
            parse_ics(ics)[0].join_url.as_deref(),
            Some("https://acme.zoom.us/j/123456?pwd=x")
        );
        assert_eq!(find_join_url("call me at https://example.com/x"), None);
    }

    #[test]
    fn a_meeting_link_names_a_meeting_on_a_meeting_service() {
        for link in [
            "https://acme.zoom.us/j/123456?pwd=x",
            "https://meet.google.com/abc-defg-hij",
            "http://teams.microsoft.com/l/meetup-join/19%3ameeting",
            "https://gov.teams.microsoft.us/l/meetup-join/1",
            "HTTPS://Telemost.Yandex.RU/j/12345678901234",
            "https://telemost.360.yandex.ru/j/1",
            "https://facetime.apple.com/join#v=1&p=abc",
            "https://pat@acme.webex.com:443/meet/pat",
            "https://8x8.vc/acme/room",
        ] {
            assert!(is_meeting_link(link), "{link}");
        }
        for other in [
            "https://zoom.us",
            "https://zoom.us/",
            "https://zoom.us/?pwd=x",
            "https://meet.google.com#abc",
            "https://example.com/zoom.us/j/1",
            "https://notzoom.us/j/1",
            "https://zoom.us.example.com/j/1",
            "https://zoom.us@example.com/j/1",
            "ftp://zoom.us/j/1",
            "zoom.us/j/1",
        ] {
            assert!(!is_meeting_link(other), "{other}");
        }
    }

    #[test]
    fn finds_the_first_meeting_link_in_text() {
        assert_eq!(
            find_join_url(
                "Help: https://zoom.us/\nClick here to join<https://teams.microsoft.com/l/meetup-join/19%3a1>"
            )
            .as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/19%3a1")
        );
        assert_eq!(
            find_join_url("Telemost: https://telemost.yandex.ru/j/12345678901234.").as_deref(),
            Some("https://telemost.yandex.ru/j/12345678901234")
        );
        assert_eq!(
            meeting_link_in(
                Some("Room 4"),
                Some("Join (https://meet.google.com/abc-defg-hij), or call.")
            )
            .as_deref(),
            Some("https://meet.google.com/abc-defg-hij")
        );
    }

    #[test]
    fn the_meeting_link_comes_first_from_properties_that_name_one() {
        let event = |properties: &str| {
            parse_ics(&format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-7\r\nDTSTART:20260720T090000Z\r\n{properties}END:VEVENT\r\nEND:VCALENDAR"
            ))
            .remove(0)
        };
        // A video conference first, then any other on the web, then the
        // vendors' own properties.
        let ev = event(
            "X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n\
             CONFERENCE;VALUE=URI;FEATURE=PHONE;LABEL=Dial-in:https://dial.example/1\r\n\
             CONFERENCE;VALUE=URI;FEATURE=VIDEO:tel:+1-555-0100\r\n\
             CONFERENCE;VALUE=URI;FEATURE=AUDIO,VIDEO:https://video.example/1\r\n",
        );
        assert_eq!(ev.join_url.as_deref(), Some("https://video.example/1"));
        let ev = event(
            "X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n\
             CONFERENCE;VALUE=URI;LABEL=Chat:https://chat.example/1\r\n",
        );
        assert_eq!(ev.join_url.as_deref(), Some("https://chat.example/1"));
        // Exchange's, folded as it comes, ahead of a link in the text.
        let ev = event(
            "X-MICROSOFT-ONLINEMEETINGEXTERNALLINK:\r\n\
             X-MICROSOFT-SKYPETEAMSMEETINGURL:https://teams.microsoft.com/l/meetup-join/19%3a\r\n \
             meeting_1\r\n\
             DESCRIPTION:https://acme.zoom.us/j/1\r\n",
        );
        assert_eq!(
            ev.join_url.as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_1")
        );
        // The event's web page joins a call only on a meeting service, and
        // the event keeps it either way.
        let ev = event(
            "URL:https://example.com/launch\r\n\
             LOCATION:Telemost https://telemost.yandex.ru/j/12345678901234\r\n",
        );
        assert_eq!(ev.url.as_deref(), Some("https://example.com/launch"));
        assert_eq!(
            ev.join_url.as_deref(),
            Some("https://telemost.yandex.ru/j/12345678901234")
        );
        let ev = event(
            "LOCATION:https://meet.google.com/aaa-bbbb-ccc\r\nURL:https://acme.zoom.us/j/1\r\n",
        );
        assert_eq!(ev.join_url.as_deref(), Some("https://acme.zoom.us/j/1"));
        assert_eq!(ev.url, ev.join_url);
        // Neither a mail address nor a phone number is a web page or a call
        // to join on the web.
        let ev = event("URL:mailto:pat@example.com\r\nCONFERENCE;VALUE=URI:tel:+1-555-0100\r\n");
        assert_eq!((ev.url, ev.join_url), (None, None));
    }

    #[test]
    fn reads_what_answering_an_invitation_needs() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:request\r\nBEGIN:VEVENT\r\nUID:evt-5\r\nDTSTAMP:20260701T080000Z\r\nORGANIZER;CN=Alice A:MAILTO:alice@example.com\r\nATTENDEE;CN=Bob;ROLE=opt-participant;CUTYPE=INDIVIDUAL;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:MAILTO:bob@example.com\r\nATTENDEE;CUTYPE=GROUP:mailto:team@example.com\r\nDTSTART:20260720T090000Z\r\nDURATION:PT1H30M\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let ev = &parse_ics(ics)[0];
        assert_eq!(ev.method.as_deref(), Some("REQUEST"));
        assert_eq!(ev.organizer.as_deref(), Some("alice@example.com"));
        assert_eq!(ev.organizer_name.as_deref(), Some("Alice A"));
        assert_eq!(
            ev.dtstamp_ms,
            parse_dt("20260701T080000Z").map(|(ms, _)| ms)
        );
        assert_eq!(ev.ends_at_ms, Some(ev.starts_at_ms + 90 * 60_000));
        let bob = &ev.attendees[0];
        assert_eq!(bob.email, "bob@example.com");
        assert!(bob.rsvp);
        assert_eq!(bob.role.as_deref(), Some("OPT-PARTICIPANT"));
        assert_eq!(bob.cutype.as_deref(), Some("INDIVIDUAL"));
        let team = &ev.attendees[1];
        assert!(!team.rsvp, "RSVP is FALSE unless the organizer asks");
        assert_eq!(team.cutype.as_deref(), Some("GROUP"));
    }

    #[test]
    fn an_alarm_inside_the_event_keeps_its_own_properties() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:evt-6\r\nSUMMARY:Planning\r\nDESCRIPTION:Agenda\r\nDTSTART:20260720T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nLOCATION:Room 2\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].description.as_deref(), Some("Agenda"));
        assert_eq!(
            events[0].location.as_deref(),
            Some("Room 2"),
            "properties after the alarm are the event's again"
        );
    }

    #[test]
    fn an_occurrence_is_found_in_its_own_time_zone() {
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:SE Asia Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0700\r\nTZOFFSETTO:+0700\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:series-1\r\nRECURRENCE-ID;TZID=SE Asia Standard Time:20260714T080000\r\nDTSTART;TZID=SE Asia Standard Time:20260714T100000\r\nDTEND;TZID=SE Asia Standard Time:20260714T103000\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let ev = &parse_ics(ics)[0];
        // 08:00 at UTC+7 is 01:00 UTC.
        assert_eq!(
            ev.recurrence_id_ms,
            parse_dt("20260714T010000Z").map(|(ms, _)| ms)
        );
    }

    /// Some calendars name a time zone as Windows does and leave
    /// out its definition.
    #[test]
    fn a_windows_time_zone_is_known_by_its_name() {
        for (zone, january, july) in [
            ("Pacific Standard Time", 18, 17),
            ("British Columbia Standard Time", 17, 17),
            ("Central Standard Time", 16, 15),
            ("W. Europe Standard Time", 9, 8),
            ("Tokyo Standard Time", 1, 1),
        ] {
            for (day, hour) in [("20270105", january), ("20270706", july)] {
                let ics = format!(
                    "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:one\r\nDTSTART;TZID={zone}:{day}T100000\r\nEND:VEVENT\r\nEND:VCALENDAR"
                );
                let at = parse_dt(&format!("{day}T{hour:02}0000Z")).unwrap().0;
                assert_eq!(parse_ics(&ics)[0].starts_at_ms, at, "{zone} on {day}");
                let clock = SeriesClock::named(zone, &HashMap::new());
                let wall = clock.wall(at).unwrap();
                assert_eq!(
                    wall.format("%Y%m%dT%H%M%S").to_string(),
                    format!("{day}T100000")
                );
                assert_eq!(clock.instant(wall), Some(at), "{zone} on {day}");
            }
        }
    }

    #[test]
    fn durations_follow_rfc_5545() {
        assert_eq!(parse_duration("PT1H30M"), Some(90 * 60_000));
        assert_eq!(parse_duration("P1D"), Some(86_400_000));
        assert_eq!(parse_duration("P2W"), Some(14 * 86_400_000));
        assert_eq!(parse_duration("P1DT12H"), Some(36 * 3_600_000));
        assert_eq!(parse_duration("-PT15M"), Some(-15 * 60_000));
        assert_eq!(parse_duration("P"), None);
        assert_eq!(parse_duration("PT"), None);
        assert_eq!(parse_duration("PT1D"), None);
        assert_eq!(parse_duration("1H"), None);
    }

    /// Nor does an invitation or its answer name people with spaces only
    /// (#1519).
    #[test]
    fn a_blank_name_stays_out_of_an_invitation_and_its_answer() {
        let blank = |email: &str| Address {
            name: Some("  ".into()),
            email: email.into(),
        };
        let ana = blank("ana@example.com");
        let request = build_request_ics(&InviteSpec {
            uid: "a@example.com",
            sequence: 0,
            summary: "Plan",
            description: None,
            location: None,
            join_url: None,
            organizer: &blank("bo@example.com"),
            attendees: std::slice::from_ref(&ana),
            starts_at_ms: 1_784_124_000_000,
            ends_at_ms: 1_784_127_600_000,
            dtstamp_ms: 1_784_000_000_000,
        });
        let reply = build_reply_ics(&ReplySpec {
            invitation: None,
            uid: "a@example.com",
            recurrence_id_ms: None,
            all_day: false,
            sequence: 0,
            summary: None,
            organizer: "bo@example.com",
            attendee: &ana,
            sent_by: None,
            partstat: "ACCEPTED",
            comment: None,
            dtstamp_ms: 1_784_000_000_000,
        });
        assert!(!request.contains("CN="), "{request}");
        assert!(!reply.contains("CN="), "{reply}");
    }

    #[test]
    fn request_roundtrips_through_parser() {
        let organizer = Address {
            name: Some("Dean".into()),
            email: "bd@northbeam.com".into(),
        };
        let attendees = vec![
            Address {
                name: Some("Bob, Jr.".into()),
                email: "bob@example.com".into(),
            },
            Address {
                name: None,
                email: "carol@example.com".into(),
            },
        ];
        let ics = build_request_ics(&InviteSpec {
            uid: "abc-123@flectar-mail",
            sequence: 0,
            summary: "Planning; H2, kickoff",
            description: Some("Line one\nline two"),
            location: Some("Room 9"),
            join_url: Some("https://meet.google.com/xyz"),
            organizer: &organizer,
            attendees: &attendees,
            starts_at_ms: 1_784_124_000_000,
            ends_at_ms: 1_784_127_600_000,
            dtstamp_ms: 1_784_000_000_000,
        });
        let evs = parse_ics(&ics);
        assert_eq!(evs.len(), 1);
        let ev = &evs[0];
        assert_eq!(ev.method.as_deref(), Some("REQUEST"));
        assert_eq!(ev.uid, "abc-123@flectar-mail");
        assert_eq!(ev.summary.as_deref(), Some("Planning; H2, kickoff"));
        assert_eq!(ev.location.as_deref(), Some("Room 9"));
        assert_eq!(ev.organizer.as_deref(), Some("bd@northbeam.com"));
        assert_eq!(ev.starts_at_ms, 1_784_124_000_000);
        assert_eq!(ev.ends_at_ms, Some(1_784_127_600_000));
        assert_eq!(ev.join_url.as_deref(), Some("https://meet.google.com/xyz"));
        assert_eq!(ev.attendees.len(), 2);
        assert_eq!(ev.attendees[0].name.as_deref(), Some("Bob, Jr."));
        assert_eq!(ev.attendees[0].partstat.as_deref(), Some("NEEDS-ACTION"));
        // every line respects the 75-octet cap
        for line in ics.lines() {
            assert!(line.len() <= 75, "line too long: {line}");
        }
    }

    const INVITATION: &str = "BEGIN:VCALENDAR\r\nPRODID:-//Example//EN\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VTIMEZONE\r\nTZID:Asia/Tokyo\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0900\r\nTZOFFSETTO:+0900\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:weekly-1@example.com\r\nSEQUENCE:3\r\nDTSTAMP:20261101T080000Z\r\nDTSTART;TZID=Europe/Madrid:20261102T100000\r\nDTEND;TZID=Europe/Madrid:20261102T110000\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Weekly sync\r\nLOCATION:Room 4\r\nDESCRIPTION:A long agenda\r\nORGANIZER;CN=Alice;SCHEDULE-AGENT=SERVER:mailto:alice@example.com\r\nATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@example.com\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:weekly-1@example.com\r\nRECURRENCE-ID;TZID=Europe/Madrid:20261109T100000\r\nSEQUENCE:4\r\nDTSTART;TZID=Europe/Madrid:20261109T120000\r\nDTEND;TZID=Europe/Madrid:20261109T130000\r\nSUMMARY:Weekly sync (moved)\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn bob() -> Address {
        Address {
            name: Some("Bob".into()),
            email: "BOB@example.com".into(),
        }
    }

    fn answer<'a>(invitation: Option<&'a str>, attendee: &'a Address) -> ReplySpec<'a> {
        ReplySpec {
            invitation,
            uid: "weekly-1@example.com",
            recurrence_id_ms: None,
            all_day: false,
            sequence: 3,
            summary: Some("Weekly sync"),
            organizer: "alice@example.com",
            attendee,
            sent_by: None,
            partstat: "ACCEPTED",
            comment: None,
            dtstamp_ms: 1_794_000_000_000,
        }
    }

    fn unfolded(ics: &str) -> Vec<String> {
        unfold(ics).into_iter().map(Cow::into_owned).collect()
    }

    #[test]
    fn a_reply_repeats_the_invitation_and_answers_for_one_attendee() {
        let me = bob();
        let ics = build_reply_ics(&ReplySpec {
            comment: Some("See you there"),
            ..answer(Some(INVITATION), &me)
        });
        let lines = unfolded(&ics);
        let has = |line: &str| lines.iter().any(|l| l == line);
        assert!(has("METHOD:REPLY"));
        assert!(has("UID:weekly-1@example.com"));
        assert!(has("SEQUENCE:3"));
        // The organizer's own times, in their zone, with that zone.
        assert!(has("DTSTART;TZID=Europe/Madrid:20261102T100000"));
        assert!(has("TZID:Europe/Madrid"));
        assert!(
            !has("TZID:Asia/Tokyo"),
            "zones the reply doesn't use stay out"
        );
        assert!(has("ORGANIZER;CN=Alice:mailto:alice@example.com"));
        assert!(has(
            "ATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:bob@example.com"
        ));
        assert!(has("COMMENT:See you there"));
        assert!(has(&format!("DTSTAMP:{}", fmt_utc(1_794_000_000_000))));
        let attendees = lines.iter().filter(|l| l.starts_with("ATTENDEE")).count();
        assert_eq!(attendees, 1, "only the attendee answering");
        for absent in [
            "RRULE",
            "DESCRIPTION",
            "BEGIN:VALARM",
            "RECURRENCE-ID",
            "SCHEDULE-AGENT",
        ] {
            assert!(!ics.contains(absent), "{absent} in:\n{ics}");
        }
        let ev = &parse_ics(&ics)[0];
        assert_eq!(ev.method.as_deref(), Some("REPLY"));
        assert_eq!(ev.attendees[0].partstat.as_deref(), Some("ACCEPTED"));
    }

    #[test]
    fn the_stored_form_drops_the_method_and_the_organizers_alarms() {
        let stored = stored_form(INVITATION);
        assert!(!stored.contains("METHOD"), "{stored}");
        assert!(!stored.contains("VALARM"), "{stored}");
        assert!(stored.contains("RRULE:FREQ=WEEKLY"));
        assert!(
            stored.contains("TZID:Asia/Tokyo"),
            "the rest stays as it was"
        );
        assert_eq!(
            parse_ics(&stored).len(),
            2,
            "the series and its moved occurrence"
        );
    }

    #[test]
    fn the_stored_form_drops_every_alarm_the_reminders_read() {
        const ALARM: &str = "ACTION:DISPLAY\r\nDESCRIPTION:Now\r\nTRIGGER:-PT1H\r\n";
        let no_alarms = alarms::EventAlarms::default();
        let invitation = |inside: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:plan@example.com\r\n\
                 DTSTART:20270104T090000Z\r\nSUMMARY:Planning\r\n{inside}END:VEVENT\r\n\
                 END:VCALENDAR\r\n"
            )
        };
        // However the alarm's lines are written, as long as the reminders
        // read them.
        let spellings = [
            format!("BEGIN:VALARM \r\n{ALARM}END:VALARM\r\n"),
            format!("BEGIN;X-A=1:VALARM\r\n{ALARM}END;X-A=1:VALARM\r\n"),
            format!("begin:valarm\r\n{ALARM}end:valarm\r\n"),
            format!(
                "BEGIN:VALARM\r\n{ALARM}BEGIN:VLOCATION\r\nUID:near\r\nEND:VLOCATION\r\n\
                 END:VALARM\r\n"
            ),
        ];
        for spelling in &spellings {
            let sent = invitation(spelling);
            assert!(alarms::parse(&sent).series.is_some(), "{sent}");
            let stored = stored_form(&sent);
            assert_eq!(alarms::parse(&stored), no_alarms, "{stored}");
            let events = parse_ics(&stored);
            assert_eq!(events.len(), 1, "{stored}");
            assert_eq!(events[0].summary.as_deref(), Some("Planning"));
        }
        // And wherever the reminders find it, even where the calendar's
        // components don't add up.
        let misplaced = [
            invitation(&format!(
                "BEGIN;X-A=1:X-NOTE\r\nEND:X-NOTE\r\nBEGIN:VALARM\r\n{ALARM}END:VALARM\r\n"
            )),
            invitation("").replace(
                "END:VCALENDAR",
                &format!(
                    "BEGIN:X-WRAP\r\nBEGIN:VEVENT\r\nUID:plan@example.com\r\n\
                     DTSTART:20270104T090000Z\r\nBEGIN:VALARM\r\n{ALARM}END:VALARM\r\n\
                     END:VEVENT\r\nEND:X-WRAP\r\nEND:VCALENDAR"
                ),
            ),
            format!(
                "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN;X-A=1:VEVENT\r\n\
                 UID:plan@example.com\r\nDTSTART:20270104T090000Z\r\nBEGIN:VALARM\r\n{ALARM}\
                 END:VALARM\r\nEND:VCALENDAR\r\n"
            ),
        ];
        for sent in &misplaced {
            assert!(alarms::parse(sent).series.is_some(), "{sent}");
            let stored = stored_form(sent);
            assert_eq!(alarms::parse(&stored), no_alarms, "{stored}");
        }
    }

    #[test]
    fn answering_on_a_server_changes_only_the_attendees_participation() {
        let answered = with_partstat(INVITATION, "BOB@example.com", "ACCEPTED").unwrap();
        let lines = unfolded(&answered);
        let bob: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("ATTENDEE") && line.ends_with("bob@example.com"))
            .collect();
        assert_eq!(
            bob,
            [
                "ATTENDEE;CN=\"Doe, Bob\";ROLE=REQ-PARTICIPANT;RSVP=TRUE;PARTSTAT=ACCEPTED:mailto:bob@example.com",
                "ATTENDEE;RSVP=TRUE;PARTSTAT=ACCEPTED:mailto:bob@example.com",
            ],
            "in the series and its moved occurrence"
        );
        let unchanged =
            |line: &&String| !(line.starts_with("ATTENDEE") && line.ends_with("bob@example.com"));
        assert_eq!(
            lines.iter().filter(unchanged).collect::<Vec<_>>(),
            unfolded(&CalendarParts::parse(INVITATION).render())
                .iter()
                .filter(unchanged)
                .collect::<Vec<_>>(),
            "everything else is as the server sent it"
        );
        assert!(with_partstat(INVITATION, "nobody@example.com", "ACCEPTED").is_none());
    }

    #[test]
    fn a_copy_the_client_schedules_is_recognized() {
        assert!(!client_schedules(INVITATION));
        let stored = INVITATION.replace(
            "ORGANIZER;CN=Alice;SCHEDULE-AGENT=SERVER:",
            "ORGANIZER;CN=Alice;SCHEDULE-AGENT=CLIENT:",
        );
        assert!(client_schedules(&stored));
    }

    #[test]
    fn a_moved_occurrence_is_answered_with_its_own_details() {
        let me = bob();
        let moved = parse_ics(INVITATION)[1].recurrence_id_ms;
        let ics = build_reply_ics(&ReplySpec {
            recurrence_id_ms: moved,
            partstat: "DECLINED",
            ..answer(Some(INVITATION), &me)
        });
        let lines = unfolded(&ics);
        let has = |line: &str| lines.iter().any(|l| l == line);
        assert!(has("RECURRENCE-ID;TZID=Europe/Madrid:20261109T100000"));
        assert!(has("SEQUENCE:4"));
        assert!(has("DTSTART;TZID=Europe/Madrid:20261109T120000"));
        assert!(has("ATTENDEE;PARTSTAT=DECLINED:mailto:bob@example.com"));
    }

    #[test]
    fn an_occurrence_the_invitation_does_not_list_is_named_by_its_start() {
        let me = bob();
        let zoned = "DTSTART;TZID=Europe/Madrid:20261102T100000";
        for (start, third, named) in [
            (
                zoned,
                "20261116T090000Z",
                "RECURRENCE-ID;TZID=Europe/Madrid:20261116T100000",
            ),
            // In UTC it is on the day before.
            (
                "DTSTART;TZID=Asia/Tokyo:20261102T080000",
                "20261115T230000Z",
                "RECURRENCE-ID;TZID=Asia/Tokyo:20261116T080000",
            ),
            (
                "DTSTART:20261102T090000Z",
                "20261116T090000Z",
                "RECURRENCE-ID:20261116T090000Z",
            ),
            // The calendar doesn't define this one.
            (
                "DTSTART;TZID=Europe/Lisbon:20261102T090000",
                "20261116T090000Z",
                "RECURRENCE-ID:20261116T090000Z",
            ),
        ] {
            let invitation = INVITATION.replace(zoned, start);
            let third = parse_dt(third).unwrap().0;
            let ics = build_reply_ics(&ReplySpec {
                recurrence_id_ms: Some(third),
                partstat: "DECLINED",
                ..answer(Some(&invitation), &me)
            });
            let lines = unfolded(&ics);
            let has = |line: &str| lines.iter().any(|l| l == line);
            assert!(has(named), "{named} in\n{ics}");
            let zone = named
                .strip_prefix("RECURRENCE-ID;TZID=")
                .map(|rest| rest.split_once(':').unwrap().0);
            for defined in ["Europe/Madrid", "Asia/Tokyo"] {
                assert_eq!(has(&format!("TZID:{defined}")), zone == Some(defined));
            }
            assert!(
                !ics.contains("DTSTART;") && !ics.contains(start),
                "the series' start isn't this occurrence's"
            );
            assert!(has("SEQUENCE:3"));

            // Answered once, the calendar has it on its own.
            let answered =
                with_occurrence_partstat(&invitation, third, "bob@example.com", "DECLINED", third)
                    .unwrap();
            let again = build_reply_ics(&ReplySpec {
                recurrence_id_ms: Some(third),
                ..answer(Some(&answered), &me)
            });
            assert!(
                unfolded(&again).iter().any(|line| line == named),
                "{named} in\n{again}"
            );
        }

        let ics = build_reply_ics(&ReplySpec {
            recurrence_id_ms: parse_dt("20261116").map(|(ms, _)| ms),
            all_day: true,
            ..answer(None, &me)
        });
        assert!(
            unfolded(&ics)
                .iter()
                .any(|l| l == "RECURRENCE-ID;VALUE=DATE:20261116")
        );
    }

    #[test]
    fn without_the_invitation_a_reply_names_only_the_event() {
        let me = bob();
        let ics = build_reply_ics(&ReplySpec {
            sent_by: Some("assistant@example.com"),
            ..answer(None, &me)
        });
        let lines = unfolded(&ics);
        let has = |line: &str| lines.iter().any(|l| l == line);
        assert!(has("UID:weekly-1@example.com"));
        assert!(has("SEQUENCE:3"));
        assert!(has("SUMMARY:Weekly sync"));
        assert!(has("ORGANIZER:mailto:alice@example.com"));
        assert!(has(
            "ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED;SENT-BY=\"mailto:assistant@example.com\":mailto:BOB@example.com"
        ));
        assert!(!ics.contains("DTSTART"), "no times it could get wrong");
    }

    const WEEKLY: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:weekly@example.com\r\nSEQUENCE:1\r\nDTSTAMP:20261101T080000Z\r\nDTSTART;TZID=Europe/Madrid:20261116T100000\r\nDTEND;TZID=Europe/Madrid:20261116T110000\r\nRRULE:FREQ=WEEKLY;COUNT=5\r\nSUMMARY:Weekly\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:me@test.dev\r\nBEGIN:VALARM\r\nTRIGGER:-PT15M\r\nACTION:DISPLAY\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn answer_of(event: &IcsEvent, email: &str) -> Option<String> {
        event
            .attendees
            .iter()
            .find(|attendee| attendee.email.eq_ignore_ascii_case(email))
            .and_then(|attendee| attendee.partstat.clone())
    }

    #[test]
    fn one_occurrence_is_answered_on_a_vevent_of_its_own() {
        // 10:00 in Madrid on 23 November is 09:00 UTC.
        let second = parse_dt("20261123T090000Z").unwrap().0;
        let now = parse_dt("20261110T120000Z").unwrap().0;
        let answered =
            with_occurrence_partstat(WEEKLY, second, "ME@test.dev", "DECLINED", now).unwrap();
        let events = parse_ics(&answered);
        assert_eq!(events.len(), 2);
        let (series, occurrence) = (&events[0], &events[1]);
        assert_eq!(series.recurrence_id_ms, None);
        assert_eq!(
            answer_of(series, "me@test.dev").as_deref(),
            Some("ACCEPTED")
        );
        assert_eq!(occurrence.recurrence_id_ms, Some(second));
        assert_eq!(
            (occurrence.starts_at_ms, occurrence.ends_at_ms),
            (second, Some(second + 3_600_000))
        );
        assert!(occurrence.rrule.is_none());
        assert_eq!(
            (occurrence.sequence, occurrence.summary.as_deref()),
            (1, Some("Weekly"))
        );
        assert_eq!(
            answer_of(occurrence, "me@test.dev").as_deref(),
            Some("DECLINED")
        );
        assert_eq!(
            answer_of(occurrence, "alice@example.com").as_deref(),
            Some("ACCEPTED")
        );
        for line in [
            "RECURRENCE-ID:20261123T090000Z",
            "DTSTART:20261123T090000Z",
            "DTEND:20261123T100000Z",
            "DTSTAMP:20261110T120000Z",
        ] {
            assert!(answered.contains(line), "{line} in {answered}");
        }
        assert_eq!(
            answered.matches("TRIGGER:-PT15M").count(),
            2,
            "its alarm too"
        );

        // Answering it again changes that VEVENT, adding none.
        let again =
            with_occurrence_partstat(&answered, second, "me@test.dev", "TENTATIVE", now).unwrap();
        let events = parse_ics(&again);
        assert_eq!(events.len(), 2);
        assert_eq!(
            answer_of(&events[0], "me@test.dev").as_deref(),
            Some("ACCEPTED")
        );
        assert_eq!(
            answer_of(&events[1], "me@test.dev").as_deref(),
            Some("TENTATIVE")
        );
        assert_eq!(
            with_occurrence_partstat(WEEKLY, second, "someone@else.dev", "ACCEPTED", now),
            None
        );
        assert_eq!(occurrence_start(&answered, second), Some(second));
        assert_eq!(stands_for(&answered), None);
    }

    #[test]
    fn an_occurrence_taken_out_of_its_series_is_lacking() {
        let rule = "RRULE:FREQ=WEEKLY;COUNT=5";
        let with = |dates: &str| WEEKLY.replace(rule, dates);
        let out = with(&format!(
            "{rule}\r\nEXDATE;TZID=Europe/Madrid:20261123T100000"
        ));
        let [second, third, never] = ["20261123T090000Z", "20261130T090000Z", "20261124T090000Z"]
            .map(|date| parse_dt(date).unwrap().0);
        assert!(!lacks_occurrence(WEEKLY, second));
        assert!(lacks_occurrence(&out, second));
        assert!(!lacks_occurrence(&out, third));
        assert!(lacks_occurrence(WEEKLY, never));
        // One that was answered before has a VEVENT of its own.
        let own = with_occurrence_partstat(WEEKLY, second, "me@test.dev", "DECLINED", 0);
        let own = own.unwrap().replace(rule, "RRULE:FREQ=WEEKLY;COUNT=1");
        assert!(!lacks_occurrence(&own, second));
        let cancelled = own.replacen("RECURRENCE-ID", "STATUS:CANCELLED\r\nRECURRENCE-ID", 1);
        assert!(lacks_occurrence(&cancelled, second));
        // Which dates these have can't be told here, by a rule that isn't
        // read or a list.
        for dates in [
            "RRULE:FREQ=WEEKLY;BYEASTER=1",
            "RDATE;TZID=Europe/Madrid:20261123T100000",
        ] {
            assert!(!lacks_occurrence(&with(dates), second), "{dates}");
        }
        // The organizer made it a single event.
        let once = WEEKLY.replace(&format!("{rule}\r\n"), "");
        assert!(lacks_occurrence(&once, second));
    }

    #[test]
    fn an_all_day_occurrence_is_named_by_its_date() {
        let daily = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:days@example.com\r\nDTSTAMP:20261101T080000Z\r\nDTSTART;VALUE=DATE:20261116\r\nDTEND;VALUE=DATE:20261117\r\nRRULE:FREQ=DAILY;COUNT=3\r\nORGANIZER:mailto:alice@example.com\r\nATTENDEE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let second = parse_dt("20261117").unwrap().0;
        let answered =
            with_occurrence_partstat(daily, second, "me@test.dev", "ACCEPTED", 0).unwrap();
        for line in [
            "RECURRENCE-ID;VALUE=DATE:20261117",
            "DTSTART;VALUE=DATE:20261117",
            "DTEND;VALUE=DATE:20261118",
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev",
        ] {
            assert!(answered.contains(line), "{line} in {answered}");
        }
        assert!(
            answered.contains("\r\nATTENDEE:mailto:me@test.dev\r\n"),
            "the series is left as it was"
        );
    }

    #[test]
    fn an_invitation_to_occurrences_alone_stands_for_the_first() {
        let moved = parse_dt("20261124T090000Z").unwrap().0;
        let occurrences = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x@example.com\r\nRECURRENCE-ID:20261130T090000Z\r\nDTSTART:20261130T090000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:x@example.com\r\nRECURRENCE-ID:20261123T090000Z\r\nDTSTART:20261124T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let first = parse_dt("20261123T090000Z").unwrap().0;
        assert_eq!(stands_for(occurrences), Some(first));
        assert_eq!(occurrence_start(occurrences, first), Some(moved));
        assert_eq!(stands_for(WEEKLY), None);
    }

    #[test]
    fn guests_are_read_with_who_tells_them() {
        let calendar = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:g@example.com\r\n\
            DTSTART:20261210T090000Z\r\nRRULE:FREQ=WEEKLY\r\nORGANIZER:mailto:me@example.com\r\n\
            ATTENDEE;CN=\"Doe, Ann\";PARTSTAT=ACCEPTED:mailto:ann@example.com\r\n\
            ATTENDEE;SCHEDULE-AGENT=CLIENT:MAILTO:Bob@example.com\r\n\
            ATTENDEE;SCHEDULE-AGENT=NONE:mailto:carol@example.com\r\n\
            ATTENDEE;CUTYPE=ROOM:urn:uuid:room-4\r\nBEGIN:VALARM\r\n\
            ATTENDEE:mailto:alarm@example.com\r\nEND:VALARM\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:g@example.com\r\nRECURRENCE-ID:20261217T090000Z\r\n\
            DTSTART:20261217T100000Z\r\nATTENDEE:mailto:ANN@example.com\r\n\
            ATTENDEE:mailto:dan@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let guests: Vec<_> = invitees(calendar)
            .into_iter()
            .map(|guest| (guest.address.email, guest.address.name, guest.agent))
            .collect();
        assert_eq!(
            guests,
            [
                (
                    "ann@example.com".to_owned(),
                    Some("Doe, Ann".to_owned()),
                    ScheduleAgent::Server
                ),
                ("Bob@example.com".to_owned(), None, ScheduleAgent::Client),
                ("carol@example.com".to_owned(), None, ScheduleAgent::None),
                ("dan@example.com".to_owned(), None, ScheduleAgent::Server),
            ]
        );
    }

    #[test]
    fn each_guest_is_sent_the_events_they_are_invited_to() {
        let calendar = "BEGIN:VCALENDAR\r\nPRODID:-//Example//EN\r\nVERSION:2.0\r\n\
            BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
            TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
            BEGIN:VEVENT\r\nUID:w@example.com\r\nSEQUENCE:3\r\n\
            DTSTART;TZID=Europe/Madrid:20261207T100000\r\nRRULE:FREQ=WEEKLY\r\n\
            ORGANIZER;SCHEDULE-AGENT=SERVER:mailto:me@example.com\r\n\
            ATTENDEE;PARTSTAT=ACCEPTED;SCHEDULE-STATUS=2.0:mailto:ann@example.com\r\n\
            ATTENDEE:mailto:bob@example.com\r\nX-MOZ-LASTACK:20261207T090000Z\r\n\
            BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
            BEGIN:VEVENT\r\nUID:w@example.com\r\n\
            RECURRENCE-ID;TZID=Europe/Madrid:20261214T100000\r\nSEQUENCE:4\r\n\
            DTSTART;TZID=Europe/Madrid:20261214T120000\r\nORGANIZER:mailto:me@example.com\r\n\
            ATTENDEE:mailto:ann@example.com\r\nATTENDEE:mailto:carol@example.com\r\n\
            END:VEVENT\r\nEND:VCALENDAR\r\n";
        // Ann is invited to all of it.
        let ann = invitation_for(calendar, "REQUEST", "ANN@example.com").unwrap();
        assert!(ann.contains("METHOD:REQUEST"), "{ann}");
        assert_eq!(ann.matches("BEGIN:VEVENT").count(), 2, "{ann}");
        assert!(
            ann.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:ann@example.com"),
            "{ann}"
        );
        assert!(ann.contains("ORGANIZER:mailto:me@example.com"), "{ann}");
        for gone in ["SCHEDULE-", "VALARM", "X-MOZ-LASTACK", "EXDATE"] {
            assert!(!ann.contains(gone), "{gone}: {ann}");
        }
        // Bob to the series, but not to the occurrence he was taken off.
        let bob = invitation_for(calendar, "REQUEST", "bob@example.com").unwrap();
        assert_eq!(bob.matches("BEGIN:VEVENT").count(), 1, "{bob}");
        assert!(
            bob.contains("EXDATE;TZID=Europe/Madrid:20261214T100000\r\nEND:VEVENT"),
            "{bob}"
        );
        assert!(bob.contains("TZID:Europe/Madrid"), "{bob}");
        // Carol to that occurrence alone.
        let carol = invitation_for(calendar, "REQUEST", "carol@example.com").unwrap();
        assert_eq!(carol.matches("BEGIN:VEVENT").count(), 1, "{carol}");
        assert!(
            carol.contains("RECURRENCE-ID;TZID=Europe/Madrid:20261214T100000"),
            "{carol}"
        );
        assert!(!carol.contains("RRULE"), "{carol}");
        assert_eq!(invitation_for(calendar, "REQUEST", "dan@example.com"), None);
    }

    #[test]
    fn combined_calendars_hold_every_event_and_each_zone_once() {
        let zone = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";
        let occurrence = |day: u32| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//{day}//EN\r\n{zone}BEGIN:VEVENT\r\nUID:series@test\r\nRECURRENCE-ID;TZID=Europe/Berlin:202601{day:02}T100000\r\nDTSTART;TZID=Europe/Berlin:202601{day:02}T110000\r\nSUMMARY:Day {day}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let (first, second) = (occurrence(5), occurrence(12));
        let merged = combined([first.as_str(), second.as_str()]).unwrap();

        assert_eq!(merged.matches("BEGIN:VTIMEZONE").count(), 1);
        assert!(merged.find("END:VTIMEZONE") < merged.find("BEGIN:VEVENT"));
        assert!(merged.contains("PRODID:-//Test//5//EN"));
        assert!(!merged.contains("PRODID:-//Test//12//EN"));
        let summaries: Vec<_> = parse_ics(&merged)
            .into_iter()
            .map(|event| event.summary.unwrap_or_default())
            .collect();
        assert_eq!(summaries, ["Day 5", "Day 12"]);
        assert_eq!(combined([first.as_str()]).as_deref(), Some(first.as_str()));
        assert_eq!(combined(std::iter::empty()), None);
    }
}
