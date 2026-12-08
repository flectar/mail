//! Duration tracking while typing in the calendar event editor.
use chrono::{Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc};

pub(crate) struct EditorTiming {
    duration: Option<Duration>,
    all_day: bool,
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
            duration: duration_millis.map(Duration::milliseconds),
            all_day,
            end_edited: false,
        }
    }

    pub(crate) fn edit_end(&mut self) {
        // Even incomplete input belongs to the user from this point on.
        self.end_edited = true;
    }

    pub(crate) fn end_edited(&self) -> bool {
        self.end_edited
    }

    /// Until To is edited, retain the known duration even in a clock fold,
    /// where the displayed end may have the same HH:MM as the start.
    pub(crate) fn new_event_times(
        &self,
        start: NaiveDateTime,
        end: NaiveDateTime,
    ) -> Result<(i64, i64), EventTimeError> {
        if self.end_edited {
            return new_event_times(start, end);
        }
        let start = editor_timestamp(start, false, false)?;
        let end = start
            .checked_add(self.duration.unwrap_or_default().num_milliseconds())
            .ok_or(EventTimeError::EndBeforeStart)?;
        valid_range(start, end)
    }

    /// Keep the elapsed length until the user edits To. All-day dates are
    /// inclusive in the form and UTC-midnight sentinels in storage.
    pub(crate) fn followed_end(&self, start: NaiveDateTime) -> Option<NaiveDateTime> {
        if self.end_edited {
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
