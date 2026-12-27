//! Recurrence expansion as RFC 5545 section 3.3.10 defines it: every
//! frequency from SECONDLY to YEARLY, with INTERVAL, COUNT, UNTIL, WKST and
//! every BYxxx part, BYSETPOS included. The rule's dates are added to by
//! RDATE and left out by EXDATE, and occurrences changed on their own
//! (RECURRENCE-ID) take their own times, all read from the raw VCALENDAR.
//! A rule this doesn't read (another calendar scale, say) gives None, and
//! callers show the series' first occurrence alone.
//!
//! The rule walks the wall-clock time of the event's start, in its own time
//! zone (see [`SeriesClock`]), so a weekly 09:00 meeting stays at 09:00
//! there across DST transitions, wherever this device is. All-day
//! expansion uses UTC civil dates, matching the database's timezone-neutral
//! DATE sentinel.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Weekday};

use crate::calendar::{SeriesClock, added_dates, parse_dt, parse_ics, repetition};

/// Cap one requested expansion window. This must be anchored to the visible
/// window, not DTSTART: otherwise an old birthday/anniversary master can never
/// produce an occurrence in the current year.
const MAX_HORIZON_MS: i64 = 548 * 86_400_000; // ~18 months
const MAX_CANDIDATES: usize = 100_000;
const MAX_OCCURRENCES: usize = 250;
/// The periods (years, months, weeks, days, hours, minutes or seconds) one
/// expansion walks at most, so that a rule that never matches, such as
/// February 30, stops. A rule with COUNT is walked from its start.
const MAX_PERIODS: usize = 1_000_000;
/// The starts one expansion makes at most, those before the window too,
/// so that a rule with many starts a day can't fill memory. A rule that
/// reaches it shows only the occurrences found before.
const MAX_WALLS: usize = 1_000_000;
/// The starts one expansion builds at most, those BYSETPOS drops too, so
/// that a rule keeping few of many starts a period stops. A rule that
/// reaches it shows only the occurrences found before.
const MAX_BUILT: usize = 10_000_000;
/// How far before the window a series without COUNT starts its walk, so that
/// an occurrence moved on its own from a little earlier still shows.
const LEAD_MS: i64 = 366 * 86_400_000;
/// The same lead for rules that repeat within a day.
const SUB_DAILY_LEAD_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Occurrence {
    pub start: i64,
    pub end: i64,
    /// The start the series gives it, which names it (its RECURRENCE-ID)
    /// also when it was moved on its own.
    pub original: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Freq {
    Secondly,
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// The rule's UNTIL, in the form it was written.
#[derive(Debug, Clone, Copy)]
enum Until {
    Instant(i64),
    Wall(NaiveDateTime),
    Date(NaiveDate),
}

#[derive(Debug, Clone)]
struct Rule {
    freq: Freq,
    interval: i64,
    count: Option<usize>,
    until: Option<Until>,
    by_month: Vec<u32>,
    by_week_no: Vec<i32>,
    by_year_day: Vec<i32>,
    by_month_day: Vec<i32>,
    /// (nth, weekday); nth 0 for every such weekday.
    by_day: Vec<(i32, Weekday)>,
    by_hour: Vec<u32>,
    by_minute: Vec<u32>,
    by_second: Vec<u32>,
    by_set_pos: Vec<i32>,
    week_start: Weekday,
}

fn weekday_of(s: &str) -> Option<Weekday> {
    match s {
        "MO" => Some(Weekday::Mon),
        "TU" => Some(Weekday::Tue),
        "WE" => Some(Weekday::Wed),
        "TH" => Some(Weekday::Thu),
        "FR" => Some(Weekday::Fri),
        "SA" => Some(Weekday::Sat),
        "SU" => Some(Weekday::Sun),
        _ => None,
    }
}

/// A list of numbers, each nonzero and at most `max` either way.
fn signed_list(value: &str, max: i32) -> Option<Vec<i32>> {
    value
        .split(',')
        .map(|item| {
            item.trim()
                .parse::<i32>()
                .ok()
                .filter(|n| *n != 0 && n.abs() <= max)
        })
        .collect()
}

/// A list of numbers, each from `min` to `max`.
fn unsigned_list(value: &str, min: u32, max: u32) -> Option<Vec<u32>> {
    value
        .split(',')
        .map(|item| {
            item.trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (min..=max).contains(n))
        })
        .collect()
}

/// One BYDAY entry, such as "TU", "2TU" or "-1FR".
fn by_day(token: &str) -> Option<(i32, Weekday)> {
    let token = token.trim().to_ascii_uppercase();
    if !token.is_ascii() || token.len() < 2 {
        return None;
    }
    let (nth, day) = token.split_at(token.len() - 2);
    let day = weekday_of(day)?;
    let nth = if nth.is_empty() {
        0
    } else {
        nth.parse::<i32>()
            .ok()
            .filter(|n| *n != 0 && n.abs() <= 53)?
    };
    Some((nth, day))
}

fn parse_until(value: &str) -> Option<Until> {
    if value.ends_with('Z') {
        parse_dt(value).map(|(ms, _)| Until::Instant(ms))
    } else if value.contains('T') {
        NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
            .ok()
            .map(Until::Wall)
    } else {
        NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .map(Until::Date)
    }
}

/// The rule `rrule`, or None when it has a part this doesn't read, a value
/// out of range, a part twice, or a part RFC 5545 rules out for its
/// frequency.
fn parse_rule(rrule: &str) -> Option<Rule> {
    let mut rule = Rule {
        freq: Freq::Weekly,
        interval: 1,
        count: None,
        until: None,
        by_month: Vec::new(),
        by_week_no: Vec::new(),
        by_year_day: Vec::new(),
        by_month_day: Vec::new(),
        by_day: Vec::new(),
        by_hour: Vec::new(),
        by_minute: Vec::new(),
        by_second: Vec::new(),
        by_set_pos: Vec::new(),
        week_start: Weekday::Mon,
    };
    let mut seen: Vec<String> = Vec::new();
    let mut saw_freq = false;
    for part in rrule.split(';') {
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let name = name.trim().to_ascii_uppercase();
        let value = value.trim();
        if seen.contains(&name) {
            return None;
        }
        seen.push(name.clone());
        match name.as_str() {
            "FREQ" => {
                saw_freq = true;
                rule.freq = match value.to_ascii_uppercase().as_str() {
                    "SECONDLY" => Freq::Secondly,
                    "MINUTELY" => Freq::Minutely,
                    "HOURLY" => Freq::Hourly,
                    "DAILY" => Freq::Daily,
                    "WEEKLY" => Freq::Weekly,
                    "MONTHLY" => Freq::Monthly,
                    "YEARLY" => Freq::Yearly,
                    _ => return None,
                };
            }
            "INTERVAL" => rule.interval = value.parse::<u32>().unwrap_or(1).max(1).into(),
            "COUNT" => rule.count = value.parse().ok(),
            "UNTIL" => rule.until = Some(parse_until(value)?),
            "WKST" => rule.week_start = weekday_of(&value.to_ascii_uppercase())?,
            // RFC 7529: only the Gregorian calendar, whose invalid dates
            // are left out.
            "RSCALE" if value.eq_ignore_ascii_case("GREGORIAN") => {}
            "SKIP" if value.eq_ignore_ascii_case("OMIT") => {}
            "BYMONTH" => rule.by_month = unsigned_list(value, 1, 12)?,
            "BYWEEKNO" => rule.by_week_no = signed_list(value, 53)?,
            "BYYEARDAY" => rule.by_year_day = signed_list(value, 366)?,
            "BYMONTHDAY" => rule.by_month_day = signed_list(value, 31)?,
            "BYDAY" => rule.by_day = value.split(',').map(by_day).collect::<Option<_>>()?,
            "BYHOUR" => rule.by_hour = unsigned_list(value, 0, 23)?,
            "BYMINUTE" => rule.by_minute = unsigned_list(value, 0, 59)?,
            // A leap second (60) has no place on this clock.
            "BYSECOND" => rule.by_second = unsigned_list(value, 0, 59)?,
            "BYSETPOS" => rule.by_set_pos = signed_list(value, 366)?,
            _ => return None,
        }
    }
    let freq = rule.freq;
    let nth = rule.by_day.iter().any(|(nth, _)| *nth != 0);
    let ruled_out = (!rule.by_week_no.is_empty() && freq != Freq::Yearly)
        || (!rule.by_year_day.is_empty()
            && matches!(freq, Freq::Daily | Freq::Weekly | Freq::Monthly))
        || (!rule.by_month_day.is_empty() && freq == Freq::Weekly)
        || (nth
            && !(freq == Freq::Monthly || (freq == Freq::Yearly && rule.by_week_no.is_empty())));
    (saw_freq && !ruled_out).then_some(rule)
}

fn days_in_year(year: i32) -> i32 {
    if NaiveDate::from_ymd_opt(year, 2, 29).is_some() {
        366
    } else {
        365
    }
}

fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

fn days_in_month(date: NaiveDate) -> i32 {
    let first = first_of_month(date);
    let next = first
        .checked_add_months(chrono::Months::new(1))
        .unwrap_or(first + Duration::days(31));
    (next - first).num_days() as i32
}

/// Whether the day number `value` of a span `len` days long is the `nth`
/// from its start (nth > 0) or from its end (nth < 0).
fn nth_of(nth: i32, value: i32, len: i32) -> bool {
    if nth > 0 {
        nth == value
    } else {
        len + 1 + nth == value
    }
}

/// The first day of week 1 of `year`: the first week, starting on
/// `week_start`, with at least four days in the year.
fn week_one(year: i32, week_start: Weekday) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(year, 1, 1)?;
    let offset = i64::from(
        (first.weekday().num_days_from_monday() + 7 - week_start.num_days_from_monday()) % 7,
    );
    Some(if offset <= 3 {
        first - Duration::days(offset)
    } else {
        first + Duration::days(7 - offset)
    })
}

fn epoch() -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or_default()
}

/// What one period of a rule makes.
struct Period {
    starts: Vec<NaiveDateTime>,
    /// The first unit worth walking to next, when the period's day, hour or
    /// minute is ruled out as a whole.
    skip_to: Option<i64>,
    /// The starts built before BYSETPOS.
    built: usize,
}

impl Rule {
    /// The rule with what it leaves to its start `start` filled in (RFC
    /// 5545 section 3.3.10): the day, and the time of day.
    fn anchored(mut self, start: NaiveDateTime) -> Self {
        if self.by_week_no.is_empty()
            && self.by_year_day.is_empty()
            && self.by_month_day.is_empty()
            && self.by_day.is_empty()
        {
            match self.freq {
                Freq::Yearly => {
                    if self.by_month.is_empty() {
                        self.by_month = vec![start.month()];
                    }
                    self.by_month_day = vec![start.day() as i32];
                }
                Freq::Monthly => self.by_month_day = vec![start.day() as i32],
                Freq::Weekly => self.by_day = vec![(0, start.weekday())],
                _ => {}
            }
        }
        if self.freq >= Freq::Daily && self.by_hour.is_empty() {
            self.by_hour = vec![start.hour()];
        }
        if self.freq >= Freq::Hourly && self.by_minute.is_empty() {
            self.by_minute = vec![start.minute()];
        }
        if self.freq >= Freq::Minutely && self.by_second.is_empty() {
            self.by_second = vec![start.second()];
        }
        for list in [&mut self.by_hour, &mut self.by_minute, &mut self.by_second] {
            list.sort_unstable();
            list.dedup();
        }
        self
    }

    /// The period `wall` falls in, as a count of the frequency's units: the
    /// year, the month since year 0, the day (of the week's first day, for a
    /// week) since 1970, or the hour, minute or second since 1970.
    fn unit_of(&self, wall: NaiveDateTime) -> i64 {
        let day = (wall.date() - epoch()).num_days();
        match self.freq {
            Freq::Yearly => i64::from(wall.year()),
            Freq::Monthly => i64::from(wall.year()) * 12 + i64::from(wall.month0()),
            Freq::Weekly => {
                let back = (wall.weekday().num_days_from_monday() + 7
                    - self.week_start.num_days_from_monday())
                    % 7;
                day - i64::from(back)
            }
            Freq::Daily => day,
            Freq::Hourly => day * 24 + i64::from(wall.hour()),
            Freq::Minutely => (day * 24 + i64::from(wall.hour())) * 60 + i64::from(wall.minute()),
            Freq::Secondly => {
                ((day * 24 + i64::from(wall.hour())) * 60 + i64::from(wall.minute())) * 60
                    + i64::from(wall.second())
            }
        }
    }

    /// Units from one period to the next.
    fn step(&self) -> i64 {
        if self.freq == Freq::Weekly {
            7 * self.interval
        } else {
            self.interval
        }
    }

    /// The first moment of the period `unit`.
    fn period_start(&self, unit: i64) -> Option<NaiveDateTime> {
        let day = |days: i64| {
            epoch()
                .checked_add_signed(Duration::try_days(days)?)
                .map(|date| date.and_time(chrono::NaiveTime::MIN))
        };
        match self.freq {
            Freq::Yearly => NaiveDate::from_ymd_opt(i32::try_from(unit).ok()?, 1, 1)
                .map(|date| date.and_time(chrono::NaiveTime::MIN)),
            Freq::Monthly => NaiveDate::from_ymd_opt(
                i32::try_from(unit.div_euclid(12)).ok()?,
                u32::try_from(unit.rem_euclid(12)).ok()? + 1,
                1,
            )
            .map(|date| date.and_time(chrono::NaiveTime::MIN)),
            Freq::Weekly | Freq::Daily => day(unit),
            Freq::Hourly => {
                day(unit.div_euclid(24))?.checked_add_signed(Duration::hours(unit.rem_euclid(24)))
            }
            Freq::Minutely => day(unit.div_euclid(1440))?
                .checked_add_signed(Duration::minutes(unit.rem_euclid(1440))),
            Freq::Secondly => day(unit.div_euclid(86_400))?
                .checked_add_signed(Duration::seconds(unit.rem_euclid(86_400))),
        }
    }

    /// Whether `date` passes the rule's day parts: BYMONTH, BYYEARDAY,
    /// BYMONTHDAY and BYDAY. Each limits, so where RFC 5545 has one expand
    /// a period that the others then limit, this keeps the days of the
    /// period that all of them allow. The entries of one part are a union.
    fn day_matches(&self, date: NaiveDate) -> bool {
        if !self.by_month.is_empty() && !self.by_month.contains(&date.month()) {
            return false;
        }
        if !self.by_year_day.is_empty() {
            let (day, len) = (date.ordinal() as i32, days_in_year(date.year()));
            if !self.by_year_day.iter().any(|nth| nth_of(*nth, day, len)) {
                return false;
            }
        }
        if !self.by_month_day.is_empty() {
            let (day, len) = (date.day() as i32, days_in_month(date));
            if !self.by_month_day.iter().any(|nth| nth_of(*nth, day, len)) {
                return false;
            }
        }
        if !self.by_day.is_empty() {
            // A numbered weekday counts within the month, or within the
            // year for a yearly rule without BYMONTH.
            let (first, len) = if self.freq == Freq::Yearly && self.by_month.is_empty() {
                (
                    NaiveDate::from_ymd_opt(date.year(), 1, 1).unwrap_or(date),
                    days_in_year(date.year()),
                )
            } else {
                (first_of_month(date), days_in_month(date))
            };
            let index = (date - first).num_days() as i32;
            let from_start = index / 7 + 1;
            let from_end = -((len - 1 - index) / 7 + 1);
            if !self.by_day.iter().any(|(nth, weekday)| {
                *weekday == date.weekday() && (*nth == 0 || *nth == from_start || *nth == from_end)
            }) {
                return false;
            }
        }
        true
    }

    /// The days of the period `unit` of a yearly, monthly, weekly or daily
    /// rule that it keeps.
    fn days(&self, unit: i64, first: NaiveDate) -> Option<Vec<NaiveDate>> {
        let (first, last, weeks) = match self.freq {
            Freq::Yearly if !self.by_week_no.is_empty() => {
                // The year's weeks, which may start in the year before and
                // end in the year after. A week across a year's end belongs
                // to the year its number counts in, which INTERVAL then
                // steps. RFC 5545 doesn't settle which year that is.
                let year = i32::try_from(unit).ok()?;
                let one = week_one(year, self.week_start)?;
                let next = week_one(year + 1, self.week_start)?;
                (
                    one,
                    next - Duration::days(1),
                    Some((one, (next - one).num_days() / 7)),
                )
            }
            Freq::Yearly => (first, first.with_month(12)?.with_day(31)?, None),
            Freq::Monthly => (
                first,
                first + Duration::days(i64::from(days_in_month(first)) - 1),
                None,
            ),
            Freq::Weekly => (first, first + Duration::days(6), None),
            _ => (first, first, None),
        };
        Some(
            first
                .iter_days()
                .take_while(|date| *date <= last)
                .filter(|date| {
                    weeks.is_none_or(|(one, count)| {
                        let week = (*date - one).num_days() / 7 + 1;
                        self.by_week_no
                            .iter()
                            .any(|nth| nth_of(*nth, week as i32, count as i32))
                    })
                })
                .filter(|date| self.day_matches(*date))
                .collect(),
        )
    }

    /// The starts the period `unit` makes, in order, BYSETPOS applied.
    fn period(&self, unit: i64) -> Option<Period> {
        let start = self.period_start(unit)?;
        let mut starts = Vec::new();
        if self.freq >= Freq::Daily {
            let days = self.days(unit, start.date())?;
            let per_day = self.by_hour.len() * self.by_minute.len() * self.by_second.len();
            // A period with more starts than one view may hold ends the walk.
            if days.len().saturating_mul(per_day) > MAX_CANDIDATES {
                self.reached("starts in one period");
                return None;
            }
            for date in days {
                for hour in &self.by_hour {
                    for minute in &self.by_minute {
                        for second in &self.by_second {
                            starts.extend(date.and_hms_opt(*hour, *minute, *second));
                        }
                    }
                }
            }
        } else {
            // A sub-daily period is one hour, minute or second, which the
            // day parts and the larger time parts limit.
            let date = start.date();
            if !self.day_matches(date) {
                let skip_to = Some(self.unit_of(date.succ_opt()?.and_time(chrono::NaiveTime::MIN)));
                return Some(Period {
                    starts,
                    skip_to,
                    built: 0,
                });
            }
            if !self.by_hour.is_empty() && !self.by_hour.contains(&start.hour()) {
                let skip_to =
                    Some(self.unit_of(start.with_minute(0)?.with_second(0)? + Duration::hours(1)));
                return Some(Period {
                    starts,
                    skip_to,
                    built: 0,
                });
            }
            if self.freq < Freq::Hourly
                && !self.by_minute.is_empty()
                && !self.by_minute.contains(&start.minute())
            {
                let skip_to = Some(self.unit_of(start.with_second(0)? + Duration::minutes(1)));
                return Some(Period {
                    starts,
                    skip_to,
                    built: 0,
                });
            }
            let minutes = if self.freq == Freq::Hourly {
                self.by_minute.clone()
            } else {
                vec![start.minute()]
            };
            let seconds = if self.freq == Freq::Secondly {
                let second = start.second();
                if self.by_second.is_empty() || self.by_second.contains(&second) {
                    vec![second]
                } else {
                    Vec::new()
                }
            } else {
                self.by_second.clone()
            };
            for minute in minutes {
                for second in &seconds {
                    starts.extend(
                        start
                            .with_minute(minute)
                            .and_then(|at| at.with_second(*second)),
                    );
                }
            }
        }
        let built = starts.len();
        if !self.by_set_pos.is_empty() {
            let len = starts.len() as i32;
            let mut kept: Vec<NaiveDateTime> = self
                .by_set_pos
                .iter()
                .filter_map(|pos| {
                    let index = if *pos > 0 { pos - 1 } else { len + pos };
                    (0..len).contains(&index).then(|| starts[index as usize])
                })
                .collect();
            kept.sort_unstable();
            kept.dedup();
            starts = kept;
        }
        Some(Period {
            starts,
            skip_to: None,
            built,
        })
    }

    /// The starts the rule makes after `start`, in order, up to `horizon`,
    /// walking from the period of `from` when given. Those from `shown` on
    /// count toward the cap on candidates.
    fn starts_after(
        &self,
        start: NaiveDateTime,
        from: Option<NaiveDateTime>,
        shown: NaiveDateTime,
        horizon: NaiveDateTime,
    ) -> Vec<NaiveDateTime> {
        let base = self.unit_of(start);
        let step = self.step();
        let mut k = from.map_or(0, |from| {
            ((self.unit_of(from) - base).div_euclid(step) - 1).max(0)
        });
        let mut out = Vec::new();
        let mut counted = 0;
        let mut built = 0usize;
        for _ in 0..MAX_PERIODS {
            let unit = base + k * step;
            let Some(period_start) = self.period_start(unit) else {
                return out;
            };
            // A year of weeks may start up to three days before its year.
            if period_start - Duration::days(7) > horizon {
                return out;
            }
            let Some(period) = self.period(unit) else {
                return out;
            };
            built += period.built;
            if built > MAX_BUILT {
                self.reached("starts built");
                return out;
            }
            for wall in period.starts {
                if wall <= start {
                    continue;
                }
                // With the start, COUNT walls are all there may be.
                let full = self.count.is_some_and(|count| out.len() + 1 >= count);
                if wall > horizon || full {
                    return out;
                }
                if counted >= MAX_CANDIDATES || out.len() >= MAX_WALLS {
                    self.reached("starts made");
                    return out;
                }
                counted += usize::from(wall >= shown);
                out.push(wall);
            }
            k = match period.skip_to {
                Some(to) => (k + 1).max((to - base + step - 1).div_euclid(step)),
                None => k + 1,
            };
        }
        self.reached("periods walked");
        out
    }

    /// Notes that the cap `cap` stopped a walk, so that a series shown cut
    /// off can be told from one that ends. Only the cap and the frequency,
    /// nothing of the event.
    fn reached(&self, cap: &str) {
        tracing::debug!(cap, freq = ?self.freq, "repeat rule walk stopped at a cap");
    }
}

/// The last wall-clock start `until` allows, on the series' clock: a
/// date-time in UTC read there, a floating one as it is, and a date until
/// its end.
fn until_wall(until: Until, clock: &SeriesClock) -> Option<NaiveDateTime> {
    match until {
        Until::Instant(ms) => clock.wall(ms),
        Until::Wall(wall) => Some(wall),
        Until::Date(date) => date.and_hms_opt(23, 59, 59),
    }
}

/// Whether the rule `rrule` itself makes a start on the civil date `date`,
/// at any time of that day. An event's start is always its first
/// occurrence (see [`expand`]); this tells whether the rule agrees on its
/// day. None when the rule isn't read.
pub fn makes_date(rrule: &str, date: NaiveDate) -> Option<bool> {
    let midnight = date.and_time(chrono::NaiveTime::MIN);
    let rule = parse_rule(rrule)?.anchored(midnight);
    if rule.freq < Freq::Daily {
        // Some hour of a day the rule allows will do.
        return Some(rule.day_matches(date));
    }
    let unit = rule.unit_of(midnight);
    // A week-numbered year may start in the year before and end in the
    // year after.
    let units = if rule.freq == Freq::Yearly && !rule.by_week_no.is_empty() {
        unit - 1..=unit + 1
    } else {
        unit..=unit
    };
    let mut read = false;
    for unit in units {
        if let Some(period) = rule.period(unit) {
            read = true;
            if period.starts.iter().any(|wall| wall.date() == date) {
                return Some(true);
            }
        }
    }
    read.then_some(false)
}

/// Expand a recurring master into concrete occurrences overlapping
/// [window_start, window_end). `ical_raw` (when present) supplies RDATEs,
/// EXDATEs and RECURRENCE-ID overrides. Returns None when the rule is
/// unsupported (caller shows the master only).
///
/// The start is always the first occurrence, and COUNT counts it, also when
/// the rule wouldn't make it: RFC 5545 section 3.8.5.3 has DTSTART define
/// the first instance, and RFC 8984 section 4.3.3 says the start "is always
/// the first occurrence in the expansion (and is counted if the recurrence
/// is limited by a "count" property), even if it would normally not match
/// the rule". RDATEs add to what the rule makes and don't count.
pub fn expand(
    rrule: &str,
    dtstart_ms: i64,
    duration_ms: i64,
    all_day: bool,
    ical_raw: Option<&str>,
    window_start: i64,
    window_end: i64,
) -> Option<Vec<Occurrence>> {
    let rule = parse_rule(rrule)?;

    // The clock and EXDATEs of the raw calendar; all-day events repeat on
    // their dates.
    let (clock, mut exdates) = match ical_raw {
        Some(raw) => repetition(raw),
        None => (SeriesClock::device(), Vec::new()),
    };
    let clock = if all_day { SeriesClock::utc() } else { clock };
    let dtstart = clock.wall(dtstart_ms)?;
    let rule = rule.anchored(dtstart);
    let horizon_anchor = window_start.max(dtstart_ms);
    let horizon_ms = horizon_anchor
        .saturating_add(MAX_HORIZON_MS)
        .min(window_end.max(dtstart_ms));
    let mut horizon = clock.wall(horizon_ms)?;
    if let Some(until) = rule.until {
        horizon = horizon.min(until_wall(until, &clock)?);
    }
    // Without COUNT, nothing before the window changes what it holds, so
    // the walk can start a little before it.
    let lead = if rule.freq < Freq::Daily {
        SUB_DAILY_LEAD_MS
    } else {
        LEAD_MS
    };
    let from = window_start
        .saturating_sub(duration_ms.max(0))
        .saturating_sub(lead);
    let from = rule
        .count
        .is_none()
        .then(|| clock.wall(from))
        .flatten()
        .filter(|from| *from > dtstart);
    let shown = clock
        .wall(window_start.saturating_sub(duration_ms.max(0)))
        .unwrap_or(dtstart);
    let mut walls = vec![dtstart];
    walls.extend(rule.starts_after(dtstart, from, shown, horizon));
    if let Some(count) = rule.count {
        walls.truncate(count);
    }

    // (original start, its own end from an RDATE period)
    let mut instances: Vec<(i64, Option<i64>)> = walls
        .into_iter()
        .filter_map(|wall| clock.instant(wall))
        .map(|start| (start, None))
        .collect();
    // A time in the hour clocks skip reads as the hour after, which may
    // come after a later time or be one too.
    instances.sort_by_key(|(start, _)| *start);
    instances.dedup_by_key(|(start, _)| *start);
    if let Some(raw) = ical_raw {
        let time = (!all_day).then(|| dtstart.time());
        let made: Vec<i64> = instances.iter().map(|(start, _)| *start).collect();
        let mut added = added_dates(raw, time);
        added.sort_by_key(|(start, _)| *start);
        let mut last: Option<i64> = None;
        for (start, end) in added {
            if !near(&made, start) && last.is_none_or(|last| !same_occurrence(last, start)) {
                instances.push((start, end));
                last = Some(start);
            }
        }
        instances.sort_by_key(|(start, _)| *start);
    }

    // Overrides from the raw calendar.
    let mut overrides: Vec<(i64, i64, i64)> = Vec::new(); // (orig_start, new_start, new_end)
    if let Some(raw) = ical_raw {
        for ev in parse_ics(raw) {
            if let Some(orig) = ev.recurrence_id_ms {
                let end = ev.ends_at_ms.unwrap_or(ev.starts_at_ms + duration_ms);
                if ev.status.as_deref() == Some("CANCELLED") {
                    exdates.push(orig);
                } else {
                    overrides.push((orig, ev.starts_at_ms, end));
                }
            }
        }
    }

    exdates.sort_unstable();
    overrides.sort_by_key(|(orig, _, _)| *orig);
    let mut occurrences: Vec<Occurrence> = Vec::new();
    for (start, own_end) in instances {
        if near(&exdates, start) {
            continue;
        }
        let original = start;
        let at = overrides.partition_point(|(orig, _, _)| *orig <= start - SAME_MS);
        let (start, end) = match overrides
            .get(at)
            .filter(|(orig, _, _)| same_occurrence(*orig, start))
        {
            Some((_, s, e)) => (*s, *e),
            None => (start, own_end.unwrap_or(start + duration_ms)),
        };
        if start < window_end && end > window_start {
            occurrences.push(Occurrence {
                start,
                end,
                original,
            });
            if occurrences.len() >= MAX_OCCURRENCES {
                break;
            }
        }
    }
    Some(occurrences)
}

/// EXDATE/RECURRENCE-ID values may be date-only or differ by TZ rendering;
/// treat anything within the same civil day + exact-time matches as the same
/// occurrence when exact, else compare with minute tolerance.
fn same_occurrence(a: i64, b: i64) -> bool {
    (a - b).abs() < SAME_MS
}

/// How close two starts are to name one occurrence.
const SAME_MS: i64 = 60_000;

/// Whether the sorted starts `sorted` hold one that names the same
/// occurrence as `at` (see [`same_occurrence`]).
fn near(sorted: &[i64], at: i64) -> bool {
    let index = sorted.partition_point(|start| *start <= at - SAME_MS);
    sorted
        .get(index)
        .is_some_and(|start| same_occurrence(*start, at))
}

#[cfg(test)]
#[path = "rrule_rule_tests.rs"]
mod rule_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    fn local_ms(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        chrono::Local
            .from_local_datetime(
                &NaiveDate::from_ymd_opt(y, mo, d)
                    .unwrap()
                    .and_hms_opt(h, mi, 0)
                    .unwrap(),
            )
            .earliest()
            .unwrap()
            .timestamp_millis()
    }

    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 86_400_000;

    #[test]
    fn daily_count() {
        let start = local_ms(2026, 7, 1, 9, 0);
        let occ = expand(
            "FREQ=DAILY;COUNT=3",
            start,
            HOUR,
            false,
            None,
            0,
            start + 30 * DAY,
        )
        .unwrap();
        assert_eq!(occ.len(), 3);
        assert_eq!(occ[0].start, start);
        assert_eq!(occ[2].start, local_ms(2026, 7, 3, 9, 0));
        assert_eq!(occ[0].end - occ[0].start, HOUR);
    }

    #[test]
    fn weekly_byday_interval() {
        // Wed Jul 1 2026; every 2 weeks on Mon+Fri.
        let start = local_ms(2026, 7, 1, 10, 0);
        let occ = expand(
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,FR",
            start,
            HOUR,
            false,
            None,
            0,
            local_ms(2026, 8, 1, 0, 0),
        )
        .unwrap();
        // The start, Wed Jul 1, comes first though the rule doesn't make
        // it. Week of Jun 29: Fri Jul 3 (Mon Jun 29 predates dtstart). Then
        // week of Jul 13: Mon 13, Fri 17. Then week of Jul 27: Mon 27, Fri 31.
        let starts: Vec<i64> = occ.iter().map(|o| o.start).collect();
        assert_eq!(
            starts,
            vec![
                local_ms(2026, 7, 1, 10, 0),
                local_ms(2026, 7, 3, 10, 0),
                local_ms(2026, 7, 13, 10, 0),
                local_ms(2026, 7, 17, 10, 0),
                local_ms(2026, 7, 27, 10, 0),
                local_ms(2026, 7, 31, 10, 0),
            ]
        );
    }

    #[test]
    fn weekly_keeps_wall_clock_across_dst() {
        // Weekly on the dtstart weekday from late October (DST ends Oct 25
        // 2026 in Europe; if the host TZ has no DST this still passes since
        // wall-clock arithmetic is used throughout).
        let start = local_ms(2026, 10, 20, 9, 0);
        let occ = expand(
            "FREQ=WEEKLY;COUNT=3",
            start,
            HOUR,
            false,
            None,
            0,
            start + 40 * DAY,
        )
        .unwrap();
        assert_eq!(occ.len(), 3);
        for (i, o) in occ.iter().enumerate() {
            let dt = chrono::Local
                .timestamp_millis_opt(o.start)
                .unwrap()
                .naive_local();
            assert_eq!(
                dt.time(),
                chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                "occ {i}"
            );
        }
    }

    #[test]
    fn yearly_all_day_birthday_reaches_the_visible_year() {
        let start = chrono::Utc
            .with_ymd_and_hms(1990, 8, 4, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let window_start = chrono::Utc
            .with_ymd_and_hms(2026, 8, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let window_end = chrono::Utc
            .with_ymd_and_hms(2026, 9, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let occurrences = expand(
            "FREQ=YEARLY",
            start,
            DAY,
            true,
            None,
            window_start,
            window_end,
        )
        .unwrap();
        assert_eq!(occurrences.len(), 1);
        assert_eq!(
            occurrences[0].start,
            chrono::Utc
                .with_ymd_and_hms(2026, 8, 4, 0, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
        assert_eq!(occurrences[0].end - occurrences[0].start, DAY);
    }

    #[test]
    fn monthly_ordinal_and_last() {
        // 2nd Tuesday monthly from Jul 2026.
        let start = local_ms(2026, 7, 14, 15, 0);
        let occ = expand(
            "FREQ=MONTHLY;BYDAY=2TU;COUNT=3",
            start,
            HOUR,
            false,
            None,
            0,
            start + 200 * DAY,
        )
        .unwrap();
        let starts: Vec<i64> = occ.iter().map(|o| o.start).collect();
        assert_eq!(
            starts,
            vec![
                local_ms(2026, 7, 14, 15, 0),
                local_ms(2026, 8, 11, 15, 0),
                local_ms(2026, 9, 8, 15, 0),
            ]
        );
        // Last Friday.
        let start = local_ms(2026, 7, 31, 8, 0);
        let occ = expand(
            "FREQ=MONTHLY;BYDAY=-1FR;COUNT=2",
            start,
            HOUR,
            false,
            None,
            0,
            start + 100 * DAY,
        )
        .unwrap();
        assert_eq!(occ[1].start, local_ms(2026, 8, 28, 8, 0));
    }

    #[test]
    fn monthly_day_31_skips_short_months() {
        let start = local_ms(2026, 1, 31, 12, 0);
        let occ = expand(
            "FREQ=MONTHLY;COUNT=4",
            start,
            HOUR,
            false,
            None,
            0,
            start + 200 * DAY,
        )
        .unwrap();
        let starts: Vec<i64> = occ.iter().map(|o| o.start).collect();
        // Feb/Apr have no 31st; COUNT applies to emitted candidates.
        assert_eq!(
            starts,
            vec![
                local_ms(2026, 1, 31, 12, 0),
                local_ms(2026, 3, 31, 12, 0),
                local_ms(2026, 5, 31, 12, 0),
                local_ms(2026, 7, 31, 12, 0),
            ]
        );
    }

    #[test]
    fn explicit_month_day_31_skips_short_months_after_the_start() {
        let start = local_ms(2026, 1, 15, 12, 0);
        let occurrences = expand(
            "FREQ=MONTHLY;BYMONTHDAY=31;COUNT=4",
            start,
            HOUR,
            false,
            None,
            start,
            local_ms(2026, 8, 1, 0, 0),
        )
        .unwrap();
        // The start counts as the first of the four.
        assert_eq!(
            occurrences.iter().map(|o| o.start).collect::<Vec<_>>(),
            [
                start,
                local_ms(2026, 1, 31, 12, 0),
                local_ms(2026, 3, 31, 12, 0),
                local_ms(2026, 5, 31, 12, 0),
            ]
        );
        for occurrence in occurrences {
            assert_eq!(occurrence.original, occurrence.start);
            assert_eq!(occurrence.end - occurrence.start, HOUR);
        }
    }

    #[test]
    fn explicit_month_day_before_dtstart_waits_for_the_next_interval_month() {
        let start = local_ms(2026, 1, 15, 12, 0);
        let occurrences = expand(
            "FREQ=MONTHLY;INTERVAL=2;BYMONTHDAY=1;COUNT=3",
            start,
            HOUR,
            false,
            None,
            start,
            local_ms(2026, 8, 1, 0, 0),
        )
        .unwrap();
        assert_eq!(
            occurrences.iter().map(|o| o.start).collect::<Vec<_>>(),
            [
                start,
                local_ms(2026, 3, 1, 12, 0),
                local_ms(2026, 5, 1, 12, 0),
            ]
        );
    }

    #[test]
    fn explicit_month_day_uses_the_series_clock_across_dst() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:monthly\r\n\
                   DTSTART;TZID=Europe/Copenhagen:20260210T090000\r\n\
                   RRULE:FREQ=MONTHLY;BYMONTHDAY=25;COUNT=4\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let event = parse_ics(raw).remove(0);
        let utc = |month, hour| {
            chrono::Utc
                .with_ymd_and_hms(2026, month, 25, hour, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let occurrences = expand(
            event.rrule.as_deref().unwrap(),
            event.starts_at_ms,
            HOUR,
            false,
            Some(raw),
            event.starts_at_ms,
            utc(5, 0),
        )
        .unwrap();
        assert_eq!(
            occurrences.iter().map(|o| o.start).collect::<Vec<_>>(),
            [event.starts_at_ms, utc(2, 8), utc(3, 8), utc(4, 7)]
        );
    }

    #[test]
    fn invalid_month_day_shapes_do_not_invent_a_schedule() {
        let start = local_ms(2026, 1, 15, 12, 0);
        for rule in [
            "FREQ=MONTHLY;BYMONTHDAY=0",
            "FREQ=MONTHLY;BYMONTHDAY=32",
            "FREQ=MONTHLY;BYMONTHDAY=-32",
            "FREQ=MONTHLY;BYMONTHDAY=",
            "FREQ=MONTHLY;BYMONTHDAY=1,",
            "FREQ=MONTHLY;BYMONTHDAY=1;BYMONTHDAY=2",
            "FREQ=WEEKLY;BYMONTHDAY=1",
        ] {
            assert!(
                expand(rule, start, HOUR, false, None, start, start + 200 * DAY).is_none(),
                "{rule}"
            );
        }
    }

    #[test]
    fn until_bound_is_inclusive() {
        let start = local_ms(2026, 7, 1, 9, 0);
        let until = chrono::Local
            .timestamp_millis_opt(local_ms(2026, 7, 3, 9, 0))
            .earliest()
            .unwrap()
            .with_timezone(&chrono::Utc)
            .format("%Y%m%dT%H%M%SZ")
            .to_string();
        let occ = expand(
            &format!("FREQ=DAILY;UNTIL={until}"),
            start,
            HOUR,
            false,
            None,
            0,
            start + 30 * DAY,
        )
        .unwrap();
        assert_eq!(occ.len(), 3);
    }

    #[test]
    fn exdate_and_override() {
        let start = local_ms(2026, 7, 6, 9, 0); // Monday
        let ex = chrono::Local
            .timestamp_millis_opt(local_ms(2026, 7, 13, 9, 0))
            .earliest()
            .unwrap()
            .with_timezone(&chrono::Utc)
            .format("%Y%m%dT%H%M%SZ")
            .to_string();
        let ovr_orig = chrono::Local
            .timestamp_millis_opt(local_ms(2026, 7, 20, 9, 0))
            .earliest()
            .unwrap()
            .with_timezone(&chrono::Utc)
            .format("%Y%m%dT%H%M%SZ")
            .to_string();
        let raw = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:m1\r\nDTSTART:20260706T090000\r\nRRULE:FREQ=WEEKLY\r\nEXDATE:{ex}\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:m1\r\nRECURRENCE-ID:{ovr_orig}\r\nDTSTART:20260721T140000\r\nDTEND:20260721T150000\r\nSUMMARY:moved\r\nEND:VEVENT\r\nEND:VCALENDAR"
        );
        let occ = expand(
            "FREQ=WEEKLY",
            start,
            HOUR,
            false,
            Some(&raw),
            0,
            local_ms(2026, 7, 28, 0, 0),
        )
        .unwrap();
        let starts: Vec<i64> = occ.iter().map(|o| o.start).collect();
        assert!(starts.contains(&local_ms(2026, 7, 6, 9, 0)));
        assert!(
            !starts.contains(&local_ms(2026, 7, 13, 9, 0)),
            "EXDATE skipped"
        );
        assert!(
            !starts.contains(&local_ms(2026, 7, 20, 9, 0)),
            "overridden slot moved"
        );
        assert!(
            starts.contains(&local_ms(2026, 7, 21, 14, 0)),
            "override present"
        );
    }

    #[test]
    fn a_series_repeats_on_the_clock_of_its_own_time_zone() {
        let calendar = |start: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Madrid\r\n\
                 BEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\n\
                 DTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\n\
                 END:DAYLIGHT\r\nBEGIN:STANDARD\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\n\
                 DTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
                 END:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:m1\r\n{start}\r\n\
                 RRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let utc = |month: u32, day: u32, hour: u32| {
            chrono::Utc
                .with_ymd_and_hms(2026, month, day, hour, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let starts = |raw: &str| -> Vec<i64> {
            expand(
                "FREQ=WEEKLY",
                utc(10, 19, 8),
                HOUR,
                false,
                Some(raw),
                0,
                utc(11, 3, 0),
            )
            .unwrap()
            .iter()
            .map(|occurrence| occurrence.start)
            .collect()
        };
        // Weekly at 10:00 in Madrid from October 19, in summer time: once
        // the clocks there go back on October 25, 10:00 is an hour later in
        // UTC, whatever this device's time zone.
        assert_eq!(
            starts(&calendar("DTSTART;TZID=Europe/Madrid:20261019T100000")),
            [utc(10, 19, 8), utc(10, 26, 9), utc(11, 2, 9)]
        );
        // One that starts in UTC stays on UTC's clock.
        assert_eq!(
            starts(&calendar("DTSTART:20261019T080000Z")),
            [utc(10, 19, 8), utc(10, 26, 8), utc(11, 2, 8)]
        );
    }

    #[test]
    fn a_date_left_out_is_read_in_its_own_time_zone() {
        // Weekly at 09:00 in New York, four hours behind UTC in July,
        // whatever this device's time zone.
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:America/New_York\r\n\
                   BEGIN:DAYLIGHT\r\nDTSTART:19700308T020000\r\nTZOFFSETFROM:-0500\r\n\
                   TZOFFSETTO:-0400\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\nEND:DAYLIGHT\r\n\
                   BEGIN:STANDARD\r\nDTSTART:19701101T020000\r\nTZOFFSETFROM:-0400\r\n\
                   TZOFFSETTO:-0500\r\nRRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\nEND:STANDARD\r\n\
                   END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:m1\r\n\
                   DTSTART;TZID=America/New_York:20260706T090000\r\nRRULE:FREQ=WEEKLY\r\n\
                   EXDATE;TZID=America/New_York:20260713T090000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let utc = |day: u32| {
            chrono::Utc
                .with_ymd_and_hms(2026, 7, day, 13, 0, 0)
                .unwrap()
                .timestamp_millis()
        };
        let starts: Vec<i64> = expand("FREQ=WEEKLY", utc(6), HOUR, false, Some(raw), 0, utc(21))
            .unwrap()
            .iter()
            .map(|occurrence| occurrence.start)
            .collect();
        assert_eq!(starts, [utc(6), utc(20)]);
    }

    #[test]
    fn a_series_keeps_its_hour_on_the_night_the_clocks_go_forward() {
        // New York, whose clocks go from 02:00 EST to 03:00 EDT on March 8,
        // 2026, with its summer time listed first, as calendars often do.
        let calendar = |start: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:America/New_York\r\n\
                 BEGIN:DAYLIGHT\r\nDTSTART:19700308T020000\r\nTZOFFSETFROM:-0500\r\n\
                 TZOFFSETTO:-0400\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\nEND:DAYLIGHT\r\n\
                 BEGIN:STANDARD\r\nDTSTART:19701101T020000\r\nTZOFFSETFROM:-0400\r\n\
                 TZOFFSETTO:-0500\r\nRRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\nEND:STANDARD\r\n\
                 END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:m1\r\n\
                 DTSTART;TZID=America/New_York:{start}\r\nRRULE:FREQ=WEEKLY\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let utc = |day: u32, hour: u32, minute: u32| {
            chrono::Utc
                .with_ymd_and_hms(2026, 3, day, hour, minute, 0)
                .unwrap()
                .timestamp_millis()
        };
        let starts = |start: &str, first: i64| -> Vec<i64> {
            expand(
                "FREQ=WEEKLY",
                first,
                HOUR,
                false,
                Some(&calendar(start)),
                0,
                utc(23, 0, 0),
            )
            .unwrap()
            .iter()
            .map(|occurrence| occurrence.start)
            .collect()
        };
        // At 01:30 from that night, half an hour before the clocks jump: at
        // 01:30 each week, in standard time and then in summer time.
        assert_eq!(
            starts("20260308T013000", utc(8, 6, 30)),
            [utc(8, 6, 30), utc(15, 5, 30), utc(22, 5, 30)]
        );
        // At 02:30, which that night skips: then it reads with the offset
        // before the gap, at 03:30 EDT (RFC 5545 section 3.3.5).
        assert_eq!(
            starts("20260301T023000", utc(1, 7, 30)),
            [utc(1, 7, 30), utc(8, 7, 30), utc(15, 6, 30), utc(22, 6, 30)]
        );
    }

    #[test]
    fn unsupported_rules_bail_to_master() {
        let start = local_ms(2026, 7, 1, 9, 0);
        for rule in [
            // no FREQ
            "COUNT=3",
            "FREQ=FORTNIGHTLY",
            "FREQ=WEEKLY;BYDAY=🦀",
            "FREQ=MONTHLY;BYDAY=1é",
            "FREQ=MONTHLY;BYDAY=0MO",
            // RFC 7529 calendars other than the Gregorian one.
            "FREQ=YEARLY;RSCALE=CHINESE;BYMONTH=5L",
            "FREQ=MONTHLY;RSCALE=GREGORIAN;SKIP=BACKWARD;BYMONTHDAY=31",
            // Parts RFC 5545 rules out for the frequency.
            "FREQ=WEEKLY;BYDAY=1MO",
            "FREQ=DAILY;BYYEARDAY=1",
            "FREQ=MONTHLY;BYWEEKNO=1",
            "FREQ=YEARLY;BYWEEKNO=1;BYDAY=1MO",
            "FREQ=WEEKLY;BYSECOND=60",
            "FREQ=DAILY;UNTIL=soon",
            "FREQ=DAILY;X-NAME=1",
        ] {
            assert!(
                expand(rule, start, HOUR, false, None, 0, i64::MAX / 2).is_none(),
                "{rule}"
            );
        }
        assert!(
            expand(
                "FREQ=MONTHLY;RSCALE=GREGORIAN;SKIP=OMIT",
                start,
                HOUR,
                false,
                None,
                0,
                i64::MAX / 2
            )
            .is_some()
        );
    }

    #[test]
    fn horizon_and_occurrence_caps() {
        let start = local_ms(2026, 1, 1, 9, 0);
        let occ = expand(
            "FREQ=DAILY",
            start,
            HOUR,
            false,
            None,
            0,
            start + 10_000 * DAY,
        )
        .unwrap();
        assert!(occ.len() <= MAX_OCCURRENCES);
        let last = occ.last().unwrap().start;
        assert!(last <= start + MAX_HORIZON_MS);
    }

    #[test]
    fn window_filtering() {
        let start = local_ms(2026, 7, 1, 9, 0);
        let occ = expand(
            "FREQ=DAILY",
            start,
            HOUR,
            false,
            None,
            local_ms(2026, 7, 10, 0, 0),
            local_ms(2026, 7, 12, 0, 0),
        )
        .unwrap();
        assert_eq!(occ.len(), 2); // Jul 10 + Jul 11
    }
}
