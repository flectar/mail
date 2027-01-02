//! Rules as inbox rules in a Microsoft mailbox (#238), which Microsoft Graph
//! reaches whether mail goes over Graph or IMAP. Microsoft documents its
//! conditions on lists of exact sender and recipient addresses, but not how
//! its text conditions match, what it counts as an attachment or how it
//! measures size, nor how several conditions of a rule combine. So a rule
//! goes there when it has one condition on a whole address, or several any
//! of which will do, each then an inbox rule of its own.
//!
//! The app's inbox rules are named "Flectar Mail: " and the rule's name, run
//! after the user's own in the app's order, and stop the rules when they file
//! mail away, as the app's rules do.

use super::{GoAhead, Held, Remote, Wanted, digest};
use crate::db::repo;
use crate::db::repo::server_rules::Mirror;
use crate::error::{CoreError, Result};
use crate::models::{
    MailProtocol, Provider, RuleAction, RuleCondition, RuleField, RuleHere, RuleHereWhy, RuleOp,
    ServerRules, roles,
};
use crate::net::proxy::Owner;
use crate::sync::engine::SyncCtx;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::{Client, RequestBuilder, StatusCode};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const GRAPH: &str = "https://graph.microsoft.com/v1.0";
/// Begins the names of the app's inbox rules, which tells them from the
/// user's own.
const PREFIX: &str = "Flectar Mail: ";
/// What an id must not hold as it is in a URL's path.
const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');
/// The name Graph knows a mailbox's Inbox by, in any language.
const INBOX: &str = "inbox";
/// The longest rule name the app gives an inbox rule, past the prefix.
const MOST_NAME_CHARS: usize = 200;
/// The most a Graph answer may hold.
const MOST_BODY_BYTES: usize = 4 << 20;
/// The most pages of a list the app reads.
const MOST_PAGES: usize = 20;

/// A folder a rule files mail into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Target {
    /// Graph folder IDs survive renames. A displayed path can be ambiguous.
    Graph(String),
    Imap {
        path: Vec<String>,
        /// The name Graph knows it by in any language.
        #[serde(skip_serializing_if = "Option::is_none")]
        well_known: Option<&'static str>,
    },
}

/// The name Graph knows a folder with `role` by, if it has one.
fn well_known(role: Option<&str>) -> Option<&'static str> {
    match role? {
        roles::INBOX => Some(INBOX),
        roles::TRASH => Some("deleteditems"),
        roles::SPAM => Some("junkemail"),
        roles::ARCHIVE => Some("archive"),
        _ => None,
    }
}

/// What a rule does, as an inbox rule would.
#[derive(Debug)]
enum Action {
    /// Files mail into this folder, None when it's gone.
    File(Option<Target>),
    MarkRead,
    /// Something inbox rules can't do, and why.
    Not(RuleHereWhy),
}

/// A rule as an inbox rule would run it.
#[derive(Debug)]
pub(super) struct Rule {
    id: i64,
    name: String,
    match_all: bool,
    conditions: Vec<RuleCondition>,
    actions: Vec<Action>,
    stop: bool,
}

/// Account `account_id`'s enabled rules and the folders they file mail into.
pub(super) fn resolve(conn: &Connection, account_id: i64) -> Result<Vec<Rule>> {
    let graph = repo::accounts::protocol(conn, account_id)? == Some(MailProtocol::Graph);
    let target = |folder: Option<repo::folders::Folder>| -> Result<Option<Target>> {
        let Some(folder) = folder.filter(|folder| folder.account_id == account_id) else {
            return Ok(None);
        };
        if graph {
            return Ok(repo::ews::folder_ews_id(conn, account_id, folder.id)?
                .filter(|id| !id.is_empty())
                .map(Target::Graph));
        }
        let name = crate::imap::decode_mailbox_name(&folder.path);
        let delimiter = folder.delimiter.unwrap_or_default();
        Ok(Some(Target::Imap {
            path: if delimiter.is_empty() {
                vec![name]
            } else {
                name.split(delimiter.as_str()).map(str::to_owned).collect()
            },
            well_known: well_known(folder.role.as_deref()),
        }))
    };
    let role = |role: &str| repo::folders::by_role(conn, account_id, role);
    repo::rules::enabled_for(conn, account_id)?
        .into_iter()
        .map(|rule| {
            let mut actions = Vec::new();
            for action in &rule.actions {
                actions.push(match action {
                    // Tabs are this device's alone, and the app puts mail in
                    // them.
                    RuleAction::ShowIn { .. } => continue,
                    RuleAction::Move { folder } => {
                        Action::File(target(repo::folders::get(conn, *folder)?)?)
                    }
                    // As archiving does in the app.
                    RuleAction::Archive => Action::File(target(match role(roles::ARCHIVE)? {
                        Some(archive) => Some(archive),
                        None => role(roles::ALL)?,
                    })?),
                    RuleAction::Trash => Action::File(target(role(roles::TRASH)?)?),
                    RuleAction::Junk => Action::File(target(role(roles::SPAM)?)?),
                    RuleAction::MarkRead => Action::MarkRead,
                    RuleAction::Label { .. } => Action::Not(RuleHereWhy::Label),
                    // Inbox rules can't flag mail, and copies are JMAP's.
                    RuleAction::Star | RuleAction::Copy { .. } => {
                        Action::Not(RuleHereWhy::Unsupported)
                    }
                });
            }
            Ok(Rule {
                id: rule.id,
                name: rule.name,
                match_all: rule.match_all,
                conditions: rule.conditions,
                actions,
                stop: rule.stop,
            })
        })
        .collect()
}

/// A rule as inbox rules run it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Planned {
    #[serde(skip)]
    id: i64,
    name: String,
    /// Any of which runs it, each an inbox rule of its own.
    conditions: Vec<Condition>,
    /// The folder it files mail into.
    folder: Option<Target>,
    read: bool,
    stop: bool,
}

/// What an inbox rule tests.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", content = "address", rename_all = "camelCase")]
enum Condition {
    /// The message is from this address.
    From(String),
    /// It was sent to this address.
    SentTo(String),
}

/// Whether `value` is a whole email address, which the app compares with an
/// address as Microsoft does.
fn whole_address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && value.is_ascii()
        && !value
            .chars()
            .any(|c| c.is_ascii_whitespace() || c.is_ascii_control() || "<>\"(),;:[]\\".contains(c))
}

/// `condition` as an inbox rule tests it.
fn condition(condition: &RuleCondition) -> std::result::Result<Condition, RuleHereWhy> {
    let value = condition.value.trim();
    let tested = match (condition.field, condition.op) {
        (RuleField::From, RuleOp::Is) if whole_address(value) => Condition::From(value.into()),
        (RuleField::ToOrCc, RuleOp::Is) if whole_address(value) => Condition::SentTo(value.into()),
        (RuleField::From | RuleField::To | RuleField::Cc | RuleField::ToOrCc, _) => {
            return Err(RuleHereWhy::Address);
        }
        (RuleField::Attachments, _) => return Err(RuleHereWhy::Attachments),
        (RuleField::Size, _) => return Err(RuleHereWhy::Size),
        (RuleField::Subject | RuleField::Header | RuleField::MailingList | RuleField::Body, _) => {
            return Err(RuleHereWhy::Text);
        }
    };
    if condition.negate {
        return Err(RuleHereWhy::Unsupported);
    }
    Ok(tested)
}

/// `rule` as inbox rules run it, or why they can't.
fn plan(rule: &Rule) -> std::result::Result<Planned, RuleHereWhy> {
    if rule.conditions.is_empty() {
        return Err(RuleHereWhy::Unsupported);
    }
    if rule.match_all && rule.conditions.len() > 1 {
        return Err(RuleHereWhy::Combined);
    }
    let conditions = rule
        .conditions
        .iter()
        .map(condition)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut folder = None;
    let mut read = false;
    for action in &rule.actions {
        match action {
            Action::File(None) => return Err(RuleHereWhy::Folder),
            Action::File(Some(target)) => folder = Some(target.clone()),
            Action::MarkRead => read = true,
            Action::Not(why) => return Err(*why),
        }
    }
    Ok(Planned {
        id: rule.id,
        name: rule.name.clone(),
        conditions,
        // Filing mail away ends the rules, as in the app.
        stop: rule.stop || folder.is_some(),
        folder,
        read,
    })
}

/// The longest run of `rules`, from the first, that inbox rules run as the
/// app does, and why the others don't go there. A rule that changes nothing
/// there and lets the rules go on doesn't end the run.
fn compile(rules: &[Rule]) -> (Vec<Planned>, Vec<RuleHere>) {
    let mut planned = Vec::new();
    let mut here = Vec::new();
    let mut cut = false;
    for rule in rules {
        if cut {
            here.push(RuleHere {
                rule_id: rule.id,
                why: RuleHereWhy::After,
            });
            continue;
        }
        match plan(rule) {
            Ok(rule) => planned.push(rule),
            Err(why) => {
                here.push(RuleHere {
                    rule_id: rule.id,
                    why,
                });
                let idle = rule.actions.is_empty() && !rule.stop;
                cut |= !idle;
            }
        }
    }
    (planned, here)
}

/// An inbox rule's name: the prefix that marks the app's, then the rule's.
fn name(rule: &str) -> String {
    let rule = rule
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MOST_NAME_CHARS)
        .collect::<String>();
    format!("{PREFIX}{}", rule.trim())
}

/// The inbox rules for `planned`, which file mail into the folders with ids
/// `folders`, one for each.
fn items(planned: &[Planned], folders: &[Option<String>]) -> Vec<Value> {
    let mut items = Vec::new();
    // Exchange may refuse two rules of one name, which a rule split up, or
    // two rules named alike, would give.
    let mut names = HashSet::new();
    for (rule, folder) in planned.iter().zip(folders) {
        let mut actions = Map::new();
        if let Some(folder) = folder {
            actions.insert("moveToFolder".into(), json!(folder));
        }
        if rule.read {
            actions.insert("markAsRead".into(), json!(true));
        }
        if rule.stop {
            actions.insert("stopProcessingRules".into(), json!(true));
        }
        if actions.is_empty() {
            continue;
        }
        for condition in &rule.conditions {
            let (predicate, address) = match condition {
                Condition::From(address) => ("fromAddresses", address),
                Condition::SentTo(address) => ("sentToAddresses", address),
            };
            let mut conditions = Map::new();
            conditions.insert(
                predicate.into(),
                json!([{ "emailAddress": { "address": address } }]),
            );
            let first = name(&rule.name);
            let mut shown = first.clone();
            let mut count = 1;
            while !names.insert(shown.clone()) {
                count += 1;
                shown = format!("{first} ({count})");
            }
            items.push(json!({
                "displayName": shown,
                "isEnabled": true,
                "conditions": conditions,
                "actions": actions,
            }));
        }
    }
    items
}

/// Puts `rules`, account `account_id`'s, in its mailbox through `graph`, as
/// far as inbox rules run them as the app does, and gives where they run.
/// No `graph` when the app may not change the mailbox's settings.
pub(super) async fn mirror(
    ctx: &SyncCtx,
    account_id: i64,
    rules: &[Rule],
    graph: Option<Graph>,
    mirror: &Mirror,
    go: GoAhead,
) -> Result<ServerRules> {
    let (planned, here) = compile(rules);
    let Some(graph) = graph else {
        let folders = planned
            .iter()
            .map(|rule| {
                rule.folder.as_ref().map(|target| match target {
                    Target::Graph(id) => id.clone(),
                    Target::Imap { path, .. } => path.join("/"),
                })
            })
            .collect::<Vec<_>>();
        let wanted = Wanted {
            items: items(&planned, &folders),
            here,
            ..Wanted::default()
        };
        return super::put_wanted(ctx, account_id, None::<&mut Inbox>, mirror, wanted, go).await;
    };
    // The rules go there as far as Graph knows their folders.
    let mut lookup = Folders {
        graph: &graph,
        children: HashMap::new(),
    };
    let mut kept = Vec::new();
    let mut folders = Vec::new();
    let mut lost = None;
    for rule in planned {
        if lost.is_some() {
            continue;
        }
        let folder = match &rule.folder {
            Some(target) => match lookup.id(target).await {
                Ok(Some(id)) => Some(id),
                Ok(None) => {
                    lost = Some(rule.id);
                    continue;
                }
                // The folders need a permission the app may not have any
                // more.
                Err(CoreError::NeedsReauth | CoreError::Auth(_)) => {
                    let wanted = Wanted {
                        items: vec![Value::Null],
                        ..Wanted::default()
                    };
                    return Ok(super::needs_allow(account_id, mirror, wanted));
                }
                Err(error) => return Err(error),
            },
            None => None,
        };
        folders.push(folder);
        kept.push(rule);
    }
    let here = match lost {
        // The rules after a folder Graph doesn't know run here too.
        Some(lost) => {
            let place = |id: i64| rules.iter().position(|rule| rule.id == id);
            let cut = place(lost);
            let mut here = rules
                .iter()
                .filter(|rule| place(rule.id) > cut)
                .filter(|rule| !kept.iter().any(|kept: &Planned| kept.id == rule.id))
                .map(|rule| RuleHere {
                    rule_id: rule.id,
                    why: RuleHereWhy::After,
                })
                .chain(here.into_iter().filter(|here| place(here.rule_id) < cut))
                .chain(std::iter::once(RuleHere {
                    rule_id: lost,
                    why: RuleHereWhy::Folder,
                }))
                .collect::<Vec<_>>();
            // In the rules' order.
            here.sort_by_key(|here| place(here.rule_id));
            here
        }
        None => here,
    };
    let wanted = Wanted {
        items: items(&kept, &folders),
        digest: digest(&serde_json::to_value(&kept)?),
        on_server: kept.iter().map(|rule| rule.id).collect(),
        here,
    };
    let mut inbox = Inbox { graph, first: 1 };
    super::put_wanted(ctx, account_id, Some(&mut inbox), mirror, wanted, go).await
}

/// Microsoft Graph, for a mailbox's inbox rules and its folders.
pub(super) struct Graph {
    http: Client,
    base: String,
    token: String,
}

impl Graph {
    /// Graph for account `account_id`, with a token for its settings and
    /// folders, which the user let the app have.
    pub(super) async fn connect(ctx: &SyncCtx, account_id: i64) -> Result<Self> {
        let token = ctx
            .tokens
            .access_token_for_scope(
                account_id,
                Provider::Microsoft,
                &crate::oauth::providers::MS_RULES_SCOPES.join(" "),
            )
            .await?;
        Self::new(Owner::Account(account_id), GRAPH, token)
    }

    /// Graph at `base`, through the proxy of `owner`.
    pub(super) fn new(owner: Owner, base: &str, token: String) -> Result<Self> {
        let http = crate::net::proxy::http_builder(owner)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("Flectar-Mail/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| CoreError::Network(error.to_string()))?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// Graph's answer to `request`, a refused token as a permission to give
    /// again.
    async fn send(&self, request: RequestBuilder) -> Result<Value> {
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|error| CoreError::Network(error.to_string()))?;
        let status = response.status();
        // The token comes with the permissions or not at all, so a refusal
        // with it is the mailbox's own, such as an organization's policy.
        if status == StatusCode::UNAUTHORIZED {
            return Err(CoreError::NeedsReauth);
        }
        let body =
            crate::http_body::text(response, MOST_BODY_BYTES, "Microsoft Graph response").await?;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|error| error["error"]["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| status.to_string());
            return Err(match status {
                StatusCode::NOT_FOUND => CoreError::NotFound(format!("Microsoft Graph: {message}")),
                status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
                    CoreError::Network(format!("Microsoft Graph: {message}"))
                }
                _ => CoreError::Other(format!("Microsoft Graph: {message}")),
            });
        }
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&body)
            .map_err(|error| CoreError::Network(format!("invalid Microsoft Graph JSON: {error}")))
    }

    /// Every item of the list at `url`, page by page.
    async fn list(&self, url: String) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut next = Some(url);
        for _ in 0..MOST_PAGES {
            let Some(url) = next.take() else {
                break;
            };
            let mut page = self.send(self.http.get(&url)).await?;
            if let Some(Value::Array(found)) = page.get_mut("value").map(Value::take) {
                items.extend(found);
            }
            // Only Graph's own pages get the token.
            next = page
                .get("@odata.nextLink")
                .and_then(Value::as_str)
                .filter(|link| link.starts_with(&format!("{}/", self.base)))
                .map(str::to_owned);
        }
        Ok(items)
    }

    fn rules_url(&self) -> String {
        format!("{}/me/mailFolders/inbox/messageRules", self.base)
    }

    /// The mailbox's inbox rules.
    async fn rules(&self) -> Result<Vec<Value>> {
        self.list(self.rules_url()).await
    }

    /// Makes inbox rule `rule`, and gives it as Graph keeps it.
    async fn create_rule(&self, rule: &Value) -> Result<Value> {
        self.send(self.http.post(self.rules_url()).json(rule)).await
    }

    /// Deletes inbox rule `id`, which may be gone already.
    async fn delete_rule(&self, id: &str) -> Result<()> {
        let url = format!("{}/{}", self.rules_url(), utf8_percent_encode(id, SEGMENT));
        match self.send(self.http.delete(url)).await {
            Ok(_) | Err(CoreError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// The id of the folder Graph knows by the name `well_known`.
    async fn folder_id(&self, well_known: &str) -> Result<String> {
        self.send(self.http.get(format!(
            "{}/me/mailFolders/{well_known}?$select=id",
            self.base
        )))
        .await?["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| CoreError::Network("Microsoft gave a folder without an id".into()))
    }

    /// The folders in folder `parent`, or at the top: their ids and names.
    async fn folders(&self, parent: Option<&str>) -> Result<Vec<(String, String)>> {
        let url = match parent {
            None => format!("{}/me/mailFolders", self.base),
            Some(id) => format!(
                "{}/me/mailFolders/{}/childFolders",
                self.base,
                utf8_percent_encode(id, SEGMENT)
            ),
        };
        Ok(self
            .list(format!("{url}?$top=100&$select=id,displayName"))
            .await?
            .into_iter()
            .filter_map(|folder| {
                Some((
                    folder["id"].as_str()?.to_owned(),
                    folder["displayName"].as_str()?.to_owned(),
                ))
            })
            .collect())
    }
}

/// The mailbox's folders by path, looked up a level at a time as rules need
/// them.
struct Folders<'a> {
    graph: &'a Graph,
    /// The folders in each folder looked in, or at the top: ids and names.
    children: HashMap<Option<String>, Vec<(String, String)>>,
}

impl Folders<'_> {
    /// Only IMAP folders need a lookup by path or well-known name.
    async fn id(&mut self, target: &Target) -> Result<Option<String>> {
        let (path, well_known) = match target {
            Target::Graph(id) => return Ok(Some(id.clone())),
            Target::Imap { path, well_known } => (path, well_known),
        };
        if let Some(id) = self.by_path(path).await? {
            return Ok(Some(id));
        }
        let Some(well_known) = well_known else {
            return Ok(None);
        };
        match self.graph.folder_id(well_known).await {
            Ok(id) => Ok(Some(id)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The id of the folder at `path`, but for the Inbox, which IMAP calls
    /// INBOX in any language. None when there's none.
    async fn by_path(&mut self, path: &[String]) -> Result<Option<String>> {
        let mut names = path.iter().peekable();
        let mut parent = None::<String>;
        if names
            .peek()
            .is_some_and(|name| name.eq_ignore_ascii_case("INBOX"))
        {
            names.next();
            // Graph knows the Inbox by that name too.
            parent = Some(match names.peek() {
                Some(_) => INBOX.into(),
                None => self.graph.folder_id(INBOX).await?,
            });
        }
        for name in names {
            if !self.children.contains_key(&parent) {
                let listed = self.graph.folders(parent.as_deref()).await?;
                self.children.insert(parent.clone(), listed);
            }
            let name = name.to_lowercase();
            let Some(id) = self.children[&parent]
                .iter()
                .find(|(_, shown)| shown.to_lowercase() == name)
                .map(|(id, _)| id.clone())
            else {
                return Ok(None);
            };
            parent = Some(id);
        }
        Ok(parent)
    }
}

/// A mailbox's inbox rules, among which the app's are named with
/// [`PREFIX`].
pub(super) struct Inbox {
    graph: Graph,
    /// The place of the app's first rule, after the user's own.
    first: i64,
}

/// A rule as Graph keeps it, without what changes as rules come and go: its
/// id, its place among the user's, and whether it failed.
fn as_kept(rule: &Value) -> Value {
    let mut rule = rule.clone();
    if let Some(object) = rule.as_object_mut() {
        object.retain(|key, _| {
            !key.starts_with('@')
                && !matches!(key.as_str(), "id" | "sequence" | "hasError" | "isReadOnly")
        });
    }
    rule
}

/// Whether inbox rule `rule` files mail away and lets the rules after it
/// run on that mail.
fn files_away_and_goes_on(rule: &Value) -> bool {
    let actions = &rule["actions"];
    let files = actions["moveToFolder"]
        .as_str()
        .is_some_and(|id| !id.is_empty())
        || actions["delete"] == true
        || actions["permanentDelete"] == true;
    files && actions["stopProcessingRules"] != true
}

impl Remote for Inbox {
    async fn held(&mut self, _ids: &[String], _pending: Option<&Value>) -> Result<Held> {
        let mut ours = Vec::new();
        let mut theirs = Vec::new();
        for rule in self.graph.rules().await? {
            let sequence = rule["sequence"].as_i64().unwrap_or_default();
            if rule["displayName"]
                .as_str()
                .is_some_and(|name| name.starts_with(PREFIX))
            {
                ours.push((sequence, rule));
            } else {
                theirs.push((sequence, rule));
            }
        }
        self.first = theirs
            .iter()
            .map(|(sequence, _)| *sequence)
            .max()
            .unwrap_or(0)
            + 1;
        ours.sort_by_key(|(sequence, _)| *sequence);
        let running = theirs
            .iter()
            .filter(|(_, rule)| rule["isEnabled"] != false)
            .collect::<Vec<_>>();
        let first = ours.first().map(|(sequence, _)| *sequence);
        Ok(Held {
            ids: ours
                .iter()
                .filter_map(|(_, rule)| rule["id"].as_str().map(str::to_owned))
                .collect(),
            kept: digest(&Value::Array(
                ours.iter().map(|(_, rule)| as_kept(rule)).collect(),
            )),
            theirs_file_away: running.iter().any(|(_, rule)| files_away_and_goes_on(rule)),
            // The user's own come first, as mail reached the app after them.
            misordered: first
                .is_some_and(|first| running.iter().any(|(sequence, _)| *sequence >= first)),
        })
    }

    async fn remove(&mut self, id: &str) -> Result<()> {
        self.graph.delete_rule(id).await
    }

    async fn add(&mut self, item: &Value, index: usize) -> Result<(String, bool)> {
        let mut rule = item.clone();
        rule["sequence"] = json!(self.first + index as i64);
        self.graph
            .create_rule(&rule)
            .await?
            .get("id")
            .and_then(Value::as_str)
            .map(|id| (id.to_owned(), true))
            .ok_or_else(|| CoreError::Network("Microsoft made an inbox rule without an id".into()))
    }
}

#[cfg(test)]
#[path = "outlook_tests.rs"]
mod tests;
