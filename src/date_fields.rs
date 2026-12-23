//! What the date and time fields show and where their keys move
//! (ui/components/date-field.slint and time-field.slint): the month a date
//! picker lays out, the day its keys move to, and the times a time field
//! lists. It needs only chrono, so UI tests can include it.

use chrono::{Datelike, Days, Months, NaiveDate, Weekday};

/// How the fields write and read dates and times: the UI language's formats
/// in the app (`date_format::DateFormats`).
pub(crate) trait FieldText {
    /// An ungrouped day or year in the calendar's digits.
    fn calendar_number(&self, value: i32) -> String {
        value.to_string()
    }
    /// A date as a field shows it, with its weekday.
    fn date(&self, date: NaiveDate) -> String;
    /// A typed date. One typed without its year is the one nearest
    /// `reference`.
    fn parse_date(&self, text: &str, reference: NaiveDate) -> Option<NaiveDate>;
    /// A month's heading, such as "October 2026", for any day of it.
    fn month_title(&self, month: NaiveDate) -> String;
    /// A month's short name, such as "Oct", counting from 0 for January.
    fn month_name(&self, month0: u32) -> String;
    /// A time of day in minutes after midnight.
    fn time(&self, minutes: u32) -> String;
    /// A typed time, in minutes after midnight.
    fn parse_time(&self, text: &str) -> Option<u32>;
    /// The day the pickers start weeks on.
    fn first_weekday(&self) -> Weekday;
}

/// A date as the fields hold it: ISO 8601, such as "2026-10-22".
pub(crate) fn parse_iso(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .filter(|date| supported_year(date.year()))
}

pub(crate) fn iso(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// The month of `date` as one number, its year times 12 plus its month
/// counted from 0, so that the next month is one more.
pub(crate) fn month_index(date: NaiveDate) -> i32 {
    date.year() * 12 + date.month0() as i32
}

/// The first day of the month `month_index` numbers.
pub(crate) fn month_start(month_index: i32) -> Option<NaiveDate> {
    let year = month_index.div_euclid(12);
    if !supported_year(year) {
        return None;
    }
    NaiveDate::from_ymd_opt(year, month_index.rem_euclid(12) as u32 + 1, 1)
}

/// Six weeks, so a date picker keeps its height from month to month.
pub(crate) const GRID_DAYS: usize = 42;

/// Minutes in a day.
pub(crate) const DAY_MINUTES: u32 = 24 * 60;

/// The dates a field takes, both ends included.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DateBounds {
    pub(crate) earliest: Option<NaiveDate>,
    pub(crate) latest: Option<NaiveDate>,
}

impl DateBounds {
    pub(crate) fn contains(&self, date: NaiveDate) -> bool {
        self.earliest.is_none_or(|earliest| date >= earliest)
            && self.latest.is_none_or(|latest| date <= latest)
    }
}

/// One day of a date picker's month. The picker marks the date chosen
/// itself, so that choosing one doesn't lay the month out again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GridDay {
    pub(crate) date: NaiveDate,
    /// In the month before or after the one shown.
    pub(crate) outside: bool,
    pub(crate) today: bool,
    /// Outside the dates the field takes.
    pub(crate) disabled: bool,
}

/// The six weeks shown for the month of `month`, from the week holding its
/// first day, each week starting on `first_weekday`.
pub(crate) fn month_grid(
    month: NaiveDate,
    first_weekday: Weekday,
    today: NaiveDate,
    bounds: DateBounds,
) -> Vec<GridDay> {
    let first = month.with_day(1).unwrap_or(month);
    grid_start(first, first_weekday)
        .iter_days()
        .take(GRID_DAYS)
        .map(|date| GridDay {
            date,
            outside: (date.year(), date.month()) != (first.year(), first.month()),
            today: date == today,
            disabled: !bounds.contains(date),
        })
        .collect()
}

/// Where `date` is among the days `month_grid` lays out for `month`.
pub(crate) fn grid_position(
    date: NaiveDate,
    month: NaiveDate,
    first_weekday: Weekday,
) -> Option<usize> {
    let first = month.with_day(1).unwrap_or(month);
    usize::try_from((date - grid_start(first, first_weekday)).num_days())
        .ok()
        .filter(|&position| position < GRID_DAYS)
}

fn grid_start(first: NaiveDate, first_weekday: Weekday) -> NaiveDate {
    first
        .checked_sub_days(Days::new(days_into_week(first, first_weekday).into()))
        .unwrap_or(first)
}

/// How far `date` is into a week that starts on `first_weekday`.
fn days_into_week(date: NaiveDate, first_weekday: Weekday) -> u32 {
    (7 + date.weekday().num_days_from_monday() - first_weekday.num_days_from_monday()) % 7
}

/// A move of a date picker's focused day, by the keys of the WAI-ARIA date
/// picker pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateStep {
    /// Left Arrow.
    PreviousDay,
    /// Right Arrow.
    NextDay,
    /// Up Arrow: the same weekday a week before.
    PreviousWeek,
    /// Down Arrow.
    NextWeek,
    /// Home: the first day of the week.
    WeekStart,
    /// End: the last day of the week.
    WeekEnd,
    /// Page Up: the same day of the month before, or its last day when it
    /// is shorter.
    PreviousMonth,
    /// Page Down.
    NextMonth,
    /// Shift+Page Up: the same day a year before, February 28 for the 29th.
    PreviousYear,
    /// Shift+Page Down.
    NextYear,
}

/// The years the fields read and the pickers reach: four digits.
pub(crate) fn supported_year(year: i32) -> bool {
    (1..=9999).contains(&year)
}

/// The day `step` moves to from `date`. A move past the years the fields take
/// stays where it is.
pub(crate) fn step_date(date: NaiveDate, step: DateStep, first_weekday: Weekday) -> NaiveDate {
    let into_week = u64::from(days_into_week(date, first_weekday));
    let moved = match step {
        DateStep::PreviousDay => date.pred_opt(),
        DateStep::NextDay => date.succ_opt(),
        DateStep::PreviousWeek => date.checked_sub_days(Days::new(7)),
        DateStep::NextWeek => date.checked_add_days(Days::new(7)),
        DateStep::WeekStart => date.checked_sub_days(Days::new(into_week)),
        DateStep::WeekEnd => date.checked_add_days(Days::new(6 - into_week)),
        // chrono keeps the day of the month, or takes the month's last.
        DateStep::PreviousMonth => date.checked_sub_months(Months::new(1)),
        DateStep::NextMonth => date.checked_add_months(Months::new(1)),
        DateStep::PreviousYear => date.checked_sub_months(Months::new(12)),
        DateStep::NextYear => date.checked_add_months(Months::new(12)),
    };
    moved
        .filter(|moved| supported_year(moved.year()))
        .unwrap_or(date)
}

/// The same day of the month in another month, or that month's last day
/// when it is shorter, as when a picker's month view picks a month.
pub(crate) fn in_month(date: NaiveDate, year: i32, month: u32) -> Option<NaiveDate> {
    if !supported_year(year) {
        return None;
    }
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    (0..4)
        .find_map(|shorter| first.with_day(date.day().saturating_sub(shorter)))
        .or(Some(first))
}

/// The times a time field lists, `step` minutes apart from midnight through
/// the end of the day.
pub(crate) fn time_choices(step: u32) -> Vec<u32> {
    let step = step.clamp(1, DAY_MINUTES);
    (0..DAY_MINUTES).step_by(step as usize).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn the_grid_starts_on_the_first_weekday_and_keeps_six_weeks() {
        let today = date(2026, 10, 22);
        let grid = month_grid(
            date(2026, 10, 9),
            Weekday::Mon,
            today,
            DateBounds::default(),
        );
        assert_eq!(grid.len(), GRID_DAYS);
        // October 2026 starts on a Thursday.
        assert_eq!(grid[0].date, date(2026, 9, 28));
        assert!(grid[0].outside);
        assert_eq!(grid[3].date, date(2026, 10, 1));
        assert!(!grid[3].outside);
        assert_eq!(grid[41].date, date(2026, 11, 8));
        assert!(grid[41].outside);
        assert_eq!(
            grid.iter()
                .filter(|day| day.today)
                .map(|day| day.date)
                .collect::<Vec<_>>(),
            [today]
        );
        for (position, day) in grid.iter().enumerate() {
            assert_eq!(
                grid_position(day.date, date(2026, 10, 31), Weekday::Mon),
                Some(position)
            );
        }
        assert_eq!(
            grid_position(date(2026, 9, 27), date(2026, 10, 1), Weekday::Mon),
            None
        );
        assert_eq!(
            grid_position(date(2026, 11, 9), date(2026, 10, 1), Weekday::Mon),
            None
        );

        let sunday_first = month_grid(
            date(2026, 10, 1),
            Weekday::Sun,
            today,
            DateBounds::default(),
        );
        assert_eq!(sunday_first[0].date, date(2026, 9, 27));
        assert_eq!(sunday_first[0].date.weekday(), Weekday::Sun);
        // A month that starts on the first weekday starts the grid: February
        // 2027 starts on a Monday.
        let february = month_grid(
            date(2027, 2, 14),
            Weekday::Mon,
            today,
            DateBounds::default(),
        );
        assert_eq!(february[0].date, date(2027, 2, 1));
        assert!(!february[0].outside);
    }

    #[test]
    fn days_outside_the_bounds_are_disabled() {
        let bounds = DateBounds {
            earliest: Some(date(2026, 10, 10)),
            latest: Some(date(2026, 10, 20)),
        };
        let grid = month_grid(date(2026, 10, 1), Weekday::Mon, date(2026, 10, 1), bounds);
        let enabled: Vec<_> = grid
            .iter()
            .filter(|day| !day.disabled)
            .map(|day| day.date.day())
            .collect();
        assert_eq!(enabled, (10..=20).collect::<Vec<_>>());
        assert!(DateBounds::default().contains(date(1, 1, 1)));
    }

    #[test]
    fn keys_move_by_day_week_month_and_year() {
        let thursday = date(2026, 10, 22);
        let step = |date, step| step_date(date, step, Weekday::Mon);
        assert_eq!(step(thursday, DateStep::PreviousDay), date(2026, 10, 21));
        assert_eq!(step(thursday, DateStep::NextDay), date(2026, 10, 23));
        assert_eq!(step(thursday, DateStep::PreviousWeek), date(2026, 10, 15));
        assert_eq!(step(thursday, DateStep::NextWeek), date(2026, 10, 29));
        assert_eq!(step(thursday, DateStep::WeekStart), date(2026, 10, 19));
        assert_eq!(step(thursday, DateStep::WeekEnd), date(2026, 10, 25));
        assert_eq!(step(thursday, DateStep::PreviousMonth), date(2026, 9, 22));
        assert_eq!(step(thursday, DateStep::NextMonth), date(2026, 11, 22));
        assert_eq!(step(thursday, DateStep::PreviousYear), date(2025, 10, 22));
        assert_eq!(step(thursday, DateStep::NextYear), date(2027, 10, 22));
        // A shorter month keeps its last day.
        assert_eq!(
            step(date(2026, 1, 31), DateStep::NextMonth),
            date(2026, 2, 28)
        );
        assert_eq!(
            step(date(2026, 3, 31), DateStep::PreviousMonth),
            date(2026, 2, 28)
        );
        assert_eq!(
            step(date(2028, 2, 29), DateStep::NextYear),
            date(2029, 2, 28)
        );
        // Weeks follow the first weekday.
        let sunday_first = |date, step| step_date(date, step, Weekday::Sun);
        assert_eq!(
            sunday_first(thursday, DateStep::WeekStart),
            date(2026, 10, 18)
        );
        assert_eq!(
            sunday_first(thursday, DateStep::WeekEnd),
            date(2026, 10, 24)
        );
        assert_eq!(
            sunday_first(date(2026, 10, 18), DateStep::WeekStart),
            date(2026, 10, 18)
        );
        // The fields take four-digit years only.
        assert_eq!(
            step(date(9999, 12, 31), DateStep::NextDay),
            date(9999, 12, 31)
        );
        assert_eq!(step(date(1, 1, 1), DateStep::PreviousMonth), date(1, 1, 1));
    }

    #[test]
    fn months_count_on_across_years() {
        assert_eq!(month_index(date(2026, 10, 22)), 2026 * 12 + 9);
        assert_eq!(
            month_start(month_index(date(2026, 12, 31)) + 1),
            Some(date(2027, 1, 1))
        );
        assert_eq!(
            month_start(month_index(date(2026, 1, 1)) - 1),
            Some(date(2025, 12, 1))
        );
        assert_eq!(month_start(10000 * 12), None);
        assert_eq!(month_start(-1), None);
        assert_eq!(parse_iso("2026-10-22"), Some(date(2026, 10, 22)));
        assert_eq!(iso(date(2026, 1, 2)), "2026-01-02");
        assert_eq!(parse_iso("Oct 22, 2026"), None);
        assert_eq!(parse_iso(""), None);
    }

    #[test]
    fn picking_a_month_keeps_the_day_or_takes_its_last() {
        assert_eq!(
            in_month(date(2026, 10, 22), 2027, 3),
            Some(date(2027, 3, 22))
        );
        assert_eq!(
            in_month(date(2026, 1, 31), 2026, 2),
            Some(date(2026, 2, 28))
        );
        assert_eq!(
            in_month(date(2026, 1, 31), 2028, 2),
            Some(date(2028, 2, 29))
        );
        assert_eq!(
            in_month(date(2026, 1, 31), 2026, 4),
            Some(date(2026, 4, 30))
        );
        assert_eq!(in_month(date(2026, 1, 31), 2026, 13), None);
        assert_eq!(in_month(date(2026, 1, 31), 10000, 1), None);
    }

    #[test]
    fn time_choices_cover_the_day() {
        let quarters = time_choices(15);
        assert_eq!(quarters.len(), 96);
        assert_eq!(quarters.first(), Some(&0));
        assert_eq!(quarters.last(), Some(&(23 * 60 + 45)));
        assert_eq!(time_choices(30).len(), 48);
        assert_eq!(time_choices(0).len(), DAY_MINUTES as usize);
    }
}
