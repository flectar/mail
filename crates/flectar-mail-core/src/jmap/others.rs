//! What others share with the user of a JMAP account: their accounts in the
//! account's session (RFC 8620 section 1.6.2), who owns each (RFC 9670), and
//! what it holds for the user. Their calendars (see [`super::calendars`])
//! and address books (see [`super::contacts`]) sync beside the account's
//! own, but for those of anyone whose mailbox or account is on this device,
//! which brings them itself.

use super::client::{self, Answer, CORE_CAPABILITY, ConnectedClient};
use super::methods::{failure, list, page_size, reason, took};
use crate::caldav::discovery::belongs_to;
use crate::db::Db;
use crate::db::repo;
use crate::error::Result;
use crate::models::{AccountConfig, ShareOwner, clean_account_name};
use jmap_client::core::session::Capabilities;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

/// The capabilities of JMAP Sharing (RFC 9670 section 1.5): who the
/// server's users and groups are, and which of them owns an account.
const PRINCIPALS: &str = "urn:ietf:params:jmap:principals";
const OWNER: &str = "urn:ietf:params:jmap:principals:owner";

/// How long what others share stays as the server last told it.
pub(super) const OTHERS_REFRESH: Duration = Duration::from_secs(6 * 60 * 60);
/// How soon a server is asked again when it couldn't say all of it.
pub(super) const OTHERS_RETRY: Duration = Duration::from_secs(5 * 60);

/// What people share with each other one by one, such as calendars.
pub(super) struct Shares {
    /// The capability of the accounts that hold it.
    pub capability: &'static str,
    /// The method that lists it, and the one that changes it.
    pub get: &'static str,
    pub set: &'static str,
    /// Whether whoever shares it goes by any address the server has of them,
    /// where it sends no invitations for them.
    pub any_address: bool,
}

/// Someone who shares something with the user, by the account that holds it
/// on the user's server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sharer {
    pub remote_account_id: String,
    pub owner: ShareOwner,
}

/// What the session `c` calls the account `account` on its server, if
/// anything.
pub(super) fn session_name(c: &ConnectedClient, account: &str) -> Option<String> {
    let session = c.client.session();
    let name = session.account(account)?.name();
    Some(name.to_owned()).filter(|name| !name.is_empty())
}

/// What a session says of whoever owns an account in it.
pub(super) struct SessionOwner {
    /// What it calls the account (RFC 8620 section 2).
    name: Option<String>,
    /// The address their calendars schedule for.
    pub address: Option<String>,
    /// Their principal: the account that holds it, and its id there.
    pub principal: Option<(String, String)>,
}

impl SessionOwner {
    pub fn of(c: &ConnectedClient, account: &str) -> Self {
        let session = c.client.session();
        let account = session.account(account);
        let capability = |name: &str| match account.and_then(|account| account.capability(name)) {
            Some(Capabilities::Other(capability)) => capability.clone(),
            _ => Value::Null,
        };
        let owner = capability(OWNER);
        let text = |key: &str| owner[key].as_str().map(str::to_owned);
        Self {
            name: account.and_then(|account| clean_account_name(account.name())),
            address: calendar_address(&capability(PRINCIPALS)),
            principal: text("accountIdForPrincipal").zip(text("principalId")),
        }
    }

    /// The owner by the name people know them by: that of their `principal`,
    /// when the server has one, else what the session calls the account,
    /// whose id is `account`. Their address is the one that the server
    /// schedules for (see [`super::calendars::scheduling`]), or with
    /// `any_address`, else their principal's.
    fn named(self, principal: Option<&Value>, account: &str, any_address: bool) -> ShareOwner {
        let text = |key: &str| {
            principal
                .and_then(|principal| principal[key].as_str())
                .and_then(clean_account_name)
        };
        let address = self
            .address
            .or_else(|| calendar_address(&principal?["capabilities"]));
        // Stalwart has the address as a principal's name, and the name as
        // its description.
        let name = text("name")
            .filter(|name| crate::normalize_account_email(name).is_none())
            .or_else(|| text("description"))
            .or(self.name)
            .or_else(|| address.clone())
            .or_else(|| text("email"))
            .unwrap_or_else(|| account.to_owned());
        let address = address.or_else(|| {
            let email = principal.filter(|_| any_address)?["email"].as_str()?;
            crate::normalize_account_email(email)
        });
        ShareOwner { name, address }
    }
}

/// The address a principal's calendars schedule for, by its `capabilities`
/// (draft-ietf-jmap-calendars section 2.1).
pub(super) fn calendar_address(capabilities: &Value) -> Option<String> {
    capabilities[super::calendars::CAPABILITY]["calendarAddress"]
        .as_str()
        .and_then(email_of)
}

/// Reads the principals `wanted`, each by the account that holds it and its
/// id there (RFC 9670 section 2.1). One the server doesn't find is left out.
/// It is asked for all that it has of them, as Cyrus refuses to be asked for
/// `capabilities`, which it doesn't know.
pub(super) async fn principals(
    c: &ConnectedClient,
    wanted: Vec<(String, String)>,
) -> Result<HashMap<(String, String), Value>> {
    const GET: &str = "Principal/get";
    // A server without calendars refuses a request that names them.
    let mut using = vec![CORE_CAPABILITY, PRINCIPALS];
    if c.client
        .session()
        .has_capability(super::calendars::CAPABILITY)
    {
        using.push(super::calendars::CAPABILITY);
    }
    let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (account, id) in wanted {
        ids.entry(account).or_default().push(id);
    }
    let gets: Vec<(&String, Value)> = ids
        .iter()
        .flat_map(|(account, ids)| {
            ids.chunks(page_size(c))
                .map(move |ids| (account, json!({"accountId": account, "ids": ids})))
        })
        .collect();
    let mut found = HashMap::new();
    for gets in gets.chunks(c.calls_per_request()) {
        let calls = gets.iter().map(|(_, get)| (GET, get.clone())).collect();
        let answers = c.calls(&using, calls).await.map_err(client::map_error)?;
        for ((account, _), answer) in gets.iter().zip(answers) {
            for principal in answered(GET, answer)? {
                if let Some(id) = principal["id"].as_str().map(str::to_owned) {
                    found.insert(((*account).clone(), id), principal);
                }
            }
        }
    }
    Ok(found)
}

/// The objects a /get of `method` answered with, none from a server that
/// doesn't know the method, or has none of them for the user.
pub(super) fn answered(method: &str, answer: Answer) -> Result<Vec<Value>> {
    match answer {
        Answer::Done(response) => Ok(list(response)),
        answer if answer.settles() => Ok(Vec::new()),
        answer => Err(failure(method, answer)),
    }
}

/// The email address of a mailto: URI, lowercase.
pub(super) fn email_of(uri: &str) -> Option<String> {
    let uri = uri.trim();
    uri.get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        .map(|_| uri[7..].trim().to_ascii_lowercase())
        .filter(|address| !address.is_empty())
}

/// The accounts in the session `c` whose owners have theirs on this device
/// another way: those of `accounts`, and those of whoever signs in to one of
/// `servers`, the CalDAV or CardDAV servers here, each by its address and
/// the name it is signed in to with.
pub(super) fn present_in(
    c: &ConnectedClient,
    accounts: &HashSet<String>,
    servers: &[(String, String)],
) -> HashSet<String> {
    let signed_in = |account: &str| {
        let address = SessionOwner::of(c, account).address;
        let names: Vec<String> = session_name(c, account)
            .into_iter()
            .chain(address)
            .collect();
        servers
            .iter()
            .any(|(url, user)| signs_in_as(url, user, &c.base_url, &names))
    };
    c.client
        .session()
        .accounts()
        .filter(|account| accounts.contains(*account) || signed_in(account))
        .cloned()
        .collect()
}

/// The shared mailboxes that open here with the account's sign-in, by their
/// accounts on the server. They bring what those hold themselves.
pub(super) async fn opened_mailboxes(db: &Db, account_id: i64) -> Result<HashMap<String, i64>> {
    db.read(move |conn| {
        let Some(config) = repo::accounts::get_config(conn, account_id)? else {
            return Ok(HashMap::new());
        };
        Ok(repo::accounts::shared_mailboxes_of(conn, &config)?
            .into_iter()
            .filter_map(|mailbox| Some((mailbox.jmap_account_id?, mailbox.id)))
            .collect())
    })
    .await
}

/// The account whose sign-in opens the shared mailbox `account_id`.
pub(super) async fn opener(db: &Db, account_id: i64) -> Result<Option<i64>> {
    db.read(move |conn| {
        let Some(config) = repo::accounts::get_config(conn, account_id)? else {
            return Ok(None);
        };
        Ok(repo::accounts::sign_in_owner(conn, &config)?.map(|opener| opener.id))
    })
    .await
}

/// What the accounts that others share with a user said of their calendars,
/// or whatever they were asked for.
pub(super) struct ListedByOthers {
    /// Those of each account that has some the user may see.
    pub shared: Vec<(String, Vec<Value>)>,
    /// The accounts that couldn't say.
    pub silent: HashSet<String>,
}

/// Lists what others share with the user of the session `c`, with its
/// `properties`, all when null, but for that in the accounts `left_out`. The
/// session doesn't tell who has some: Stalwart's lists calendars for whoever
/// shares anything.
pub(super) async fn listed_by_others(
    c: &ConnectedClient,
    shares: &Shares,
    left_out: &HashSet<String>,
    properties: Value,
) -> ListedByOthers {
    let own = c.account_for(shares.capability);
    let mut accounts: Vec<String> = {
        let session = c.client.session();
        session
            .accounts()
            .filter(|id| Some(*id) != own.as_ref() && !left_out.contains(*id))
            .filter(|id| {
                session.account(id).is_some_and(|account| {
                    !account.is_personal() && account.capability(shares.capability).is_some()
                })
            })
            .cloned()
            .collect()
    };
    accounts.sort_unstable();
    let get = json!({"ids": null, "properties": properties});
    let answers = c
        .call_each(
            &[CORE_CAPABILITY, shares.capability],
            &accounts,
            shares.get,
            get,
        )
        .await;
    let mut listed = ListedByOthers {
        shared: Vec::new(),
        silent: HashSet::new(),
    };
    for (account, answer) in accounts.into_iter().zip(answers) {
        match answer {
            Some(Answer::Done(response)) => {
                let objects = list(response);
                if !objects.is_empty() {
                    listed.shared.push((account, objects));
                }
            }
            Some(answer) if answer.settles() => {}
            _ => {
                listed.silent.insert(account);
            }
        }
    }
    listed
}

/// Whether the user subscribed to a calendar or an address book. Servers
/// without subscriptions show every one.
pub(crate) fn subscribed(shared: &Value) -> bool {
    shared["isSubscribed"].as_bool() != Some(false)
}

/// Subscribes the user to the `ids` in someone else's `account`. Those the
/// server took, none when it couldn't answer.
pub(super) async fn subscribe(
    c: &ConnectedClient,
    shares: &Shares,
    account: &str,
    ids: &[&str],
) -> Option<HashSet<String>> {
    let mut taken = HashSet::new();
    if ids.is_empty() {
        return Some(taken);
    }
    let method = shares.set;
    let update: Map<String, Value> = ids
        .iter()
        .map(|id| ((*id).to_owned(), json!({"isSubscribed": true})))
        .collect();
    let set = json!({"accountId": account, "update": update});
    let using = [CORE_CAPABILITY, shares.capability];
    let answer = match c.calls(&using, vec![(method, set)]).await {
        Ok(mut answers) => answers.remove(0),
        Err(error) => {
            tracing::warn!(%error, method, "JMAP: what others share couldn't be turned on");
            return None;
        }
    };
    match answer {
        Answer::Done(response) => {
            for id in ids {
                if took(&response, "updated", id) {
                    taken.insert((*id).to_owned());
                } else {
                    let reason = reason(&response["notUpdated"][*id]);
                    tracing::warn!(%reason, method, "JMAP: one that someone shares stays off");
                }
            }
            Some(taken)
        }
        answer => {
            let settled = answer.settles();
            let error = failure(method, answer);
            tracing::warn!(%error, "JMAP: what others share couldn't be turned on");
            settled.then_some(taken)
        }
    }
}

/// Who owns each of `accounts`, which others share with the user of the
/// session `c`, and whether the server could say. When it couldn't, they
/// go by the names in `known`, or by what the session calls their accounts.
pub(super) async fn sharers(
    c: &ConnectedClient,
    shares: &Shares,
    accounts: Vec<String>,
    known: &[Sharer],
) -> (Vec<Sharer>, bool) {
    let owners: Vec<(String, SessionOwner)> = accounts
        .into_iter()
        .map(|account| {
            let owner = SessionOwner::of(c, &account);
            (account, owner)
        })
        .collect();
    let named = owners
        .iter()
        .filter_map(|(_, owner)| owner.principal.clone())
        .collect();
    let (principals, said) = match principals(c, named).await {
        Ok(principals) => (principals, true),
        Err(error) => {
            tracing::warn!(%error, "JMAP: who shares something couldn't be read");
            (HashMap::new(), false)
        }
    };
    let sharers = owners
        .into_iter()
        .map(|(account, owner)| {
            let before = known
                .iter()
                .find(|theirs| !said && theirs.remote_account_id == account);
            before.cloned().unwrap_or_else(|| {
                let principal = owner.principal.as_ref().and_then(|id| principals.get(id));
                Sharer {
                    owner: owner.named(principal, &account, shares.any_address),
                    remote_account_id: account,
                }
            })
        })
        .collect();
    (sharers, said)
}

/// Each of `chosen` with the one of `listed` that has its name, each name
/// being one on both sides. What a switch from a CalDAV or CardDAV server
/// left is told so from what the JMAP server lists.
pub(crate) fn by_name<'a, A, B>(
    chosen: &'a [A],
    listed: &'a [B],
    chosen_name: impl Fn(&A) -> &str,
    listed_name: impl Fn(&B) -> Option<&str>,
) -> Vec<(&'a A, &'a B)> {
    let same = |a: &A, name: &str| chosen_name(a) == name;
    chosen
        .iter()
        .filter(|one| chosen.iter().filter(|o| same(o, chosen_name(one))).count() == 1)
        .filter_map(|one| {
            let mut named = listed
                .iter()
                .filter(|listed| listed_name(listed).map(str::trim) == Some(chosen_name(one)));
            let found = named.next()?;
            named.next().is_none().then_some((one, found))
        })
        .collect()
}

/// Whether the CalDAV or CardDAV server at `url`, signed in to as
/// `username`, is on the site of the JMAP server at `base_url` and has what
/// is there for the user of one of these `logins`.
pub(super) fn signs_in_as(url: &str, username: &str, base_url: &str, logins: &[String]) -> bool {
    let user = username.trim();
    same_site(url, base_url) && logins.iter().any(|login| login.eq_ignore_ascii_case(user))
}

/// A shared mailbox, to find its calendars and address books on the CalDAV
/// and CardDAV servers of the account that opens it: servers list those
/// shared with a user among the user's own.
#[derive(Debug, Clone)]
pub(super) struct Opened {
    /// The account that opens it.
    pub by: i64,
    /// What its JMAP server calls it, and its address.
    pub names: Vec<String>,
}

impl Opened {
    /// How the account of `config`, which its server calls `name`, opens, if
    /// it is a shared mailbox.
    pub fn of(
        conn: &Connection,
        config: &AccountConfig,
        name: Option<String>,
    ) -> Result<Option<Self>> {
        let opener = repo::accounts::sign_in_owner(conn, config)?;
        Ok(opener.map(|opener| Self {
            by: opener.id,
            names: name.into_iter().chain([config.email.clone()]).collect(),
        }))
    }

    /// Whether the calendar or address book at `url` is the mailbox's.
    pub fn has(&self, url: &str) -> bool {
        belongs_to(url, &self.names)
    }
}

/// Whether two servers' addresses are on one site (see
/// [`crate::link_safety::same_site`]).
pub(crate) fn same_site(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    a.host()
        .zip(b.host())
        .is_some_and(|(a, b)| crate::link_safety::same_site(&a, &b))
}
