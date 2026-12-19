//! The reminders in an event's iCalendar text (VALARM, RFC 5545 §3.6.6):
//! the alarms that show a message or play a sound, when each goes off, and
//! what the user did with them on another device: dismissed (RFC 9074 §6)
//! or snoozed (§7), or the same in Thunderbird, which keeps its own marks
//! on the event (X-MOZ-LASTACK, X-MOZ-SNOOZE-TIME).

use std::borrow::Cow;

use super::{param, parse_dt, parse_duration, parse_vtimezones, resolve_dt, split_prop, unfold};

/// How many times an alarm may go off again after the first. RFC 5545 sets
/// no limit; this keeps a malformed one from reminding all day.
const MAX_REPEAT: u32 = 10;
/// The furthest ahead of its event a reminder can be chosen, in minutes:
/// four weeks, as Google Calendar allows.
pub const MAX_LEAD_MINUTES: i64 = 4 * 7 * 24 * 60;

/// When an alarm goes off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// This many milliseconds after the occurrence starts, before it when
    /// negative.
    Start(i64),
    /// This many milliseconds after the occurrence ends.
    End(i64),
    /// At this instant.
    At(i64),
}

impl Trigger {
    /// When it goes off for an occurrence from `start` to `end`.
    fn at(self, start: i64, end: i64) -> i64 {
        match self {
            Trigger::Start(offset) => start.saturating_add(offset),
            Trigger::End(offset) => end.saturating_add(offset),
            Trigger::At(at) => at,
        }
    }
}

/// An alarm that shows a message or plays a sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alarm {
    pub trigger: Trigger,
    /// How many more times it goes off after the first, `every`
    /// milliseconds apart.
    pub repeat: u32,
    pub every: i64,
    /// When it was last dismissed on a device that writes so
    /// (ACKNOWLEDGED): it is done for whatever went off by then.
    pub acknowledged: Option<i64>,
    /// It brings back a reminder snoozed on another device (RFC 9074 §7),
    /// so it is none of the reminders people choose.
    pub snooze: bool,
    /// When Thunderbird snoozed its occurrence until: it goes off no
    /// earlier.
    pub snoozed_until: Option<i64>,
}

impl Alarm {
    /// An alarm `minutes` before the start.
    pub fn before_start(minutes: i64) -> Self {
        Self {
            trigger: Trigger::Start(minutes.saturating_mul(-60_000)),
            repeat: 0,
            every: 0,
            acknowledged: None,
            snooze: false,
            snoozed_until: None,
        }
    }

    /// When it first goes off for an occurrence from `start` to `end`.
    pub fn first(&self, start: i64, end: i64) -> i64 {
        let at = self.trigger.at(start, end);
        self.snoozed_until.map_or(at, |until| at.max(until))
    }

    /// When it goes off again after `after`, having first gone off at
    /// `first`, if it repeats that late.
    pub fn again_after(&self, first: i64, after: i64) -> Option<i64> {
        (1..=i64::from(self.repeat))
            .map(|times| first.saturating_add(times.saturating_mul(self.every)))
            .find(|&at| at > after)
    }

    /// Whether it was dismissed after it first went off at `first`.
    pub fn acknowledged_after(&self, first: i64) -> bool {
        self.acknowledged.is_some_and(|at| at >= first)
    }

    /// How many minutes before the start it goes off, when it is a
    /// reminder as people choose them: by the start, at it or before, in
    /// whole minutes, and no further ahead than [`MAX_LEAD_MINUTES`].
    pub fn lead_minutes(&self) -> Option<i64> {
        match self.trigger {
            Trigger::Start(offset) if offset <= 0 && offset % 60_000 == 0 => {
                Some(-offset / 60_000).filter(|&minutes| minutes <= MAX_LEAD_MINUTES)
            }
            _ => None,
        }
    }
}

/// What one VALARM does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AlarmKind {
    /// It reminds here (see [`parse`]).
    Reminds(Alarm),
    /// Nothing (ACTION:NONE): what Apple's calendars write for "None".
    Nothing,
    /// Something else, such as sending mail.
    Other,
}

/// What the VALARM in `lines`, from its BEGIN to its END, does.
pub(crate) fn kind_of(lines: &[String]) -> AlarmKind {
    let mut draft = Draft::default();
    let mut depth = 0usize;
    for line in lines {
        let Some((key, params, value)) = split_prop(line) else {
            continue;
        };
        match key.as_str() {
            "BEGIN" => depth += 1,
            "END" => depth = depth.saturating_sub(1),
            _ if depth == 1 => draft.read(&key, &params, value),
            _ => {}
        }
    }
    if draft.action.as_deref() == Some("NONE") {
        return AlarmKind::Nothing;
    }
    draft.finish().map_or(AlarmKind::Other, AlarmKind::Reminds)
}

/// The alarms of an event's VEVENTs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventAlarms {
    /// The alarms of the series, or of the event when it doesn't repeat.
    /// `None` when its VEVENT has no VALARM; empty when its alarms only do
    /// something else, such as send mail, or nothing (ACTION:NONE, which
    /// Apple's calendars write for "None").
    pub series: Option<Vec<Alarm>>,
    /// The alarms of each occurrence whose own VEVENT has a VALARM, by its
    /// RECURRENCE-ID.
    pub occurrences: Vec<(i64, Vec<Alarm>)>,
    /// The snoozes among the series' alarms that tell which occurrence they
    /// bring back (see [`SeriesSnooze`]).
    series_snoozes: Vec<SeriesSnooze>,
    /// When Thunderbird last dismissed or snoozed a reminder of the event
    /// (X-MOZ-LASTACK on the series): every alarm of every occurrence that
    /// went off by then is done, as Thunderbird reads it.
    last_ack: Option<i64>,
    /// Until when Thunderbird snoozed the event's reminders: those of the
    /// event that doesn't repeat (X-MOZ-SNOOZE-TIME), or of one occurrence,
    /// by its RECURRENCE-ID (X-MOZ-SNOOZE-TIME-<microseconds>).
    snoozes: Vec<(Option<i64>, i64)>,
}

impl EventAlarms {
    /// The alarms of the occurrence that `original` names (its
    /// RECURRENCE-ID), or of the event when it doesn't repeat. `None` when
    /// it has no VALARM.
    ///
    /// An occurrence whose own VEVENT has no VALARM keeps the series'
    /// alarms: RFC 5545 makes such a VEVENT whole, but calendars that move
    /// one occurrence don't all copy the alarms over, and a missed meeting
    /// costs more than one reminder too many. The series' alarms at a set
    /// time go off once, not for every occurrence, so occurrences leave
    /// them out, but for a snooze of one of the series' reminders, given
    /// the occurrence's start and end in `span`: it brings that reminder
    /// back for the occurrence it was snoozed for (see [`SeriesSnooze`]).
    /// What Thunderbird did with the reminders applies to each.
    pub fn of(&self, original: Option<i64>, span: Option<(i64, i64)>) -> Option<Vec<Alarm>> {
        let alarms = match original {
            None => self.series.clone(),
            Some(original) => match self
                .occurrences
                .iter()
                .find(|(at, _)| same_occurrence(*at, original))
            {
                Some((_, alarms)) => Some(alarms.clone()),
                None => self.series.as_ref().map(|alarms| {
                    let snoozes = self
                        .series_snoozes
                        .iter()
                        .filter(move |snooze| span.is_some_and(|span| snooze.is_for(span)));
                    alarms
                        .iter()
                        .filter(|alarm| !matches!(alarm.trigger, Trigger::At(_)))
                        .copied()
                        .chain(snoozes.map(|snooze| snooze.alarm))
                        .collect()
                }),
            },
        };
        let snoozed_until = self
            .snoozes
            .iter()
            .find(|(at, _)| match (*at, original) {
                (None, None) => true,
                (Some(at), Some(original)) => same_occurrence(at, original),
                _ => false,
            })
            .map(|&(_, until)| until);
        alarms.map(|alarms| {
            alarms
                .into_iter()
                .map(|alarm| Alarm {
                    acknowledged: alarm.acknowledged.max(self.last_ack),
                    snoozed_until,
                    ..alarm
                })
                .collect()
        })
    }
}

/// Whether two RECURRENCE-IDs name the same occurrence.
fn same_occurrence(left: i64, right: i64) -> bool {
    (left - right).abs() < 60_000
}

/// A snooze of one of the series' reminders (RFC 9074 §7), kept with the
/// series' alarms, as a JMAP server keeps any (JMAP Calendars §6.3): the
/// alarm that brings the reminder back, and what tells the occurrence it
/// brings back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SeriesSnooze {
    alarm: Alarm,
    /// When the reminder it snoozes goes off for each occurrence.
    snoozes: Trigger,
    /// When that reminder was snoozed: its ACKNOWLEDGED.
    snoozed_at: i64,
}

impl SeriesSnooze {
    /// Whether it is for the occurrence from `start` to `end`: one that the
    /// reminder had gone off for, and that wasn't over, when it was
    /// snoozed. A reminder far enough ahead to have gone off for several
    /// occurrences by then comes back for each, as nothing tells which one
    /// it was.
    fn is_for(&self, (start, end): (i64, i64)) -> bool {
        self.snoozes.at(start, end) <= self.snoozed_at && self.snoozed_at < end
    }
}

/// The snoozes among a series' `alarms`, whose UIDs `ids` gives, that tell
/// their occurrence (see [`SeriesSnooze`]): of a reminder that goes off by
/// each occurrence's start or end, and that was dismissed.
fn series_snoozes(alarms: &[Alarm], ids: &[AlarmIds]) -> Vec<SeriesSnooze> {
    alarms
        .iter()
        .zip(ids)
        .filter_map(|(alarm, (_, snoozed))| {
            if !matches!(alarm.trigger, Trigger::At(_)) {
                return None;
            }
            let snoozed = snoozed.as_deref()?;
            let original = ids
                .iter()
                .position(|(uid, _)| uid.as_deref() == Some(snoozed))
                .map(|index| alarms[index])?;
            if matches!(original.trigger, Trigger::At(_)) {
                return None;
            }
            Some(SeriesSnooze {
                alarm: *alarm,
                snoozes: original.trigger,
                snoozed_at: original.acknowledged?,
            })
        })
        .collect()
}

/// A VEVENT being read: its RECURRENCE-ID, its alarms once it has a VALARM,
/// with the UIDs that tie each snooze to the alarm it snoozes, and
/// Thunderbird's marks.
#[derive(Default)]
struct EventDraft {
    recurrence_id: Option<i64>,
    alarms: Option<Vec<Alarm>>,
    ids: Vec<AlarmIds>,
    last_ack: Option<i64>,
    snoozes: Vec<(Option<i64>, i64)>,
}

/// An alarm's UID, and the UID of the alarm it snoozes, if it is a snooze.
type AlarmIds = (Option<String>, Option<String>);

impl EventDraft {
    fn push(&mut self, alarm: Draft) {
        let ids = (alarm.uid.clone(), alarm.snoozes.clone());
        let alarms = self.alarms.get_or_insert_with(Vec::new);
        if let Some(done) = alarm.finish() {
            alarms.push(done);
            self.ids.push(ids);
        }
    }

    /// Thunderbird's snooze of the event (`suffix` empty) or of the
    /// occurrence whose RECURRENCE-ID `suffix` gives in microseconds.
    fn read_moz_snooze(&mut self, suffix: &str, value: &str) {
        let Some((until, _)) = parse_dt(value) else {
            return;
        };
        let occurrence = match suffix.strip_prefix('-') {
            None if suffix.is_empty() => None,
            Some(micros) => match micros.parse::<i64>() {
                Ok(micros) => Some(micros / 1_000),
                Err(_) => return,
            },
            None => return,
        };
        self.snoozes.push((occurrence, until));
    }

    /// Keep what was read. Thunderbird keeps its marks on the series' VEVENT
    /// only, and reads them only there.
    fn finish(mut self, found: &mut EventAlarms) {
        if let Some(alarms) = self.alarms.as_mut() {
            end_finished_snoozes(alarms, &self.ids);
        }
        match self.recurrence_id {
            Some(original) => {
                if let Some(alarms) = self.alarms {
                    found.occurrences.push((original, alarms));
                }
            }
            None if found.series.is_none() => {
                if let Some(alarms) = self.alarms.as_deref() {
                    found.series_snoozes = series_snoozes(alarms, &self.ids);
                }
                found.series = self.alarms;
                found.last_ack = self.last_ack;
                found.snoozes = self.snoozes;
            }
            None => {}
        }
    }
}

/// A snooze is over once the alarm it snoozes was dismissed at or after it
/// went off, as calendars that end a snooze by dismissing the original
/// leave it (RFC 9074 §7).
fn end_finished_snoozes(alarms: &mut [Alarm], ids: &[AlarmIds]) {
    for index in 0..alarms.len() {
        let (Some(snoozed), Trigger::At(at)) = (&ids[index].1, alarms[index].trigger) else {
            continue;
        };
        let dismissed = ids
            .iter()
            .position(|(uid, _)| uid.as_deref() == Some(snoozed.as_str()))
            .and_then(|original| alarms[original].acknowledged)
            .filter(|&dismissed| dismissed >= at);
        if dismissed.is_some() {
            alarms[index].acknowledged = alarms[index].acknowledged.max(dismissed);
        }
    }
}

/// The alarms in the VEVENTs of `calendar`.
pub fn parse(calendar: &str) -> EventAlarms {
    let lines = unfold(calendar);
    let zones = parse_vtimezones(&lines);
    let mut found = EventAlarms::default();
    let mut event: Option<EventDraft> = None;
    // How many components are open inside it: 1 inside a VALARM, more
    // inside one of its own, such as a place (RFC 9073).
    let mut depth = 0usize;
    let mut alarm: Option<Draft> = None;
    for line in &lines {
        let Some((key, params, value)) = split_prop(line) else {
            continue;
        };
        let Some(current) = event.as_mut() else {
            if key == "BEGIN" && value.trim().eq_ignore_ascii_case("VEVENT") {
                event = Some(EventDraft::default());
                depth = 0;
            }
            continue;
        };
        match key.as_str() {
            "BEGIN" => {
                depth += 1;
                if depth == 1 && is_alarm(value) {
                    alarm = Some(Draft::default());
                    current.alarms.get_or_insert_with(Vec::new);
                }
            }
            "END" if depth > 0 => {
                if depth == 1
                    && let Some(done) = alarm.take()
                {
                    current.push(done);
                }
                depth -= 1;
            }
            "END" => {
                if let Some(done) = event.take() {
                    done.finish(&mut found);
                }
            }
            _ if depth == 1 => {
                if let Some(draft) = alarm.as_mut() {
                    draft.read(&key, &params, value);
                }
            }
            "RECURRENCE-ID" if depth == 0 => {
                current.recurrence_id =
                    resolve_dt(value, param(&params, "TZID"), &zones).map(|(at, _)| at);
            }
            "X-MOZ-LASTACK" if depth == 0 => {
                current.last_ack = parse_dt(value).map(|(at, _)| at);
            }
            _ if depth == 0 => {
                if let Some(suffix) = key.strip_prefix("X-MOZ-SNOOZE-TIME") {
                    current.read_moz_snooze(suffix, value);
                }
            }
            _ => {}
        }
    }
    found
}

/// Whether a BEGIN line's value, as [`split_prop`] gives it, opens a VALARM:
/// in any case and with space around it. [`parse`] and [`strip`] both go by
/// it, so that a calendar stripped of its alarms has none left to read.
fn is_alarm(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("VALARM")
}

/// Leave out of `lines`, the unfolded lines of a calendar or of one of its
/// components, every VALARM with the components it holds: each one
/// [`parse`] reads, however its BEGIN and END lines are written, and any
/// other, such as one outside an event.
pub(super) fn strip(lines: &mut Vec<String>) {
    // How deep in the alarm being left out: 1 in it, more in one of its
    // own components, such as a place (RFC 9074 §8).
    let mut depth = 0usize;
    lines.retain(|line| match split_prop(line) {
        Some((key, _, value)) if key == "BEGIN" && (depth > 0 || is_alarm(value)) => {
            depth += 1;
            false
        }
        Some((key, ..)) if key == "END" && depth > 0 => {
            depth -= 1;
            false
        }
        _ => depth == 0,
    });
}

/// A VALARM being read.
#[derive(Default)]
struct Draft {
    action: Option<String>,
    trigger: Option<Trigger>,
    repeat: u32,
    every: Option<i64>,
    acknowledged: Option<i64>,
    proximity: bool,
    uid: Option<String>,
    /// The UID of the alarm it snoozes (RELATED-TO;RELTYPE=SNOOZE).
    snoozes: Option<String>,
}

impl Draft {
    fn read(&mut self, key: &str, params: &[(String, Cow<'_, str>)], value: &str) {
        let value = value.trim();
        match key {
            "UID" => self.uid = Some(value.to_owned()),
            "RELATED-TO"
                if param(params, "RELTYPE")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("SNOOZE")) =>
            {
                self.snoozes = Some(value.to_owned());
            }
            "ACTION" => self.action = Some(value.to_ascii_uppercase()),
            "TRIGGER" => {
                let is = |name, expected: &str| {
                    param(params, name).is_some_and(|found| found.eq_ignore_ascii_case(expected))
                };
                self.trigger = if is("VALUE", "DATE-TIME") {
                    parse_dt(value).map(|(at, _)| Trigger::At(at))
                } else if is("RELATED", "END") {
                    parse_duration(value).map(Trigger::End)
                } else {
                    parse_duration(value).map(Trigger::Start)
                };
            }
            "REPEAT" => self.repeat = value.parse().unwrap_or(0),
            "DURATION" => self.every = parse_duration(value),
            "ACKNOWLEDGED" => self.acknowledged = parse_dt(value).map(|(at, _)| at),
            "PROXIMITY" => self.proximity = true,
            _ => {}
        }
    }

    /// The alarm, when it reminds here: one that sends mail or runs a
    /// program is for something else to carry out (RFC 5545 §3.8.6.1), and
    /// one that goes off on arriving somewhere or leaving goes by place, not
    /// time (RFC 9074 §8).
    fn finish(self) -> Option<Alarm> {
        if !matches!(self.action.as_deref(), Some("DISPLAY" | "AUDIO")) || self.proximity {
            return None;
        }
        let (repeat, every) = match self.every {
            Some(every) if every > 0 && self.repeat > 0 => (self.repeat.min(MAX_REPEAT), every),
            _ => (0, 0),
        };
        Some(Alarm {
            trigger: self.trigger?,
            repeat,
            every,
            acknowledged: self.acknowledged,
            snooze: self.snoozes.is_some(),
            snoozed_until: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;

    fn calendar(events: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
    }

    #[test]
    fn reads_the_alarms_that_show_or_sound() {
        let found = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261210T090000Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Soon\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER;RELATED=END:-PT5M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20261209T170000Z\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-P1D\r\nATTENDEE:mailto:me@example.com\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nPROXIMITY:DEPART\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:X-UNKNOWN\r\nTRIGGER:-PT2H\r\nEND:VALARM\r\n\
             END:VEVENT\r\n",
        ));
        let triggers: Vec<_> = found
            .series
            .unwrap()
            .into_iter()
            .map(|alarm| alarm.trigger)
            .collect();
        assert_eq!(
            triggers,
            [
                Trigger::Start(-15 * MINUTE),
                Trigger::End(-5 * MINUTE),
                Trigger::At(parse_dt("20261209T170000Z").unwrap().0),
            ]
        );
    }

    #[test]
    fn tells_no_alarms_from_alarms_that_remind_of_nothing() {
        let none = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261210T090000Z\r\nEND:VEVENT\r\n",
        ));
        assert_eq!(none.of(None, None), None);
        // What Apple's calendars write for "None".
        let silenced = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261210T090000Z\r\nBEGIN:VALARM\r\n\
             ACTION:NONE\r\nTRIGGER;VALUE=DATE-TIME:19760401T005545Z\r\nEND:VALARM\r\nEND:VEVENT\r\n",
        ));
        assert_eq!(silenced.of(None, None), Some(Vec::new()));
    }

    #[test]
    fn reads_repeats_and_acknowledgements() {
        let found = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261210T090000Z\r\n\
             BEGIN:VALARM\r\nUID:alarm-1\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nREPEAT:200\r\n\
             DURATION:PT2M\r\nACKNOWLEDGED:20261210T085100Z\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT30M\r\nREPEAT:2\r\nEND:VALARM\r\n\
             END:VEVENT\r\n",
        ));
        let alarms = found.series.unwrap();
        let start = parse_dt("20261210T090000Z").unwrap().0;
        let first = alarms[0].first(start, start);
        assert_eq!(first, start - 10 * MINUTE);
        assert_eq!(alarms[0].repeat, MAX_REPEAT);
        assert_eq!(
            alarms[0].again_after(first, first),
            Some(first + 2 * MINUTE)
        );
        assert_eq!(
            alarms[0].again_after(first, first + 20 * MINUTE),
            None,
            "it stops after ten repeats"
        );
        assert!(alarms[0].acknowledged_after(first));
        assert!(!alarms[0].acknowledged_after(first + 2 * MINUTE));
        // A repeat without a gap between is no repeat.
        assert_eq!((alarms[1].repeat, alarms[1].every), (0, 0));
    }

    #[test]
    fn tells_reminders_people_choose_from_other_alarms() {
        let kind = |text: &str| {
            kind_of(
                &unfold(&format!("BEGIN:VALARM\r\n{text}END:VALARM\r\n"))
                    .into_iter()
                    .map(Cow::into_owned)
                    .collect::<Vec<_>>(),
            )
        };
        let lead = |text: &str| match kind(text) {
            AlarmKind::Reminds(alarm) => alarm.lead_minutes(),
            other => panic!("{other:?}"),
        };
        assert_eq!(lead("ACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n"), Some(15));
        assert_eq!(lead("ACTION:AUDIO\r\nTRIGGER:PT0S\r\n"), Some(0));
        assert_eq!(
            lead("ACTION:DISPLAY\r\nTRIGGER:-P4W\r\n"),
            Some(MAX_LEAD_MINUTES)
        );
        assert_eq!(lead("ACTION:DISPLAY\r\nTRIGGER:-P5W\r\n"), None);
        assert_eq!(
            lead("ACTION:DISPLAY\r\nTRIGGER:PT5M\r\n"),
            None,
            "after it starts"
        );
        assert_eq!(lead("ACTION:DISPLAY\r\nTRIGGER:-PT90S\r\n"), None);
        assert_eq!(
            lead("ACTION:DISPLAY\r\nTRIGGER;RELATED=END:-PT5M\r\n"),
            None
        );
        assert_eq!(
            lead("ACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20261209T170000Z\r\n"),
            None
        );
        assert_eq!(
            kind("ACTION:NONE\r\nTRIGGER;VALUE=DATE-TIME:19760401T005545Z\r\n"),
            AlarmKind::Nothing
        );
        assert_eq!(kind("ACTION:EMAIL\r\nTRIGGER:-P1D\r\n"), AlarmKind::Other);
        // A place it goes off at, inside, isn't its trigger.
        assert_eq!(
            kind(
                "ACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nBEGIN:VLOCATION\r\nUID:x\r\n\
                 TRIGGER:-PT2H\r\nEND:VLOCATION\r\n"
            ),
            AlarmKind::Reminds(Alarm::before_start(60))
        );
    }

    #[test]
    fn an_occurrence_of_its_own_has_its_alarms_or_the_series() {
        let found = parse(&calendar(
            "BEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
             TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n\
             BEGIN:VEVENT\r\nUID:w\r\nDTSTART;TZID=Europe/Madrid:20261207T100000\r\nRRULE:FREQ=WEEKLY\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20261214T085000Z\r\nEND:VALARM\r\n\
             END:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:w\r\nRECURRENCE-ID;TZID=Europe/Madrid:20261214T100000\r\n\
             DTSTART;TZID=Europe/Madrid:20261214T120000\r\n\
             BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT1H\r\nBEGIN:VLOCATION\r\nUID:x\r\n\
             END:VLOCATION\r\nEND:VALARM\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:w\r\nRECURRENCE-ID;TZID=Europe/Madrid:20261221T100000\r\n\
             DTSTART;TZID=Europe/Madrid:20261221T110000\r\nEND:VEVENT\r\n",
        ));
        let moved = parse_dt("20261214T090000Z").unwrap().0;
        let later = parse_dt("20261221T090000Z").unwrap().0;
        let triggers = |original| {
            found
                .of(original, None)
                .unwrap()
                .into_iter()
                .map(|alarm| alarm.trigger)
                .collect::<Vec<_>>()
        };
        assert_eq!(triggers(Some(moved)), [Trigger::Start(-60 * MINUTE)]);
        // No VALARM of its own: the series' alarms, without the one at a set
        // time.
        assert_eq!(triggers(Some(later)), [Trigger::Start(-15 * MINUTE)]);
        assert_eq!(triggers(None).len(), 2);
    }

    #[test]
    fn a_snooze_from_another_device_reminds_until_its_alarm_is_dismissed() {
        let dismissed_at = |dismissed: &str| {
            parse(&calendar(&format!(
                "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261210T090000Z\r\n\
                 BEGIN:VALARM\r\nUID:first\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n\
                 ACKNOWLEDGED:{dismissed}\r\nEND:VALARM\r\n\
                 BEGIN:VALARM\r\nUID:again\r\nACTION:DISPLAY\r\n\
                 TRIGGER;VALUE=DATE-TIME:20261210T085500Z\r\n\
                 RELATED-TO;RELTYPE=SNOOZE:first\r\nEND:VALARM\r\n\
                 BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20261210T080000Z\r\n\
                 RELATED-TO:first\r\nEND:VALARM\r\n\
                 END:VEVENT\r\n"
            )))
            .series
            .unwrap()
        };
        let again = parse_dt("20261210T085500Z").unwrap().0;
        let snoozed = dismissed_at("20261210T085000Z");
        assert_eq!(
            snoozed.iter().map(|alarm| alarm.snooze).collect::<Vec<_>>(),
            [false, true, false],
            "only a snooze relation makes a snooze"
        );
        assert!(!snoozed[1].acknowledged_after(again));
        // Dismissed once it came back: the snooze is over too.
        assert!(dismissed_at("20261210T085600Z")[1].acknowledged_after(again));
    }

    #[test]
    fn a_snooze_kept_with_the_series_brings_back_the_occurrence_it_was_for() {
        // The 8th's reminder snoozed, as a JMAP server keeps it: with the
        // series' alarms. An alarm at a set time, snoozed too, isn't any
        // occurrence's.
        let found = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:w\r\nDTSTART:20261207T090000Z\r\nRRULE:FREQ=DAILY\r\n\
             BEGIN:VALARM\r\nUID:first\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n\
             ACKNOWLEDGED:20261208T084600Z\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nUID:again\r\nACTION:DISPLAY\r\n\
             TRIGGER;VALUE=DATE-TIME:20261208T085100Z\r\n\
             RELATED-TO;RELTYPE=SNOOZE:first\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nUID:set\r\nACTION:DISPLAY\r\n\
             TRIGGER;VALUE=DATE-TIME:20261208T080000Z\r\n\
             ACKNOWLEDGED:20261208T084600Z\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20261208T085200Z\r\n\
             RELATED-TO;RELTYPE=SNOOZE:set\r\nEND:VALARM\r\n\
             END:VEVENT\r\n",
        ));
        let day = |date: &str| parse_dt(&format!("{date}T090000Z")).unwrap().0;
        let triggers = |date: &str, span: bool| {
            let start = day(date);
            found
                .of(Some(start), span.then_some((start, start + HOUR)))
                .unwrap()
                .into_iter()
                .map(|alarm| alarm.trigger)
                .collect::<Vec<_>>()
        };
        let before = Trigger::Start(-15 * MINUTE);
        let again = Trigger::At(parse_dt("20261208T085100Z").unwrap().0);
        // It went off at 08:45 and was snoozed at 08:46.
        assert_eq!(triggers("20261208", true), [before, again]);
        // The 9th's goes off after that, and the 7th was over by then.
        assert_eq!(triggers("20261209", true), [before]);
        assert_eq!(triggers("20261207", true), [before]);
        // Without the occurrence's times there is no telling.
        assert_eq!(triggers("20261208", false), [before]);
        assert_eq!(found.of(None, None).unwrap().len(), 4);
    }

    #[test]
    fn reads_what_thunderbird_dismissed_and_snoozed() {
        let day = |date: &str| parse_dt(&format!("{date}T090000Z")).unwrap().0;
        let found = parse(&calendar(&format!(
            "BEGIN:VEVENT\r\nUID:w\r\nDTSTART:20261207T090000Z\r\nRRULE:FREQ=DAILY\r\n\
             X-MOZ-LASTACK:20261208T085000Z\r\n\
             X-MOZ-SNOOZE-TIME-{}:20261208T085500Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:w\r\nRECURRENCE-ID:20261209T090000Z\r\nDTSTART:20261209T100000Z\r\n\
             X-MOZ-LASTACK:20261209T095000Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n",
            day("20261208") * 1_000,
        )));
        let reminds = |original: i64, start: i64| {
            let alarm = found
                .of(Some(original), Some((start, start + HOUR)))
                .unwrap()[0];
            let first = alarm.first(start, start + HOUR);
            (first, !alarm.acknowledged_after(first))
        };
        // Dismissed in Thunderbird after it went off.
        assert_eq!(
            reminds(day("20261207"), day("20261207")),
            (day("20261207") - 15 * MINUTE, false)
        );
        // Snoozed there: it goes off again then.
        assert_eq!(
            reminds(day("20261208"), day("20261208")),
            (day("20261208") - 5 * MINUTE, true)
        );
        // Thunderbird reads its marks on the series only.
        let moved = day("20261209") + HOUR;
        assert_eq!(reminds(day("20261209"), moved), (moved - 15 * MINUTE, true));
        assert_eq!(
            reminds(day("20261210"), day("20261210")),
            (day("20261210") - 15 * MINUTE, true)
        );

        let single = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:n\r\nDTSTART:20261210T090000Z\r\n\
             X-MOZ-LASTACK:20261210T084600Z\r\nX-MOZ-SNOOZE-TIME:20261210T085100Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n",
        ));
        let alarm = single.of(None, None).unwrap()[0];
        let first = alarm.first(day("20261210"), day("20261210"));
        assert_eq!(first, day("20261210") - 9 * MINUTE);
        assert!(!alarm.acknowledged_after(first));
    }
}
