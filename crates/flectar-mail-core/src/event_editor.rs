//! Atomic saving of the extra calendar editor fields with the basic event.
use crate::{
    Core, caldav, calendar,
    db::repo,
    error::{CoreError, Result},
    models::CalendarConnectionKind,
};
use calendar::editor::{EventEditorDetails, EventEditorPatch};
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
                let raw = caldav::push::build_put_body(&row, None);
                let mut details = calendar::editor::read(&raw, &row.ical_uid, occurrence);
                details.rrule = row.event.rrule;
                Ok(details)
            })
            .await
    }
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
    if patch.is_empty() {
        return Ok(());
    }
    let row = repo::calendar::sync_row_for(conn, event_id)?
        .ok_or_else(|| CoreError::NotFound("event".into()))?;
    let calendar = row
        .event
        .calendar_id
        .map(|id| repo::caldav::get_calendar(conn, id))
        .transpose()?
        .flatten();
    validate_provider(
        patch,
        calendar.as_ref().map(|c| c.kind),
        row.event.starts_at,
    )?;
    if let Some(rule) = &patch.rrule {
        if let Some(until) = rule.split(';').find_map(|p| p.strip_prefix("UNTIL="))
            && calendar::parse_dt(until).is_some_and(|(until, _)| until < row.event.starts_at)
        {
            return Err(CoreError::Other(
                "the last repeat date is before the event starts".into(),
            ));
        }
    }
    if let Some(minutes) = &patch.reminders {
        repo::event_reminders::choose(conn, event_id, minutes)?;
        if calendar.is_some() {
            repo::event_reminders::send_choice(conn, row.event.account_id, event_id)?;
        }
    }
    if patch.categories.is_none() && patch.html.is_none() && patch.rrule.is_none() {
        return Ok(());
    }
    let raw = caldav::push::build_put_body(&row, None);
    let copy = calendar::editor::apply(&raw, &row.ical_uid, occurrence, patch)?;
    let mut fields = EditedFields::default();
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
        rusqlite::params![event_id, patch.rrule.is_some(), patch.rrule, fields.bits()],
    )?;
    Ok(())
}

pub(crate) fn validate_provider(
    patch: &EventEditorPatch,
    kind: Option<CalendarConnectionKind>,
    start: i64,
) -> Result<()> {
    let microsoft = kind == Some(CalendarConnectionKind::Microsoft);
    if microsoft && let Some(rule) = &patch.rrule {
        calendar::editor::graph_recurrence(Some(rule), start)?;
    }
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
