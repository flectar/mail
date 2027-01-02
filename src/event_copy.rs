//! "Duplicate" in an event's menu (#2221): a new event in the editor with what
//! the event says. It becomes an event of its own once it is saved.

use crate::calendar::{EventPlace, EventPrefill, LocalCalendarEvent};
use crate::calendar_editor::{EditorFields, EditorTiming};
use chrono::{Duration, NaiveTime};
use flectar_mail_core::calendar::editor::EventEditorDetails;
use flectar_mail_core::models::Address;

/// What the editor opens a copy of `event` with. `details` and `reminders`
/// are the event's, and `guests` the people the copy invites. The copy
/// doesn't repeat: one date of a series becomes a single event. The event's
/// own links stay with it, as its meeting link leads to its meeting.
pub(crate) fn prefill(
    event: &LocalCalendarEvent,
    details: EventEditorDetails,
    reminders: Vec<i64>,
    guests: &[Address],
) -> EventPrefill {
    EventPrefill {
        place: Some(match event.calendar_id {
            Some(calendar) => EventPlace::Calendar(calendar),
            None if event.account_id == 0 => EventPlace::ThisDevice,
            None => EventPlace::Account(event.account_id),
        }),
        title: event.title.clone(),
        location: event.location.clone(),
        times: Some(times(event)),
        attendees: crate::calendar_form::attendees_text(guests),
        notes: event.description.clone(),
        details: EventEditorDetails {
            categories: details.categories,
            html: details.html,
            class: details.class,
            free: details.free,
            ..EventEditorDetails::default()
        },
        reminders: Some(reminders),
        link: None,
    }
}

/// The event's times. One without an end gets the length it is drawn with,
/// as a new event needs one.
fn times(event: &LocalCalendarEvent) -> EditorFields {
    let length = event
        .given_end
        .map(|end| end - event.occurrence_start)
        .filter(|length| *length > 0)
        .unwrap_or_else(|| {
            if event.all_day {
                Duration::days(1)
            } else {
                Duration::minutes(30)
            }
            .num_milliseconds()
        });
    let start = event.span().start;
    let end = EditorTiming::new(Some(length), event.all_day)
        .followed_end(start)
        .unwrap_or(start);
    let minutes = |time: NaiveTime| (time - NaiveTime::MIN).num_minutes() as i32;
    // An all-day event's hidden times are the ones a new event gets.
    let (start_minutes, end_minutes) = if event.all_day {
        (9 * 60, 10 * 60)
    } else {
        (minutes(start.time()), minutes(end.time()))
    };
    EditorFields {
        start_date: start.format("%Y-%m-%d").to_string(),
        start_minutes,
        end_date: end.format("%Y-%m-%d").to_string(),
        end_minutes,
        all_day: event.all_day,
    }
}
