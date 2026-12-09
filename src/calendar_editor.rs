//! The times in the calendar event editor. Moving the start keeps the
//! event's length, and setting the end sets a new length, as calendar apps
//! do it (Thunderbird's calendar-item-iframe.js, Outlook's Office.js
//! `Time.setAsync`).
use chrono::{Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};

/// The editor's time fields as the dialog holds them: ISO 8601 dates and
/// minutes after midnight. All-day events hide the times, which keep their
/// values for when the event gets times again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EditorFields {
    pub(crate) start_date: String,
    pub(crate) start_minutes: i32,
    pub(crate) end_date: String,
    pub(crate) end_minutes: i32,
    pub(crate) all_day: bool,
}

impl EditorFields {
    /// The start shown, if its fields read as a date and time.
    pub(crate) fn start(&self) -> Option<NaiveDateTime> {
        editor_endpoint(&self.start_date, self.start_minutes, self.all_day)
    }

    pub(crate) fn end(&self) -> Option<NaiveDateTime> {
        editor_endpoint(&self.end_date, self.end_minutes, self.all_day)
    }
}

/// An endpoint from its fields. An all-day event's is its date, whatever its
/// hidden time says.
pub(crate) fn editor_endpoint(date: &str, minutes: i32, all_day: bool) -> Option<NaiveDateTime> {
    let date = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok()?;
    let time = if all_day {
        NaiveTime::MIN
    } else {
        let seconds = u32::try_from(minutes).ok()?.checked_mul(60)?;
        NaiveTime::from_num_seconds_from_midnight_opt(seconds, 0)?
    };
    Some(date.and_time(time))
}

pub(crate) struct EditorTiming {
    keep_duration: bool,
    /// How long the event lasts, which a moved start keeps. None for an event
    /// without an end.
    duration: Option<Duration>,
    all_day: bool,
    /// The end was set in the editor, rather than kept by the length the
    /// event came with.
    end_edited: bool,
}

impl Default for EditorTiming {
    fn default() -> Self {
        Self::new(Some(3_600_000), false)
    }
}

impl EditorTiming {
    pub(crate) fn new(duration_millis: Option<i64>, all_day: bool) -> Self {
        Self {
            keep_duration: true,
            duration: duration_millis.map(Duration::milliseconds),
            all_day,
            end_edited: false,
        }
    }

    pub(crate) fn end_edited(&self) -> bool {
        self.end_edited
    }

    /// The start changed: the end fields that keep the event's length, or
    /// none while the start doesn't read as a time.
    pub(crate) fn start_changed(&self, fields: &EditorFields) -> Option<(String, i32)> {
        if !self.keep_duration {
            return None;
        }
        let end = self.followed_end(fields.start()?)?;
        let minutes = if fields.all_day {
            fields.end_minutes
        } else {
            (end.time() - NaiveTime::MIN).num_minutes() as i32
        };
        Some((end.date().format("%Y-%m-%d").to_string(), minutes))
    }

    /// The end changed: the event now lasts from the start shown to it. An
    /// end before the start keeps the length the event had, so moving the
    /// start puts the end after it again.
    pub(crate) fn end_changed(&mut self, fields: &EditorFields) -> Result<(), EventTimeError> {
        self.end_edited = true;
        let (Some(start), Some(end)) = (fields.start(), fields.end()) else {
            return Ok(());
        };
        let (start, end) = self.explicit_times(start, end)?;
        self.duration = Some(Duration::milliseconds(end - start));
        Ok(())
    }

    /// An explicit unlock keeps the endpoints independent. Re-locking uses
    /// the duration currently shown, not the one the event originally had.
    pub(crate) fn set_locked(
        &mut self,
        locked: bool,
        fields: &EditorFields,
    ) -> Result<(), EventTimeError> {
        if locked {
            if let Err(error) = self.end_changed(fields) {
                self.keep_duration = false;
                return Err(error);
            }
        } else {
            self.end_edited = true;
        }
        self.keep_duration = locked;
        Ok(())
    }

    /// All day was turned on or off: the length is what the fields show in
    /// the new mode.
    pub(crate) fn mode_changed(&mut self, fields: &EditorFields) -> Result<(), EventTimeError> {
        self.all_day = fields.all_day;
        self.end_edited = true;
        let (Some(start), Some(end)) = (fields.start(), fields.end()) else {
            return Ok(());
        };
        let (start, end) = self.explicit_times(start, end)?;
        self.duration = Some(Duration::milliseconds(end - start));
        Ok(())
    }

    fn explicit_times(
        &self,
        start: NaiveDateTime,
        end: NaiveDateTime,
    ) -> Result<(i64, i64), EventTimeError> {
        valid_range(
            editor_timestamp(start, self.all_day, false)?,
            editor_timestamp(end, self.all_day, true)?,
        )
    }

    /// A new event's times. While the end follows the start they come from
    /// the length, which stays right in a clock fold, where the end shown
    /// may read the same as the start.
    pub(crate) fn new_event_times(
        &self,
        start: NaiveDateTime,
        end: NaiveDateTime,
    ) -> Result<(i64, i64), EventTimeError> {
        if self.end_edited {
            return self.explicit_times(start, end);
        }
        let start = editor_timestamp(start, self.all_day, false)?;
        let end = start
            .checked_add(self.duration.unwrap_or_default().num_milliseconds())
            .ok_or(EventTimeError::EndBeforeStart)?;
        valid_range(start, end)
    }

    /// What saving would find wrong with the times shown, as the editor can
    /// tell it while they change: a time the clocks skip, or an end before
    /// the start. An event that came without an end keeps having none until
    /// one is set, so it has none to check.
    pub(crate) fn check(&self, fields: &EditorFields) -> Result<(), EventTimeError> {
        let (Some(start), Some(end)) = (fields.start(), fields.end()) else {
            return Ok(());
        };
        if self.duration.is_none() && !self.end_edited {
            return editor_timestamp(start, self.all_day, false).map(|_| ());
        }
        self.new_event_times(start, end).map(|_| ())
    }

    /// Where the end goes when the start moves to `start`. All-day dates are
    /// inclusive in the form and UTC-midnight sentinels in storage.
    pub(crate) fn followed_end(&self, start: NaiveDateTime) -> Option<NaiveDateTime> {
        if self.all_day {
            let duration = self.duration.unwrap_or_else(|| Duration::days(1));
            let end = start
                .date()
                .and_time(NaiveTime::MIN)
                .checked_add_signed(duration)?
                .checked_sub_signed(Duration::days(1))?;
            Some(end)
        } else {
            let start = Local.from_local_datetime(&start).earliest()?;
            let end = start.checked_add_signed(self.duration.unwrap_or_default())?;
            // Going through UTC also normalizes the offset across DST.
            Some(
                Utc.timestamp_millis_opt(end.timestamp_millis())
                    .single()?
                    .with_timezone(&Local)
                    .naive_local(),
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventTimeError {
    MissingLocalTime,
    EndBeforeStart,
}

pub(crate) fn editor_timestamp(
    value: NaiveDateTime,
    all_day: bool,
    end: bool,
) -> Result<i64, EventTimeError> {
    if all_day {
        let date = if end {
            value
                .date()
                .succ_opt()
                .ok_or(EventTimeError::EndBeforeStart)?
        } else {
            value.date()
        };
        Ok(date.and_time(NaiveTime::MIN).and_utc().timestamp_millis())
    } else {
        Local
            .from_local_datetime(&value)
            .earliest()
            .map(|value| value.timestamp_millis())
            .ok_or(EventTimeError::MissingLocalTime)
    }
}

/// Explicit endpoints each resolve independently in the current time zone.
#[cfg(test)]
pub(crate) fn new_event_times(
    start: NaiveDateTime,
    end: NaiveDateTime,
) -> Result<(i64, i64), EventTimeError> {
    valid_range(
        editor_timestamp(start, false, false)?,
        editor_timestamp(end, false, true)?,
    )
}

fn valid_range(start: i64, end: i64) -> Result<(i64, i64), EventTimeError> {
    if end <= start {
        return Err(EventTimeError::EndBeforeStart);
    }
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn fields(start: (u32, i32), end: (u32, i32), all_day: bool) -> EditorFields {
        EditorFields {
            start_date: format!("2026-12-{:02}", start.0),
            start_minutes: start.1,
            end_date: format!("2026-12-{:02}", end.0),
            end_minutes: end.1,
            all_day,
        }
    }

    #[test]
    fn the_end_keeps_the_length_and_a_set_end_sets_a_new_one() {
        let mut timing = EditorTiming::default();
        // Moving the start keeps the hour the event lasts.
        let moved = fields((10, 13 * 60), (10, 10 * 60), false);
        assert_eq!(
            timing.start_changed(&moved),
            Some(("2026-12-10".into(), 14 * 60))
        );
        assert!(!timing.end_edited());

        // Setting the end makes the event last 90 minutes ...
        let set = fields((10, 9 * 60), (10, 10 * 60 + 30), false);
        assert_eq!(timing.end_changed(&set), Ok(()));
        assert!(timing.end_edited());
        // ... which the end keeps when the start moves again, also past
        // midnight.
        let late = fields((10, 23 * 60), (10, 10 * 60 + 30), false);
        assert_eq!(timing.start_changed(&late), Some(("2026-12-11".into(), 30)));
        let (start, end) = timing
            .new_event_times(at(10, 23, 0), at(11, 0, 30))
            .unwrap();
        assert_eq!(end - start, 90 * 60_000);
    }

    #[test]
    fn an_end_before_the_start_keeps_the_length_it_had() {
        let mut timing = EditorTiming::default();
        let before = fields((10, 9 * 60), (10, 8 * 60), false);
        assert_eq!(
            timing.end_changed(&before),
            Err(EventTimeError::EndBeforeStart)
        );
        assert_eq!(
            timing.start_changed(&before),
            Some(("2026-12-10".into(), 10 * 60))
        );
        // Fields that don't read as a time yet leave everything as it was.
        let unread = EditorFields {
            end_date: String::new(),
            ..before.clone()
        };
        assert_eq!(timing.end_changed(&unread), Ok(()));
        assert_eq!(
            timing.start_changed(&unread),
            Some(("2026-12-10".into(), 10 * 60))
        );
        let no_start = EditorFields {
            start_minutes: -1,
            ..before
        };
        assert_eq!(timing.start_changed(&no_start), None);
    }

    #[test]
    fn the_check_finds_what_saving_would() {
        let mut timing = EditorTiming::default();
        let hour = fields((10, 9 * 60), (10, 10 * 60), false);
        assert_eq!(timing.check(&hour), Ok(()));
        // A set end before the start is wrong until the start moves.
        let before = fields((10, 9 * 60), (10, 8 * 60), false);
        assert_eq!(
            timing.end_changed(&before),
            Err(EventTimeError::EndBeforeStart)
        );
        assert_eq!(timing.check(&before), Err(EventTimeError::EndBeforeStart));
        let (date, minutes) = timing.start_changed(&before).unwrap();
        let followed = EditorFields {
            end_date: date,
            end_minutes: minutes,
            ..before.clone()
        };
        assert_eq!(timing.check(&followed), Ok(()));
        // An event that came without an end shows its start as the end, and
        // keeps having no end.
        let no_end = EditorTiming::new(None, false);
        let same = fields((10, 9 * 60), (10, 9 * 60), false);
        assert_eq!(no_end.check(&same), Ok(()));
        // Text that isn't a time yet is the field's to report.
        let unread = EditorFields {
            end_minutes: -1,
            ..before.clone()
        };
        assert_eq!(timing.check(&unread), Ok(()));
    }

    #[test]
    fn all_day_events_use_inclusive_dates_and_exclusive_utc_midnights() {
        let mut timing = EditorTiming::default();
        // The hidden times stay as they were.
        let three_days = fields((10, 9 * 60), (12, 10 * 60), true);
        assert_eq!(timing.mode_changed(&three_days), Ok(()));
        let (start, end) = timing.new_event_times(at(10, 0, 0), at(12, 0, 0)).unwrap();
        assert_eq!(start, at(10, 0, 0).and_utc().timestamp_millis());
        assert_eq!(end, at(13, 0, 0).and_utc().timestamp_millis());
        let moved = fields((11, 9 * 60), (12, 10 * 60), true);
        assert_eq!(
            timing.start_changed(&moved),
            Some(("2026-12-13".into(), 10 * 60))
        );

        let timed = fields((10, 9 * 60), (10, 10 * 60), false);
        assert_eq!(timing.mode_changed(&timed), Ok(()));
        let moved = fields((11, 9 * 60), (10, 10 * 60), false);
        assert_eq!(
            timing.start_changed(&moved),
            Some(("2026-12-11".into(), 10 * 60))
        );
        let (start, end) = timing.new_event_times(at(11, 9, 0), at(11, 10, 0)).unwrap();
        assert_eq!(end - start, 3_600_000);
    }

    #[test]
    fn endpoints_read_iso_dates_and_minutes() {
        assert_eq!(
            editor_endpoint("2026-12-10", 9 * 60 + 5, false),
            Some(at(10, 9, 5))
        );
        assert_eq!(
            editor_endpoint(" 2026-12-10 ", 0, false),
            Some(at(10, 0, 0))
        );
        assert_eq!(
            editor_endpoint("2026-12-10", 13 * 60, true),
            Some(at(10, 0, 0))
        );
        assert_eq!(editor_endpoint("2026-12-10", -1, true), Some(at(10, 0, 0)));
        assert_eq!(editor_endpoint("2026-12-10", -1, false), None);
        assert_eq!(editor_endpoint("2026-12-10", 24 * 60, false), None);
        assert_eq!(editor_endpoint("Thu, Dec 10, 2026", 0, false), None);
        assert_eq!(editor_endpoint("", 0, false), None);
    }

    #[test]
    fn optional_duration_unlock_and_relock_use_the_current_endpoints() {
        let mut timing = EditorTiming::default();
        let shown = fields((10, 9 * 60), (10, 11 * 60), false);
        timing.set_locked(false, &shown).unwrap();
        assert_eq!(timing.start_changed(&shown), None);
        timing.set_locked(true, &shown).unwrap();
        let moved = fields((11, 23 * 60), (10, 11 * 60), false);
        assert_eq!(
            timing.start_changed(&moved),
            Some(("2026-12-12".into(), 60))
        );
    }
}
