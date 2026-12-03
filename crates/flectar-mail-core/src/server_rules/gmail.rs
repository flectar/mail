//! Rules as Gmail filters (#238). Google documents what a filter's size
//! criteria compare, the whole message in bytes, and that a filter's
//! criteria must all hold. It leaves open how names, addresses and other
//! text match, and what counts as an attachment, so only rules on size go
//! there. Gmail runs every filter that matches a message, in no order, so
//! the filters hold a run of rules that leave the rules going, and the rule
//! that ends them.

use super::{Held, Remote, Wanted, digest};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{RuleAction, RuleCondition, RuleField, RuleHere, RuleHereWhy, RuleOp, roles};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

/// Gmail keeps sizes as 32-bit numbers.
const MOST_BYTES: i64 = i32::MAX as i64;

/// What a rule does, as Gmail's labels do it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Labels {
    add: Vec<String>,
    remove: Vec<String>,
    /// It files mail away, which ends the rules for it.
    files_away: bool,
}

impl Labels {
    fn add(&mut self, label: &str) {
        if !self.add.iter().any(|added| added == label) {
            self.add.push(label.to_owned());
        }
    }

    fn remove(&mut self, label: &str) {
        if !self.remove.iter().any(|removed| removed == label) {
            self.remove.push(label.to_owned());
        }
    }

    /// Whether they change nothing, as for a rule that only shows mail in a
    /// tab.
    fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty() && !self.files_away
    }
}

/// A rule as Gmail would run it.
#[derive(Debug)]
struct Rule {
    id: i64,
    match_all: bool,
    conditions: Vec<RuleCondition>,
    /// What it does, or why Gmail can't do that.
    labels: std::result::Result<Labels, RuleHereWhy>,
    stop: bool,
}

/// The filters that run account `account_id`'s rules on Gmail, as far as
/// Gmail runs them as the app does.
pub(super) fn wanted(conn: &Connection, account_id: i64) -> Result<Wanted> {
    let rules = repo::rules::enabled_for(conn, account_id)?
        .into_iter()
        .map(|rule| {
            Ok(Rule {
                id: rule.id,
                match_all: rule.match_all,
                labels: labels(conn, account_id, &rule.actions)?,
                conditions: rule.conditions,
                stop: rule.stop,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(compile(&rules))
}

/// The Gmail label of the user's that `column`, a folder or a label of the
/// app's, is.
fn user_label(conn: &Connection, account_id: i64, column: &str, id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT provider_id FROM gmail_labels
                 WHERE account_id = ?1 AND {column} = ?2 AND kind = 'user'"
            ),
            params![account_id, id],
            |row| row.get(0),
        )
        .optional()?)
}

/// What `actions` do to a message's Gmail labels, or why a filter can't.
fn labels(
    conn: &Connection,
    account_id: i64,
    actions: &[RuleAction],
) -> Result<std::result::Result<Labels, RuleHereWhy>> {
    let mut labels = Labels::default();
    let mut user_labels = 0;
    for action in actions {
        match action {
            // Tabs are this device's alone, and the app puts mail in them.
            RuleAction::ShowIn { .. } => {}
            RuleAction::MarkRead => labels.remove("UNREAD"),
            RuleAction::Star => labels.add("STARRED"),
            RuleAction::Archive => {
                labels.remove("INBOX");
                labels.files_away = true;
            }
            RuleAction::Trash => {
                labels.add("TRASH");
                labels.files_away = true;
            }
            RuleAction::Label { label } => {
                let Some(id) = user_label(conn, account_id, "local_label_id", *label)? else {
                    return Ok(Err(RuleHereWhy::Label));
                };
                labels.add(&id);
                user_labels += 1;
            }
            RuleAction::Move { folder } => {
                let Some(found) = repo::folders::get(conn, *folder)?
                    .filter(|found| found.account_id == account_id)
                else {
                    return Ok(Err(RuleHereWhy::Folder));
                };
                labels.files_away = true;
                match found.role.as_deref() {
                    // As archiving does in the app.
                    Some(roles::ARCHIVE | roles::ALL) => labels.remove("INBOX"),
                    Some(roles::TRASH) => labels.add("TRASH"),
                    // Mail arriving there stays.
                    Some(roles::INBOX) => {}
                    Some(_) => return Ok(Err(RuleHereWhy::Unsupported)),
                    None => {
                        let Some(id) = user_label(conn, account_id, "folder_id", *folder)? else {
                            return Ok(Err(RuleHereWhy::Folder));
                        };
                        labels.add(&id);
                        labels.remove("INBOX");
                        user_labels += 1;
                    }
                }
            }
            // A filter can't send mail to Spam, and copies are JMAP's.
            RuleAction::Junk | RuleAction::Copy { .. } => {
                return Ok(Err(RuleHereWhy::Unsupported));
            }
        }
    }
    // "Only one user-defined label is allowed per filter."
    if user_labels > 1 {
        return Ok(Err(RuleHereWhy::Unsupported));
    }
    Ok(Ok(labels))
}

/// The filters for `rules`, from the first, as far as Gmail runs them as
/// the app does. They stop at the first rule Gmail can't run, and after a
/// rule that ends the rules, as Gmail would run the next as well.
fn compile(rules: &[Rule]) -> Wanted {
    let mut wanted = Wanted::default();
    let mut cut = None;
    for rule in rules {
        if let Some(why) = cut {
            wanted.here.push(RuleHere {
                rule_id: rule.id,
                why,
            });
            cut = Some(RuleHereWhy::After);
            continue;
        }
        match filters(rule) {
            Ok(filters) => {
                wanted.items.extend(filters);
                wanted.on_server.push(rule.id);
                if rule.stop || rule.labels.as_ref().is_ok_and(|labels| labels.files_away) {
                    cut = Some(RuleHereWhy::Order);
                }
            }
            Err(why) => {
                wanted.here.push(RuleHere {
                    rule_id: rule.id,
                    why,
                });
                // A rule that changes nothing Gmail keeps, and lets the rules
                // go on, can run in the app after the filters.
                if rule.stop || !rule.labels.as_ref().is_ok_and(Labels::is_empty) {
                    cut = Some(RuleHereWhy::After);
                }
            }
        }
    }
    // Gmail keeps one filter of a kind: two rules that make the same filter
    // need it once.
    let mut seen = Vec::new();
    wanted.items.retain(|item| {
        let item = super::canonical(item);
        let first = !seen.contains(&item);
        seen.push(item);
        first
    });
    wanted.digest = digest(&Value::Array(wanted.items.clone()));
    wanted
}

/// The filters that run `rule`: one for all its conditions, or one for each
/// when any will do. None when Gmail has nothing to do for it.
fn filters(rule: &Rule) -> std::result::Result<Vec<Value>, RuleHereWhy> {
    let labels = rule.labels.as_ref().map_err(|why| *why)?;
    if rule.conditions.is_empty() {
        return Err(RuleHereWhy::Unsupported);
    }
    let mut criteria = rule
        .conditions
        .iter()
        .map(size)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // A filter compares one size.
    if rule.match_all && criteria.len() > 1 {
        return Err(RuleHereWhy::Combined);
    }
    let mut action = Map::new();
    if !labels.add.is_empty() {
        action.insert("addLabelIds".into(), json!(labels.add));
    }
    if !labels.remove.is_empty() {
        action.insert("removeLabelIds".into(), json!(labels.remove));
    }
    if action.is_empty() {
        criteria.clear();
    }
    Ok(criteria
        .into_iter()
        .map(|criteria| json!({ "criteria": criteria, "action": action }))
        .collect())
}

/// `condition` as a filter's criteria, which compare the size of the whole
/// message in bytes, as the app does.
fn size(condition: &RuleCondition) -> std::result::Result<Value, RuleHereWhy> {
    match condition.field {
        RuleField::Size => {}
        RuleField::Attachments => return Err(RuleHereWhy::Attachments),
        _ => return Err(RuleHereWhy::Text),
    }
    let bytes = condition
        .value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|kb| *kb >= 0)
        .and_then(|kb| kb.checked_mul(1024))
        .ok_or(RuleHereWhy::Unsupported)?;
    // Over is more than, and not over at most, which is less than one more.
    let (bytes, comparison) = match (condition.op, condition.negate) {
        (RuleOp::Over, false) => (bytes, "larger"),
        (RuleOp::Under, false) => (bytes, "smaller"),
        (RuleOp::Over, true) => (bytes + 1, "smaller"),
        (RuleOp::Under, true) => (bytes - 1, "larger"),
        _ => return Err(RuleHereWhy::Unsupported),
    };
    if !(0..=MOST_BYTES).contains(&bytes) {
        return Err(RuleHereWhy::Unsupported);
    }
    Ok(json!({ "size": bytes, "sizeComparison": comparison }))
}

/// A filter's criteria and action, as compared: what it does and to what,
/// whoever made it.
fn work(filter: &Value) -> Value {
    super::canonical(&json!({
        "criteria": filter.get("criteria"),
        "action": filter.get("action"),
    }))
}

fn id_of(filter: &Value) -> Option<&str> {
    filter.get("id").and_then(Value::as_str)
}

/// Whether `filter` files mail away: it skips the Inbox, deletes mail or
/// sends it to Spam.
fn files_away(filter: &Value) -> bool {
    let has = |list: &str, label: &str| {
        filter
            .pointer(&format!("/action/{list}"))
            .and_then(Value::as_array)
            .is_some_and(|labels| labels.iter().any(|kept| kept == label))
    };
    has("removeLabelIds", "INBOX") || has("addLabelIds", "TRASH") || has("addLabelIds", "SPAM")
}

/// Gmail's filters, among which the app's are those whose ids it keeps, as
/// filters have no name to tell them by.
pub(super) struct Filters {
    gmail: crate::sync::gmail::Filters,
    /// Every filter, as last listed.
    listed: Vec<Value>,
}

impl Filters {
    pub(super) fn new(gmail: crate::sync::gmail::Filters) -> Self {
        Self {
            gmail,
            listed: Vec::new(),
        }
    }

    /// A filter that does what `item` does, if there is one.
    fn like(&self, item: &Value) -> Option<String> {
        let work = work(item);
        self.listed
            .iter()
            .find(|filter| self::work(filter) == work)
            .and_then(id_of)
            .map(str::to_owned)
    }
}

impl Remote for Filters {
    async fn held(&mut self, ids: &[String], pending: Option<&Value>) -> Result<Held> {
        self.listed = self.gmail.list().await?;
        let mut ours = ids
            .iter()
            .filter(|id| {
                self.listed
                    .iter()
                    .any(|filter| id_of(filter) == Some(id.as_str()))
            })
            .cloned()
            .collect::<Vec<_>>();
        // What a write cut short made without hearing back is the app's too.
        if let Some(made) = pending.and_then(|pending| self.like(pending))
            && !ours.contains(&made)
        {
            ours.push(made);
        }
        let mut kept = Vec::new();
        let mut theirs_file_away = false;
        for filter in &self.listed {
            match id_of(filter) {
                Some(id) if ours.iter().any(|ours| ours == id) => kept.push(work(filter)),
                _ => theirs_file_away |= files_away(filter),
            }
        }
        Ok(Held {
            ids: ours,
            kept: digest(&Value::Array(kept)),
            theirs_file_away,
            misordered: false,
        })
    }

    async fn remove(&mut self, id: &str) -> Result<()> {
        self.gmail.delete(id).await?;
        self.listed.retain(|filter| id_of(filter) != Some(id));
        Ok(())
    }

    async fn add(&mut self, item: &Value, _index: usize) -> Result<(String, bool)> {
        // Gmail keeps one filter of a kind, and refuses another ("Filter
        // already exists"), so one just like it does the work, and stays
        // whoever's it is.
        if let Some(there) = self.like(item) {
            return Ok((there, false));
        }
        let refused = match self.gmail.create(item).await {
            Ok(made) => {
                let id = id_of(&made).map(str::to_owned).ok_or_else(|| {
                    CoreError::Network("Gmail made a filter without an id".into())
                })?;
                self.listed.push(made);
                return Ok((id, true));
            }
            Err(error @ CoreError::Other(_)) => error,
            Err(error) => return Err(error),
        };
        // Made meanwhile by the user or another device.
        self.listed = self.gmail.list().await?;
        self.like(item).map(|there| (there, false)).ok_or(refused)
    }
}

#[cfg(test)]
#[path = "gmail_tests.rs"]
mod tests;
