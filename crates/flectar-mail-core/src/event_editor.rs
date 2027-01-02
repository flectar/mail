//! Atomic saving of the extra calendar editor fields with the basic event.
use crate::{
    Core, caldav, calendar,
    db::repo,
    error::{CoreError, Result},
    models::CalendarConnectionKind,
};
use calendar::editor::{EventEditorDetails, EventEditorPatch};
use chrono::{TimeZone, Utc};
use repo::calendar::EditedFields;

impl Core {
    pub async fn event_editor_details(
        &self,
        event_id: i64,
        occurrence: Option<i64>,
    ) -> Result<EventEditorDetails> {
        self.calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, event_id)?
                    .filter(|r| !r.deleted)
                    .ok_or_else(|| CoreError::NotFound("event".into()))?;
                let master = caldav::push::build_put_body(&row, None);
                let has_overrides =
                    calendar::editor::read(&master, &row.ical_uid, None).has_overrides;
                let raw = match occurrence {
                    Some(original) => occurrence_copy(conn, &row, original)?,
                    None => caldav::push::build_put_body(&row, None),
                };
                let mut details =
                    calendar::editor::read_on(&raw, &row.ical_uid, occurrence, row.on_google);
                details.has_overrides = has_overrides;
                details.rrule = row.event.rrule;
                Ok(details)
            })
            .await
    }
}

/// Whether the calendar `calendar_id` is on Google, whose copies keep a
/// formatted description as HTML in DESCRIPTION (see
/// [`calendar::editor::apply_edited`]).
pub(crate) fn on_google(conn: &rusqlite::Connection, calendar_id: Option<i64>) -> Result<bool> {
    Ok(calendar_id
        .map(|id| repo::caldav::get_calendar(conn, id))
        .transpose()?
        .flatten()
        .is_some_and(|calendar| caldav::google_calendar_id(&calendar.url).is_some()))
}

/// The real displayed instance plus its still-pending local changes. Reading
/// or changing one Graph instance must not inherit stale master HTML/categories.
pub(crate) fn occurrence_copy(
    conn: &rusqlite::Connection,
    master: &repo::calendar::SyncRow,
    original: i64,
) -> Result<String> {
    let mut raw = caldav::push::build_put_body(master, None);
    if !master.event.is_local || master.event.rrule.is_none() {
        return Ok(raw);
    }
    let microsoft = master
        .event
        .calendar_id
        .map(|id| repo::caldav::get_calendar(conn, id))
        .transpose()?
        .flatten()
        .is_some_and(|calendar| calendar.kind == CalendarConnectionKind::Microsoft);
    if !microsoft {
        return Ok(raw);
    }
    if master.edited.is_empty()
        && let Some(instance) = repo::calendar::graph_occurrence_row(conn, master, original)?
        && let Some(copy) = instance.ical_raw.as_deref().and_then(|instance_raw| {
            calendar::editor::with_occurrence_copy(
                &raw,
                &master.ical_uid,
                instance_raw,
                &instance.ical_uid,
                original,
            )
        })
    {
        raw = copy;
    }
    for payload in repo::actions::waiting_occurrences(conn, master.event.account_id)? {
        if payload.get("eventId").and_then(serde_json::Value::as_i64) != Some(master.event.id)
            || payload
                .get("occurrence")
                .and_then(serde_json::Value::as_i64)
                != Some(original)
        {
            continue;
        }
        let queued: caldav::task::QueuedOccurrence = serde_json::from_value(payload)?;
        // Only Microsoft calendars get here, never Google, so the standard
        // form is the one to write.
        if let Some(copy) = queued.applied(&raw, &master.ical_uid, false) {
            raw = copy;
        }
    }
    Ok(raw)
}

/// Called inside the same transaction as creation/the basic field update,
/// before any sync task is nudged. Canceling the dialog therefore saves none
/// of these fields, and a failed metadata validation saves none of the edit.
pub(crate) fn apply_in(
    conn: &rusqlite::Connection,
    event_id: i64,
    occurrence: Option<i64>,
    patch: &EventEditorPatch,
) -> Result<()> {
    let row = repo::calendar::sync_row_for(conn, event_id)?
        .ok_or_else(|| CoreError::NotFound("event".into()))?;
    let mut raw = caldav::push::build_put_body(&row, None);
    // An all-day event is in no zone.
    let zones = patch.zones.as_ref().filter(|_| !row.event.all_day);
    if let Some(zones) = zones {
        raw = calendar::event_zones::put_in(&raw, &row.ical_uid, zones)?;
    }
    let before = row.ical_raw.as_deref().and_then(|raw| {
        calendar::parse_ics(raw)
            .into_iter()
            .find(|event| event.uid == row.ical_uid && event.recurrence_id_ms.is_none())
    });
    let mode_changed = before
        .as_ref()
        .is_some_and(|before| before.all_day != row.event.all_day);
    if mode_changed
        && row.ical_raw.as_deref().is_some_and(|raw| {
            !calendar::edit::mode_change_preserves_exceptions(raw, &row.ical_uid, row.event.all_day)
        })
    {
        return Err(CoreError::Other(
            calendar::editor::EXCEPTION_MODE_ERROR.into(),
        ));
    }
    // A series given a time of day goes on this device's time zone (see
    // `calendar::edit::edited`), where it keeps that time when clocks
    // change. Without one the series stays all day, as a timed event can't
    // be made to repeat then (see `calendar::editor::apply_edited`).
    if mode_changed
        && !row.event.all_day
        && patch
            .rrule
            .as_deref()
            .or(row.event.rrule.as_deref())
            .is_some_and(|rule| !rule.is_empty())
        && calendar::editor::time_zone(&raw, &row.ical_uid).is_none()
    {
        return Err(CoreError::Other(
            calendar::editor::LOCAL_TIME_ZONE_ERROR.into(),
        ));
    }
    let rule_changed = patch.rrule.is_some();
    let timing_changed = mode_changed
        || before
            .as_ref()
            .is_none_or(|b| b.starts_at_ms != row.event.starts_at);
    let old_start = before.as_ref().filter(|_| timing_changed).and_then(|b| {
        calendar::repetition(row.ical_raw.as_deref()?)
            .0
            .wall(b.starts_at_ms)
    });
    let mut checked = patch.clone();
    if mode_changed && checked.rrule.is_none() {
        let old = calendar::repetition(row.ical_raw.as_deref().unwrap_or(&raw)).0;
        let new = calendar::repetition(&raw).0;
        let date_shift = old_start
            .zip(new.wall(row.event.starts_at))
            .map(|(old, new)| new.date() - old.date())
            .unwrap_or_default();
        checked.rrule = row.event.rrule.as_ref().map(|rule| {
            rule.split(';')
                .map(|part| {
                    let Some((at, date)) = part.strip_prefix("UNTIL=").and_then(calendar::parse_dt)
                    else {
                        return part.to_owned();
                    };
                    let wall = if date {
                        Utc.timestamp_millis_opt(at).single().map(|d| d.naive_utc())
                    } else {
                        old.wall(at)
                    };
                    let Some(wall) = wall else {
                        return part.to_owned();
                    };
                    let wall = wall + date_shift;
                    if row.event.all_day {
                        format!("UNTIL={}", wall.format("%Y%m%d"))
                    } else {
                        let end = wall.date().and_hms_opt(23, 59, 59).unwrap();
                        new.instant(end).map_or_else(
                            || part.to_owned(),
                            |at| format!("UNTIL={}", calendar::fmt_utc(at)),
                        )
                    }
                })
                .collect::<Vec<_>>()
                .join(";")
        });
    }
    let patch = &checked;
    let calendar = row
        .event
        .calendar_id
        .map(|id| repo::caldav::get_calendar(conn, id))
        .transpose()?
        .flatten();
    let copy = calendar::editor::apply_edited(
        row.ical_raw.as_deref().unwrap_or(&raw),
        &raw,
        &row.ical_uid,
        occurrence,
        &checked,
        calendar
            .as_ref()
            .is_some_and(|calendar| caldav::google_calendar_id(&calendar.url).is_some()),
    )?;
    // Imported rules need not include DTSTART. Retiming on the same
    // civil day (including an automatic UNTIL conversion) keeps them valid.
    if (rule_changed || old_start.is_some())
        && let Some(rule) = patch
            .rrule
            .as_deref()
            .or(row.event.rrule.as_deref())
            .filter(|rule| !rule.is_empty())
        && let Some(wall) = calendar::repetition(&copy).0.wall(row.event.starts_at)
        && (rule_changed || old_start.is_some_and(|old| old.date() != wall.date()))
        && !calendar::editor::rule_includes_date(rule, &wall.date().format("%Y-%m-%d").to_string())
    {
        return Err(CoreError::Other(calendar::editor::START_DAY_ERROR.into()));
    }
    validate_provider(
        patch,
        calendar.as_ref().map(|c| c.kind),
        row.event.starts_at,
    )?;
    if (patch.rrule.is_some() || timing_changed || zones.is_some())
        && calendar
            .as_ref()
            .is_some_and(|c| c.kind == CalendarConnectionKind::Microsoft)
    {
        let zone = calendar::editor::time_zone(&copy, &row.ical_uid);
        if let Some(zone) = &zone {
            calendar::editor::graph_time_zone(zone)?;
        }
        let effective = calendar::parse_ics(&copy)
            .into_iter()
            .find(|event| event.uid == row.ical_uid && event.recurrence_id_ms.is_none())
            .and_then(|event| event.rrule);
        calendar::editor::graph_recurrence_in(
            effective.as_deref(),
            row.event.starts_at,
            zone.as_deref(),
        )?;
    }
    if patch.is_empty() {
        return Ok(());
    }
    if let Some(rule) = &patch.rrule
        && let Some(until) = rule.split(';').find_map(|p| p.strip_prefix("UNTIL="))
        && calendar::parse_dt(until).is_some_and(|(until, _)| until < row.event.starts_at)
    {
        return Err(CoreError::Other(
            "the last repeat date is before the event starts".into(),
        ));
    }
    if let Some(minutes) = &patch.reminders {
        repo::event_reminders::choose(conn, event_id, minutes)?;
        if calendar.is_some() {
            repo::event_reminders::send_choice(conn, row.event.account_id, event_id)?;
        }
    }
    if patch.categories.is_none()
        && patch.html.is_none()
        && patch.rrule.is_none()
        && zones.is_none()
    {
        return Ok(());
    }
    let mut fields = EditedFields::default();
    // The rule's last day is on the clock of the zone.
    let mut rule = patch.rrule.clone();
    if zones.is_some() {
        fields = fields | EditedFields::TIMES;
        if rule.is_none() && row.event.rrule.is_some() {
            fields = fields | EditedFields::RECURRENCE;
            rule = calendar::parse_ics(&copy)
                .into_iter()
                .find(|event| event.uid == row.ical_uid && event.recurrence_id_ms.is_none())
                .and_then(|event| event.rrule);
        }
    }
    if patch.categories.is_some() {
        fields = fields | EditedFields::CATEGORIES;
    }
    if patch.html.is_some() {
        fields = fields | EditedFields::DESCRIPTION;
    }
    if patch.rrule.is_some() {
        fields = fields | EditedFields::RECURRENCE;
    }
    repo::calendar::set_series_copy(conn, event_id, &copy, None)?;
    conn.execute(
        "UPDATE calendar_events SET rrule = CASE WHEN ?2 THEN NULLIF(?3,'') ELSE rrule END,
         edited_fields = edited_fields | ?4, dirty = 1 WHERE id = ?1",
        rusqlite::params![event_id, rule.is_some(), rule, fields.bits()],
    )?;
    Ok(())
}

pub(crate) fn validate_provider(
    patch: &EventEditorPatch,
    kind: Option<CalendarConnectionKind>,
    _start: i64,
) -> Result<()> {
    let microsoft = kind == Some(CalendarConnectionKind::Microsoft);
    let most = if microsoft { 1 } else { 5 };
    if patch
        .reminders
        .as_ref()
        .is_some_and(|minutes| minutes.len() > most)
    {
        return Err(CoreError::Other(format!(
            "this calendar supports at most {most} reminders"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UpdateEventArgs;

    #[test]
    fn mode_only_saves_convert_until_preserve_overrides_and_roll_back_invalid_dates() {
        // This device's time zone, which a series given a time of day goes on.
        let _zone = calendar::test_zone::set("UTC");
        // The imported Friday pattern starts on Thursday and its exception
        // locks the rule controls. Neither retiming nor mode changes edit it.
        for (floating, pattern) in [
            (false, "DAILY"),
            (true, "DAILY"),
            (false, "WEEKLY;BYDAY=FR"),
        ] {
            let suffix = if floating { "" } else { "Z" };
            let raw = format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:mode\r\n\
                DTSTART:20261210T090000{suffix}\r\nDTEND:20261210T100000{suffix}\r\n\
                RRULE:FREQ={pattern};UNTIL=20261220T090000{suffix}\r\nSUMMARY:Master\r\nEND:VEVENT\r\n\
                BEGIN:VEVENT\r\nUID:mode\r\nRECURRENCE-ID:20261211T090000{suffix}\r\n\
                DTSTART:20261212T090000{suffix}\r\nDTEND:20261212T100000{suffix}\r\n\
                SUMMARY:Own title\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            );
            let source = calendar::parse_ics(&raw).remove(0);
            let mut conn = rusqlite::Connection::open_in_memory().unwrap();
            crate::db::calendar_migrations::run(&mut conn).unwrap();
            let id = repo::calendar::insert_local(
                &conn,
                0,
                None,
                "mode",
                "Master",
                None,
                None,
                None,
                None,
                "",
                &[],
                source.starts_at_ms,
                source.ends_at_ms.unwrap(),
                false,
            )
            .unwrap();
            repo::calendar::set_series_copy(&conn, id, &raw, source.rrule.as_deref()).unwrap();
            let day = calendar::parse_dt("20261210").unwrap().0;
            let mut edit = UpdateEventArgs {
                event_id: id,
                summary: "Master".into(),
                location: None,
                description: None,
                join_url: None,
                starts_at: day,
                ends_at: Some(day + 86_400_000),
                all_day: true,
                attendees: vec![],
                notify: false,
                occurrence: None,
                series: true,
            };
            {
                let tx = conn.transaction().unwrap();
                repo::calendar::update_local_fields(&tx, &edit, &[]).unwrap();
                apply_in(&tx, id, None, &EventEditorPatch::default()).unwrap();
                tx.commit().unwrap();
            }
            let row = repo::calendar::sync_row_for(&conn, id).unwrap().unwrap();
            assert_eq!(
                row.event.rrule.as_deref(),
                Some(format!("FREQ={pattern};UNTIL=20261220").as_str())
            );
            let saved = row.ical_raw.unwrap();
            let own = calendar::parse_ics(&saved)
                .into_iter()
                .find(|event| event.recurrence_id_ms.is_some())
                .unwrap();
            assert_eq!(own.summary.as_deref(), Some("Own title"));
            assert_eq!(own.recurrence_id_ms, Some(day + 86_400_000));
            assert!(own.all_day);
            assert_eq!(own.starts_at_ms, day + 2 * 86_400_000);
            assert_eq!(own.ends_at_ms, Some(day + 3 * 86_400_000));
            edit.all_day = false;
            edit.starts_at = day + 9 * 3_600_000;
            edit.ends_at = Some(day + 10 * 3_600_000);
            {
                let tx = conn.transaction().unwrap();
                repo::calendar::update_local_fields(&tx, &edit, &[]).unwrap();
                apply_in(&tx, id, None, &EventEditorPatch::default()).unwrap();
                tx.commit().unwrap();
            }
            let before = repo::calendar::sync_row_for(&conn, id).unwrap().unwrap();
            assert!(
                before
                    .event
                    .rrule
                    .as_deref()
                    .unwrap()
                    .ends_with("20261220T235959Z")
            );
            let own = calendar::parse_ics(before.ical_raw.as_deref().unwrap())
                .into_iter()
                .find(|event| event.recurrence_id_ms.is_some())
                .unwrap();
            assert!(!own.all_day);
            assert_eq!(own.recurrence_id_ms, Some(day + 86_400_000 + 9 * 3_600_000));
            assert_eq!(own.starts_at_ms, day + 2 * 86_400_000 + 9 * 3_600_000);
            assert_eq!(own.ends_at_ms, Some(own.starts_at_ms + 3_600_000));
            {
                let tx = conn.transaction().unwrap();
                edit.summary = "Must roll back".into();
                repo::calendar::update_local_fields(&tx, &edit, &[]).unwrap();
                assert!(
                    apply_in(
                        &tx,
                        id,
                        None,
                        &EventEditorPatch {
                            rrule: Some("FREQ=DAILY;UNTIL=20261201".into()),
                            ..Default::default()
                        }
                    )
                    .is_err()
                );
            }
            let after = repo::calendar::sync_row_for(&conn, id).unwrap().unwrap();
            assert_eq!(after.event.summary, before.event.summary);
            assert_eq!(after.ical_raw, before.ical_raw);
            assert_eq!(after.sequence, before.sequence);
            if pattern.contains("BYDAY") {
                edit.summary = "Master".into();
                edit.starts_at += 3_600_000;
                edit.ends_at = edit.ends_at.map(|at| at + 3_600_000);
                repo::calendar::update_local_fields(&conn, &edit, &[]).unwrap();
                apply_in(&conn, id, None, &EventEditorPatch::default()).unwrap();
                edit.starts_at += 2 * 86_400_000;
                edit.ends_at = edit.ends_at.map(|at| at + 2 * 86_400_000);
                repo::calendar::update_local_fields(&conn, &edit, &[]).unwrap();
                assert_eq!(
                    apply_in(&conn, id, None, &EventEditorPatch::default())
                        .unwrap_err()
                        .to_string(),
                    calendar::editor::START_DAY_ERROR,
                );
            }
        }
    }

    #[test]
    fn a_series_given_a_time_keeps_it_on_this_devices_clock() {
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:weekly\r\n\
            DTSTART;VALUE=DATE:20261019\r\nDTEND;VALUE=DATE:20261020\r\n\
            RRULE:FREQ=WEEKLY;UNTIL=20261116\r\nSUMMARY:Weekly\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let source = calendar::parse_ics(raw).remove(0);
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::calendar_migrations::run(&mut conn).unwrap();
        let id = repo::calendar::insert_local(
            &conn,
            0,
            None,
            "weekly",
            "Weekly",
            None,
            None,
            None,
            None,
            "",
            &[],
            source.starts_at_ms,
            source.ends_at_ms.unwrap(),
            true,
        )
        .unwrap();
        repo::calendar::set_series_copy(&conn, id, raw, source.rrule.as_deref()).unwrap();
        // 9:00 to 10:00 in New York, whose summer time ends on 1 November.
        let starts_at = calendar::parse_dt("20261019T130000Z").unwrap().0;
        let edit = UpdateEventArgs {
            event_id: id,
            summary: "Weekly".into(),
            location: None,
            description: None,
            join_url: None,
            starts_at,
            ends_at: Some(starts_at + 3_600_000),
            all_day: false,
            attendees: vec![],
            notify: false,
            occurrence: None,
            series: true,
        };
        {
            // In UTC it would be an hour off for half the year.
            let _zone = calendar::test_zone::set("Nowhere/Unknown");
            let tx = conn.transaction().unwrap();
            repo::calendar::update_local_fields(&tx, &edit, &[]).unwrap();
            assert_eq!(
                apply_in(&tx, id, None, &EventEditorPatch::default())
                    .unwrap_err()
                    .to_string(),
                calendar::editor::LOCAL_TIME_ZONE_ERROR,
            );
        }
        let _zone = calendar::test_zone::set("America/New_York");
        {
            let tx = conn.transaction().unwrap();
            repo::calendar::update_local_fields(&tx, &edit, &[]).unwrap();
            apply_in(&tx, id, None, &EventEditorPatch::default()).unwrap();
            tx.commit().unwrap();
        }
        let row = repo::calendar::sync_row_for(&conn, id).unwrap().unwrap();
        // The last day ends at midnight in New York.
        assert_eq!(
            row.event.rrule.as_deref(),
            Some("FREQ=WEEKLY;UNTIL=20261117T045959Z")
        );
        let copy = row.ical_raw.unwrap();
        assert_eq!(
            calendar::editor::time_zone(&copy, "weekly").as_deref(),
            Some("America/New_York")
        );
        let occurrences = crate::caldav::rrule::expand(
            row.event.rrule.as_deref().unwrap(),
            starts_at,
            3_600_000,
            false,
            Some(&copy),
            starts_at,
            starts_at + 60 * 86_400_000,
        )
        .unwrap();
        assert_eq!(
            occurrences
                .iter()
                .map(|occurrence| calendar::fmt_utc(occurrence.start))
                .collect::<Vec<_>>(),
            [
                "20261019T130000Z",
                "20261026T130000Z",
                "20261102T140000Z",
                "20261109T140000Z",
                "20261116T140000Z",
            ]
        );
    }
}
