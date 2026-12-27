//! Follows a mail account shared with the user, of which they may see only
//! some mailboxes (RFC 8621 section 1.4).
//!
//! Email/changes doesn't tell of all that happens in one. Stalwart is silent
//! when mail of a shared mailbox is deleted or goes to one that isn't
//! shared, and neither it nor Cyrus names the mail of a mailbox shared
//! later, or no longer. So the mailboxes that changed are compared with
//! their folders here.

use super::client::{self, Answer, ConnectedClient};
use super::sync::{PAGE, changes, compare, fetch_filing, read_again, saved_email_state};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{AccountConfig, now_ms};
use crate::sync::engine::SyncCtx;
use rusqlite::OptionalExtension;
use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;

/// Into how many parts mail is divided at a time to find where it differs.
const PARTS: usize = 16;

/// The mail received from `from` on and before `to`, in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) from: Option<i64>,
    pub(super) to: Option<i64>,
}

/// Brings the mail here in line with the mailboxes of `changed`, or with all
/// of the account's without it. A mailbox that holds more or less of the
/// account's mail history than its folder here is compared with it, what is
/// here from before that is looked up when the mailbox holds more or less of
/// it than last time, and mail whose folder went is read again. What this
/// finds is never new mail: what Email/changes tells of comes with the next
/// pass, which sorts and announces it.
pub(super) async fn check(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    changed: Option<&[String]>,
) -> Result<()> {
    let account_id = config.id;
    let mail_history = config.settings.mail_history;
    let unsynced = config.settings.unsynced_folders.clone();
    let changed = changed.map(|ids| ids.iter().cloned().collect::<HashSet<_>>());
    let (history, folders, older, mut unlisted) = ctx
        .db
        .read(move |conn| {
            // As the last full read found it, which brought all of it here.
            // Counted from today, mail that has grown older since would never
            // be missed.
            let read_at = conn
                .query_row(
                    "SELECT last_full_sync FROM jmap_sync_state WHERE account_id = ?1",
                    [account_id],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?
                .flatten();
            let history = Span {
                from: mail_history.cutoff_ms_at(read_at.unwrap_or_else(now_ms)),
                to: None,
            };
            let mut folders = Vec::new();
            let mut older = Vec::new();
            for folder in repo::folders::list(conn, Some(account_id))? {
                if folder.selectable
                    && repo::folders::syncs(&folder, &unsynced)
                    && let Some(mailbox) = folder.jmap_id
                    && changed.as_ref().is_none_or(|ids| ids.contains(&mailbox))
                {
                    if history.from.is_some() {
                        let ids = repo::messages::jmap_ids_in_folder(
                            conn,
                            folder.id,
                            None,
                            history.from,
                        )?;
                        if !ids.is_empty() {
                            older.push((mailbox.clone(), ids));
                        }
                    }
                    let dates =
                        repo::messages::jmap_dates_in_folder(conn, folder.id, history.from)?;
                    folders.push((folder.id, mailbox, dates));
                }
            }
            Ok((
                history,
                folders,
                older,
                repo::messages::jmap_ids_without_mailbox(conn, account_id)?,
            ))
        })
        .await?;
    let whole = folders
        .iter()
        .map(|(_, mailbox, _)| (mailbox.as_str(), history))
        .collect::<Vec<_>>();
    let totals = totals(c, &whole).await?;
    let mut missing = Vec::new();
    for ((folder_id, mailbox, dates), total) in folders.into_iter().zip(totals) {
        if total.is_none_or(|total| total == dates.len()) {
            continue;
        }
        for span in differing(c, &mailbox, history, dates).await? {
            let (listed_only, here_only) = compare(ctx, c, folder_id, &mailbox, span).await?;
            missing.extend(listed_only);
            unlisted.extend(here_only);
        }
    }
    let (left, held) = older_mail_that_left(c, older, history.from).await?;
    unlisted.extend(left);
    // Asked after the mailboxes were listed, so it tells of all their mail
    // that came in since this pass's changes ended.
    if !missing.is_empty()
        && let Some(state) = saved_email_state(ctx, account_id).await?
    {
        let (reported, _, _) = changes(c, state).await?;
        let reported = reported.into_iter().collect::<HashSet<_>>();
        missing.retain(|id| !reported.contains(id));
    }
    let mut seen = HashSet::new();
    let ids = missing
        .into_iter()
        .chain(unlisted)
        .filter(|id| seen.insert(id.clone()))
        .collect::<Vec<_>>();
    read_again(ctx, config, c, &ids, history.from).await?;
    c.older_mail
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(held);
    Ok(())
}

/// Which of the mail in `older`, what is here of each mailbox from before
/// `before`, is no longer in its mailbox, and how much the mailboxes hold of
/// that time. Only some of it is here, such as what a search found, so the
/// folder can't be compared with its mailbox. Each of its Emails is looked up,
/// unless the mailbox still holds as much as the last time.
async fn older_mail_that_left(
    c: &ConnectedClient,
    older: Vec<(String, Vec<String>)>,
    before: Option<i64>,
) -> Result<(Vec<String>, Vec<(String, usize)>)> {
    let span = Span {
        from: None,
        to: before,
    };
    let asked = older
        .iter()
        .map(|(mailbox, _)| (mailbox.as_str(), span))
        .collect::<Vec<_>>();
    let totals = totals(c, &asked).await?;
    let mut left = Vec::new();
    let mut held = Vec::new();
    for ((mailbox, ids), total) in older.into_iter().zip(totals) {
        let Some(total) = total else {
            continue;
        };
        let last = c
            .older_mail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&mailbox)
            .copied();
        if last == Some(total) {
            continue;
        }
        let there = fetch_filing(c, &ids)
            .await?
            .into_iter()
            .filter(|email| email.mailbox_ids().contains(&mailbox.as_str()))
            .filter_map(|email| email.id().map(str::to_owned))
            .collect::<HashSet<_>>();
        left.extend(ids.into_iter().filter(|id| !there.contains(id)));
        held.push((mailbox, total));
    }
    Ok((left, held))
}

/// The spans of `span` in which `mailbox` holds more or less mail than its
/// folder here, whose mail came in at `dates`. Totals narrow them down to
/// about a page of mail each, so that a large mailbox isn't listed whole
/// whenever one Email leaves it.
async fn differing(
    c: &ConnectedClient,
    mailbox: &str,
    span: Span,
    mut dates: Vec<i64>,
) -> Result<Vec<Span>> {
    dates.sort_unstable();
    let mut found = Vec::new();
    let mut open = vec![(span, dates.as_slice())];
    while let Some((span, dates)) = open.pop() {
        let parts = if dates.len() > PAGE {
            divide(span, dates)
        } else {
            Vec::new()
        };
        if parts.len() < 2 {
            found.push(span);
            continue;
        }
        let asked = parts
            .iter()
            .map(|(span, _)| (mailbox, *span))
            .collect::<Vec<_>>();
        let totals = totals(c, &asked).await?;
        open.extend(
            parts
                .into_iter()
                .zip(totals)
                .filter(|((_, dates), total)| *total != Some(dates.len()))
                .map(|(part, _)| part),
        );
    }
    Ok(found)
}

/// `span` in parts with about as much mail each, given when its mail came in,
/// oldest first. Mail that came in within one second stays together, as
/// servers tell no finer times apart.
fn divide(span: Span, dates: &[i64]) -> Vec<(Span, &[i64])> {
    let mut parts = Vec::with_capacity(PARTS);
    let mut from = span.from;
    let mut start = 0;
    for part in 1..PARTS {
        let at = dates[dates.len() * part / PARTS];
        let end = dates.partition_point(|date| *date < at);
        if end > start {
            parts.push((Span { from, to: Some(at) }, &dates[start..end]));
            from = Some(at);
            start = end;
        }
    }
    parts.push((Span { from, to: span.to }, &dates[start..]));
    parts
}

/// How much mail each mailbox holds of the span asked for with it. None for a
/// mailbox the server doesn't say it of, as one that went meanwhile.
async fn totals(c: &ConnectedClient, asked: &[(&str, Span)]) -> Result<Vec<Option<usize>>> {
    let at = |ms: i64| {
        chrono::DateTime::from_timestamp(ms / 1000, 0)
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    };
    let filters = asked
        .iter()
        .map(|(mailbox, span)| {
            let mut filter = serde_json::json!({ "inMailbox": mailbox });
            if let Some(from) = span.from.and_then(at) {
                filter["after"] = from.into();
            }
            if let Some(to) = span.to.and_then(at) {
                filter["before"] = to.into();
            }
            filter
        })
        .collect::<Vec<_>>();
    count(c, &filters).await
}

/// How many unread messages each of `mailboxes` holds for the user, without
/// drafts, as in unreadEmails. On Cyrus everyone has a read state of their
/// own, but unreadEmails is the owner's count. Mailboxes the user can't read
/// are left out, as they can't be asked for (RFC 8621 section 2).
pub(super) async fn unread(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    mut mailboxes: Vec<String>,
) -> Result<Vec<(String, i64)>> {
    let readable = ctx
        .db
        .read(move |conn| {
            Ok(repo::folders::list(conn, Some(account_id))?
                .into_iter()
                .filter(|folder| folder.selectable)
                .filter_map(|folder| folder.jmap_id)
                .collect::<HashSet<_>>())
        })
        .await?;
    mailboxes.retain(|mailbox| readable.contains(mailbox));
    let filters = mailboxes
        .iter()
        .map(|mailbox| {
            serde_json::json!({
                "operator": "AND",
                "conditions": [
                    { "inMailbox": mailbox },
                    { "notKeyword": "$seen" },
                    { "notKeyword": "$draft" },
                ],
            })
        })
        .collect::<Vec<_>>();
    let totals = count(c, &filters).await?;
    Ok(mailboxes
        .into_iter()
        .zip(totals)
        .filter_map(|(mailbox, total)| Some((mailbox, i64::try_from(total?).ok()?)))
        .collect())
}

/// How much of the account's mail each of `filters` matches. None for one
/// the server doesn't answer.
async fn count(c: &ConnectedClient, filters: &[serde_json::Value]) -> Result<Vec<Option<usize>>> {
    let mut totals = Vec::with_capacity(filters.len());
    for filters in filters.chunks(c.calls_per_request()) {
        let calls = filters
            .iter()
            .map(|filter| {
                let arguments = serde_json::json!({
                    "accountId": c.account_id,
                    "filter": filter,
                    "limit": 1,
                    "calculateTotal": true,
                });
                ("Email/query", arguments)
            })
            .collect();
        let answers = c
            .calls(&[client::CORE_CAPABILITY, client::MAIL_CAPABILITY], calls)
            .await
            .map_err(client::map_error)?;
        for answer in answers {
            totals.push(match answer {
                Answer::Done(arguments) => arguments["total"]
                    .as_u64()
                    .and_then(|total| usize::try_from(total).ok()),
                failed if failed.failed_for_now() => {
                    return Err(CoreError::Jmap(
                        "the server couldn't count the mail of a shared mailbox just now".into(),
                    ));
                }
                Answer::Failed { .. } => None,
            });
        }
    }
    Ok(totals)
}

/// Adds to the mailboxes of each Email in `mail`, each with whether it goes
/// there, the others it is in, for it to leave. It may be in some that aren't
/// shared with the user too, which the server keeps to itself: Stalwart takes
/// a new set of mailboxes for a try to take it out of those, and refuses it.
pub(super) async fn leave_the_rest(
    c: &ConnectedClient,
    mut mail: HashMap<&str, &mut Vec<(String, bool)>>,
) -> Result<()> {
    let ids = mail.keys().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    for mut email in fetch_filing(c, &ids).await? {
        let Some(mailboxes) = mail.get_mut(&*email.take_id()) else {
            continue;
        };
        for there in email.mailbox_ids() {
            if !mailboxes.iter().any(|(mailbox, _)| mailbox == there) {
                mailboxes.push((there.to_owned(), false));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_is_divided_into_spans_that_cover_it_once() {
        let whole = Span {
            from: Some(1_000),
            to: None,
        };
        let dates = (0..2_000).map(|i| 5_000 + i * 1_000).collect::<Vec<_>>();
        let parts = divide(whole, &dates);
        assert_eq!(parts.len(), PARTS);
        assert_eq!(parts[0].0.from, whole.from);
        assert_eq!(parts[PARTS - 1].0.to, whole.to);
        for pair in parts.windows(2) {
            assert_eq!(pair[0].0.to, pair[1].0.from);
        }
        for (span, inside) in &parts {
            assert_eq!(inside.len(), dates.len() / PARTS);
            assert!(inside.iter().all(|date| {
                span.from.is_none_or(|from| *date >= from) && span.to.is_none_or(|to| *date < to)
            }));
        }
        assert_eq!(
            parts
                .iter()
                .flat_map(|(_, inside)| inside.iter().copied())
                .collect::<Vec<_>>(),
            dates
        );
    }

    #[test]
    fn mail_of_one_second_stays_together() {
        let whole = Span::default();
        assert_eq!(divide(whole, &[7_000; 900]), [(whole, &[7_000; 900][..])]);

        let mut dates = vec![7_000; 900];
        dates.push(8_000);
        assert_eq!(divide(whole, &dates).len(), 1);
        dates.extend([8_000; 100]);
        assert_eq!(
            divide(whole, &dates)
                .iter()
                .map(|(span, inside)| (span.from, span.to, inside.len()))
                .collect::<Vec<_>>(),
            [(None, Some(8_000), 900), (Some(8_000), None, 101)]
        );
    }
}
