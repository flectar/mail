//! The reminders in an event's iCalendar text (VALARM, RFC 5545 §3.6.6):
//! the alarms that show a message or play a sound, when each goes off, and
//! the ones the user already dismissed on another device (RFC 9074 §6).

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
}

impl Alarm {
    /// An alarm `minutes` before the start.
    pub fn before_start(minutes: i64) -> Self {
        Self {
            trigger: Trigger::Start(minutes.saturating_mul(-60_000)),
            repeat: 0,
            every: 0,
            acknowledged: None,
        }
    }

    /// When it first goes off for an occurrence from `start` to `end`.
    pub fn first(&self, start: i64, end: i64) -> i64 {
        match self.trigger {
            Trigger::Start(offset) => start.saturating_add(offset),
            Trigger::End(offset) => end.saturating_add(offset),
            Trigger::At(at) => at,
        }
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
    /// them out.
    pub fn of(&self, original: Option<i64>) -> Option<Vec<Alarm>> {
        let Some(original) = original else {
            return self.series.clone();
        };
        if let Some((_, alarms)) = self
            .occurrences
            .iter()
            .find(|(at, _)| (at - original).abs() < 60_000)
        {
            return Some(alarms.clone());
        }
        self.series.as_ref().map(|alarms| {
            alarms
                .iter()
                .filter(|alarm| !matches!(alarm.trigger, Trigger::At(_)))
                .copied()
                .collect()
        })
    }
}

/// The alarms in the VEVENTs of `calendar`.
pub fn parse(calendar: &str) -> EventAlarms {
    let lines = unfold(calendar);
    let zones = parse_vtimezones(&lines);
    let mut found = EventAlarms::default();
    // The VEVENT being read: its RECURRENCE-ID, and its alarms once it has
    // a VALARM.
    let mut event: Option<(Option<i64>, Option<Vec<Alarm>>)> = None;
    // How many components are open inside it: 1 inside a VALARM, more
    // inside one of its own, such as a place (RFC 9073).
    let mut depth = 0usize;
    let mut alarm: Option<Draft> = None;
    for line in &lines {
        let Some((key, params, value)) = split_prop(line) else {
            continue;
        };
        let Some((recurrence_id, alarms)) = event.as_mut() else {
            if key == "BEGIN" && value.trim().eq_ignore_ascii_case("VEVENT") {
                event = Some((None, None));
                depth = 0;
            }
            continue;
        };
        match key.as_str() {
            "BEGIN" => {
                depth += 1;
                if depth == 1 && value.trim().eq_ignore_ascii_case("VALARM") {
                    alarm = Some(Draft::default());
                    alarms.get_or_insert_with(Vec::new);
                }
            }
            "END" if depth > 0 => {
                if depth == 1
                    && let Some(done) = alarm.take().and_then(Draft::finish)
                {
                    alarms.get_or_insert_with(Vec::new).push(done);
                }
                depth -= 1;
            }
            "END" => {
                if let Some((recurrence_id, alarms)) = event.take() {
                    match recurrence_id {
                        Some(original) => {
                            if let Some(alarms) = alarms {
                                found.occurrences.push((original, alarms));
                            }
                        }
                        None if found.series.is_none() => found.series = alarms,
                        None => {}
                    }
                }
            }
            _ if depth == 1 => {
                if let Some(draft) = alarm.as_mut() {
                    draft.read(&key, &params, value);
                }
            }
            "RECURRENCE-ID" if depth == 0 => {
                *recurrence_id =
                    resolve_dt(value, param(&params, "TZID"), &zones).map(|(at, _)| at);
            }
            _ => {}
        }
    }
    found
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
}

impl Draft {
    fn read(&mut self, key: &str, params: &[(String, Cow<'_, str>)], value: &str) {
        let value = value.trim();
        match key {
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;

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
        assert_eq!(none.of(None), None);
        // What Apple's calendars write for "None".
        let silenced = parse(&calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261210T090000Z\r\nBEGIN:VALARM\r\n\
             ACTION:NONE\r\nTRIGGER;VALUE=DATE-TIME:19760401T005545Z\r\nEND:VALARM\r\nEND:VEVENT\r\n",
        ));
        assert_eq!(silenced.of(None), Some(Vec::new()));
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
                .of(original)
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
}
