//! Calendar mail this app owes: what the JMAP server of a calendar was to
//! send of a change made here, and refused to, as for a guest it can't
//! reach (draft-ietf-jmap-calendars section 5.9.2). The change went up
//! without its scheduling messages, and this app tells of it by mail
//! (iMIP, RFC 6047), as it does when no server tells the meeting's people.
//! The mail waits in the calendar store's queue from the transaction that
//! records the change, so that it goes once, also across a restart. The
//! calendar task, which opens that store, wakes the sending when some is
//! due (see [`CoreEvent::CalendarMailOwed`]).

use crate::caldav::task::QueuedAnswer;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{Address, CalendarEvent, CreateEventArgs, now_ms};
use crate::waiting::large_step;
use crate::{Answering, Core, calendar_in};
use rusqlite::Connection;

/// The kind of an owed mail in the calendar store's queue, apart from the
/// kinds the calendar task takes (`cal_`).
pub(crate) const OWED_KIND: &str = "calendar_mail";

/// The most times an owed mail is tried.
const MAX_ATTEMPTS: i64 = 8;

/// The most owed mails read at once.
const BATCH: i64 = 20;

/// A mail owed (see the module).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "mail", rename_all = "camelCase")]
pub(crate) enum OwedMail {
    /// The invitation to a meeting made here, to its guests.
    Invitation {
        #[serde(rename = "eventId")]
        event_id: i64,
    },
    /// An updated invitation, after a change to a meeting or to one
    /// occurrence of it, by its RECURRENCE-ID, to its guests.
    Update {
        #[serde(rename = "eventId")]
        event_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occurrence: Option<i64>,
    },
    /// An answer to an invitation, to its organizer.
    Reply(QueuedAnswer),
    /// The cancellation of a meeting made here, to its guests, as it was
    /// when it was deleted.
    Cancellation(Cancelled),
}

/// A meeting deleted, as its cancellation tells of it (see
/// [`Core::mail_cancellation`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cancelled {
    pub(crate) uid: String,
    pub(crate) sequence: i64,
    pub(crate) summary: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) starts_at: i64,
    pub(crate) ends_at: Option<i64>,
    pub(crate) attendees: Vec<Address>,
}

impl Cancelled {
    /// The meeting `event`, whose UID is `uid` and SEQUENCE `sequence`, with
    /// all its guests, its organizer not among them.
    pub(crate) fn of(event: &CalendarEvent, uid: &str, sequence: i64) -> Self {
        Self {
            uid: uid.to_owned(),
            sequence,
            summary: event.summary.clone(),
            location: event.location.clone(),
            starts_at: event.starts_at,
            ends_at: event.ends_at,
            attendees: event
                .attendees
                .iter()
                .filter(|attendee| {
                    let organizer = event.organizer.as_deref().unwrap_or_default().trim();
                    !attendee.email.trim().eq_ignore_ascii_case(organizer)
                })
                .map(|attendee| Address {
                    name: attendee.name.clone(),
                    email: attendee.email.clone(),
                })
                .collect(),
        }
    }
}

/// Queues `mail`, owed in the account `account_id`, with the change it
/// tells of, in the transaction of `conn` that records that.
pub(crate) fn owe(conn: &Connection, account_id: i64, mail: &OwedMail) -> Result<()> {
    let payload = serde_json::to_value(mail)?;
    repo::actions::enqueue(conn, account_id, OWED_KIND, None, None, &payload, None)?;
    Ok(())
}

/// Whether a mail is owed in the account `account_id` that is due now.
pub(crate) fn due(conn: &Connection, account_id: i64) -> Result<bool> {
    repo::actions::has_due_kind(conn, account_id, OWED_KIND, now_ms())
}

impl Core {
    /// Long-lived loop: sends the calendar mail owed when told that some is
    /// due ([`CoreEvent::CalendarMailOwed`]).
    pub(crate) async fn calendar_mail_loop(&self) {
        use tokio::sync::broadcast::error::RecvError;
        let mut events = self.bus.subscribe();
        loop {
            match events.recv().await {
                Ok(CoreEvent::CalendarMailOwed) | Err(RecvError::Lagged(_)) => {
                    large_step(self.send_owed_mail()).await;
                }
                Ok(_) => {}
                Err(RecvError::Closed) => return,
            }
        }
    }

    /// Sends the calendar mail owed that is due: each once, or tried again
    /// later, each time later than the last, until [`MAX_ATTEMPTS`], as the
    /// calendar task does with its own.
    async fn send_owed_mail(&self) {
        // Mail is owed only in a calendar store that is open: the calendar
        // task opens it, and finds there what an earlier run owed. Reading it
        // would open it for someone who has no calendars.
        if !self.calendar_db.is_open() {
            return;
        }
        loop {
            let now = now_ms();
            let due = match self
                .calendar_db
                .read(move |conn| repo::actions::due_kind(conn, OWED_KIND, now, BATCH))
                .await
            {
                Ok(due) => due,
                Err(error) => {
                    tracing::warn!(%error, "reading the calendar mail owed failed");
                    return;
                }
            };
            let full = due.len() as i64 == BATCH;
            for action in due {
                let id = action.id;
                match self
                    .calendar_db
                    .write(move |conn| repo::actions::try_claim(conn, id))
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "claiming calendar mail owed failed");
                        return;
                    }
                }
                let sent = match serde_json::from_value::<OwedMail>(action.payload) {
                    Ok(mail) => self.send_owed(action.account_id, mail).await,
                    Err(error) => Err(error.into()),
                };
                let failure = sent.err().map(|error| {
                    tracing::warn!(id, %error, "calendar mail owed could not be sent");
                    error.to_string()
                });
                let attempts = action.attempts;
                let settled = self
                    .calendar_db
                    .write(move |conn| match &failure {
                        None => repo::actions::set_state(conn, id, "done", None),
                        Some(error) if attempts + 1 >= MAX_ATTEMPTS => {
                            repo::actions::set_state(conn, id, "failed", Some(error))
                        }
                        Some(error) => {
                            let backoff = 60_000 * (1 << attempts.clamp(0, 6));
                            repo::actions::bump_attempt(conn, id, now_ms() + backoff, error)
                        }
                    })
                    .await;
                if let Err(error) = settled {
                    tracing::warn!(%error, "keeping what became of calendar mail owed failed");
                    return;
                }
            }
            if !full {
                return;
            }
        }
    }

    /// Sends `mail`, owed in the account `account_id`, as this app sends
    /// what it tells of when no server does. Nothing is owed of a meeting
    /// that is gone since, or that isn't one any more, but its
    /// cancellation, which tells of it as it was.
    async fn send_owed(&self, account_id: i64, mail: OwedMail) -> Result<()> {
        match mail {
            OwedMail::Invitation { event_id } => {
                let Some(row) = self.owed_row(event_id).await? else {
                    return Ok(());
                };
                self.mail_guests(event_id, false, &about(&row, None), false)
                    .await
            }
            OwedMail::Update {
                event_id,
                occurrence,
            } => {
                let Some(row) = self.owed_row(event_id).await? else {
                    return Ok(());
                };
                self.mail_guests(event_id, true, &about(&row, occurrence), false)
                    .await
            }
            OwedMail::Reply(answer) => {
                let Some(row) = self.owed_row(answer.event_id).await? else {
                    return Ok(());
                };
                let Some(organizer) = row
                    .event
                    .organizer
                    .as_deref()
                    .map(str::trim)
                    .filter(|organizer| !organizer.is_empty())
                else {
                    return Ok(());
                };
                let (account, identities) = self
                    .db
                    .read(move |conn| {
                        Ok((
                            repo::accounts::get(conn, account_id)?,
                            repo::sender_identities::list(conn, account_id)?,
                        ))
                    })
                    .await?;
                let account = account.ok_or_else(|| CoreError::NotFound("account".into()))?;
                let calendar_id = row.event.calendar_id;
                let (_, scheduling) = self
                    .calendar_db
                    .read(move |conn| calendar_in(conn, calendar_id))
                    .await?;
                let answering = Answering::of(
                    &account,
                    &identities,
                    &row.event.attendees,
                    scheduling.as_ref(),
                );
                self.mail_answer(
                    &row,
                    &answering,
                    organizer,
                    &answer.partstat,
                    answer.comment.as_deref(),
                    answer.occurrence,
                )
                .await
            }
            OwedMail::Cancellation(meeting) => self.mail_cancellation(account_id, &meeting).await,
        }
    }

    /// The event `event_id` that mail is owed of, unless it is gone.
    async fn owed_row(&self, event_id: i64) -> Result<Option<repo::calendar::SyncRow>> {
        Ok(self
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, event_id))
            .await?
            .filter(|row| !row.deleted))
    }
}

/// What the text of a mail of the meeting of `row` describes: the meeting
/// as its copy here reads, or its occurrence `occurrence` when given and
/// the copy has it.
fn about(row: &repo::calendar::SyncRow, occurrence: Option<i64>) -> CreateEventArgs {
    let event = &row.event;
    let mut about = CreateEventArgs {
        account_id: event.account_id,
        calendar_id: None,
        summary: event.summary.clone().unwrap_or_default(),
        description: event.description.clone(),
        location: event.location.clone(),
        join_url: event.join_url.clone(),
        starts_at: event.starts_at,
        ends_at: event.ends_at.unwrap_or(event.starts_at),
        all_day: event.all_day,
        attendees: Vec::new(),
        url: None,
    };
    if let Some(shown) = occurrence
        .zip(row.ical_raw.as_deref())
        .and_then(|(original, raw)| {
            crate::calendar::edit::occurrence_read_on(raw, &row.ical_uid, original, row.on_google)
        })
    {
        about.summary = shown.summary.unwrap_or_default();
        about.description = shown.description;
        about.location = shown.location;
        about.join_url = shown.join_url;
        about.starts_at = shown.starts_at_ms;
        about.ends_at = shown.ends_at_ms.unwrap_or(shown.starts_at_ms);
        about.all_day = shown.all_day;
    }
    about
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owed_mail_keeps_its_shape_in_the_queue() {
        let answer = QueuedAnswer {
            event_id: 7,
            partstat: "ACCEPTED".into(),
            attendee: "me@example.com".into(),
            comment: None,
            notify: true,
            meeting: None,
            calendar_id: None,
            occurrence: Some(1_798_444_800_000),
            schedule: true,
            absent: false,
            mailed: false,
        };
        for (mail, json) in [
            (
                OwedMail::Invitation { event_id: 7 },
                serde_json::json!({"mail": "invitation", "eventId": 7}),
            ),
            (
                OwedMail::Update {
                    event_id: 7,
                    occurrence: None,
                },
                serde_json::json!({"mail": "update", "eventId": 7}),
            ),
            (
                OwedMail::Cancellation(Cancelled {
                    uid: "review@this.device".into(),
                    sequence: 2,
                    summary: Some("Review".into()),
                    location: None,
                    starts_at: 1_797_840_000_000,
                    ends_at: Some(1_797_843_600_000),
                    attendees: vec![Address {
                        name: Some("Guest".into()),
                        email: "guest@example.com".into(),
                    }],
                }),
                serde_json::json!({
                    "mail": "cancellation",
                    "uid": "review@this.device",
                    "sequence": 2,
                    "summary": "Review",
                    "location": null,
                    "startsAt": 1_797_840_000_000_i64,
                    "endsAt": 1_797_843_600_000_i64,
                    "attendees": [{"name": "Guest", "email": "guest@example.com"}],
                }),
            ),
            (
                OwedMail::Reply(answer),
                serde_json::json!({
                    "mail": "reply",
                    "eventId": 7,
                    "partstat": "ACCEPTED",
                    "attendee": "me@example.com",
                    "comment": null,
                    "notify": true,
                    "occurrence": 1_798_444_800_000_i64,
                    "schedule": true,
                }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&mail).unwrap(), json);
            assert_eq!(serde_json::from_value::<OwedMail>(json).unwrap(), mail);
        }
    }
}
