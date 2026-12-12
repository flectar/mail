//! Exchange calendars over Exchange Web Services.
//!
//! Each Calendar folder the Exchange mailbox has becomes a calendar row of
//! the account's EWS connection, its EWS folder id as the calendar's url.
//! Items are pulled incrementally with SyncFolderItems, whose sync state is
//! the calendar's sync token, and each calendar item is turned into an
//! iCalendar event so the rest of the app reads it like any server event.

use super::client::EwsClient;
use crate::caldav::sync::Synced;
use crate::events::NewEventInfo;
use crate::calendar::{escape, fmt_utc, parse_ics, push_prop};
use crate::db::{Db, repo};
use crate::error::Result;
use crate::models::now_ms;
use ews::sync_folder_hierarchy::{Change as FolderChange, SyncFolderHierarchy};
use ews::sync_folder_items::{Change as ItemChange, SyncFolderItems};
use ews::{BaseFolderId, BaseShape, Folder, FolderShape, ItemShape, Message, RealItem};

/// The most changes one SyncFolderItems request asks for.
const CHANGES_PER_REQUEST: u16 = 100;
/// The most batches one calendar sync handles in one cycle.
const BATCHES_PER_SYNC: usize = 20;

/// One EWS calendar connection's cycle: list the Exchange calendars, then
/// pull each enabled one's changes.
pub(crate) async fn sync_connection(
    db: &Db,
    client: &EwsClient,
    cfg: &repo::caldav::ConnectionConfig,
) -> Result<Synced> {
    let account_id = cfg.account_id;
    let hierarchy = client
        .call(SyncFolderHierarchy {
            folder_shape: FolderShape {
                base_shape: BaseShape::Default,
                additional_properties: None,
            },
            sync_folder_id: Some(BaseFolderId::DistinguishedFolderId {
                id: "msgfolderroot".to_string(),
                change_key: None,
                mailbox: None,
            }),
            sync_state: None,
        })
        .await?;
    let mut folders = Vec::new();
    for change in hierarchy.changes.inner {
        if let FolderChange::Create { folder } | FolderChange::Update { folder } = change
            && let Folder::CalendarFolder {
                folder_id: Some(id),
                display_name,
                ..
            } = folder
        {
            folders.push((id.id, display_name.unwrap_or_else(|| "Calendar".into())));
        }
    }
    let mut calendar_ids = Vec::new();
    for (ews_id, name) in folders {
        let connection = cfg.clone();
        let calendar_id = db
            .write(move |conn| {
                repo::caldav::upsert_calendar(
                    conn,
                    &connection,
                    &ews_id,
                    Some(&name),
                    None,
                    false,
                )
            })
            .await?;
        calendar_ids.push(calendar_id);
    }
    let mut synced = Synced {
        changed: false,
        new_events: Vec::new(),
        calendar_error: None,
    };
    for calendar_id in calendar_ids {
        match sync_calendar(db, client, account_id, calendar_id).await {
            Ok((changed, new_events)) => {
                synced.changed |= changed;
                synced.add_new_events(new_events);
            }
            Err(error) => {
                synced
                    .calendar_error
                    .get_or_insert_with(|| format!("calendar {calendar_id}: {error}"));
            }
        }
    }
    Ok(synced)
}

/// Pulls one calendar's changes. Returns whether anything changed and the
/// events the incremental pull newly found.
async fn sync_calendar(
    db: &Db,
    client: &EwsClient,
    account_id: i64,
    calendar_id: i64,
) -> Result<(bool, Vec<NewEventInfo>)> {
    let (url, sync_token) = db
        .read(move |conn| {
            let calendar = repo::caldav::list_calendars(conn, Some(account_id))?
                .into_iter()
                .find(|calendar| calendar.id == calendar_id)
                .ok_or_else(|| crate::error::CoreError::NotFound(format!("calendar {calendar_id}")))?;
            let (_, sync_token) = repo::caldav::sync_state(conn, calendar_id)?;
            Ok((calendar.url, sync_token))
        })
        .await?;
    let incremental = sync_token.is_some();
    let mut state = sync_token;
    let mut new_events = Vec::new();
    let mut changed = false;
    let mut batches = 0;
    loop {
        let message = client
            .call(SyncFolderItems {
                item_shape: ItemShape {
                    base_shape: BaseShape::Default,
                    include_mime_content: Some(false),
                    additional_properties: None,
                },
                sync_folder_id: BaseFolderId::FolderId {
                    id: url.clone(),
                    change_key: None,
                },
                sync_state: state.clone(),
                ignore: None,
                max_changes_returned: CHANGES_PER_REQUEST,
                sync_scope: None,
            })
            .await?;
        let mut added = Vec::new();
        let mut updated = Vec::new();
        let mut removed = Vec::new();
        for change in message.changes.inner {
            match change {
                ItemChange::Create { item } => added.push(item),
                ItemChange::Update { item } => updated.push(item),
                ItemChange::Delete { item_id } => removed.push(item_id.id),
                ItemChange::ReadFlagChange { .. } => {}
            }
        }
        let last = message.includes_last_item_in_range;
        let next = message.sync_state;
        if !added.is_empty() || !updated.is_empty() || !removed.is_empty() {
            changed = true;
            let fresh = db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let mut fresh = Vec::new();
                    for item in added.iter().chain(&updated) {
                        let RealItem::CalendarItem(item) = item else {
                            continue;
                        };
                        let Some(ics) = ics_for(item) else {
                            continue;
                        };
                        let Some(href) = item.item_id.as_ref().map(|id| id.id.as_str()) else {
                            continue;
                        };
                        let etag = item
                            .item_id
                            .as_ref()
                            .and_then(|id| id.change_key.as_deref())
                            .unwrap_or_default()
                            .to_owned();
                        let events = parse_ics(&ics);
                        let Some(master) = events
                            .iter()
                            .find(|event| event.recurrence_id_ms.is_none())
                            .or_else(|| events.first())
                        else {
                            continue;
                        };
                        let inserted = repo::calendar::upsert_remote(
                            &tx, account_id, calendar_id, href, &etag, &ics, master,
                        )?;
                        if inserted {
                            fresh.push(NewEventInfo {
                                summary: master.summary.clone(),
                                starts_at: master.starts_at_ms,
                                all_day: master.all_day,
                            });
                        }
                    }
                    for href in &removed {
                        repo::calendar::delete_by_href(&tx, calendar_id, href)?;
                    }
                    tx.commit()?;
                    Ok(fresh)
                })
                .await?;
            if incremental {
                new_events.extend(fresh);
            }
        }
        let saved = next.clone();
        db.write(move |conn| {
            repo::caldav::set_sync_state(conn, calendar_id, None, Some(&saved), now_ms())
        })
        .await?;
        state = Some(next);
        batches += 1;
        if last || batches >= BATCHES_PER_SYNC {
            break;
        }
    }
    Ok((changed, new_events))
}

/// One Exchange calendar item as an iCalendar event, as much as EWS tells.
fn ics_for(item: &Message) -> Option<String> {
    let start = item.start.as_ref()?.0;
    let end = item.end.as_ref().map(|end| end.0);
    let start_ms = start.unix_timestamp() * 1000;
    let end_ms = end.map(|end| end.unix_timestamp() * 1000);
    let all_day = item.is_all_day_event.unwrap_or(false);
    let uid = item
        .uid
        .clone()
        .filter(|uid| !uid.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "ews-{}@flectar-mail",
                item.item_id
                    .as_ref()
                    .map(|id| id.id.as_str())
                    .unwrap_or("item")
            )
        });
    let mut ics = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Flectar Mail//Exchange//EN\r\nBEGIN:VEVENT\r\n",
    );
    push_prop(&mut ics, "UID", &uid);
    push_prop(&mut ics, "DTSTAMP", &fmt_utc(now_ms()));
    if all_day {
        push_prop(
            &mut ics,
            "DTSTART;VALUE=DATE",
            &date_of(start_ms),
        );
        if let Some(end_ms) = end_ms {
            push_prop(&mut ics, "DTEND;VALUE=DATE", &date_of(end_ms));
        }
    } else {
        push_prop(&mut ics, "DTSTART", &fmt_utc(start_ms));
        if let Some(end_ms) = end_ms {
            push_prop(&mut ics, "DTEND", &fmt_utc(end_ms));
        }
    }
    if let Some(subject) = &item.subject {
        push_prop(&mut ics, "SUMMARY", &escape(subject));
    }
    if let Some(location) = item.location.as_deref().filter(|l| !l.trim().is_empty()) {
        push_prop(&mut ics, "LOCATION", &escape(location));
    }
    if let Some(organizer) = item.organizer.as_ref()
        && let Some(email) = organizer.mailbox.email_address.as_deref()
    {
        let value = format!("mailto:{email}");
        match organizer.mailbox.name.as_deref() {
            Some(name) if !name.trim().is_empty() => push_prop(
                &mut ics,
                &format!("ORGANIZER;CN={}", escape(name)),
                &value,
            ),
            _ => push_prop(&mut ics, "ORGANIZER", &value),
        }
    }
    for attendees in [&item.required_attendees, &item.optional_attendees]
        .into_iter()
        .flatten()
    {
        for attendee in attendees.iter() {
            if let Some(email) = attendee.mailbox.email_address.as_deref() {
                push_prop(&mut ics, "ATTENDEE", &format!("mailto:{email}"));
            }
        }
    }
    if item.is_cancelled == Some(true) {
        push_prop(&mut ics, "STATUS", "CANCELLED");
    }
    ics.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    Some(ics)
}

/// The UTC date of a time, as an all-day event writes it.
fn date_of(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|time| time.format("%Y%m%d").to_string())
        .unwrap_or_default()
}

/// Answers a meeting request on the Exchange server: accepts, tentatively
/// accepts or declines it, and lets Exchange tell the organizer. `reference`
/// is the EWS id of the item the response refers to.
pub(crate) async fn answer(
    client: &EwsClient,
    reference: &str,
    partstat: &str,
    _comment: Option<&str>,
) -> Result<()> {
    let reference_item_id = ews::ReferenceItemId {
        id: reference.to_owned(),
        change_key: None,
    };
    let item = match partstat {
        "ACCEPTED" => RealItem::AcceptItem {
            reference_item_id,
        },
        "TENTATIVE" => RealItem::TentativeItem {
            reference_item_id,
        },
        "DECLINED" => RealItem::DeclineItem {
            reference_item_id,
        },
        other => {
            return Err(crate::error::CoreError::Other(format!(
                "invalid RSVP response {other:?}"
            )));
        }
    };
    client
        .call(ews::create_item::CreateItem {
            message_disposition: Some(ews::MessageDisposition::SendAndSaveCopy),
            saved_item_folder_id: None,
            items: vec![item],
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_calendar_item_becomes_an_ics_event() {
        let item: Message = quick_xml::de::from_str(
            r#"<t:CalendarItem xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">
                 <t:ItemId Id="AAA" ChangeKey="BBB"/>
                 <t:Subject>Weekly sync</t:Subject>
                 <t:Start>2026-12-08T12:00:00Z</t:Start>
                 <t:End>2026-12-08T13:00:00Z</t:End>
                 <t:Location>Room 1</t:Location>
                 <t:Organizer>
                   <t:Mailbox>
                     <t:Name>Ana</t:Name>
                     <t:EmailAddress>ana@example.com</t:EmailAddress>
                   </t:Mailbox>
                 </t:Organizer>
               </t:CalendarItem>"#,
        )
        .unwrap();
        let ics = ics_for(&item).unwrap();
        let events = parse_ics(&ics);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.summary.as_deref(), Some("Weekly sync"));
        assert_eq!(event.location.as_deref(), Some("Room 1"));
        assert_eq!(event.organizer.as_deref(), Some("ana@example.com"));
        assert_eq!(event.uid, "ews-AAA@flectar-mail");
    }
}
