//! Changes of single dates whose series no longer has them, as when someone
//! moved it to another day meanwhile. No server can take such a change, so
//! the date stays as an event of its own that only this device has, like the
//! user's side of any other conflict (see
//! [`keep_conflict_copy`](super::push::keep_conflict_copy)). So do the dates
//! changed here of a series that its server deleted.

use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::calendar::edit::{leaves_out, occurrence_stands};
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::calendar::SyncRow;
use crate::error::Result;
use crate::events::{CoreEvent, EventBus};

use super::push::keep_conflict_copy;
use super::task::QueuedOccurrence;

/// What a change says when its date is gone and couldn't be kept.
pub(crate) const GONE: &str =
    "the calendar server no longer has this occurrence; reopen the series to review the change";

/// What a change says when its series is gone for the server that still
/// names it.
pub(crate) const SERIES_GONE: &str =
    "the calendar server lists this repeating event, but says that it doesn't have it";

/// Keeps the dates changed here that the server's copies of their series no
/// longer have, or have cancelled, whether their changes wait to go up or
/// failed for good, and ends those changes. One that was deleted last has
/// nothing to keep and only ends, unless the series leaves it out: the copy
/// here does so from the deletion on, whatever the server's does, so the
/// deletion still goes up. Outlook tells of its own dates (see
/// [`crate::graphcal`]), whose series here don't say which there are. Whether
/// any change ended.
pub(crate) async fn keep(db: &Db, bus: &EventBus, account_id: i64) -> Result<bool> {
    // Most cycles find no change of a date, and need no write.
    let open = db
        .read(move |conn| repo::actions::events_with_open_occurrences(conn, account_id))
        .await?;
    if open.is_empty() {
        return Ok(false);
    }
    let (kept, ended) = db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut kept = Vec::new();
            let mut any = false;
            for event_id in repo::actions::events_with_open_occurrences(&tx, account_id)? {
                if let Some(row) = repo::calendar::sync_row_for(&tx, event_id)? {
                    let ended = keep_of(&tx, &row)?;
                    any |= ended != Ended::None;
                    if ended == Ended::Kept {
                        kept.push((event_id, row.event.summary));
                    }
                }
            }
            tx.commit()?;
            Ok((kept, any))
        })
        .await?;
    for (event_id, summary) in kept {
        tracing::warn!(event_id, "the series no longer has a date changed here");
        bus.emit(CoreEvent::CalendarConflict {
            event_id,
            summary,
            kept: true,
        });
    }
    Ok(ended)
}

/// What became of the changes of a series' dates that are gone.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ended {
    /// There were none, or they couldn't be kept.
    None,
    /// Only deletions.
    Deleted,
    /// A date is in a conflict copy now.
    Kept,
}

/// Ends the deletions of dates that the server doesn't have either, by `ics`,
/// its copy of the event at `href`, whether they wait to go up or failed for
/// good. Only a pull can tell: the copy here leaves out what was deleted here
/// too (see [`keep`]).
pub(crate) fn deleted_there_too(
    tx: &Connection,
    calendar_id: i64,
    href: &str,
    ics: &str,
) -> Result<()> {
    let event = repo::actions::event_with_open_occurrences_at(tx, calendar_id, href)?;
    let Some((event_id, uid)) = event else {
        return Ok(());
    };
    for (occurrence, date) in open_dates(tx, event_id)? {
        if date.last.change.is_none() && !occurrence_stands(ics, &uid, occurrence) {
            date.end(tx)?;
        }
    }
    Ok(())
}

/// A series its server deleted, or moved to a calendar that doesn't show
/// here, of which dates changed here stay in copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedSeries {
    event_id: i64,
    summary: Option<String>,
}

/// Keeps the dates changed here of those of `events` that are series, which
/// go next as their server took them off, and ends their changes. Those are
/// changes that wait to go up or failed for good, also ones of dates the
/// series still had. A date deleted last has nothing to keep. Gives the
/// series to [`tell_deleted`] of once that is stored.
pub(crate) fn keep_deleted(conn: &Connection, events: &[i64]) -> Result<Vec<DeletedSeries>> {
    let mut deleted = Vec::new();
    for &event_id in events {
        let dates = open_dates(conn, event_id)?;
        if dates.is_empty() {
            continue;
        }
        let Some(row) = repo::calendar::sync_row_for(conn, event_id)? else {
            continue;
        };
        let mut kept = false;
        for (occurrence, date) in dates {
            if date.last.change.is_some() {
                let copy = row
                    .ical_raw
                    .as_deref()
                    .and_then(|raw| date.last.apart(raw, &row.ical_uid, row.on_google))
                    .and_then(|alone| single(&row, occurrence, &alone));
                let Some(copy) = copy else {
                    tracing::warn!(
                        event_id,
                        "a changed date of a series that went can't be kept"
                    );
                    continue;
                };
                keep_conflict_copy(conn, &copy)?;
                kept = true;
            }
            date.end(conn)?;
        }
        if kept {
            deleted.push(DeletedSeries {
                event_id,
                summary: row.event.summary,
            });
        }
    }
    Ok(deleted)
}

/// Tells of the series that [`keep_deleted`] kept dates of.
pub(crate) fn tell_deleted(bus: &EventBus, deleted: Vec<DeletedSeries>) {
    for DeletedSeries { event_id, summary } in deleted {
        tracing::warn!(
            event_id,
            "the server took off a series with dates changed here"
        );
        bus.emit(CoreEvent::ChangedSeriesDeleted { event_id, summary });
    }
}

/// The open changes of one date.
struct OpenDate {
    actions: Vec<i64>,
    /// The last, with what those before it changed.
    last: QueuedOccurrence,
}

impl OpenDate {
    fn end(self, conn: &Connection) -> Result<()> {
        for action in self.actions {
            repo::actions::set_state(conn, action, "done", None)?;
        }
        Ok(())
    }
}

/// The dates of the series `event_id` with changes that wait to go up or
/// failed for good, by the occurrences they were.
fn open_dates(conn: &Connection, event_id: i64) -> Result<BTreeMap<i64, OpenDate>> {
    let mut dates: BTreeMap<i64, (Vec<i64>, Vec<QueuedOccurrence>)> = BTreeMap::new();
    for (action, payload) in repo::actions::open_occurrences(conn, event_id)? {
        if let Ok(queued) = serde_json::from_value::<QueuedOccurrence>(payload) {
            let (actions, changes) = dates.entry(queued.occurrence).or_default();
            actions.push(action);
            changes.push(queued);
        }
    }
    Ok(dates
        .into_iter()
        .filter_map(|(occurrence, (actions, mut changes))| {
            let last = changes.pop()?.after(changes);
            Some((occurrence, OpenDate { actions, last }))
        })
        .collect())
}

/// Writes the changes of the dates of the series `event_id` into its copy
/// here, those that failed for good too, as no server is left to take them.
pub(crate) fn write_open(conn: &Connection, event_id: i64) -> Result<()> {
    let Some(row) = repo::calendar::sync_row_for(conn, event_id)? else {
        return Ok(());
    };
    let Some(raw) = row.ical_raw else {
        return Ok(());
    };
    let mut copy = raw.clone();
    for date in open_dates(conn, event_id)?.into_values() {
        if let Some(changed) = date.last.applied(&copy, &row.ical_uid, row.on_google) {
            copy = changed;
        }
    }
    if copy != raw {
        repo::calendar::set_occurrence_copy(conn, event_id, None, &copy)?;
    }
    Ok(())
}

/// [`keep`] for the dates of the series `row`.
fn keep_of(tx: &Connection, row: &SyncRow) -> Result<Ended> {
    let Some(raw) = row.ical_raw.as_deref() else {
        return Ok(Ended::None);
    };
    let mut ended = Ended::None;
    for (occurrence, date) in open_dates(tx, row.event.id)? {
        if occurrence_stands(raw, &row.ical_uid, occurrence) {
            continue;
        }
        if date.last.change.is_none() {
            if leaves_out(raw, &row.ical_uid, occurrence) {
                continue;
            }
            ended = ended.max(Ended::Deleted);
        } else if let Some(copy) = date
            .last
            .alone(raw, &row.ical_uid, row.on_google)
            .and_then(|alone| single(row, occurrence, &alone))
        {
            keep_conflict_copy(tx, &copy)?;
            ended = Ended::Kept;
        } else {
            continue;
        }
        date.end(tx)?;
    }
    Ok(ended)
}

/// The series `row` as only the date `occurrence` of it, which reads `alone`.
fn single(row: &SyncRow, occurrence: i64, alone: &str) -> Option<SyncRow> {
    // Two dates of one series may be kept at once, and are two events.
    let uid = format!("{}-{occurrence}", row.ical_uid);
    let alone = crate::calendar::editor::detached_copy(alone, &row.ical_uid, &uid);
    let date = crate::calendar::parse_ics_on(&alone, row.on_google)
        .into_iter()
        .next()?;
    let mut copy = row.clone();
    copy.event.message_id = None;
    copy.event.summary = date.summary;
    copy.event.location = date.location;
    copy.event.description = date.description;
    copy.event.join_url = date.join_url;
    copy.event.url = date.url;
    copy.event.organizer = date.organizer;
    copy.event.attendees = date.attendees.iter().map(Into::into).collect();
    copy.event.status = date.status;
    copy.event.rrule = None;
    copy.event.starts_at = date.starts_at_ms;
    copy.event.ends_at = date.ends_at_ms;
    copy.event.all_day = date.all_day;
    copy.sequence = date.sequence;
    copy.ical_uid = uid;
    copy.ical_raw = Some(alone);
    copy.server_raw = None;
    Some(copy)
}

/// Ends the changes that wait for dates of the series `event_id` that the
/// server's copy, which it just took, doesn't have: the conflict copy of the
/// whole series has them already.
pub(crate) fn kept_with_series(tx: &Connection, event_id: i64) -> Result<()> {
    let Some(row) = repo::calendar::sync_row_for(tx, event_id)? else {
        return Ok(());
    };
    let Some(raw) = row.ical_raw.as_deref() else {
        return Ok(());
    };
    for (action, payload) in repo::actions::unsent_occurrences(tx, event_id)? {
        if let Ok(queued) = serde_json::from_value::<QueuedOccurrence>(payload)
            && !occurrence_stands(raw, &row.ical_uid, queued.occurrence)
        {
            repo::actions::set_state(tx, action, "done", None)?;
        }
    }
    Ok(())
}
