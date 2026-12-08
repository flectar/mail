//! Duration tracking while typing in the calendar event editor.
use chrono::{Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc};

pub(crate) struct EditorTiming {
    duration: Option<Duration>,
    all_day: bool,
    end_edited: bool,
    keep_duration: bool,
}

impl Default for EditorTiming {
    fn default() -> Self {
        Self::new(Some(3_600_000), false)
    }
}

impl EditorTiming {
    pub(crate) fn new(duration_millis: Option<i64>, all_day: bool) -> Self {
        Self {
            duration: duration_millis.map(Duration::milliseconds),
            all_day,
            end_edited: false,
            keep_duration: true,
        }
    }

    pub(crate) fn edit_end(&mut self) {
        // Even incomplete input belongs to the user from this point on.
        self.end_edited = true;
        self.keep_duration = false;
    }

    pub(crate) fn end_edited(&self) -> bool {
        self.end_edited || !self.keep_duration
    }

    /// Re-locking uses the endpoints currently shown, not the duration with
    /// which the editor originally opened.
    pub(crate) fn set_locked(
        &mut self,
        locked: bool,
        start: NaiveDateTime,
        end: NaiveDateTime,
    ) -> Result<(), EventTimeError> {
        if locked {
            let (start, end) = self.explicit_times(start, end)?;
            self.duration = Some(Duration::milliseconds(end - start));
        }
        self.keep_duration = locked;
        self.end_edited = true;
        Ok(())
    }

    pub(crate) fn set_all_day(
        &mut self,
        all_day: bool,
        start: NaiveDateTime,
        end: NaiveDateTime,
    ) -> Result<(), EventTimeError> {
        let duration = valid_range(
            editor_timestamp(start, all_day, false)?,
            editor_timestamp(end, all_day, true)?,
        )?;
        self.all_day = all_day;
        self.duration = Some(Duration::milliseconds(duration.1 - duration.0));
        self.end_edited = true;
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

    /// Until To is edited, retain the known duration even in a clock fold,
    /// where the displayed end may have the same HH:MM as the start.
    pub(crate) fn new_event_times(
        &self,
        start: NaiveDateTime,
        end: NaiveDateTime,
    ) -> Result<(i64, i64), EventTimeError> {
        if !self.keep_duration {
            return self.explicit_times(start, end);
        }
        let start = editor_timestamp(start, self.all_day, false)?;
        let end = start
            .checked_add(self.duration.unwrap_or_default().num_milliseconds())
            .ok_or(EventTimeError::EndBeforeStart)?;
        valid_range(start, end)
    }

    /// Keep the elapsed length until the user edits To. All-day dates are
    /// inclusive in the form and UTC-midnight sentinels in storage.
    pub(crate) fn followed_end(&self, start: NaiveDateTime) -> Option<NaiveDateTime> {
        if !self.keep_duration {
            return None;
        }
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

#[derive(Debug, PartialEq, Eq)]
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
    use chrono::NaiveDate;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    #[test]
    fn unlocking_and_relocking_uses_the_current_duration() {
        let mut timing = EditorTiming::default();
        timing
            .set_locked(false, at(10, 9, 0), at(10, 10, 0))
            .unwrap();
        assert_eq!(timing.followed_end(at(10, 8, 0)), None);
        assert_eq!(
            timing.new_event_times(at(10, 8, 0), at(10, 10, 0)),
            new_event_times(at(10, 8, 0), at(10, 10, 0))
        );
        timing
            .set_locked(true, at(10, 8, 0), at(10, 10, 0))
            .unwrap();
        let end = timing.followed_end(at(11, 23, 0)).unwrap();
        assert_eq!(end, at(12, 1, 0));
        let (start, end) = timing.new_event_times(at(11, 23, 0), end).unwrap();
        assert_eq!(end - start, 2 * 3_600_000);
        assert!(timing.end_edited());
    }

    #[test]
    fn editing_the_end_unlocks_and_may_be_relocked() {
        let mut timing = EditorTiming::default();
        timing.edit_end();
        assert!(timing.end_edited());
        assert_eq!(timing.followed_end(at(10, 9, 0)), None);
        timing
            .set_locked(true, at(10, 9, 0), at(10, 10, 30))
            .unwrap();
        assert_eq!(timing.followed_end(at(10, 11, 0)), Some(at(10, 12, 30)));
        assert_eq!(
            timing.set_locked(true, at(10, 12, 0), at(10, 10, 30)),
            Err(EventTimeError::EndBeforeStart)
        );
    }

    #[test]
    fn all_day_creation_and_mode_changes_use_exclusive_utc_midnights() {
        let mut timing = EditorTiming::default();
        timing
            .set_all_day(true, at(10, 0, 0), at(12, 0, 0))
            .unwrap();
        let (start, end) = timing.new_event_times(at(10, 0, 0), at(12, 0, 0)).unwrap();
        assert_eq!(start, at(10, 0, 0).and_utc().timestamp_millis());
        assert_eq!(end, at(13, 0, 0).and_utc().timestamp_millis());
        assert_eq!(timing.followed_end(at(11, 0, 0)), Some(at(13, 0, 0)));
        timing
            .set_all_day(false, at(10, 9, 0), at(10, 10, 0))
            .unwrap();
        assert_eq!(timing.followed_end(at(11, 9, 0)), Some(at(11, 10, 0)));
        let (start, end) = timing.new_event_times(at(11, 9, 0), at(11, 10, 0)).unwrap();
        assert_eq!(end - start, 3_600_000);
    }
}
