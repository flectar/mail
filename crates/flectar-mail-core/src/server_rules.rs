//! Rules on the server (#238). Where an account's server runs Sieve scripts,
//! over ManageSieve or JMAP, the app puts the account's rules in its own
//! script there, as far as the server runs them as the app does, so they
//! sort mail while Flectar Mail is closed. The app keeps trying every rule on
//! new mail while it's open, and finds the work of those the server ran
//! done.
//!
//! Each device keeps its own rules. The script holds the rules of the device
//! that last wrote them, and a device leaves rules another one put there
//! until the user says to replace them, so that two devices with different
//! rules don't take turns. Devices with the same rules agree.
//!
//! Gmail and Microsoft keep no script. There the app makes a filter or an
//! inbox rule of its own for each rule the server runs as the app does, once
//! the user lets it change the account's mail settings, beside the user's
//! own filters and rules, which it never touches. Gmail runs every filter
//! that matches, in no order, and Microsoft runs the app's inbox rules after
//! the user's own, as mail reached the app after those before.

mod gmail;
mod outlook;

use crate::Core;
use crate::accounts::credentials::{self, Slot};
use crate::db::repo;
use crate::db::repo::server_rules::Mirror;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{
    AccountConfig, MailProtocol, Provider, RuleAction, RuleHere, RuleHereWhy, ServerRules,
    ServerRulesAnswer, ServerRulesState, now_ms, roles,
};
use crate::sieve::rules::{Action, Engine, Folder, Rule, Why, compile};
use crate::sieve::{self, Mirrored, Question, Refused, Scripts};
use crate::sync::engine::SyncCtx;
use crate::waiting::large_step;
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// How long after a rule changes the servers hear of it, so that a run of
/// changes, such as moving a rule up a few places, goes as one.
const SETTLE: Duration = Duration::from_millis(1500);
/// How long after a Gmail or Microsoft account starts syncing the app first
/// looks at its rules there, so the mail comes first.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);
/// How often the app looks at them again, so that changes made there or on
/// another device show, as often as it reads automatic replies back.
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);
/// Bumped when the same rules go to Gmail or Microsoft in another form, so
/// that what was written before is written again.
const FORMAT: &str = "1";

/// One writer at a time for each account's script on its server.
static WRITERS: LazyLock<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);
/// The accounts whose servers are about to hear of changed rules.
static PENDING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(Default::default);

/// Held while the app's script on account `account_id`'s server is read and
/// written, for rules or for automatic replies.
pub(crate) fn writer(account_id: i64) -> Arc<tokio::sync::Mutex<()>> {
    WRITERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(account_id)
        .or_default()
        .clone()
}

/// Where an account's server keeps rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    /// In a Sieve script of the app's own, which a generic IMAP or JMAP
    /// server may run.
    Sieve,
    /// As Gmail filters.
    Gmail,
    /// As inbox rules in a Microsoft mailbox, which Microsoft Graph reaches.
    Outlook,
}

/// Where account `config`'s server keeps rules, if it runs any the app can
/// put there. A POP3 account's server files mail into folders the app never
/// downloads.
fn backend(config: &AccountConfig) -> Option<Backend> {
    match (config.provider, config.mail_protocol) {
        (Provider::Generic, MailProtocol::Imap | MailProtocol::Jmap) => Some(Backend::Sieve),
        (Provider::Gmail, MailProtocol::Gmail) => Some(Backend::Gmail),
        (Provider::Microsoft, MailProtocol::Imap | MailProtocol::Graph)
            if !config.is_shared_mailbox() =>
        {
            Some(Backend::Outlook)
        }
        _ => None,
    }
}

/// Account `account_id`'s enabled rules, as its server would run them, with
/// their folders by name and labels by keyword. A folder or label that is
/// gone has no name, which keeps the rule in the app.
fn resolve(conn: &Connection, account_id: i64) -> Result<Vec<Rule>> {
    let folder = |found: Option<repo::folders::Folder>| {
        found
            .filter(|folder| folder.account_id == account_id)
            .map(|folder| Folder {
                path: folder.path,
                jmap_id: folder.jmap_id,
            })
            .unwrap_or(Folder {
                path: String::new(),
                jmap_id: None,
            })
    };
    let role = |role: &str| repo::folders::by_role(conn, account_id, role);
    repo::rules::enabled_for(conn, account_id)?
        .into_iter()
        .map(|rule| {
            // Tabs are this device's alone, and the app puts mail in them as
            // it sees it, so the rest of the rule can still go to the server.
            let actions = rule
                .actions
                .iter()
                .filter(|action| !matches!(action, RuleAction::ShowIn { .. }))
                .map(|action| {
                    Ok(match action {
                        RuleAction::Move { folder: id } => Action::Move {
                            folder: folder(repo::folders::get(conn, *id)?),
                        },
                        RuleAction::Copy { folder: id } => Action::Copy {
                            folder: folder(repo::folders::get(conn, *id)?),
                        },
                        RuleAction::Label { label } => Action::Label {
                            keyword: repo::labels::get(conn, *label)?
                                .map(|label| label.keyword)
                                .unwrap_or_default(),
                        },
                        RuleAction::MarkRead => Action::MarkRead,
                        RuleAction::Star => Action::Star,
                        // As archiving does in the app, into All Mail when
                        // there's no Archive.
                        RuleAction::Archive => Action::Move {
                            folder: folder(match role(roles::ARCHIVE)? {
                                Some(archive) => Some(archive),
                                None => role(roles::ALL)?,
                            }),
                        },
                        RuleAction::Trash => Action::Move {
                            folder: folder(role(roles::TRASH)?),
                        },
                        RuleAction::Junk => Action::Move {
                            folder: folder(role(roles::SPAM)?),
                        },
                        RuleAction::ShowIn { .. } => unreachable!("left out above"),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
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

/// The addresses automatic replies go out for: the account's own.
pub(crate) fn reply_addresses(conn: &Connection, account_id: i64) -> Result<Vec<String>> {
    Ok(repo::sender_identities::list(conn, account_id)?
        .into_iter()
        .filter(|identity| identity.is_verified() && !identity.is_wildcard())
        .map(|identity| identity.email)
        .collect())
}

fn why(why: Why) -> RuleHereWhy {
    match why {
        Why::Pattern => RuleHereWhy::Pattern,
        Why::Attachments => RuleHereWhy::Attachments,
        Why::Case => RuleHereWhy::Case,
        Why::Name => RuleHereWhy::Name,
        Why::Folder => RuleHereWhy::Folder,
        Why::Label => RuleHereWhy::Label,
        Why::Extension(_) | Why::Value => RuleHereWhy::Unsupported,
        Why::After => RuleHereWhy::After,
    }
}

/// Puts account `account_id`'s rules in the app's script among `scripts`,
/// as far as that server runs them as the app does, and keeps where they
/// run. `answer` is the user's go-ahead for what the last try asked.
pub(crate) async fn mirror(
    ctx: &SyncCtx,
    account_id: i64,
    scripts: &mut impl Scripts,
    answer: Option<&ServerRulesAnswer>,
) -> Result<ServerRules> {
    let (rules, written, addresses) = ctx
        .db
        .read(move |conn| {
            Ok((
                resolve(conn, account_id)?,
                repo::server_rules::written(conn, account_id)?,
                reply_addresses(conn, account_id)?,
            ))
        })
        .await?;
    let compiled = {
        let offers = |extension: &str| scripts.has_extension(extension);
        compile(
            &rules,
            &Engine {
                offers: &offers,
                implementation: scripts.implementation(),
            },
        )
    };
    let allowed = match answer {
        Some(ServerRulesAnswer::RunBefore(theirs)) => Some(Question::RunBefore(theirs.clone())),
        Some(ServerRulesAnswer::ReplaceChanges) => Some(Question::ReplaceChanges),
        _ => None,
    };
    let replace = answer == Some(&ServerRulesAnswer::ReplaceOthers);
    let mirrored = sieve::put_rules(
        scripts,
        compiled.section.as_ref(),
        written.as_deref(),
        &addresses,
        replace,
        allowed.as_ref(),
    )
    .await?;
    let state = match mirrored {
        Mirrored::Done => ServerRulesState::Runs,
        Mirrored::Others => ServerRulesState::Others,
        Mirrored::Ask(Question::RunBefore(theirs)) => ServerRulesState::RunBefore(theirs),
        Mirrored::Ask(Question::ReplaceChanges) => ServerRulesState::Edited,
        Mirrored::Refused(Refused::NoInclude(theirs)) => ServerRulesState::Failed(format!(
            "Your server runs your filter script \u{201c}{theirs}\u{201d} and can't run \
             Flectar Mail's rules beside it"
        )),
        Mirrored::Refused(Refused::TheirsReply(theirs)) => ServerRulesState::Failed(format!(
            "Your filter script \u{201c}{theirs}\u{201d} on the server sends automatic replies \
             as Flectar Mail does. Turn one of them off"
        )),
        Mirrored::Refused(Refused::Missing(extension)) => ServerRulesState::Failed(format!(
            "Your server lacks the Sieve extension \u{201c}{extension}\u{201d}"
        )),
    };
    let runs = state == ServerRulesState::Runs;
    let checked = ServerRules {
        account_id,
        state,
        on_server: if runs { compiled.on_server } else { Vec::new() },
        here: if runs {
            compiled
                .here
                .into_iter()
                .map(|(rule_id, reason)| RuleHere {
                    rule_id,
                    why: why(reason),
                })
                .collect()
        } else {
            Vec::new()
        },
        checked_at: now_ms(),
    };
    let digest = compiled.section.map(|section| section.digest);
    store(ctx, &checked, runs.then_some(digest)).await?;
    Ok(checked)
}

/// Keeps where account `checked.account_id`'s rules run, and the digest of
/// the rules this device put there when it wrote them, and tells the app
/// when that changed.
async fn store(
    ctx: &SyncCtx,
    checked: &ServerRules,
    written: Option<Option<String>>,
) -> Result<()> {
    let checked_copy = checked.clone();
    let changed = ctx
        .db
        .write(move |conn| {
            repo::server_rules::store(conn, &checked_copy, written.as_ref().map(Option::as_deref))
        })
        .await?;
    if changed {
        ctx.bus.emit(CoreEvent::ServerRulesChanged {
            account_id: checked.account_id,
        });
    }
    Ok(())
}

/// Keeps that account `account_id`'s rules can't run on its server, for
/// `state`'s reason.
pub(crate) async fn store_state(
    ctx: &SyncCtx,
    account_id: i64,
    state: ServerRulesState,
) -> Result<()> {
    store(
        ctx,
        &ServerRules {
            account_id,
            state,
            on_server: Vec::new(),
            here: Vec::new(),
            checked_at: now_ms(),
        },
        None,
    )
    .await
}

/// Puts account `config`'s rules on its server now, as [`mirror`] does,
/// signing in for it. None when the account's server can't run rules.
pub(crate) async fn mirror_now(
    ctx: &SyncCtx,
    config: &AccountConfig,
    answer: Option<&ServerRulesAnswer>,
) -> Result<Option<ServerRules>> {
    let Some(backend) = backend(config) else {
        return Ok(None);
    };
    let writer = writer(config.id);
    let _writing = writer.lock().await;
    if backend != Backend::Sieve {
        return match put_remote(ctx, config, backend, answer).await {
            Ok(checked) => Ok(Some(checked)),
            Err(error) => {
                store_state(ctx, config.id, ServerRulesState::Failed(error.to_string())).await?;
                Err(error)
            }
        };
    }
    let mirrored = if config.mail_protocol == MailProtocol::Jmap {
        let connected =
            crate::jmap::client::connect_signed_in(&ctx.db, &ctx.credentials, config).await?;
        match crate::jmap::sieve::scripts(&connected) {
            Some(mut scripts) => Some(mirror(ctx, config.id, &mut scripts, answer).await),
            None => None,
        }
    } else {
        let password =
            credentials::load_async(ctx.credentials.clone(), config.id, Slot::Password).await?;
        match sieve::open(
            &sieve::server(config),
            &config.username,
            &password,
            &sieve::USEFUL,
        )
        .await?
        {
            Some(mut session) => {
                let mirrored = mirror(ctx, config.id, &mut session, answer).await;
                let _ = session.logout().await;
                Some(mirrored)
            }
            None => None,
        }
    };
    match mirrored {
        Some(Ok(checked)) => Ok(Some(checked)),
        Some(Err(error)) => {
            store_state(ctx, config.id, ServerRulesState::Failed(error.to_string())).await?;
            Err(error)
        }
        None => {
            store_state(ctx, config.id, ServerRulesState::Unavailable).await?;
            Ok(None)
        }
    }
}

/// Looks at a Gmail or Microsoft account's rules on its server while the
/// account syncs: soon after it starts, then every half hour, so that a
/// change made there or on another device shows.
pub(crate) async fn watch(ctx: SyncCtx, config: AccountConfig) {
    tokio::time::sleep(FIRST_CHECK_AFTER).await;
    loop {
        if let Err(error) = large_step(mirror_now(&ctx, &config, None)).await {
            tracing::warn!(account_id = config.id, %error, "rules on the server failed");
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// The rules a Gmail or Microsoft server can run as the app does, as that
/// server takes them.
#[derive(Debug, Default)]
struct Wanted {
    /// The filters or inbox rules to make there, in order.
    items: Vec<Value>,
    /// Tells these rules from others, however the server gives them back.
    /// None when there are none.
    digest: Option<String>,
    /// The rules the server runs once they're there.
    on_server: Vec<i64>,
    /// The other rules, which run in the app alone, and why.
    here: Vec<RuleHere>,
}

/// `value`, its objects' keys in order, so that one value always reads the
/// same.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), canonical(&object[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        value => value.clone(),
    }
}

/// Tells `value` from any other, None for an empty list.
fn digest(value: &Value) -> Option<String> {
    if value.as_array().is_some_and(Vec::is_empty) {
        return None;
    }
    let json = canonical(value).to_string();
    Some(
        Sha256::digest(format!("{FORMAT}\n{json}").as_bytes())[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// What a Gmail or Microsoft server holds, as the app finds it.
#[derive(Debug, Default)]
struct Held {
    /// The app's filters or inbox rules there, in the order the server runs
    /// them.
    ids: Vec<String>,
    /// Tells how the server gives them back, None for none.
    kept: Option<String>,
    /// The user's own filters or inbox rules move mail out of the Inbox and
    /// leave the app's to run on it too, though the app never sees that mail.
    theirs_file_away: bool,
    /// One of the user's own inbox rules runs after the app's, which come
    /// after them.
    misordered: bool,
}

/// A server that keeps the app's rules as filters or inbox rules beside the
/// user's own: Gmail, or a Microsoft mailbox.
trait Remote {
    /// What the server holds of the app's, and what the user's own do. On
    /// Gmail the app's are the filters with `ids`, and one just like
    /// `pending`, which a write cut short may have made without hearing back.
    async fn held(&mut self, ids: &[String], pending: Option<&Value>) -> Result<Held>;
    /// Deletes the app's filter or rule `id`, which may be gone already.
    async fn remove(&mut self, id: &str) -> Result<()>;
    /// Makes `item`, the `index`th of the app's, and gives its id, and
    /// whether the app made it: Gmail keeps one filter of a kind, so a
    /// filter just like it, there already, stands in for it.
    async fn add(&mut self, item: &Value, index: usize) -> Result<(String, bool)>;
}

async fn save_mirror(ctx: &SyncCtx, account_id: i64, mirror: &Mirror) -> Result<()> {
    let mirror = mirror.clone();
    ctx.db
        .write(move |conn| repo::server_rules::set_mirror(conn, account_id, &mirror))
        .await
}

/// What putting rules on a Gmail or Microsoft server came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Put {
    /// The server runs the rules as wanted.
    Runs,
    /// What the app put there was changed elsewhere, and stays until the
    /// user says to replace it.
    Changed,
    /// The user's own filters or inbox rules move mail out of the Inbox, and
    /// the server would run the rules on that mail too, so they run in the
    /// app until the user says they may run there.
    Alongside,
}

/// The user's go-ahead for what putting rules there asked.
#[derive(Debug, Clone, Copy, Default)]
struct GoAhead {
    /// Replace what was changed elsewhere.
    replace: bool,
    /// Run the rules beside the user's own that file mail away.
    alongside: bool,
}

/// Puts `wanted` on `remote` in place of what the app put there before,
/// which `mirror` tells, unless that changed there since or the user's own
/// filters file mail away, and the user didn't give the go-ahead.
async fn put(
    ctx: &SyncCtx,
    account_id: i64,
    remote: &mut impl Remote,
    mirror: &Mirror,
    wanted: &Wanted,
    go: GoAhead,
) -> Result<Put> {
    let pending = mirror
        .pending
        .as_deref()
        .filter(|_| mirror.writing)
        .and_then(|json| serde_json::from_str::<Value>(json).ok());
    let held = remote.held(&mirror.ids, pending.as_ref()).await?;
    // What a write cut short left is the app's own.
    let unchanged = mirror.writing || held.kept == mirror.kept;
    if !unchanged && !go.replace && !(held.ids.is_empty() && wanted.items.is_empty()) {
        return Ok(Put::Changed);
    }
    let alongside = mirror.alongside || go.alongside;
    // Until the user says otherwise, the app's step aside for the user's own
    // filters that file mail away.
    let asking = held.theirs_file_away && !alongside && !wanted.items.is_empty();
    let none = Wanted::default();
    let wanted = if asking { &none } else { wanted };
    let done = !mirror.writing
        && held.kept == mirror.kept
        && wanted.digest == mirror.wanted
        && alongside == mirror.alongside
        && !held.misordered;
    if !done {
        write(ctx, account_id, remote, mirror, &held, wanted, alongside).await?;
    }
    Ok(if asking { Put::Alongside } else { Put::Runs })
}

/// Puts `wanted` on `remote` in place of `held`, the app's there, keeping
/// the filters that were there before the app wanted them.
async fn write(
    ctx: &SyncCtx,
    account_id: i64,
    remote: &mut impl Remote,
    mirror: &Mirror,
    held: &Held,
    wanted: &Wanted,
    alongside: bool,
) -> Result<()> {
    let mut written = Mirror {
        allowed: true,
        alongside,
        refused: false,
        writing: true,
        ids: held.ids.clone(),
        pending: None,
        ..mirror.clone()
    };
    save_mirror(ctx, account_id, &written).await?;
    for id in &held.ids {
        if !mirror.shared.contains(id) {
            remote.remove(id).await?;
        }
    }
    written.ids.clear();
    written.shared.clear();
    for (index, item) in wanted.items.iter().enumerate() {
        // Should the answer get lost, the next write knows what this made.
        written.pending = Some(canonical(item).to_string());
        save_mirror(ctx, account_id, &written).await?;
        let (id, made) = remote.add(item, index).await?;
        if !written.ids.contains(&id) {
            if !made {
                written.shared.push(id.clone());
            }
            written.ids.push(id);
        }
        written.pending = None;
        save_mirror(ctx, account_id, &written).await?;
    }
    let held = remote.held(&written.ids, None).await?;
    let shared = written
        .shared
        .into_iter()
        .filter(|id| held.ids.contains(id))
        .collect();
    save_mirror(
        ctx,
        account_id,
        &Mirror {
            allowed: true,
            alongside,
            refused: false,
            wanted: wanted.digest.clone(),
            kept: held.kept,
            ids: held.ids,
            shared,
            writing: false,
            pending: None,
        },
    )
    .await
}

/// Where the rules run while the app may not change the account's mail
/// settings. Gmail or Microsoft would run some of them once the user lets
/// it, or let the app remove what it put there before.
fn needs_allow(account_id: i64, mirror: &Mirror, wanted: Wanted) -> ServerRules {
    let none = wanted.items.is_empty() && mirror.made().next().is_none();
    ServerRules {
        account_id,
        state: if none {
            ServerRulesState::Runs
        } else {
            ServerRulesState::Allow
        },
        on_server: Vec::new(),
        here: if none { wanted.here } else { Vec::new() },
        checked_at: now_ms(),
    }
}

/// Puts `wanted` on `remote`, as [`put`] does, and gives where the rules run.
/// No `remote` when the app may not change the account's mail settings.
async fn put_wanted(
    ctx: &SyncCtx,
    account_id: i64,
    remote: Option<&mut impl Remote>,
    mirror: &Mirror,
    wanted: Wanted,
    go: GoAhead,
) -> Result<ServerRules> {
    let Some(remote) = remote else {
        return Ok(needs_allow(account_id, mirror, wanted));
    };
    let put = match put(ctx, account_id, remote, mirror, &wanted, go).await {
        Ok(put) => put,
        // The permission is gone, or the sign-in: allowing it again signs in
        // again too.
        Err(CoreError::NeedsReauth | CoreError::Auth(_)) => {
            return Ok(needs_allow(account_id, mirror, wanted));
        }
        Err(error) => return Err(error),
    };
    let (state, runs) = match put {
        Put::Runs => (ServerRulesState::Runs, true),
        Put::Changed => (ServerRulesState::Changed, false),
        Put::Alongside => (ServerRulesState::Alongside, false),
    };
    Ok(ServerRules {
        account_id,
        state,
        on_server: if runs { wanted.on_server } else { Vec::new() },
        here: if runs { wanted.here } else { Vec::new() },
        checked_at: now_ms(),
    })
}

/// The failure a provider refusing the app, right after the user allowed
/// it, leaves until the user tries again.
const REFUSED: &str = "The server didn't let Flectar Mail change this account's rules";

/// Puts account `config`'s rules on its Gmail or Microsoft server, as far as
/// it runs them as the app does, and keeps where they run.
async fn put_remote(
    ctx: &SyncCtx,
    config: &AccountConfig,
    backend: Backend,
    answer: Option<&ServerRulesAnswer>,
) -> Result<ServerRules> {
    let account_id = config.id;
    let go = GoAhead {
        replace: answer == Some(&ServerRulesAnswer::ReplaceOthers),
        alongside: answer == Some(&ServerRulesAnswer::RunAlongside),
    };
    let mirror = ctx
        .db
        .read(move |conn| repo::server_rules::mirror(conn, account_id))
        .await?;
    let checked = if mirror.refused {
        // Asking again would only loop through the same refusal.
        ServerRules {
            account_id,
            state: ServerRulesState::Failed(REFUSED.into()),
            on_server: Vec::new(),
            here: Vec::new(),
            checked_at: now_ms(),
        }
    } else {
        match backend {
            Backend::Gmail => {
                let wanted = ctx
                    .db
                    .read(move |conn| gmail::wanted(conn, account_id))
                    .await?;
                let mut filters = if mirror.allowed {
                    Some(gmail::Filters::new(crate::sync::gmail::Filters::new(
                        ctx.clone(),
                        config.clone(),
                    )?))
                } else {
                    None
                };
                put_wanted(ctx, account_id, filters.as_mut(), &mirror, wanted, go).await?
            }
            Backend::Outlook => {
                let rules = ctx
                    .db
                    .read(move |conn| outlook::resolve(conn, account_id))
                    .await?;
                let graph = if mirror.allowed {
                    match outlook::Graph::connect(ctx, account_id).await {
                        Ok(graph) => Some(graph),
                        Err(CoreError::NeedsReauth | CoreError::Auth(_)) => None,
                        Err(error) => return Err(error),
                    }
                } else {
                    None
                };
                outlook::mirror(ctx, account_id, &rules, graph, &mirror, go).await?
            }
            Backend::Sieve => unreachable!("Sieve servers keep a script"),
        }
    };
    store(ctx, &checked, None).await?;
    Ok(checked)
}

/// Keeps whether the provider refused the app right after the user allowed
/// it, and whether the app may change account `account_id`'s settings.
async fn set_refused(ctx: &SyncCtx, account_id: i64, refused: bool, allowed: bool) -> Result<()> {
    ctx.db
        .write(move |conn| {
            let mirror = repo::server_rules::mirror(conn, account_id)?;
            repo::server_rules::set_mirror(
                conn,
                account_id,
                &Mirror {
                    allowed,
                    refused,
                    ..mirror
                },
            )
        })
        .await
}

impl Core {
    /// Lets the app change account `account_id`'s mail settings for its
    /// rules, which Google or Microsoft asks the user in the browser
    /// `open_url` opens, then puts the rules on its server and gives where
    /// they run.
    pub async fn allow_rules_on_server(
        &self,
        account_id: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Option<ServerRules>> {
        let (account, config) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::accounts::get(conn, account_id)?,
                    repo::accounts::get_config(conn, account_id)?,
                ))
            })
            .await?;
        let (Some(account), Some(config)) = (account, config) else {
            return Err(CoreError::NotFound("account".into()));
        };
        match backend(&config) {
            Some(Backend::Gmail) => self.grant_gmail_settings(&account, open_url).await?,
            Some(Backend::Outlook) => {
                self.graph_token_with_consents(
                    account_id,
                    &crate::oauth::providers::MS_RULES_SCOPES,
                    open_url,
                )
                .await?;
            }
            _ => {
                return Err(CoreError::Other(
                    "This account's server doesn't ask before it runs rules".into(),
                ));
            }
        }
        set_refused(&self.sync_ctx(), account_id, false, true).await?;
        let ctx = self.sync_ctx();
        let checked = mirror_now(&ctx, &config, None).await?;
        // Refused right after the user allowed it, the provider won't take
        // rules from the app. Asking again would loop, so the rules stay
        // here until the user tries again.
        if let Some(checked) = &checked
            && checked.state == ServerRulesState::Allow
        {
            set_refused(&ctx, account_id, true, true).await?;
            let failed = ServerRulesState::Failed(REFUSED.into());
            store_state(&ctx, account_id, failed.clone()).await?;
            return Ok(Some(ServerRules {
                state: failed,
                on_server: Vec::new(),
                here: Vec::new(),
                ..checked.clone()
            }));
        }
        Ok(checked)
    }

    /// Where each account's rules run, as last checked. Accounts never
    /// checked, and those whose servers the app can't put rules on, aren't
    /// there: their rules run in the app.
    pub async fn server_rules(&self) -> Result<Vec<ServerRules>> {
        self.db.read(|conn| repo::server_rules::all(conn)).await
    }

    /// Puts account `account_id`'s rules on its server now, with the user's
    /// `answer` to what the last try asked, if any, and gives where they
    /// run. None when its server can't run rules.
    pub async fn put_rules_on_server(
        &self,
        account_id: i64,
        answer: Option<ServerRulesAnswer>,
    ) -> Result<Option<ServerRules>> {
        self.credentials.ask_again();
        let config = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        let ctx = self.sync_ctx();
        // Trying again tries what a provider refused, too.
        if matches!(backend(&config), Some(Backend::Gmail | Backend::Outlook)) {
            let allowed = ctx
                .db
                .read(move |conn| repo::server_rules::allowed(conn, account_id))
                .await?;
            set_refused(&ctx, account_id, false, allowed).await?;
        }
        mirror_now(&ctx, &config, answer.as_ref()).await
    }

    /// Tells the servers of the accounts whose rules changed, `account_id`'s
    /// or, for None, every account's, shortly, once for a run of changes.
    pub(crate) fn rules_changed(&self, account_id: Option<i64>) {
        let ctx = self.sync_ctx();
        crate::tasks::spawn(async move {
            let configs = match ctx.db.read(|conn| repo::accounts::list_configs(conn)).await {
                Ok(configs) => configs,
                Err(error) => {
                    tracing::warn!(%error, "rules on the server: accounts unreadable");
                    return;
                }
            };
            let unavailable = ctx
                .db
                .read(|conn| repo::server_rules::all(conn))
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|checked| checked.state == ServerRulesState::Unavailable)
                .map(|checked| checked.account_id)
                .collect::<HashSet<_>>();
            for config in configs {
                // A server without Sieve is asked again by the daily check.
                if account_id.is_some_and(|id| id != config.id)
                    || backend(&config).is_none()
                    || unavailable.contains(&config.id)
                {
                    continue;
                }
                if !PENDING
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(config.id)
                {
                    continue;
                }
                let ctx = ctx.clone();
                crate::tasks::spawn(async move {
                    tokio::time::sleep(SETTLE).await;
                    PENDING
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&config.id);
                    if let Err(error) = mirror_now(&ctx, &config, None).await {
                        tracing::warn!(account_id = config.id, %error, "rules on the server failed");
                    }
                });
            }
        });
    }
}

#[cfg(test)]
#[path = "server_rules_tests.rs"]
mod tests;
