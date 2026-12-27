//! The date and time fields' side in Rust: `DateTimeFields` in
//! ui/components/date-time-fields.slint. It needs only the generated global
//! and `date_fields`, so the editor's UI test runs it too, with test formats.

use crate::date_fields::{self, DateBounds, DateStep as Step, FieldText};
use crate::{DateGridDay, DateStep, DateTimeFields};
use chrono::{Datelike, NaiveDate, Weekday};
use slint::{ComponentHandle, Global, ModelRc, SharedString, VecModel};
use std::rc::Rc;

/// Answers the fields' callbacks in `component`'s window, in the formats
/// `text` gives at the time.
pub(crate) fn install<C, T>(component: &C, text: impl Fn() -> Rc<T> + 'static)
where
    C: ComponentHandle,
    for<'a> DateTimeFields<'a>: Global<'a, C>,
    T: FieldText + ?Sized + 'static,
{
    let fields = component.global::<DateTimeFields>();
    let text = Rc::new(text);
    fields.set_first_weekday(days_from_monday(text().first_weekday()));

    let formats = Rc::clone(&text);
    fields.on_format_date(move |iso, _revision| {
        date_fields::parse_iso(&iso)
            .map(|date| formats().date(date))
            .unwrap_or_default()
            .into()
    });
    let formats = Rc::clone(&text);
    fields.on_parse_date(move |typed, reference, _revision| {
        let reference =
            date_fields::parse_iso(&reference).unwrap_or_else(|| chrono::Local::now().date_naive());
        formats()
            .parse_date(&typed, reference)
            .filter(|date| date_fields::supported_year(date.year()))
            .map(date_fields::iso)
            .unwrap_or_default()
            .into()
    });
    fields.on_date_in_range(|iso, earliest, latest| {
        date_fields::parse_iso(&iso).is_some_and(|date| bounds(&earliest, &latest).contains(date))
    });
    fields.on_month_of(|iso| date_fields::parse_iso(&iso).map_or(-1, date_fields::month_index));
    let formats = Rc::clone(&text);
    fields.on_year_title(move |year, _revision| formats().calendar_number(year).into());
    let formats = Rc::clone(&text);
    fields.on_month_title(move |month, _revision| {
        date_fields::month_start(month)
            .map(|month| formats().month_title(month))
            .unwrap_or_default()
            .into()
    });
    let formats = Rc::clone(&text);
    fields.on_month_name(move |month0, _revision| {
        u32::try_from(month0)
            .ok()
            .filter(|month0| *month0 < 12)
            .map(|month0| formats().month_name(month0))
            .unwrap_or_default()
            .into()
    });
    fields.on_day_index(|iso, month, first_weekday| {
        date_fields::parse_iso(&iso)
            .zip(date_fields::month_start(month))
            .and_then(|(date, month)| {
                date_fields::grid_position(date, month, weekday(first_weekday))
            })
            .map_or(-1, |position| position as i32)
    });
    let formats = Rc::clone(&text);
    fields.on_month_days(
        move |month, first_weekday, today, earliest, latest, _revision| {
            let Some(month) = date_fields::month_start(month) else {
                return ModelRc::default();
            };
            let today = date_fields::parse_iso(&today).unwrap_or(NaiveDate::MIN);
            let formats = formats();
            let days: Vec<DateGridDay> = date_fields::month_grid(
                month,
                weekday(first_weekday),
                today,
                bounds(&earliest, &latest),
            )
            .into_iter()
            .map(|day| DateGridDay {
                iso: date_fields::iso(day.date).into(),
                day: formats.calendar_number(day.date.day() as i32).into(),
                label: formats.date(day.date).into(),
                outside: day.outside,
                today: day.today,
                disabled: day.disabled,
            })
            .collect();
            ModelRc::new(VecModel::from(days))
        },
    );
    fields.on_step_date(|iso, step, first_weekday| {
        date_fields::parse_iso(&iso)
            .map(|date| {
                date_fields::iso(date_fields::step_date(
                    date,
                    step_of(step),
                    weekday(first_weekday),
                ))
            })
            .unwrap_or_default()
            .into()
    });
    fields.on_in_month(|iso, month| {
        date_fields::parse_iso(&iso)
            .zip(date_fields::month_start(month))
            .and_then(|(date, month)| date_fields::in_month(date, month.year(), month.month()))
            .map(date_fields::iso)
            .unwrap_or_default()
            .into()
    });
    let formats = Rc::clone(&text);
    fields.on_format_time(move |minutes, _revision| {
        u32::try_from(minutes)
            .ok()
            .filter(|minutes| *minutes < date_fields::DAY_MINUTES)
            .map(|minutes| formats().time(minutes))
            .unwrap_or_default()
            .into()
    });
    let formats = Rc::clone(&text);
    fields.on_parse_time(move |typed, _revision| {
        formats()
            .parse_time(&typed)
            .filter(|minutes| *minutes < date_fields::DAY_MINUTES)
            .map_or(-1, |minutes| minutes as i32)
    });
    fields.on_time_choices(move |step, _revision| {
        let formats = text();
        let choices: Vec<SharedString> =
            date_fields::time_choices(u32::try_from(step).unwrap_or(0))
                .into_iter()
                .map(|minutes| formats.time(minutes).into())
                .collect();
        ModelRc::new(VecModel::from(choices))
    });
}

/// Tells the fields the day it is, for the pickers' today and the dates
/// typed without a year.
pub(crate) fn set_today<C>(component: &C, today: NaiveDate)
where
    C: ComponentHandle,
    for<'a> DateTimeFields<'a>: Global<'a, C>,
{
    let fields = component.global::<DateTimeFields>();
    let today: SharedString = date_fields::iso(today).into();
    if fields.get_today() != today {
        fields.set_today(today);
    }
}

/// The language, the clock or the first day of the week changed: the fields
/// write their dates and times again, and the pickers start weeks on the day
/// `formats` gives.
pub(crate) fn formats_changed<C, T>(component: &C, formats: &T)
where
    C: ComponentHandle,
    for<'a> DateTimeFields<'a>: Global<'a, C>,
    T: FieldText + ?Sized,
{
    let fields = component.global::<DateTimeFields>();
    fields.set_first_weekday(days_from_monday(formats.first_weekday()));
    fields.set_revision(fields.get_revision().wrapping_add(1));
}

fn bounds(earliest: &str, latest: &str) -> DateBounds {
    DateBounds {
        earliest: date_fields::parse_iso(earliest),
        latest: date_fields::parse_iso(latest),
    }
}

/// A day counted from Monday, as the UI counts the first day of the week.
fn days_from_monday(weekday: Weekday) -> i32 {
    weekday.num_days_from_monday() as i32
}

/// The first day of the week, counted from Monday as the UI does.
fn weekday(days_from_monday: i32) -> Weekday {
    Weekday::try_from(u8::try_from(days_from_monday.rem_euclid(7)).unwrap_or(0))
        .unwrap_or(Weekday::Mon)
}

fn step_of(step: DateStep) -> Step {
    match step {
        DateStep::PreviousDay => Step::PreviousDay,
        DateStep::NextDay => Step::NextDay,
        DateStep::PreviousWeek => Step::PreviousWeek,
        DateStep::NextWeek => Step::NextWeek,
        DateStep::WeekStart => Step::WeekStart,
        DateStep::WeekEnd => Step::WeekEnd,
        DateStep::PreviousMonth => Step::PreviousMonth,
        DateStep::NextMonth => Step::NextMonth,
        DateStep::PreviousYear => Step::PreviousYear,
        DateStep::NextYear => Step::NextYear,
    }
}
