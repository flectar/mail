//! Calendars of JMAP accounts (draft-ietf-jmap-calendars). Their events are
//! kept as iCalendar through the JSCalendar conversion (see
//! [`crate::jscalendar`]), so the calendar layer shows them as it shows the
//! events of CalDAV calendars. The account's server is a calendar
//! connection of its own (see [`repo::jmap_calendars`]): the account's mail
//! worker keeps it as the server's session says, and the account's calendar
//! task syncs it. A sync reads the calendars and their events, then uploads
//! the changes made on this device as what they change of the server's
//! events (see [`crate::jscalendar::changes`]), and reads back what the
//! server made of them. A shared mailbox has the calendars of its own
//! account on the server, a team's or another person's. Those of others
//! whose mailboxes aren't open here sync beside the user's own (see
//! [`offer_others`]).

use super::client::{self, Answer, CORE_CAPABILITY, ConnectedClient};
use super::methods::{
    self, Changes, Kind, PAGE, Page, SetAnswer, done, failure, gets_of_changes, list, objects,
    read_changes, set_answer, set_limits, state_after, strings, text, took,
};
use crate::caldav::discovery::{Scheduling, belongs_to};
use crate::caldav::gone_dates::{self, DeletedSeries};
use crate::caldav::push::{build_put_body, keep_conflict_copy, push_failure};
use crate::caldav::route::PendingPush;
use crate::caldav::sync::Synced;
use crate::caldav::task::{QueuedAcknowledgement, QueuedAnswer, QueuedOccurrence};
use crate::calendar::edit::occurrence_stands;
use crate::calendar_mail::{Cancelled, OwedMail};
use crate::db::Db;
use crate::db::repo::{
    self,
    calendar::SyncRow,
    jmap_calendars::{
        CalendarsPut, Carried, JmapConnection, Offered, Removed, RowEvents, Settled, Sharer,
        StoredEvent,
    },
};
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::jscalendar::alerts;
use crate::jscalendar::changes::{self, Edit};
use crate::models::{
    AccountConfig, CalendarChange, CalendarConnectionKind, CalendarOwner, JmapCalendars,
    SharedCalendars, clean_account_name, now_ms,
};
use crate::sync::engine::SyncCtx;
use jmap_client::core::session::Capabilities;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

pub(crate) const CAPABILITY: &str = "urn:ietf:params:jmap:calendars";
const USING: [&str; 2] = [CORE_CAPABILITY, CAPABILITY];
const MAX_LISTING_RESTARTS: usize = 3;
const MAX_CHANGE_PAGES: usize = 10_000;
/// How many times a sync uploads its changes when the server's events
/// changed since they synced.
const MAX_UPLOADS: usize = 3;
const CALENDAR_SET: &str = "Calendar/set";
const QUERY: &str = "CalendarEvent/query";
const SET: &str = "CalendarEvent/set";

const CALENDARS: Kind = Kind {
    changes: "Calendar/changes",
    get: "Calendar/get",
    properties: Some(&[
        "id",
        "name",
        "description",
        "color",
        "sortOrder",
        "isSubscribed",
        "isVisible",
        "isDefault",
        "defaultAlertsWithTime",
        "defaultAlertsWithoutTime",
        "timeZone",
        "myRights",
    ]),
};

const EVENTS: Kind = Kind {
    changes: "CalendarEvent/changes",
    get: "CalendarEvent/get",
    properties: None,
};

/// The members of a CalendarEvent that JMAP adds to the JSCalendar Event
/// it is (draft section 5), and those Cyrus adds, which have no place in
/// the event's iCalendar.
const JMAP_MEMBERS: [&str; 11] = [
    "id",
    "baseEventId",
    "calendarIds",
    "isDraft",
    "isOrigin",
    "useDefaultAlerts",
    "utcStart",
    "utcEnd",
    "x-href",
    "blobId",
    "debugBlobId",
];

/// The session account that holds the calendars of the user, or of the
/// shared mailbox the connection is for, when the server offers them.
pub(crate) fn remote_account(connected: &ConnectedClient) -> Option<String> {
    connected.account_for(CAPABILITY)
}

/// An account on the server whose calendars sync here, in a session that
/// reaches it.
pub(crate) struct Place<'a> {
    c: &'a ConnectedClient,
    /// Its id on the server.
    remote: String,
    /// Whether it is someone else's, who shares it with the user.
    shared: bool,
    /// Whether this app can tell a meeting's people by mail of a change made
    /// there, when the server won't. Not in the name of a shared mailbox's
    /// owner where the user can't send from it, nor of someone whose mailbox
    /// isn't open here: a change there that needs telling stays as the server
    /// refused it.
    mails: bool,
}

impl<'a> Place<'a> {
    /// The account whose mail the session `c` is for: the user's own, or a
    /// shared mailbox's.
    pub fn of(c: &'a ConnectedClient) -> Result<Self> {
        Ok(Self {
            c,
            remote: remote_account(c).ok_or_else(not_offered)?,
            shared: c.shared,
            mails: !c.shared || c.supports_submission,
        })
    }

    /// The account `remote` of someone else, who shares calendars with the
    /// user of the session `c`. None when the session doesn't list it with
    /// calendars, as once they stopped.
    pub fn theirs(c: &'a ConnectedClient, remote: &str) -> Option<Self> {
        c.client.session().account(remote)?.capability(CAPABILITY)?;
        Some(Self {
            c,
            remote: remote.to_owned(),
            shared: true,
            mails: false,
        })
    }

    async fn calls(&self, calls: Vec<(&str, Value)>) -> Result<Vec<Answer>> {
        self.c.calls(&USING, calls).await.map_err(client::map_error)
    }

    async fn call(&self, method: &str, arguments: Value) -> Result<Answer> {
        Ok(self.calls(vec![(method, arguments)]).await?.remove(0))
    }
}

/// What the server of a session said of its calendars: the account on it
/// that holds them, or none when it offers no calendars this app reads.
pub(crate) type Offer = Option<String>;

/// Keeps the account's calendar connection as its server says, after a
/// pass of its mail: there while the server offers calendars, unless a
/// CalDAV server on the same site syncs them for the same user, as every
/// event would show twice (see [`caldav_syncs`]). `known` holds what the
/// server said in this session, which is asked once, and again when the
/// server names another, as it does once someone shares their calendars or
/// stops. Mail syncs whatever happens here, and a server that can't say
/// leaves the connection as it was. Calendars that could not sign in try
/// again, as mail just did.
pub(crate) async fn offer(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    known: &mut Option<Offer>,
) {
    if c.session_changed() {
        *known = None;
    }
    let outcome = async {
        let offer = match known.clone() {
            Some(offer) => offer,
            None => {
                let offer = ask(c).await?;
                *known = Some(offer.clone());
                offer
            }
        };
        let name = c.account_name();
        let signs_in = ctx
            .db
            .read(move |conn| {
                let config = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                Ok(SignIn {
                    logins: logins(&config),
                    opened: Opened::of(conn, &config, name)?,
                })
            })
            .await?;
        keep(&ctx.calendar_db, account_id, &c.base_url, offer, signs_in).await
    }
    .await;
    match outcome {
        Ok(Kept::AsWas) => {}
        // Mail just signed in as the calendars do, with the account's
        // password: they try again now rather than at their next poll, so
        // that they stop asking for a sign-in once the password is right.
        Ok(Kept::SignedOut) => ctx.calendars.nudge(Some(account_id)).await,
        Ok(Kept::Changed) => connections_changed(ctx, account_id).await,
        Err(error) => tracing::warn!(account_id, %error, "JMAP calendars could not be offered"),
    }
}

/// Syncs the account's calendars now that its connections changed, and
/// tells of it.
async fn connections_changed(ctx: &SyncCtx, account_id: i64) {
    ctx.calendars.refresh(account_id).await;
    ctx.calendars.nudge(Some(account_id)).await;
    ctx.bus.emit(CoreEvent::CalendarUpdated { account_id });
}

/// What [`keep`] did with the account's calendar connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Nothing, as it was as the server says.
    AsWas,
    /// Nothing, but its last sign-in failed.
    SignedOut,
    /// It changed.
    Changed,
}

/// What the server says of its calendars.
async fn ask(c: &ConnectedClient) -> Result<Offer> {
    let Ok(place) = Place::of(c) else {
        return Ok(None);
    };
    Ok(speaks_jscalendar(&place).await?.then_some(place.remote))
}

/// Whether the server's events are of the JSCalendar this app reads,
/// version 2.0 (draft-ietf-calext-jscalendarbis), which has the `version`
/// member. A server of the earlier drafts, such as Cyrus 3.12, refuses to
/// be asked for it. So does one asked for those of an account that shares
/// its mail with the user and no calendar: Stalwart's Session lists
/// calendars for it all the same.
async fn speaks_jscalendar(place: &Place<'_>) -> Result<bool> {
    let get = json!({"accountId": place.remote, "ids": [], "properties": ["version"]});
    match place.call(EVENTS.get, get).await? {
        Answer::Done(_) => Ok(true),
        Answer::Failed { kind, .. } if kind == "invalidArguments" => Ok(false),
        answer if place.shared && answer.settles() => Ok(false),
        answer => Err(methods::failure(EVENTS.get, answer)),
    }
}

const IDENTITIES: &str = "ParticipantIdentity/get";
/// The capabilities of JMAP Sharing (RFC 9670 section 1.5): who the
/// server's users and groups are, and which of them owns an account.
const PRINCIPALS: &str = "urn:ietf:params:jmap:principals";
const OWNER: &str = "urn:ietf:params:jmap:principals:owner";

/// How the server schedules in the account, as a CalDAV server tells it (see
/// [`crate::caldav::discovery::Scheduling`]): for the addresses of the
/// user's participant identities in it (draft section 3), and in a shared
/// account, for whoever owns it (see [`owner_address`]). The mailto: ones,
/// as this app's events name people by email. It sends the scheduling
/// messages of a change it is asked to (section 5.9.2), which it can only do
/// for those. A server that names none schedules for no one.
pub(crate) async fn scheduling(place: &Place<'_>) -> Result<Scheduling> {
    let addresses: Vec<String> = if place.shared {
        owner_address(place).await?.into_iter().collect()
    } else {
        let (method, get) = identities_call(&place.remote);
        return scheduling_of(place.call(method, get).await?);
    };
    Ok(scheduling_for(addresses))
}

/// The call that asks for the user's participant identities in the account
/// `remote`.
fn identities_call(remote: &str) -> (&'static str, Value) {
    let get = json!({"accountId": remote, "ids": null, "properties": ["calendarAddress"]});
    (IDENTITIES, get)
}

/// How the server schedules for the user, by its `answer` to
/// [`identities_call`].
fn scheduling_of(answer: Answer) -> Result<Scheduling> {
    let addresses = answered(IDENTITIES, answer)?
        .iter()
        .filter_map(|identity| identity["calendarAddress"].as_str())
        .filter_map(email_of)
        .collect();
    Ok(scheduling_for(addresses))
}

/// Scheduling for `addresses`, or for no one without any.
fn scheduling_for(mut addresses: Vec<String>) -> Scheduling {
    addresses.sort();
    addresses.dedup();
    Scheduling {
        auto_schedule: !addresses.is_empty(),
        addresses,
    }
}

/// The address of whoever owns the account of `place`, which is shared with
/// the user: they organize the meetings of its calendars, whoever makes one,
/// and hear by it of other people's (draft section 2.1). It is asked of their
/// principal, which the account names (RFC 9670 section 1.5.2), as the
/// participant identities in the account may be the user's own. Cyrus has
/// the address in the Session, and finds no principal by the name it gives.
async fn owner_address(place: &Place<'_>) -> Result<Option<String>> {
    let owner = SessionOwner::of(place.c, &place.remote);
    if owner.address.is_some() {
        return Ok(owner.address);
    }
    let Some(principal) = owner.principal else {
        return Ok(None);
    };
    let principals = principals(place.c, vec![principal.clone()]).await?;
    Ok(principals
        .get(&principal)
        .and_then(|principal| calendar_address(&principal["capabilities"])))
}

/// What the session `c` calls the account `account` on its server.
fn session_name(c: &ConnectedClient, account: &str) -> Option<String> {
    let session = c.client.session();
    let account = session.account(account)?;
    Some(account.name().to_owned())
}

/// What a session says of whoever owns an account in it.
struct SessionOwner {
    /// What it calls the account (RFC 8620 section 2).
    name: Option<String>,
    /// The address their calendars schedule for.
    address: Option<String>,
    /// Their principal: the account that holds it, and its id there.
    principal: Option<(String, String)>,
}

impl SessionOwner {
    fn of(c: &ConnectedClient, account: &str) -> Self {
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
    /// schedules for (see [`scheduling`]).
    fn named(self, principal: Option<&Value>, account: &str) -> CalendarOwner {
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
        CalendarOwner { name, address }
    }
}

/// The address a principal's calendars schedule for, by its `capabilities`
/// (draft section 2.1).
fn calendar_address(capabilities: &Value) -> Option<String> {
    capabilities[CAPABILITY]["calendarAddress"]
        .as_str()
        .and_then(email_of)
}

/// Reads the principals `wanted`, each by the account that holds it and its
/// id there (RFC 9670 section 2.1). One the server doesn't find is left out.
/// It is asked for all that it has of them, as Cyrus refuses to be asked for
/// `capabilities`, which it doesn't know.
async fn principals(
    c: &ConnectedClient,
    wanted: Vec<(String, String)>,
) -> Result<HashMap<(String, String), Value>> {
    const GET: &str = "Principal/get";
    let mut ids: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (account, id) in wanted {
        ids.entry(account).or_default().push(id);
    }
    let gets: Vec<(&String, Value)> = ids
        .iter()
        .flat_map(|(account, ids)| {
            ids.chunks(methods::page_size(c))
                .map(move |ids| (account, json!({"accountId": account, "ids": ids})))
        })
        .collect();
    let mut found = HashMap::new();
    for gets in gets.chunks(c.calls_per_request()) {
        let calls = gets.iter().map(|(_, get)| (GET, get.clone())).collect();
        let answers = c
            .calls(&[CORE_CAPABILITY, PRINCIPALS, CAPABILITY], calls)
            .await
            .map_err(client::map_error)?;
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
fn answered(method: &str, answer: Answer) -> Result<Vec<Value>> {
    match answer {
        Answer::Done(response) => Ok(list(response)),
        answer if answer.settles() => Ok(Vec::new()),
        answer => Err(failure(method, answer)),
    }
}

/// The email address of a mailto: URI, lowercase.
fn email_of(uri: &str) -> Option<String> {
    let uri = uri.trim();
    uri.get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        .map(|_| uri[7..].trim().to_ascii_lowercase())
        .filter(|address| !address.is_empty())
}

/// Who signs in to an account's JMAP server, to find the CalDAV servers that
/// sync the same calendars (see [`caldav_syncs`]).
#[derive(Debug, Clone)]
struct SignIn {
    /// The names the account signs in with (see [`logins`]).
    logins: Vec<String>,
    /// For a shared mailbox, how the account that opens it has it.
    opened: Option<Opened>,
}

/// Keeps the account's calendar connection as `offer` says, for the
/// account that `signs_in` so.
async fn keep(
    db: &Db,
    account_id: i64,
    base_url: &str,
    offer: Offer,
    signs_in: SignIn,
) -> Result<Kept> {
    let (url, wanted, same) = (base_url.to_owned(), offer.clone(), signs_in.clone());
    if let Some(kept) = db
        .read(move |conn| kept(conn, account_id, &url, wanted.as_deref(), &same))
        .await?
    {
        return Ok(kept);
    }
    let base_url = base_url.to_owned();
    db.write(move |conn| {
        let tx = conn.transaction()?;
        let mut changed = match offer.as_deref() {
            Some(remote) => {
                repo::jmap_calendars::offered_elsewhere(&tx, account_id, &base_url, remote)?;
                match caldav_syncs(&tx, account_id, &base_url, &signs_in)? {
                    Some(caldav) => {
                        let changed =
                            repo::jmap_calendars::stand_by(&tx, account_id, &base_url, remote)?;
                        repo::jmap_calendars::note_gave_way_to(&tx, account_id, caldav)?;
                        changed
                    }
                    None => {
                        repo::jmap_calendars::offer(&tx, account_id, &base_url, remote)?
                            != Offered::Kept
                    }
                }
            }
            None => repo::jmap_calendars::withdraw(&tx, account_id)?,
        };
        // Until now, whom the account's owner shares them with had them
        // beside their own (see [`offer_others`]).
        if let Some(remote) = offer.as_deref() {
            for theirs in repo::jmap_calendars::others_to(&tx, account_id, &base_url, remote)? {
                repo::caldav::remove_connection(&tx, theirs.id)?;
                changed = true;
            }
        }
        tx.commit()?;
        Ok(if changed { Kept::Changed } else { Kept::AsWas })
    })
    .await
}

/// What [`keep`] would do with the account's connection, if it would not
/// change it.
fn kept(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    offer: Option<&str>,
    signs_in: &SignIn,
) -> Result<Option<Kept>> {
    let as_offered = match offer {
        Some(remote) if caldav_syncs(conn, account_id, base_url, signs_in)?.is_some() => {
            repo::jmap_calendars::standing_by(conn, account_id, base_url, remote)?
        }
        Some(remote) => repo::jmap_calendars::offered(conn, account_id, base_url, remote)?,
        None => {
            repo::jmap_calendars::of_account(conn, account_id)?.is_none()
                && repo::jmap_calendars::offer_of(conn, account_id)?.is_none()
        }
    };
    let to_take = match offer {
        Some(remote) => {
            !repo::jmap_calendars::others_to(conn, account_id, base_url, remote)?.is_empty()
        }
        None => false,
    };
    if !as_offered || to_take {
        return Ok(None);
    }
    Ok(Some(
        if repo::jmap_calendars::waits_for_sign_in(conn, account_id)? {
            Kept::SignedOut
        } else {
            Kept::AsWas
        },
    ))
}

/// How long what others share stays as the server last told it.
const OTHERS_REFRESH: Duration = Duration::from_secs(6 * 60 * 60);
/// How soon a server is asked again when it couldn't say all of it.
const OTHERS_RETRY: Duration = Duration::from_secs(5 * 60);

/// When a server was asked for the calendars that others share with an
/// account (see [`offer_others`]), and what that left here.
pub(crate) struct Asked {
    here: Here,
    /// The shared mailboxes open here then (see [`opened_mailboxes`]).
    mailboxes: HashMap<String, i64>,
    /// When to ask again.
    pub(super) again: Instant,
}

/// What this device has that decides which calendars of others sync beside
/// an account's own. What the server says of them is for this, and once it
/// changes, the server is asked again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Here {
    /// The connections to them.
    others: Vec<i64>,
    /// What a switch from CalDAV left of them.
    carried: Vec<Carried>,
    /// Those whose own calendars are here.
    present: Present,
    /// How often the user changed them on this device.
    changed: i64,
}

impl Here {
    /// None while the account's own calendars don't sync from the server at
    /// `base_url`. Others' sync with those, which a CalDAV server may sync
    /// instead: it lists theirs among them.
    fn of(conn: &Connection, account_id: i64, base_url: &str) -> Result<Option<Self>> {
        let own = repo::jmap_calendars::of_account(conn, account_id)?;
        if own.is_none_or(|own| own.base_url != base_url) {
            return Ok(None);
        }
        let others = repo::jmap_calendars::others(conn, account_id)?;
        Ok(Some(Self {
            others: others.iter().map(|theirs| theirs.id).collect(),
            carried: repo::jmap_calendars::others_carried(conn, account_id)?,
            present: Present::of(conn, account_id, base_url)?,
            changed: repo::jmap_calendars::others_changed(conn, account_id)?,
        }))
    }
}

/// Those whose own calendars are on this device. What they share with an
/// account here doesn't come with that a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Present {
    /// The accounts that come with another one here (see
    /// [`repo::jmap_calendars::present`]).
    accounts: HashSet<String>,
    /// The CalDAV servers here, which sync the calendars of whomever they are
    /// signed in to as (see [`syncs_the_same`]).
    over_caldav: Vec<(String, String)>,
}

impl Present {
    fn of(conn: &Connection, account_id: i64, base_url: &str) -> Result<Self> {
        Ok(Self {
            accounts: repo::jmap_calendars::present(conn, account_id, base_url)?,
            over_caldav: repo::caldav::caldav_sign_ins(conn)?,
        })
    }

    /// Their accounts in the session `c`.
    fn accounts_in(&self, c: &ConnectedClient) -> HashSet<String> {
        let kind = CalendarConnectionKind::Generic;
        let over_caldav = |account: &str| {
            let address = SessionOwner::of(c, account).address;
            let names = session_name(c, account).into_iter().chain(address);
            let names: Vec<String> = names.filter(|name| !name.is_empty()).collect();
            self.over_caldav
                .iter()
                .any(|(url, user)| same_calendars(kind, url, user, &[], &c.base_url, &names))
        };
        c.client
            .session()
            .accounts()
            .filter(|account| self.accounts.contains(*account) || over_caldav(account))
            .cloned()
            .collect()
    }
}

/// Keeps a connection beside the account's own for everyone who shares
/// calendars with it that the user subscribed to, after [`offer`] kept its
/// own. Those of anyone whose mailbox or account is here come with that.
/// `asked` holds when the server was asked for them in this session: it is
/// asked again once that changes, as when someone shares a calendar or
/// stops, once what is here does, as when a mailbox opens or closes, and
/// every few hours, as no server tells of a calendar the user subscribed to
/// on another device. The first time after a switch from CalDAV, the user is
/// subscribed to those that showed here (see [`turn_on_again`]).
pub(crate) async fn offer_others(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    asked: &mut Option<Asked>,
) {
    match follow_others(ctx, account_id, c, asked).await {
        Ok(false) => {}
        Ok(true) => connections_changed(ctx, account_id).await,
        Err(error) => {
            tracing::warn!(account_id, %error, "JMAP calendars of others could not be offered");
        }
    }
}

/// Does what [`offer_others`] says. Whether a connection changed.
async fn follow_others(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    asked: &mut Option<Asked>,
) -> Result<bool> {
    // What is shared with the user is in the session of a shared mailbox
    // too, and the account that opens it has it.
    if c.shared {
        return Ok(false);
    }
    let base_url = c.base_url.clone();
    let read = ctx
        .calendar_db
        .read(move |conn| {
            let here = Here::of(conn, account_id, &base_url)?;
            Ok((here, repo::jmap_calendars::others(conn, account_id)?))
        })
        .await?;
    let (Some(here), others) = read else {
        *asked = None;
        return Ok(false);
    };
    let mailboxes = opened_mailboxes(&ctx.db, account_id).await?;
    let fresh = asked.as_ref().is_some_and(|asked| {
        asked.here == here && asked.mailboxes == mailboxes && Instant::now() < asked.again
    });
    if fresh && !c.session_changed() {
        return Ok(false);
    }
    let present = here.present.accounts_in(c);
    let mut left_out = present.clone();
    if !here.carried.is_empty() {
        // A switch from CalDAV left the calendars of those mailboxes too.
        left_out.retain(|account| !mailboxes.contains_key(account));
    }
    let properties = json!(["id", "name", "isSubscribed"]);
    let mut listed = listed_by_others(c, &left_out, properties).await;
    let Again { on, waiting } = turn_on_again(c, &mut listed, &here.carried).await;
    // A mailbox opened here brings its calendars once its mail first synced,
    // and those that sync here already stay until then.
    let sync_here = |account: &String| {
        let mut others = others.iter();
        !present.contains(account)
            && (!mailboxes.contains_key(account)
                || others.any(|theirs| theirs.remote_account_id == *account))
    };
    listed.silent.retain(&sync_here);
    let subscribed = listed
        .calendars
        .into_iter()
        .filter(|(account, calendars)| {
            sync_here(account) && calendars.iter().any(repo::jmap_calendars::subscribed)
        })
        .map(|(account, _)| account)
        .collect();
    let (mut sharing, named) = sharers(c, subscribed, &others).await;
    // Whoever's account couldn't say shares what they did.
    let all = named && listed.silent.is_empty() && waiting.is_empty();
    sharing.extend(
        others
            .iter()
            .filter(|theirs| listed.silent.contains(&theirs.remote_account_id))
            .filter_map(JmapConnection::sharer),
    );
    let (base_url, before, opened) = (c.base_url.clone(), here, mailboxes.clone());
    let in_mailboxes: HashSet<i64> = on
        .iter()
        .filter_map(|found| mailboxes.get(&found.account).copied())
        .collect();
    let left = ctx
        .calendar_db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // It changed meanwhile, as when the user turned one on or off,
            // and the server may have answered without that.
            if Here::of(&tx, account_id, &base_url)?.as_ref() != Some(&before) {
                return Ok(None);
            }
            let mut changed = repo::jmap_calendars::keep_others(&tx, account_id, &sharing)?;
            for found in &on {
                changed |= found.keep(&tx, account_id, &base_url, &opened)?;
            }
            repo::jmap_calendars::keep_carried(&tx, account_id, &waiting)?;
            let here = Here::of(&tx, account_id, &base_url)?;
            tx.commit()?;
            Ok(here.map(|here| (here, changed)))
        })
        .await?;
    // A mailbox's calendars sync in a task of its own.
    for mailbox in in_mailboxes {
        ctx.calendars.nudge(Some(mailbox)).await;
    }
    let Some((here, changed)) = left else {
        *asked = None;
        return Ok(false);
    };
    *asked = Some(Asked {
        here,
        mailboxes,
        again: Instant::now() + if all { OTHERS_REFRESH } else { OTHERS_RETRY },
    });
    Ok(changed)
}

/// The shared mailboxes that open here with the account's sign-in, by their
/// accounts on the server. They bring their calendars themselves.
async fn opened_mailboxes(db: &Db, account_id: i64) -> Result<HashMap<String, i64>> {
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
async fn opener(db: &Db, account_id: i64) -> Result<Option<i64>> {
    db.read(move |conn| {
        let Some(config) = repo::accounts::get_config(conn, account_id)? else {
            return Ok(None);
        };
        Ok(repo::accounts::sign_in_owner(conn, &config)?.map(|opener| opener.id))
    })
    .await
}

/// What the accounts that others share with a user said of their calendars.
struct ListedByOthers {
    /// Those of each account that has some the user may see.
    calendars: Vec<(String, Vec<Value>)>,
    /// The accounts that couldn't say.
    silent: HashSet<String>,
}

/// Lists the calendars that others share with the user of the session `c`,
/// with their `properties`, all when null, but for those of the accounts
/// `left_out`. The session doesn't tell who has some: Stalwart's lists
/// calendars for whoever shares anything.
async fn listed_by_others(
    c: &ConnectedClient,
    left_out: &HashSet<String>,
    properties: Value,
) -> ListedByOthers {
    let own = remote_account(c);
    let mut accounts: Vec<String> = {
        let session = c.client.session();
        session
            .accounts()
            .filter(|id| Some(*id) != own.as_ref() && !left_out.contains(*id))
            .filter(|id| {
                session.account(id).is_some_and(|account| {
                    !account.is_personal() && account.capability(CAPABILITY).is_some()
                })
            })
            .cloned()
            .collect()
    };
    accounts.sort_unstable();
    let get = json!({"ids": null, "properties": properties});
    let answers = c.call_each(&USING, &accounts, CALENDARS.get, get).await;
    let mut listed = ListedByOthers {
        calendars: Vec::new(),
        silent: HashSet::new(),
    };
    for (account, answer) in accounts.into_iter().zip(answers) {
        match answer {
            Some(Answer::Done(response)) => {
                let calendars = list(response);
                if !calendars.is_empty() {
                    listed.calendars.push((account, calendars));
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

/// What a switch from CalDAV left of others' calendars, once their server
/// was asked for them (see [`turn_on_again`]).
struct Again {
    /// Those the user is subscribed to there.
    on: Vec<FoundAgain>,
    /// Those of whoever's account can't answer now.
    waiting: Vec<Carried>,
}

/// A calendar that someone shares, as a switch from CalDAV left it.
struct FoundAgain {
    /// The account on the server that holds it, and its id there.
    account: String,
    id: String,
    chosen: Carried,
}

impl FoundAgain {
    /// Has it here as the user had it, beside the calendars of the account
    /// `account_id`, whose server is at `base_url`, or with those of its
    /// mailbox when that is one of `mailboxes`. Whether that changed
    /// anything.
    fn keep(
        &self,
        conn: &Connection,
        account_id: i64,
        base_url: &str,
        mailboxes: &HashMap<String, i64>,
    ) -> Result<bool> {
        let mailbox = mailboxes.get(&self.account).copied();
        let connection = match mailbox {
            Some(mailbox) => repo::jmap_calendars::of_account(conn, mailbox)?,
            None => repo::jmap_calendars::other(conn, account_id, &self.account)?,
        };
        match (connection, mailbox) {
            (Some(connection), _) => {
                repo::jmap_calendars::add_carried(conn, &connection, &self.id, &self.chosen)
            }
            // The mailbox's calendars have yet to come over JMAP.
            (None, Some(mailbox)) => {
                let account = &self.account;
                repo::jmap_calendars::carry_to(conn, mailbox, base_url, account, &self.chosen)?;
                Ok(false)
            }
            (None, None) => Ok(false),
        }
    }
}

/// Whether what a switch from CalDAV left is of a calendar in the account
/// that its server calls `owner`.
fn left_of(carried: &Carried, owner: Option<&String>) -> bool {
    let named = carried.shared.as_deref().zip(owner);
    named.is_some_and(|(url, owner)| belongs_to(url, std::slice::from_ref(owner)))
}

/// Subscribes the user of the session `c` to the calendars of others that
/// showed here over CalDAV before a switch to its server, as `carried` has
/// them (see [`take_over`]). They are found among those `listed`, which then
/// has them so, by whose they are and their names. One that the server
/// refuses, or no longer has, is given up.
async fn turn_on_again(
    c: &ConnectedClient,
    listed: &mut ListedByOthers,
    carried: &[Carried],
) -> Again {
    let of = |account: &str| -> Vec<Carried> {
        let owner = session_name(c, account);
        let left = carried
            .iter()
            .filter(|chosen| left_of(chosen, owner.as_ref()));
        left.cloned().collect()
    };
    let mut again = Again {
        on: Vec::new(),
        waiting: listed
            .silent
            .iter()
            .flat_map(|account| of(account))
            .collect(),
    };
    for (account, calendars) in &mut listed.calendars {
        let chosen = of(account);
        let found: Vec<(FoundAgain, bool)> =
            Carried::matched(&chosen, calendars, |calendar| calendar["name"].as_str())
                .into_iter()
                .filter_map(|(chosen, calendar)| {
                    let found = FoundAgain {
                        account: account.clone(),
                        id: calendar["id"].as_str()?.to_owned(),
                        chosen: chosen.clone(),
                    };
                    Some((found, repo::jmap_calendars::subscribed(calendar)))
                })
                .collect();
        let off: Vec<&str> = found
            .iter()
            .filter(|(found, on)| found.chosen.shows && !on)
            .map(|(found, _)| found.id.as_str())
            .collect();
        let taken = subscribe(c, account, &off).await;
        for calendar in calendars.iter_mut() {
            let id = calendar["id"].as_str().unwrap_or_default();
            if taken.as_ref().is_some_and(|taken| taken.contains(id)) {
                calendar["isSubscribed"] = json!(true);
            }
        }
        for (found, on) in found {
            match &taken {
                _ if on => again.on.push(found),
                Some(taken) if taken.contains(&found.id) => again.on.push(found),
                None if found.chosen.shows => again.waiting.push(found.chosen),
                _ => {}
            }
        }
    }
    again
}

/// Subscribes the user to the calendars `ids` in someone else's `account`.
/// Those the server took, none when it couldn't answer.
async fn subscribe(c: &ConnectedClient, account: &str, ids: &[&str]) -> Option<HashSet<String>> {
    let mut taken = HashSet::new();
    if ids.is_empty() {
        return Some(taken);
    }
    let update: Map<String, Value> = ids
        .iter()
        .map(|id| ((*id).to_owned(), json!({"isSubscribed": true})))
        .collect();
    let set = json!({"accountId": account, "update": update});
    let answer = match c.calls(&USING, vec![(CALENDAR_SET, set)]).await {
        Ok(mut answers) => answers.remove(0),
        Err(error) => {
            tracing::warn!(%error, "JMAP: shared calendars couldn't be turned on");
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
                    tracing::warn!(%reason, "JMAP: a shared calendar stays off");
                }
            }
            Some(taken)
        }
        answer => {
            let settled = answer.settles();
            let error = failure(CALENDAR_SET, answer);
            tracing::warn!(%error, "JMAP: shared calendars couldn't be turned on");
            settled.then_some(taken)
        }
    }
}

/// Who owns each of `accounts`, which others share with the user of the
/// session `c`, and whether the server could say. When it couldn't, they
/// go by the names their connections in `known` have, or by what the
/// session calls their accounts.
async fn sharers(
    c: &ConnectedClient,
    accounts: Vec<String>,
    known: &[JmapConnection],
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
            tracing::warn!(%error, "JMAP: who shares calendars couldn't be read");
            (HashMap::new(), false)
        }
    };
    let sharers = owners
        .into_iter()
        .map(|(account, owner)| {
            let before = known
                .iter()
                .find(|theirs| !said && theirs.remote_account_id == account)
                .and_then(JmapConnection::sharer);
            before.unwrap_or_else(|| {
                let principal = owner.principal.as_ref().and_then(|id| principals.get(id));
                Sharer {
                    owner: owner.named(principal, &account),
                    remote_account_id: account,
                }
            })
        })
        .collect();
    (sharers, said)
}

/// The names an account signs in with: its login name and its address,
/// which the CalDAV form fills in when the account has no login name. For a
/// shared mailbox, those of the account that opens it too.
pub(crate) fn logins(config: &AccountConfig) -> Vec<String> {
    [&*config.username, &*config.email]
        .into_iter()
        .chain(config.shared_mailbox_owner())
        .map(|login| login.trim().to_owned())
        .filter(|login| !login.is_empty())
        .collect()
}

/// Whether the CalDAV `connection` syncs the calendars that the JMAP
/// server at `base_url` offers the account whose `logins` these are: a
/// generic one on the server's site that signs in as the account does, or
/// whose principal schedules for one of its addresses and that has the same
/// events (see [`same_calendars`] and [`scheduled_for`]). One signing in as
/// someone else, such as a team's account on the same server, syncs other
/// calendars, and they sync beside it.
pub(crate) fn syncs_the_same(
    conn: &Connection,
    connection: &repo::caldav::ConnectionConfig,
    base_url: &str,
    logins: &[String],
) -> Result<bool> {
    Ok(same_calendars(
        connection.kind,
        &connection.base_url,
        &connection.username,
        &scheduled_for(conn, connection.account_id, connection.id)?,
        base_url,
        logins,
    ))
}

/// [`syncs_the_same`], for a CalDAV connection of `kind` to `caldav_url`
/// signing in as `username`, whose principal schedules for
/// `scheduled_for` (its calendar-user-address-set, RFC 6638 section
/// 2.4.1), as [`scheduled_for`] tells them. A server that schedules for one of
/// the account's addresses says the calendars are the account's, whatever
/// name signs in to them, as Nextcloud does for a user who signs in with a
/// user name other than their address.
pub(crate) fn same_calendars(
    kind: CalendarConnectionKind,
    caldav_url: &str,
    username: &str,
    scheduled_for: &[String],
    base_url: &str,
    logins: &[String],
) -> bool {
    let is_login = |name: &str| {
        let name = name.trim();
        !name.is_empty() && logins.iter().any(|login| login.eq_ignore_ascii_case(name))
    };
    kind == CalendarConnectionKind::Generic
        && same_site(caldav_url, base_url)
        && (is_login(username) || scheduled_for.iter().any(|address| is_login(address)))
}

/// The addresses the principal of the account's CalDAV connection schedules
/// for, as its last sync found them, once its events show that it syncs the
/// account's own calendars: a server may schedule for the user's address in
/// other calendars too. Its events are compared while the account's JMAP
/// calendars sync beside it (see [`repo::jmap_calendars::events_all_in`]).
/// Once those gave way to one, only that one has them, as no other was
/// compared.
pub(crate) fn scheduled_for(
    conn: &Connection,
    account_id: i64,
    connection_id: i64,
) -> Result<Vec<String>> {
    let Some((scheduling, _)) = repo::caldav::scheduling(conn, connection_id)? else {
        return Ok(Vec::new());
    };
    let same = match repo::jmap_calendars::of_account(conn, account_id)? {
        Some(jmap) => repo::jmap_calendars::events_all_in(conn, &jmap, connection_id)?,
        None => repo::jmap_calendars::gave_way_to(conn, account_id, connection_id)?,
    };
    Ok(if same {
        scheduling.addresses
    } else {
        Vec::new()
    })
}

/// A shared mailbox, to find its calendars and address books on the CalDAV
/// and CardDAV servers of the account that opens it: servers list those
/// shared with a user among the user's own.
#[derive(Debug, Clone)]
pub(super) struct Opened {
    /// The account that opens it.
    pub by: i64,
    /// What its JMAP server calls it, and its address.
    names: Vec<String>,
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

/// The CalDAV connection that syncs the calendars that the JMAP server at
/// `base_url` offers the account, if one does (see [`syncs_the_same`]). For a
/// shared mailbox, one of the account that opens it does too, on the same site
/// and with a calendar of the mailbox's.
fn caldav_syncs(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    signs_in: &SignIn,
) -> Result<Option<i64>> {
    for connection in repo::caldav::account_connections(conn, account_id)? {
        if syncs_the_same(conn, &connection, base_url, &signs_in.logins)? {
            return Ok(Some(connection.id));
        }
    }
    let Some(mailbox) = &signs_in.opened else {
        return Ok(None);
    };
    for connection in repo::caldav::account_connections(conn, mailbox.by)? {
        if connection.kind == CalendarConnectionKind::Generic
            && same_site(&connection.base_url, base_url)
            && repo::caldav::connection_calendars(conn, connection.id)?
                .iter()
                .any(|calendar| mailbox.has(&calendar.url))
        {
            return Ok(Some(connection.id));
        }
    }
    Ok(None)
}

/// Stops syncing the account's JMAP calendars when the CalDAV `connection`
/// syncs them (see [`syncs_the_same`]), which the user chose it for, and
/// Settings offers to switch back. Whether it did.
pub(crate) fn give_way(
    conn: &Connection,
    connection: &repo::caldav::ConnectionConfig,
    logins: &[String],
) -> Result<bool> {
    match repo::jmap_calendars::of_account(conn, connection.account_id)? {
        Some(jmap) if syncs_the_same(conn, connection, &jmap.base_url, logins)? => {
            repo::jmap_calendars::note_gave_way_to(conn, connection.account_id, connection.id)?;
            repo::jmap_calendars::give_way(conn, connection.account_id)
        }
        _ => Ok(false),
    }
}

/// Switches the account's calendars from the CalDAV `connections`, which
/// sync what its JMAP server offers as `offer` says (see
/// [`syncs_the_same`]), to that server: the connections go, and the
/// account's JMAP connection, which it returns, takes their events over by
/// their UIDs in its first listing, so that they keep their reminders and
/// their links to mail. An edit that never reached the CalDAV server stays
/// as a conflict copy, as the server's event is the JMAP server's too. What
/// the user chose for the calendars here goes to those of the same names
/// (see [`repo::jmap_calendars::carry`]). The events of others' calendars
/// go, as those are in accounts of their own there, and come again with
/// them (see [`offer_others`]).
pub(crate) fn take_over(
    conn: &Connection,
    offer: &repo::jmap_calendars::JmapOffer,
    connections: &[repo::caldav::ConnectionConfig],
) -> Result<i64> {
    let account_id = offer.account_id;
    let mut calendars = Vec::new();
    for connection in connections {
        calendars.extend(repo::caldav::connection_calendars(conn, connection.id)?);
    }
    repo::jmap_calendars::offer(conn, account_id, &offer.base_url, &offer.remote_account_id)?;
    repo::jmap_calendars::carry(conn, account_id, &calendars)?;
    let to = repo::jmap_calendars::of_account(conn, account_id)?
        .ok_or_else(not_offered)?
        .id;
    // Only a listing tells which of them the server has.
    repo::jmap_calendars::set_event_state(conn, to, None)?;
    for calendar in &calendars {
        for row in repo::calendar::unsent_edits(conn, calendar.id)? {
            keep_conflict_copy(conn, &row)?;
            back_to_server_copy(conn, account_id, calendar.id, &row)?;
        }
        if !calendar.shared_in {
            repo::caldav::hand_over_calendar(conn, calendar.id, to)?;
        }
    }
    for connection in connections {
        repo::caldav::remove_connection(conn, connection.id)?;
    }
    Ok(to)
}

/// Makes the row of an edit that never reached its CalDAV server the
/// server's event again, as its copy last read says. Without a copy that
/// reads, the row goes, and the server's event comes as a new one.
fn back_to_server_copy(
    conn: &Connection,
    account_id: i64,
    calendar_id: i64,
    row: &SyncRow,
) -> Result<()> {
    let event_id = row.event.id;
    let copy = row.server_raw.as_deref().or(row.ical_raw.as_deref());
    let read = copy.and_then(|ics| {
        let events = crate::calendar::parse_ics_on(ics, row.on_google);
        let main = events
            .iter()
            .find(|event| event.recurrence_id_ms.is_none())
            .or_else(|| events.first())
            .cloned()?;
        Some((ics, main))
    });
    let (Some((ics, main)), Some(href)) = (read, row.caldav_href.as_deref()) else {
        conn.execute("DELETE FROM calendar_events WHERE id = ?1", [event_id])?;
        return Ok(());
    };
    conn.execute(
        "UPDATE calendar_events SET dirty = 0, edited_fields = 0 WHERE id = ?1",
        [event_id],
    )?;
    repo::calendar::upsert_remote(
        conn,
        account_id,
        calendar_id,
        href,
        row.etag.as_deref().unwrap_or_default(),
        ics,
        &main,
    )?;
    Ok(())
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

/// Brings the calendars of a JMAP connection, those of `place`, up to date
/// with its server, and uploads `pushes`, the changes made here that go to
/// it (see [`Source::push`]). The account's address is `self_email`, which
/// its events name the user by.
pub(crate) async fn sync(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    connection_id: i64,
    pushes: &[PendingPush],
    self_email: &str,
) -> Result<Synced> {
    let (base_url, opened) = (place.c.base_url.clone(), place.remote.clone());
    let connection = db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let connection = repo::jmap_calendars::open(&tx, connection_id, &base_url, &opened)?;
            tx.commit()?;
            Ok(connection)
        })
        .await?;
    let Some(connection) = connection else {
        return Ok(Synced::default());
    };
    // Someone else's events have them in the user's place.
    let owner = connection.owner.clone();
    let self_email = match &owner {
        Some(owner) => owner.address.as_deref().unwrap_or_default(),
        None => self_email,
    };
    let mut source = Source::new(db, bus, place, connection);
    let mut synced = match source.pull().await {
        Ok(synced) => synced,
        // Whoever shared the last calendar of the account stopped, and it
        // goes once the mail next syncs (see [`offer`] and
        // [`offer_others`]). Someone else's leave without a word.
        Err(CoreError::Jmap(_) | CoreError::JmapRefused(_))
            if place.shared && matches!(speaks_jscalendar(place).await, Ok(false)) =>
        {
            return match owner {
                Some(_) => Ok(Synced::default()),
                None => Err(not_offered()),
            };
        }
        Err(error) => return Err(error),
    };
    let mut tried = HashSet::new();
    let mut uploads = 0;
    while !pushes.is_empty() && source.reload().await? {
        if uploads == MAX_UPLOADS {
            // The rest goes up with the next sync.
            tracing::warn!(
                connection_id,
                "the events of a connection kept changing during the upload"
            );
            synced.calendar_error.get_or_insert_with(|| {
                "Could not upload events (the server's events kept changing)".into()
            });
            break;
        }
        uploads += 1;
        match source
            .push(bus, pushes, self_email, &mut tried, &mut synced)
            .await?
        {
            Pushed::Nothing => break,
            // What the server made of the changes comes back with the
            // events' changes since they last synced.
            Pushed::Sent { taken } => {
                if taken {
                    absorb(&mut synced, source.pull().await?);
                }
                break;
            }
            // The changes that went up come back with the others.
            Pushed::Outdated => absorb(&mut synced, source.pull().await?),
        }
    }
    synced.changed |= source.give_failed_dates_back(bus).await?;
    let at = now_ms();
    db.write(move |conn| repo::jmap_calendars::synced(conn, connection_id, at))
        .await?;
    Ok(synced)
}

fn not_offered() -> CoreError {
    CoreError::Jmap("the server no longer offers calendars".into())
}

/// Adds what a later pass of a sync did to what the sync did before.
fn absorb(synced: &mut Synced, later: Synced) {
    synced.changed |= later.changed;
    synced.add_new_events(later.new_events);
    if let Some(error) = later.calendar_error {
        synced.calendar_error.get_or_insert(error);
    }
}

/// The calendars that the user of an account can manage on its server, as
/// it lists them: the account's own, and those that others share with the
/// user, whose mailboxes aren't open here.
pub(crate) struct Listing {
    own: Listed,
    others: Vec<(Sharer, Vec<Value>)>,
}

impl Listing {
    /// Lists those of the account `account_id`, whose session is `c`.
    pub async fn read(
        db: &Db,
        calendar_db: &Db,
        account_id: i64,
        c: &ConnectedClient,
    ) -> Result<Self> {
        Ok(Self {
            own: listed(&Place::of(c)?).await?,
            others: shared_by_others(db, calendar_db, account_id, c).await?,
        })
    }

    /// Makes `change` to the calendars of the account, or to those of
    /// `sharer`, the account on the server of someone who shares them with
    /// the user, and lists them all as [`Self::read`] does, as they are
    /// then. A color or a default chosen for a calendar that syncs here
    /// applies here too, once the server took it (see
    /// [`repo::jmap_calendars::chosen_here`]), and so does turning on the
    /// first calendar of someone's or turning off the last: whether what is
    /// here changed so. A color the server refuses stays on this device, when
    /// the calendar syncs here. What a switch from CalDAV left of someone's
    /// calendar no longer counts then (see [`turn_on_again`]).
    pub async fn changed(
        db: &Db,
        calendar_db: &Db,
        account_id: i64,
        c: &ConnectedClient,
        sharer: Option<&str>,
        change: CalendarChange,
    ) -> Result<(bool, Self)> {
        let own = Place::of(c)?;
        // Read first, so that nothing the server took ends in an error.
        let mut others = shared_by_others(db, calendar_db, account_id, c).await?;
        // A switch left a mailbox's with the account that opens it.
        let switched = match sharer {
            Some(sharer) => Some((account_id, sharer.to_owned())),
            None if c.shared => opener(db, account_id).await?.zip(Some(own.remote.clone())),
            None => None,
        };
        let (own, theirs, refusal) = match sharer {
            None => {
                let (own, refusal) = set_or_refused(&own, &change).await?;
                (own, None, refusal)
            }
            Some(sharer) => {
                let not_shared = || CoreError::NotFound("calendar".into());
                let place = Place::theirs(c, sharer).ok_or_else(not_shared)?;
                let theirs = others
                    .iter_mut()
                    .find(|(theirs, _)| theirs.remote_account_id == sharer)
                    .ok_or_else(not_shared)?;
                let own = listed(&own).await?;
                let (listed, refusal) = set_or_refused(&place, &change).await?;
                theirs.1 = listed.calendars;
                (own, Some(theirs.clone()), refusal)
            }
        };
        let (sharer, listed) = match theirs {
            Some((sharer, listed)) => (Some(sharer), listed),
            None => (None, own.calendars.clone()),
        };
        let switched = switched.map(|(by, account)| (by, session_name(c, &account)));
        let changed = calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let connection = connection_to(&tx, account_id, sharer.as_ref())?;
                let mut changed = match &connection {
                    Some(connection) => repo::jmap_calendars::chosen_here(
                        &tx,
                        connection,
                        &change,
                        &listed,
                        refusal.is_some(),
                    )?,
                    None => false,
                };
                if let Some(error) = refusal {
                    if !changed {
                        return Err(error);
                    }
                    tracing::warn!(account_id, %error, "a calendar's color stays on this device");
                }
                if let Some(sharer) = &sharer {
                    let syncs = listed.iter().any(repo::jmap_calendars::subscribed);
                    changed |= repo::jmap_calendars::keep_other(&tx, account_id, sharer, syncs)?;
                }
                if let Some((by, owner)) = switched {
                    let name = listed
                        .iter()
                        .find(|calendar| calendar["id"].as_str() == change.calendar())
                        .and_then(|calendar| calendar["name"].as_str())
                        .map(str::trim);
                    let mut waiting = repo::jmap_calendars::others_carried(&tx, by)?;
                    waiting.retain(|chosen| {
                        Some(&*chosen.name) != name || !left_of(chosen, owner.as_ref())
                    });
                    repo::jmap_calendars::keep_carried(&tx, by, &waiting)?;
                }
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        Ok((changed, Self { own, others }))
    }

    /// The calendars for the user to manage, with what this device shows of
    /// them (see [`repo::jmap_calendars::managed`]). Others have access to
    /// those of a shared mailbox, whomever they are shared with: whoever it
    /// belongs to. Its default calendar is a team's to choose, whose members
    /// may create calendars there too, and another person's alone.
    pub async fn managed(self, calendar_db: &Db, account_id: i64) -> Result<JmapCalendars> {
        let Self { own, others } = self;
        calendar_db
            .read(move |conn| {
                let calendars = |sharer: Option<&Sharer>, listed: &[Value], shared: bool| {
                    let connection = connection_to(conn, account_id, sharer)?;
                    repo::jmap_calendars::managed(conn, connection.as_ref(), listed, shared)
                };
                let mut shared = Vec::new();
                for (sharer, listed) in others.iter().filter(|(_, listed)| !listed.is_empty()) {
                    shared.push(SharedCalendars {
                        remote_account_id: sharer.remote_account_id.clone(),
                        owner: sharer.owner.clone(),
                        calendars: calendars(Some(sharer), listed, true)?,
                    });
                }
                shared.sort_by_cached_key(|theirs| {
                    (
                        theirs.owner.name.to_lowercase(),
                        theirs.remote_account_id.clone(),
                    )
                });
                // A server without `isDefault` doesn't know
                // `onSuccessSetIsDefault` either.
                let has_default = own
                    .calendars
                    .iter()
                    .any(|calendar| calendar["isDefault"].is_boolean());
                Ok(JmapCalendars {
                    may_create: own.may_create,
                    has_default: has_default && (!own.shared || own.may_create),
                    calendars: calendars(None, &own.calendars, own.shared)?,
                    others: shared,
                })
            })
            .await
    }
}

/// The connection that syncs the calendars of the account `account_id`, or
/// those that `sharer` shares with it, while they sync here.
fn connection_to(
    conn: &Connection,
    account_id: i64,
    sharer: Option<&Sharer>,
) -> Result<Option<JmapConnection>> {
    match sharer {
        Some(sharer) => repo::jmap_calendars::other(conn, account_id, &sharer.remote_account_id),
        None => repo::jmap_calendars::of_account(conn, account_id),
    }
}

/// The calendars that others share with the user of the account
/// `account_id`, whose session is `c`, but for those of anyone whose mailbox
/// or account is here. Those of anyone whose account can't say now are as
/// they last synced.
async fn shared_by_others(
    db: &Db,
    calendar_db: &Db,
    account_id: i64,
    c: &ConnectedClient,
) -> Result<Vec<(Sharer, Vec<Value>)>> {
    // What is shared with the user is the business of the account that opens
    // a shared mailbox.
    if c.shared {
        return Ok(Vec::new());
    }
    let base_url = c.base_url.clone();
    let mut left_out = calendar_db
        .read(move |conn| Present::of(conn, account_id, &base_url))
        .await?
        .accounts_in(c);
    left_out.extend(opened_mailboxes(db, account_id).await?.into_keys());
    let ListedByOthers { calendars, silent } = listed_by_others(c, &left_out, Value::Null).await;
    let (known, last) = calendar_db
        .read(move |conn| {
            let known = repo::jmap_calendars::others(conn, account_id)?;
            let mut last = Vec::new();
            for theirs in &known {
                if let Some(sharer) = theirs
                    .sharer()
                    .filter(|sharer| silent.contains(&sharer.remote_account_id))
                {
                    let calendars = repo::jmap_calendars::calendars(conn, theirs.id)?;
                    last.push((sharer, calendars.into_values().collect()));
                }
            }
            Ok((known, last))
        })
        .await?;
    let (accounts, calendars): (Vec<_>, Vec<_>) = calendars.into_iter().unzip();
    let (sharers, _) = sharers(c, accounts, &known).await;
    Ok(sharers.into_iter().zip(calendars).chain(last).collect())
}

/// The calendars of an account on a server, as Calendar/get lists them.
struct Listed {
    /// Whether the user may create calendars there.
    may_create: bool,
    /// Whether it is someone else's account.
    shared: bool,
    calendars: Vec<Value>,
}

impl Listed {
    fn of(place: &Place<'_>, answer: Answer) -> Result<Self> {
        Ok(Self {
            may_create: may_create_calendars(place),
            shared: place.shared,
            calendars: objects(answer, CALENDARS.get)?,
        })
    }
}

/// Lists the calendars of the account of `place` on its server.
async fn listed(place: &Place<'_>) -> Result<Listed> {
    let get = json!({"accountId": place.remote, "ids": null});
    Listed::of(place, place.call(CALENDARS.get, get).await?)
}

/// Makes `change` as [`set_calendars`] does. A color can do without the
/// server: with why it refused one, when it did.
async fn set_or_refused(
    place: &Place<'_>,
    change: &CalendarChange,
) -> Result<(Listed, Option<CoreError>)> {
    match set_calendars(place, change).await {
        Err(error @ CoreError::JmapRefused(_))
            if matches!(change, CalendarChange::Recolor { .. }) =>
        {
            Ok((listed(place).await?, Some(error)))
        }
        answered => Ok((answered?, None)),
    }
}

/// Makes `change` to the account's calendars on its server, and lists them
/// as they are then. Their events follow at the connection's next sync,
/// which sees the change as one made elsewhere: it lists the events of a
/// calendar the user subscribes to again, and drops those that went with
/// one. Events removed with a calendar send no scheduling messages (draft
/// section 4.3).
async fn set_calendars(place: &Place<'_>, change: &CalendarChange) -> Result<Listed> {
    let mut set = Map::new();
    set.insert("accountId".into(), json!(place.remote));
    let update = |set: &mut Map<String, Value>, id: &str, patch: Value| {
        set.insert("update".into(), json!({ id: patch }));
    };
    // The key the server answers for the change under, and where.
    let (key, answered) = match change {
        CalendarChange::Create { name } => {
            // Subscribed, as the user's own calendars are.
            let calendar = json!({"name": name, "isSubscribed": true});
            set.insert("create".into(), json!({ "calendar": calendar }));
            ("calendar", "created")
        }
        CalendarChange::Rename { id, name } => {
            update(&mut set, id, json!({"name": name}));
            (id.as_str(), "updated")
        }
        CalendarChange::Recolor { id, color } => {
            update(&mut set, id, json!({"color": color}));
            (id.as_str(), "updated")
        }
        CalendarChange::Subscribe { id, subscribed } => {
            update(&mut set, id, json!({"isSubscribed": subscribed}));
            (id.as_str(), "updated")
        }
        // The server sets it after a set that changes nothing, or keeps
        // its default, which the list then shows.
        CalendarChange::MakeDefault { id } => {
            set.insert("onSuccessSetIsDefault".into(), json!(id));
            ("", "")
        }
        // Its events that are in no other calendar go with it.
        CalendarChange::Delete { id } => {
            set.insert("destroy".into(), json!([id]));
            set.insert("onDestroyRemoveEvents".into(), json!(true));
            (id.as_str(), "destroyed")
        }
    };
    let get = json!({"accountId": place.remote, "ids": null});
    let mut answers = place
        .calls(vec![
            (CALENDAR_SET, Value::Object(set)),
            (CALENDARS.get, get),
        ])
        .await?
        .into_iter();
    let mut answer = || answers.next().expect("calls answers every call");
    let response = done(answer(), CALENDAR_SET)?;
    if !answered.is_empty() && !took(&response, answered, key) {
        let error = ["notCreated", "notUpdated", "notDestroyed"]
            .iter()
            .map(|refused| &response[refused][key])
            .find(|error| !error.is_null())
            .unwrap_or(&Value::Null);
        // Cyrus keeps the user subscribed to their own calendars.
        let kept = matches!(
            change,
            CalendarChange::Subscribe {
                subscribed: false,
                ..
            }
        ) && error["type"] == "invalidProperties"
            && strings(&error["properties"]) == ["isSubscribed"];
        if kept {
            return Err(CoreError::Jmap("the server always keeps it synced".into()));
        }
        // A rate limit may pass (RFC 8620 section 5.3), and a change the
        // server doesn't answer for may have gone through.
        return Err(if error.is_null() || error["type"] == "rateLimit" {
            CoreError::Jmap(reason(error))
        } else {
            CoreError::JmapRefused(reason(error))
        });
    }
    Listed::of(place, answer())
}

/// Whether the user may create calendars in the account of `place` (draft
/// section 1.4.1).
fn may_create_calendars(place: &Place<'_>) -> bool {
    let session = place.c.client.session();
    match session
        .account(&place.remote)
        .and_then(|account| account.capability(CAPABILITY))
    {
        Some(Capabilities::Other(capability)) => {
            capability["mayCreateCalendar"].as_bool().unwrap_or(false)
        }
        _ => false,
    }
}

/// Changes one occurrence of the event of `row` on the server of the
/// connection `connection_id` as `queued` says, over the server's copy,
/// while the events are as they last synced, and reads the event back.
/// Whether the copy here changed. A change made while the events changed
/// meanwhile waits for the next sync to bring them, as when the server is
/// out of reach. The server tells the meeting's guests of it when that was
/// decided (see [`QueuedOccurrence::schedule`]), and when it refuses to,
/// the change goes without, and this app mails them the updated meeting
/// (see [`crate::calendar_mail`]). It mails nothing of an occurrence
/// deleted, as when no server tells the guests.
///
/// Where the user may not change it, as in a calendar that turned read-only
/// since or a meeting someone else organizes, the series gives way to the
/// server's (see [`dates_give_way`]).
pub(crate) async fn change_occurrence(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    connection_id: i64,
    row: &SyncRow,
    queued: &QueuedOccurrence,
) -> Result<bool> {
    let event_id = row.event.id;
    let (connection, events, known) = db
        .read(move |conn| {
            let Some(connection) = repo::jmap_calendars::get(conn, connection_id)? else {
                return Ok((None, RowEvents::default(), HashMap::new()));
            };
            let events = repo::jmap_calendars::row_events(conn, &connection, event_id)?;
            let known = repo::jmap_calendars::calendars(conn, connection_id)?;
            Ok((Some(connection), events, known))
        })
        .await?;
    let Some((connection, state)) = connection.and_then(|connection| {
        let state = connection.event_state.clone()?;
        Some((connection, state))
    }) else {
        return Err(CoreError::Offline);
    };
    // An event the server no longer has has no occurrences to change. Nor does
    // one it only has single occurrences of, where a change says it is lost.
    let Some((remote_id, object, current)) = events.series else {
        return if events.ids.is_empty() {
            queued.series_gone(row)
        } else {
            queued.gone(row)
        };
    };
    let current = current.ok_or_else(unreadable)?;
    let Some(copy) = queued.applied(&current, &row.ical_uid, false) else {
        return queued.gone(row);
    };
    let server: Map<String, Value> = serde_json::from_str(&object)?;
    // Nothing changed on the server since `current`, so nothing conflicts.
    let edit = changes::edits(&current, &copy, &current, &server, &row.ical_uid)
        .map_err(|error| CoreError::Jmap(error.to_string()))?;
    let Edit::Patch(patch) = edit else {
        return Ok(false);
    };
    if patch.is_empty() {
        return Ok(false);
    }
    if !rights_take(&server, &patch, &known) || !origin_takes(&server, &patch) {
        return dates_give_way(db, bus, connection, event_id).await;
    }
    let mut schedule =
        queued.schedule && has_guests(&server) && !changes::per_user_only(&patch, &server);
    let mut owed = false;
    loop {
        let arguments = json!({
            "accountId": place.remote,
            "ifInState": state,
            "sendSchedulingMessages": schedule,
            "update": {remote_id.as_str(): patch},
        });
        let response = match place.call(SET, arguments).await? {
            Answer::Done(response) => response,
            Answer::Failed { kind, .. } if kind == "stateMismatch" => {
                return Err(CoreError::Offline);
            }
            // A server that won't send the scheduling messages may take the
            // change without them.
            Answer::Failed { kind, .. }
                if schedule && place.mails && !kind.starts_with("server") =>
            {
                (schedule, owed) = (false, true);
                continue;
            }
            answer => return Err(failure(SET, answer)),
        };
        match response["notUpdated"].get(&remote_id) {
            Some(error) if schedule && place.mails && unscheduled_may_go(error) => {
                (schedule, owed) = (false, true);
            }
            Some(error) => {
                return match error["type"].as_str() {
                    Some("notFound") => queued.series_gone(row),
                    _ => Err(CoreError::Jmap(reason(error))),
                };
            }
            None => break,
        }
    }
    // The deletion of an occurrence owes nothing, as this app tells of none
    // when no server does (see [`crate::Core::delete_occurrence`]).
    let owed = (owed && queued.change.is_some()).then_some(OwedMail::Update {
        event_id,
        occurrence: Some(queued.occurrence),
    });
    let (uid, queued, account_id) = (row.ical_uid.clone(), queued.clone(), row.event.account_id);
    let told = owed.is_some();
    db.write(move |conn| {
        let tx = conn.transaction()?;
        if let Some(mail) = &owed {
            crate::calendar_mail::owe(&tx, account_id, mail)?;
        }
        if let Some(row) = repo::calendar::sync_row_for(&tx, event_id)? {
            // The copy here holds the change already, and an edit of the
            // series made over it, which goes up next itself. So does the
            // server's copy that edit was made over, which tells the edit
            // apart.
            let applied = |raw: &str| {
                queued
                    .applied(raw, &uid, false)
                    .unwrap_or_else(|| raw.to_owned())
            };
            let copy = row.ical_raw.as_deref().map_or(copy, applied);
            let server_raw = row.server_raw.as_deref().map(applied);
            repo::jmap_calendars::occurrence_changed(&tx, event_id, &copy, server_raw.as_deref())?;
        }
        tx.commit()?;
        Ok(())
    })
    .await?;
    if told {
        bus.emit(CoreEvent::CalendarMailOwed);
    }
    read_back(db, bus, place, connection, "a changed occurrence").await?;
    Ok(true)
}

/// Gives the series `event_id` the server's copy back over the changes of
/// its dates that wait to go up (see [`give_dates_back`]). Whether that
/// changed anything: not once another date did it.
async fn dates_give_way(
    db: &Db,
    bus: &EventBus,
    connection: JmapConnection,
    event_id: i64,
) -> Result<bool> {
    let given = db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let given = give_dates_back(&tx, &connection, event_id)?;
            tx.commit()?;
            Ok(given)
        })
        .await?;
    let Some(given) = given else {
        return Ok(false);
    };
    given.tell(bus);
    Ok(true)
}

/// A series that has its server's copy back (see [`give_dates_back`]).
struct GivenBack {
    event_id: i64,
    /// Whether what was changed here stays in a copy of the series.
    kept: bool,
    summary: Option<String>,
    /// See [`repo::jmap_calendars::settle_row`].
    deleted: Vec<DeletedSeries>,
}

impl GivenBack {
    fn tell(self, bus: &EventBus) {
        let Self {
            event_id,
            kept,
            summary,
            deleted,
        } = self;
        tracing::warn!(event_id, "the user may not change these dates of a series");
        bus.emit(CoreEvent::CalendarConflict {
            event_id,
            summary,
            kept,
        });
        gone_dates::tell_deleted(bus, deleted);
    }
}

/// Gives the series `event_id` the server's copy back over the changes of
/// its dates, as the user may not change them there, in a read-only calendar
/// or a meeting someone else organizes, and couldn't take them back here: the
/// server would refuse them every time, or did so for good before. Changed
/// dates stay in a copy of the series that only this device has (see
/// [`keep_conflict_copy`]), one for all of them, and deleted ones come back.
/// None when no date has a change left.
fn give_dates_back(
    tx: &Connection,
    connection: &JmapConnection,
    event_id: i64,
) -> Result<Option<GivenBack>> {
    let Some(mut row) = repo::calendar::sync_row_for(tx, event_id)? else {
        return Ok(None);
    };
    let current = repo::jmap_calendars::row_events(tx, connection, event_id)?
        .series
        .and_then(|(_, _, current)| current);
    let Some(changed) = end_dates(tx, &mut row, current.as_deref())?.changed else {
        return Ok(None);
    };
    // The copy of an edit of the series still to go up has the dates too,
    // and that edit has no way there either.
    let kept = changed || repo::jmap_calendars::pending_row(tx, connection, event_id)?.is_some();
    if kept {
        keep_conflict_copy(tx, &row)?;
    }
    let deleted = repo::jmap_calendars::take_server_copy(tx, connection, event_id)?;
    Ok(Some(GivenBack {
        event_id,
        kept,
        summary: row.event.summary,
        deleted,
    }))
}

/// Ends the changes of the dates of the series `row`, and writes them into
/// its copy there, which lacks one that failed once the server's copy came
/// over it. A change whose date the series no longer has stays open, until
/// the date is kept on its own (see [`crate::caldav::gone_dates`]).
/// `current`: the server's copy, which says whether a deleted date is still
/// there to come back.
fn end_dates(tx: &Connection, row: &mut SyncRow, current: Option<&str>) -> Result<EndedDates> {
    let (ids, payloads): (Vec<_>, Vec<_>) = repo::actions::open_occurrences(tx, row.event.id)?
        .into_iter()
        .unzip();
    let dates = read_dates(payloads);
    let there = |date: &QueuedOccurrence| {
        current.is_none_or(|current| occurrence_stands(current, &row.ical_uid, date.occurrence))
    };
    let gone: Vec<bool> = dates
        .iter()
        .map(|date| date.as_ref().is_some_and(|date| !there(date)))
        .collect();
    let mut any = false;
    // The last change of a date says whether it is there.
    let mut changed = HashMap::new();
    for (at, (id, date)) in ids.into_iter().zip(&dates).enumerate() {
        if let Some(date) = date
            && !changed_again(date, &dates[at + 1..])
        {
            let copy = row
                .ical_raw
                .as_deref()
                .and_then(|raw| date.applied(raw, &row.ical_uid, false));
            if copy.is_some() {
                row.ical_raw = copy;
                if date.change.is_some() || !gone[at] {
                    changed.insert(date.occurrence, date.change.is_some());
                }
            } else if date.change.is_some() {
                continue;
            }
        }
        repo::actions::set_state(tx, id, "done", None)?;
        any = true;
    }
    Ok(EndedDates {
        any,
        changed: (!changed.is_empty()).then(|| changed.into_values().any(|changed| changed)),
    })
}

/// What became of the changes of a series' dates (see [`end_dates`]).
struct EndedDates {
    /// One ended.
    any: bool,
    /// Whether a date is changed by them, rather than only deleted. None when
    /// the series has none of the dates.
    changed: Option<bool>,
}

/// The queued changes of dates in `payloads`, None for one that can't be
/// read.
fn read_dates(payloads: Vec<Value>) -> Vec<Option<QueuedOccurrence>> {
    payloads
        .into_iter()
        .map(|payload| serde_json::from_value(payload).ok())
        .collect()
}

/// Whether `date` is a deletion that one of the `later` changes took back,
/// made once the server's copy had brought the date here again.
fn changed_again(date: &QueuedOccurrence, later: &[Option<QueuedOccurrence>]) -> bool {
    date.change.is_none()
        && later
            .iter()
            .flatten()
            .any(|later| later.occurrence == date.occurrence && later.change.is_some())
}

/// Reads back the event a change just went to, `what`, with the state the
/// events are in now, which the next change goes in. The changes still to
/// go up stay in the copies the pull brings, as after a sync. Made in the
/// state the events last synced to, the change is all the pull brings, so
/// nothing new shows. The next sync brings it when the pull fails.
async fn read_back(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    connection: JmapConnection,
    what: &str,
) -> Result<()> {
    let account_id = connection.account_id;
    match Source::new(db, bus, place, connection).pull().await {
        Ok(_) => {
            db.write(move |conn| {
                crate::caldav::task::keep_waiting_occurrences(conn, account_id).map(|_| ())
            })
            .await
        }
        Err(error) => {
            tracing::warn!(
                account_id,
                what,
                %error,
                "reading a changed event back failed"
            );
            Ok(())
        }
    }
}

/// `copy`, a copy of an invitation, with the answer `queued` in it. None
/// where it doesn't list the user.
fn with_answer(copy: &str, queued: &QueuedAnswer) -> Option<String> {
    let (attendee, partstat) = (&queued.attendee, &queued.partstat);
    match queued.occurrence {
        Some(occurrence) => crate::calendar::with_occurrence_partstat(
            copy,
            occurrence,
            attendee,
            partstat,
            now_ms(),
        ),
        None => crate::calendar::with_partstat(copy, attendee, partstat),
    }
}

/// Gives the server of the connection `connection_id` the user's answer to
/// the invitation of `row`, as `queued` says: the participationStatus of
/// the participant the user answers as, in the server's event or in the
/// occurrence answered, as the copy here has it (see
/// [`crate::calendar::with_partstat`]), over the server's copy while the
/// events are as they last synced. The server tells the organizer when that
/// was decided (see [`QueuedAnswer::schedule`]), and when it refuses to,
/// the answer goes without, and this app tells them by mail (see
/// [`crate::calendar_mail`]). An answer given while the events changed
/// meanwhile waits for the next sync to bring them, and one to an event the
/// server no longer has, or that doesn't list the user, has nothing to
/// answer. The event is read back after it (see [`read_back`]), so that the
/// next answer goes in the state it left. Whether the server's event has
/// what was answered: nothing goes up for an occurrence taken out of its
/// series.
pub(crate) async fn answer(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    connection_id: i64,
    row: &SyncRow,
    queued: &QueuedAnswer,
) -> Result<bool> {
    let event_id = row.event.id;
    let (connection, events) = db
        .read(move |conn| {
            let Some(connection) = repo::jmap_calendars::get(conn, connection_id)? else {
                return Ok((None, RowEvents::default()));
            };
            let events = repo::jmap_calendars::row_events(conn, &connection, event_id)?;
            Ok((Some(connection), events))
        })
        .await?;
    let Some((connection, state)) = connection.and_then(|connection| {
        let state = connection.event_state.clone()?;
        Some((connection, state))
    }) else {
        return Err(CoreError::Offline);
    };
    let Some((remote_id, object, current)) = events.series else {
        return Ok(true);
    };
    let current = current.ok_or_else(unreadable)?;
    if let Some(occurrence) = queued.occurrence
        && crate::calendar::lacks_occurrence(&current, occurrence)
    {
        // An occurrence that is excluded takes no answer, also when it was
        // missing here already as the user answered. Answers go up before the
        // calendar is read, so the server may have it again by now.
        let get = json!({"accountId": place.remote, "ids": [remote_id]});
        let there = place.call(EVENTS.get, get).await?;
        let there = objects(there, EVENTS.get)?
            .into_iter()
            .find_map(|object| prepare(object, &HashMap::new()));
        let Some(there) = there else {
            return Ok(true);
        };
        let there = there.ical.ok_or_else(unreadable)?;
        return if crate::calendar::lacks_occurrence(&there, occurrence) {
            Ok(false)
        } else {
            Err(CoreError::Offline)
        };
    }
    let Some(answered) = with_answer(&current, queued) else {
        return Ok(true);
    };
    let server: Map<String, Value> = serde_json::from_str(&object)?;
    // Nothing changed on the server since `current`, so nothing conflicts.
    let edit = changes::edits(&current, &answered, &current, &server, &row.ical_uid)
        .map_err(|error| CoreError::Jmap(error.to_string()))?;
    let Edit::Patch(patch) = edit else {
        return Ok(true);
    };
    // Answered so already.
    if patch.is_empty() {
        return Ok(true);
    }
    if !changes::answer_only(&patch, &server, &queued.attendee) {
        return Err(CoreError::Jmap(
            "the server's copy of the invitation can't take the answer alone".into(),
        ));
    }
    let mut schedule = queued.schedule;
    let mut owed = false;
    loop {
        let arguments = json!({
            "accountId": place.remote,
            "ifInState": state,
            "sendSchedulingMessages": schedule,
            "update": {remote_id.as_str(): patch},
        });
        let response = match place.call(SET, arguments).await? {
            Answer::Done(response) => response,
            Answer::Failed { kind, .. } if kind == "stateMismatch" => {
                return Err(CoreError::Offline);
            }
            // A server that won't send the scheduling messages may take the
            // answer without them.
            Answer::Failed { kind, .. }
                if schedule && place.mails && !kind.starts_with("server") =>
            {
                (schedule, owed) = (false, true);
                continue;
            }
            answer => return Err(failure(SET, answer)),
        };
        match response["notUpdated"].get(&remote_id) {
            Some(error) if schedule && place.mails && unscheduled_may_go(error) => {
                (schedule, owed) = (false, true);
            }
            Some(error) => {
                return match error["type"].as_str() {
                    Some("notFound") => Ok(true),
                    _ => Err(CoreError::Jmap(reason(error))),
                };
            }
            None => break,
        }
    }
    if owed {
        let (account_id, given) = (row.event.account_id, queued.clone());
        db.write(move |conn| crate::calendar_mail::owe(conn, account_id, &OwedMail::Reply(given)))
            .await?;
        bus.emit(CoreEvent::CalendarMailOwed);
    }
    // Another answer waiting goes next in the state the answer left.
    read_back(db, bus, place, connection, "an answered invitation").await?;
    Ok(true)
}

/// Gives the server of the connection `connection_id` the reminders chosen
/// here for the event of `row`, `minutes` before it starts: its alerts
/// that remind by the start give way to one for each (see
/// [`crate::calendar::edit::with_reminders`]), and an event that took its
/// calendars' default alerts has these of its own instead (draft section
/// 6.1). Whether the server has them now, and the event was read back
/// with them. Not where the user may not change their reminders, nor in
/// an event the server no longer has: the choice stays on this device
/// (see [`per_user_target`]).
pub(crate) async fn remind(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    connection_id: i64,
    row: &SyncRow,
    minutes: &[i64],
) -> Result<bool> {
    let Some(target) = per_user_target(db, connection_id, row).await? else {
        return Ok(false);
    };
    let uid = &row.ical_uid;
    let Some(mine) = crate::calendar::edit::with_reminders(&target.current, uid, minutes) else {
        // It reminds so already.
        return Ok(true);
    };
    // Nothing changed on the server since `current`, so nothing conflicts.
    let edit = changes::edits(&target.current, &mine, &target.current, &target.server, uid)
        .map_err(|error| CoreError::Jmap(error.to_string()))?;
    let Edit::Patch(mut patch) = edit else {
        return Err(CoreError::Jmap(REMINDERS_APART.into()));
    };
    if alerts::takes_defaults(&target.server) {
        patch.retain(|pointer, _| {
            crate::jsconvert::patch::tokens(pointer)
                .first()
                .is_none_or(|first| first != "alerts")
        });
        let own =
            changes::alerts_of(&mine, uid).map_err(|error| CoreError::Jmap(error.to_string()))?;
        patch.insert("alerts".into(), own);
        patch.insert("useDefaultAlerts".into(), false.into());
    }
    if patch.is_empty() {
        return Ok(true);
    }
    if !changes::per_user_only(&patch, &target.server) {
        return Err(CoreError::Jmap(REMINDERS_APART.into()));
    }
    set_per_user(db, bus, place, target, patch, "chosen reminders").await
}

/// Tells the server of the connection `connection_id` that a reminder of
/// the event of `row` was dismissed or snoozed here, as `queued` says,
/// for the user's other devices (see [`alerts::acknowledgement`]). Whether
/// its copy changed, and the event was read back so. Not where the user
/// may not change their reminders, nor in an event the server no longer
/// has: the dismissal stays on this device (see [`per_user_target`]).
pub(crate) async fn acknowledge(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    connection_id: i64,
    row: &SyncRow,
    queued: &QueuedAcknowledgement,
) -> Result<bool> {
    let Some(target) = per_user_target(db, connection_id, row).await? else {
        return Ok(false);
    };
    let ack = alerts::Acknowledgement {
        occurrence: (queued.occurrence != 0).then_some(queued.occurrence),
        at: queued.at,
        until: queued.until,
    };
    let Some(patch) = alerts::acknowledgement(&target.server, &target.in_effect, &ack) else {
        return Ok(false);
    };
    set_per_user(db, bus, place, target, patch, "a dismissed reminder").await
}

/// Why chosen reminders don't go up.
const REMINDERS_APART: &str = "the event's reminders can't change apart from the rest of it";

/// The server's event of a row, for a change of what is the user's own in
/// it (draft section 5.4), such as its reminders.
struct PerUserTarget {
    connection: JmapConnection,
    /// The state the events last synced to, which the change goes in.
    state: String,
    remote_id: String,
    /// The event as the server sent it.
    server: Map<String, Value>,
    /// The copy it converts to here.
    current: String,
    /// Its alerts as they remind: the default alerts of its calendars when
    /// it takes those (draft section 6.1).
    in_effect: Map<String, Value>,
}

/// The server's event of `row` for a change of what is the user's own in
/// it. None when the server no longer has it, and when the user may not
/// change that in each calendar it is in (draft section 4, as
/// [`repo::jmap_calendars::may_update_private`] reads the rights): in a
/// calendar shared with them read-only, it stays on this device. While the
/// events changed since they last synced, the change waits for the next
/// sync to bring them.
async fn per_user_target(
    db: &Db,
    connection_id: i64,
    row: &SyncRow,
) -> Result<Option<PerUserTarget>> {
    let event_id = row.event.id;
    let (connection, events, known) = db
        .read(move |conn| {
            let Some(connection) = repo::jmap_calendars::get(conn, connection_id)? else {
                return Ok((None, RowEvents::default(), HashMap::new()));
            };
            let events = repo::jmap_calendars::row_events(conn, &connection, event_id)?;
            let known = repo::jmap_calendars::calendars(conn, connection_id)?;
            Ok((Some(connection), events, known))
        })
        .await?;
    let Some((connection, state)) = connection.and_then(|connection| {
        let state = connection.event_state.clone()?;
        Some((connection, state))
    }) else {
        return Err(CoreError::Offline);
    };
    let Some((remote_id, object, current)) = events.series else {
        return Ok(None);
    };
    let current = current.ok_or_else(unreadable)?;
    let server: Map<String, Value> = serde_json::from_str(&object)?;
    let ids = calendar_ids(&server);
    let allowed = !ids.is_empty()
        && ids.iter().all(|id| {
            known
                .get(id)
                .is_some_and(repo::jmap_calendars::may_update_private)
        });
    if !allowed {
        return Ok(None);
    }
    let mut effective = server.clone();
    if alerts::takes_defaults(&server) {
        take_default_alerts(&mut effective, &ids, &known);
    }
    let in_effect = match effective.remove("alerts") {
        Some(Value::Object(in_effect)) => in_effect,
        _ => Map::new(),
    };
    Ok(Some(PerUserTarget {
        connection,
        state,
        remote_id,
        server,
        current,
        in_effect,
    }))
}

/// Sets `patch`, a change of what is the user's own in the event of
/// `target`, on its server, telling no one else (no scheduling messages),
/// and reads the event back, `what` the change. The occurrences of a
/// series go along when it takes alerts out (see
/// [`alerts::occurrences_along`]). Whether the server took it: not in an
/// event it no longer has, nor one it forbids, which stays on this device.
async fn set_per_user(
    db: &Db,
    bus: &EventBus,
    place: &Place<'_>,
    target: PerUserTarget,
    mut patch: Map<String, Value>,
    what: &str,
) -> Result<bool> {
    alerts::occurrences_along(&target.server, &mut patch);
    let arguments = json!({
        "accountId": place.remote,
        "ifInState": target.state,
        "sendSchedulingMessages": false,
        "update": {target.remote_id.as_str(): patch},
    });
    let response = match place.call(SET, arguments).await? {
        Answer::Done(response) => response,
        Answer::Failed { kind, .. } if kind == "stateMismatch" => {
            return Err(CoreError::Offline);
        }
        answer => return Err(failure(SET, answer)),
    };
    if let Some(error) = response["notUpdated"].get(&target.remote_id) {
        return match error["type"].as_str() {
            Some("notFound") => Ok(false),
            Some("forbidden") => {
                tracing::info!(
                    what,
                    reason = %reason(error),
                    "a change of an event stays on this device"
                );
                Ok(false)
            }
            _ => Err(CoreError::Jmap(reason(error))),
        };
    }
    read_back(db, bus, place, target.connection, what).await?;
    Ok(true)
}

fn unreadable() -> CoreError {
    CoreError::Jmap("the server's copy of the event can't be read".into())
}

/// Whether the server takes `patch` of its event `server`: in an event whose
/// server isn't its origin, a meeting someone else organizes, the user may
/// change only their own members (draft section 5.9), which the servers
/// leave to the client.
fn origin_takes(server: &Map<String, Value>, patch: &Map<String, Value>) -> bool {
    server.get("isOrigin") != Some(&Value::Bool(false)) || changes::per_user_only(patch, server)
}

/// What the changes of dates of the series `event_id` that failed for good
/// change of it together, now that the server has it as `server`, and as
/// `current` in iCalendar: nothing once it has them already, or no longer has
/// their dates. None when that can't be told.
fn failed_patch(
    conn: &Connection,
    event_id: i64,
    server: &Map<String, Value>,
    current: Option<&str>,
) -> Result<Option<Map<String, Value>>> {
    let (Some(row), Some(current)) = (repo::calendar::sync_row_for(conn, event_id)?, current)
    else {
        return Ok(None);
    };
    let uid = &row.ical_uid;
    let mut copy = current.to_owned();
    let dates = read_dates(repo::actions::failed_occurrences(conn, event_id)?);
    for (at, date) in dates.iter().enumerate() {
        let Some(date) = date else {
            return Ok(None);
        };
        if changed_again(date, &dates[at + 1..]) {
            continue;
        }
        copy = date.applied(&copy, uid, false).unwrap_or(copy);
    }
    Ok(match changes::edits(current, &copy, current, server, uid) {
        Ok(Edit::Patch(patch)) => Some(patch),
        _ => None,
    })
}

/// What uploading changes came to.
enum Pushed {
    /// No change was ready.
    Nothing,
    /// Changes went up, and the server took some when `taken`.
    Sent { taken: bool },
    /// The server's events changed since they synced, so the changes that
    /// were to go next didn't.
    Outdated,
}

/// A change going up in a CalendarEvent/set call: the push it is, and the
/// copy of its event that went up, as the copy it was made from in the
/// next change. With `schedule`, the server sends the scheduling messages
/// of the change (see [`schedules`]). `owed` is a change the server
/// refused to send them for, which goes without them: this app tells of
/// it by mail once the server took it (see [`crate::calendar_mail`]).
struct Sending {
    push: PendingPush,
    body: String,
    kind: SendKind,
    schedule: bool,
    owed: bool,
}

enum SendKind {
    /// A new event, without its id.
    Create(Map<String, Value>),
    /// A patch of the event `remote_id`.
    Update {
        remote_id: String,
        patch: Map<String, Value>,
    },
    /// The events of the row that the server has: `destroy` destroyed, and
    /// those also in calendars this app can't take them out of only taken
    /// out of the others, by these patches.
    Delete {
        destroy: Vec<String>,
        leave: Vec<(String, Map<String, Value>)>,
    },
}

/// What became of a change, to record.
enum Outcome {
    /// The server took the copy `body` of the event, as its event
    /// `remote_id`. What it made of it comes back with the next pull.
    Uploaded {
        push: PendingPush,
        remote_id: String,
        body: String,
    },
    /// The server's event `remote_id` has every change of the copy `body`
    /// already, and what changed there meanwhile.
    Agreed {
        push: PendingPush,
        remote_id: String,
        body: String,
    },
    Destroyed(i64),
    /// The server no longer has the event an edit went to, the one of this
    /// id: the copy of it here goes, so that the edit goes up as a new
    /// event next time, as when a pull tells of it.
    Lost(String),
    /// The event deleted here stays, as the server has it: it is also in
    /// calendars this app can't take it out of.
    Restored(i64),
    /// The event deleted here comes back, as the server changed it since.
    ChangedSince(i64, Option<String>),
    /// The event deleted here stays too, as its calendar turned read-only.
    /// The changes of its dates made before that go.
    MayNotDelete(i64, Option<String>),
    /// The server changed what an edit here changes, or lets only the
    /// organizer change it: the server's copy wins, and the edit stays as an
    /// event of its own (see [`keep_conflict_copy`]).
    Conflict(PendingPush),
    /// The user may not write to a calendar of the event any more: as with
    /// a conflict, and the changes of its dates stay in the same copy, as they
    /// can't go up either (see [`dates_give_way`]).
    MayNotChange(PendingPush),
    /// The server refused the change, which goes again next time.
    Refused(PendingPush, String),
    /// The server took a change without telling the meeting's people of
    /// it, as it refused to: this app owes them the mail.
    Owed(i64, OwedMail),
}

/// What a change needs: a call, or only what became of it recorded.
enum Plan {
    Send(Sending),
    Record(Outcome),
}

impl Sending {
    fn creation_id(&self) -> String {
        format!("n{}", self.push.row.event.id)
    }

    /// The change again, without the scheduling messages the server refused
    /// to send for it, which this app then owes.
    fn unscheduled(self) -> Self {
        Self {
            schedule: false,
            owed: true,
            ..self
        }
    }

    /// The mail this app owes for the change when the server took it
    /// without sending its scheduling messages: what this app sends of a
    /// meeting when no server tells its people, its invitation or an
    /// updated one (see [`crate::Core::tell_guests`]), and the cancellation
    /// of one made here (see [`crate::Core::delete_event`]). A guest's
    /// decline, which deleting an invitation sends from a server that
    /// schedules for them, this app sends none of.
    fn owed_mail(&self) -> Option<(i64, OwedMail)> {
        let row = &self.push.row;
        let event_id = row.event.id;
        let mail = match &self.kind {
            _ if !self.owed => return None,
            SendKind::Create(_) => OwedMail::Invitation { event_id },
            SendKind::Update { .. } => OwedMail::Update {
                event_id,
                occurrence: None,
            },
            SendKind::Delete { .. } if row.event.is_local && !row.event.attendees.is_empty() => {
                OwedMail::Cancellation(Cancelled::of(&row.event, &row.ical_uid, row.sequence))
            }
            SendKind::Delete { .. } => return None,
        };
        Some((row.event.account_id, mail))
    }

    /// About how many bytes it adds to a call.
    fn size(&self) -> usize {
        let object = match &self.kind {
            SendKind::Create(event) => event,
            SendKind::Update { patch, .. } => patch,
            SendKind::Delete { destroy, leave } => {
                let patches = leave.iter().map(|(id, patch)| {
                    id.len() + serde_json::to_string(patch).map_or(0, |json| json.len()) + 4
                });
                return destroy.iter().map(|id| id.len() + 3).sum::<usize>()
                    + patches.sum::<usize>();
            }
        };
        serde_json::to_string(object).map_or(0, |json| json.len()) + 32
    }
}

/// The change `push` makes of the server's events, or what became of it
/// when it needs no call: a new event goes up whole, an edit as what it
/// changes of the server's event (see [`changes::edits`]), and a deletion
/// as the server's events of the row destroyed, unless the server changed
/// the event meanwhile. `events` are those the server has of the row,
/// `waiting` the changes of its occurrences still to go up on their own
/// (see [`change_occurrence`]), `answers` those given to it here, and
/// `self_email` the account's address.
fn sending_of(
    push: PendingPush,
    events: RowEvents,
    waiting: &[QueuedOccurrence],
    answers: &[QueuedAnswer],
    self_email: &str,
    known: &HashMap<String, Value>,
) -> Plan {
    let row = &push.row;
    let home = std::slice::from_ref(&push.calendar.url);
    // The copy here holds the changes of occurrences still to go up, and so
    // may the server's copy an edit was made over (see
    // [`repo::calendar::set_series_copy`]). Written into the server's
    // copy as well, they are told apart from what changed meanwhile, and
    // go up on their own.
    let with_waiting = |raw: &str| {
        waiting.iter().fold(raw.to_owned(), |raw, queued| {
            queued.applied(&raw, &row.ical_uid, false).unwrap_or(raw)
        })
    };
    let base = row
        .server_raw
        .as_deref()
        .or(row.ical_raw.as_deref())
        .map(with_waiting);
    if row.deleted {
        if events.ids.is_empty() {
            return Plan::Record(Outcome::Destroyed(row.event.id));
        }
        // Its calendar may have turned read-only since the deletion. The
        // user can't take it back there, so the event comes back.
        if !all_writable(home, known) {
            return Plan::Record(Outcome::MayNotDelete(
                row.event.id,
                row.event.summary.clone(),
            ));
        }
        // Nor do the answers given here count as a change. The server may
        // have one that isn't known to have got there, as its response was
        // lost, so each is written into both copies.
        let with_answers = |raw: String| {
            answers
                .iter()
                .fold(raw, |raw, queued| with_answer(&raw, queued).unwrap_or(raw))
        };
        let changed = match (base, &events.ical) {
            (Some(base), Some(current)) => {
                let current = with_answers(with_waiting(current));
                changes::changed(&with_answers(base), &current).unwrap_or(false)
            }
            _ => false,
        };
        if changed {
            return Plan::Record(Outcome::ChangedSince(
                row.event.id,
                row.event.summary.clone(),
            ));
        }
        // An event also in calendars this app can't take it out of, as
        // those that don't show here (draft section 5: an event belongs to
        // one or more calendars), stays in them.
        let mut destroy = Vec::new();
        let mut leave = Vec::new();
        for id in events.ids {
            match events.elsewhere.iter().find(|(kept, _)| *kept == id) {
                None => destroy.push(id),
                Some((_, here)) if !here.is_empty() => {
                    let patch = here
                        .iter()
                        .map(|calendar| {
                            let path = ["calendarIds", calendar.as_str()];
                            (crate::jsconvert::patch::pointer(&path), Value::Null)
                        })
                        .collect();
                    leave.push((id, patch));
                }
                Some(_) => {}
            }
        }
        if destroy.is_empty() && leave.is_empty() {
            return Plan::Record(Outcome::Restored(row.event.id));
        }
        let server = events
            .series
            .as_ref()
            .and_then(|(_, object, _)| serde_json::from_str::<Map<String, Value>>(object).ok());
        let kind = SendKind::Delete { destroy, leave };
        return Plan::Send(Sending {
            schedule: schedules(row, &kind, server.as_ref()),
            kind,
            body: String::new(),
            push,
            owed: false,
        });
    }
    let mut body = build_put_body(row, Some(self_email).filter(|email| !email.is_empty()));
    if !push.reminders.is_empty()
        && let Some(reminding) =
            crate::calendar::edit::with_reminders(&body, &row.ical_uid, &push.reminders)
    {
        body = reminding;
    }
    // A new event the server has already, as when the answer to its
    // creation got lost, goes up as an edit of the server's.
    let Some((remote_id, object, current)) = events.series else {
        if !events.ids.is_empty() {
            let reason = "the server keeps only occurrences of the event";
            return Plan::Record(Outcome::Refused(push, reason.into()));
        }
        // One made here waits for the calendar to take events again, as only
        // this device has it.
        if !all_writable(home, known) {
            return Plan::Record(Outcome::Refused(push, READ_ONLY.into()));
        }
        // The server doesn't have the event, or no longer: it goes up anew.
        return match changes::creation(&body, &row.ical_uid) {
            Ok(mut event) => {
                event.insert(
                    "calendarIds".into(),
                    json!({ push.calendar.url.as_str(): true }),
                );
                let kind = SendKind::Create(event);
                Plan::Send(Sending {
                    schedule: schedules(row, &kind, None),
                    kind,
                    body,
                    push,
                    owed: false,
                })
            }
            Err(error) => Plan::Record(Outcome::Refused(push, error.to_string())),
        };
    };
    let Some(current) = current.as_deref().map(with_waiting) else {
        return Plan::Record(Outcome::Refused(push, unreadable().to_string()));
    };
    let server = match serde_json::from_str::<Map<String, Value>>(&object) {
        Ok(server) => server,
        Err(error) => return Plan::Record(Outcome::Refused(push, error.to_string())),
    };
    let base = base.unwrap_or_else(|| current.clone());
    match changes::edits(&base, &body, &current, &server, &row.ical_uid) {
        Ok(Edit::Patch(patch)) if patch.is_empty() => Plan::Record(Outcome::Agreed {
            push,
            remote_id,
            body,
        }),
        // An edit of a calendar that turned read-only since stays as a copy
        // too: the server would refuse it every time, and the user couldn't
        // take it back there.
        Ok(Edit::Patch(patch)) if !rights_take(&server, &patch, known) => {
            tracing::warn!(
                event_id = row.event.id,
                "the calendar of an edited event is read-only"
            );
            Plan::Record(Outcome::MayNotChange(push))
        }
        Ok(Edit::Patch(patch)) if origin_takes(&server, &patch) => {
            let kind = SendKind::Update { remote_id, patch };
            Plan::Send(Sending {
                schedule: schedules(row, &kind, Some(&server)),
                kind,
                body,
                push,
                owed: false,
            })
        }
        Ok(Edit::Patch(_)) => {
            tracing::warn!(
                event_id = row.event.id,
                "the server lets only the organizer change this meeting"
            );
            Plan::Record(Outcome::Conflict(push))
        }
        Ok(Edit::Conflict) if !all_writable(&calendar_ids(&server), known) => {
            Plan::Record(Outcome::MayNotChange(push))
        }
        Ok(Edit::Conflict) => Plan::Record(Outcome::Conflict(push)),
        Err(error) => Plan::Record(Outcome::Refused(push, error.to_string())),
    }
}

/// Whether the server is to send the scheduling messages of `kind`, a
/// change of the event of `row`, which the server has as `server`, none
/// for a new one (draft section 5.9.2): as was decided when the change was
/// made (see [`crate::event_edit::server_schedules`]), for a meeting, one
/// with guests before or after it, and for what its people hear of, not
/// the user's own members alone. A deletion that leaves the event in
/// calendars this app can't take it out of tells no one, and neither does
/// one of a meeting its organizer cancelled, as CalDAV's Schedule-Reply: F
/// (RFC 6638 section 8.1).
fn schedules(row: &SyncRow, kind: &SendKind, server: Option<&Map<String, Value>>) -> bool {
    let organizer = row
        .event
        .organizer
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let guests_here = row
        .event
        .attendees
        .iter()
        .any(|guest| !guest.email.trim().eq_ignore_ascii_case(organizer));
    row.server_schedules
        && match kind {
            SendKind::Create(event) => has_guests(event),
            SendKind::Update { patch, .. } => {
                !changes::per_user_only(patch, server.unwrap_or(&Map::new()))
                    && (guests_here || server.is_some_and(has_guests))
            }
            SendKind::Delete { leave, .. } => {
                leave.is_empty()
                    && server.is_some_and(|server| {
                        has_guests(server)
                            && server.get("status").and_then(Value::as_str) != Some("cancelled")
                    })
            }
        }
}

/// Whether the JSCalendar event `event` has guests: participants other
/// than its owners.
fn has_guests(event: &Map<String, Value>) -> bool {
    event
        .get("participants")
        .and_then(Value::as_object)
        .is_some_and(|participants| {
            participants
                .values()
                .any(|participant| participant.pointer("/roles/owner") != Some(&Value::Bool(true)))
        })
}

/// The result of a change in the answer to a CalendarEvent/set call: what
/// the server set beyond the change, or its SetError, null when the answer
/// leaves the change out. A deletion is the first of its events that
/// didn't go, other than those the server no longer had.
fn result(response: &Value, sending: &Sending) -> std::result::Result<Value, Value> {
    let (done, failed, key) = match &sending.kind {
        SendKind::Create(_) => ("created", "notCreated", sending.creation_id()),
        SendKind::Update { remote_id, .. } => ("updated", "notUpdated", remote_id.clone()),
        SendKind::Delete { destroy, leave } => {
            let destroyed = strings(&response["destroyed"]);
            let gone = |id: &String, failed: &str, done: bool| match response[failed].get(id) {
                Some(error) if error["type"] != "notFound" => Err(error.clone()),
                Some(_) => Ok(()),
                None if done => Ok(()),
                None => Err(Value::Null),
            };
            for id in destroy {
                gone(id, "notDestroyed", destroyed.contains(id))?;
            }
            for (id, _) in leave {
                gone(id, "notUpdated", response["updated"].get(id).is_some())?;
            }
            return Ok(Value::Null);
        }
    };
    if let Some(error) = response[failed].get(&key) {
        return Err(error.clone());
    }
    match &response[done] {
        Value::Object(done) => done.get(&key).cloned().ok_or(Value::Null),
        _ => Err(Value::Null),
    }
}

/// What a change the server took comes to.
fn taken_outcome(sending: Sending, server: &Value) -> Option<Outcome> {
    let Sending {
        push, body, kind, ..
    } = sending;
    let remote_id = match kind {
        // One left in calendars this app can't take it out of stays as the
        // server has it, and the next pull takes it where it is now.
        SendKind::Delete { leave, .. } if !leave.is_empty() => {
            return Some(Outcome::Restored(push.row.event.id));
        }
        SendKind::Delete { .. } => return Some(Outcome::Destroyed(push.row.event.id)),
        SendKind::Update { remote_id, .. } => remote_id,
        // Without its id the event can't be told apart. The next sync
        // brings it, and its UID links it to the event here.
        SendKind::Create(_) => match server["id"].as_str() {
            Some(id) => id.to_owned(),
            None => {
                tracing::warn!(
                    event = push.row.event.id,
                    "the server created an event without telling its id"
                );
                return None;
            }
        },
    };
    Some(Outcome::Uploaded {
        push,
        remote_id,
        body,
    })
}

/// A new event, `kind`, that the server refused for vendor members it
/// doesn't take, such as Cyrus, without them: members of the event itself
/// with a colon in their names, rather than paths into it, such as an
/// override's, whose keys are times.
fn adapted(kind: &SendKind, error: &Value) -> Option<SendKind> {
    let SendKind::Create(event) = kind else {
        return None;
    };
    if error["type"] != "invalidProperties" {
        return None;
    }
    let properties = strings(&error["properties"]);
    let vendor = |property: &String| {
        property.contains(':') && !property.contains('/') && event.contains_key(property)
    };
    if properties.is_empty() || !properties.iter().all(vendor) {
        return None;
    }
    let mut event = event.clone();
    for property in &properties {
        event.remove(property);
    }
    Some(SendKind::Create(event))
}

/// Why a new event stays here while its calendar takes none.
const READ_ONLY: &str = "the calendar is read-only";

/// Whether the user may write events in each of the calendars `ids`, as
/// `known` has the server's calendars: a change of an event takes the right
/// in all it is in (draft section 4). The server tells of one not known here.
fn all_writable(ids: &[String], known: &HashMap<String, Value>) -> bool {
    ids.iter()
        .all(|id| known.get(id).is_none_or(repo::jmap_calendars::writable))
}

/// Whether the rights in the calendars of the server's event `server` let
/// `patch` change it: where the user may not write events, only what is
/// theirs alone may change, when `mayUpdatePrivate` allows that.
fn rights_take(
    server: &Map<String, Value>,
    patch: &Map<String, Value>,
    known: &HashMap<String, Value>,
) -> bool {
    let ids = calendar_ids(server);
    all_writable(&ids, known)
        || changes::per_user_only(patch, server)
            && ids.iter().all(|id| {
                known
                    .get(id)
                    .is_none_or(repo::jmap_calendars::may_update_private)
            })
}

/// What became of a change the server refused with SetError `error`.
fn refusal(sending: Sending, error: &Value) -> Outcome {
    match (&sending.kind, error["type"].as_str()) {
        // The server deleted the event the edit goes to.
        (SendKind::Update { remote_id, .. }, Some("notFound")) => Outcome::Lost(remote_id.clone()),
        _ => Outcome::Refused(sending.push, reason(error)),
    }
}

/// Whether a change the server refused with SetError `error`, asked to send
/// its scheduling messages, may go again without them: after any refusal
/// but notFound, for an event the server no longer has. Not after an answer
/// that leaves the change out (a null `error`), as a new event may have
/// gone up then. A change refused for what it is, not for its messages, is
/// refused again and recorded so.
fn unscheduled_may_go(error: &Value) -> bool {
    error.is_object() && error["type"] != "notFound"
}

/// What a refusal of a change shows: the server's description of its
/// SetError, or else its type.
fn reason(error: &Value) -> String {
    error["description"]
        .as_str()
        .filter(|description| !description.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            error["type"]
                .as_str()
                .map(|kind| format!("{}{kind}", client::REFUSED_CHANGE))
        })
        .unwrap_or_else(|| "the server didn't answer for the change".into())
}

/// Records that the server has the copy `body` of the event of `push`, as
/// its event `remote_id`: the row is no longer pending unless it changed
/// meanwhile (see [`repo::calendar::clear_dirty_set_etag`]), and reminders
/// chosen for a new event went up with it.
fn uploaded(conn: &Connection, push: &PendingPush, remote_id: &str, body: &str) -> Result<()> {
    let event_id = push.row.event.id;
    repo::calendar::clear_dirty_set_etag(
        conn,
        event_id,
        push.row.sequence,
        push.calendar.id,
        remote_id,
        None,
        body,
    )?;
    if let Some(chosen) = push.carried_choice() {
        repo::event_reminders::chosen_reached_server(conn, event_id, chosen, false)?;
    }
    Ok(())
}

struct Source<'a> {
    db: &'a Db,
    bus: &'a EventBus,
    place: &'a Place<'a>,
    page: Page,
    connection: JmapConnection,
}

impl<'a> Source<'a> {
    fn new(
        db: &'a Db,
        bus: &'a EventBus,
        place: &'a Place<'a>,
        connection: JmapConnection,
    ) -> Self {
        Self {
            db,
            bus,
            place,
            page: Page::of(place.c),
            connection,
        }
    }

    /// Reads the connection again, for the states the last pull stored.
    /// False when it is gone.
    async fn reload(&mut self) -> Result<bool> {
        let connection_id = self.connection.id;
        let connection = self
            .db
            .read(move |conn| repo::jmap_calendars::get(conn, connection_id))
            .await?;
        match connection {
            Some(connection) => {
                self.connection = connection;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Uploads `pushes`, as many to a CalendarEvent/set call as the server
    /// takes (see [`set_limits`]), but those `tried` already. Changes of
    /// the server's events go in the state the events last synced to, or
    /// the one the call before left, so that one changed meanwhile isn't
    /// overwritten. A change the server refuses waits for the next sync,
    /// and the first refusal shows in Settings as CalDAV's do.
    async fn push(
        &self,
        bus: &EventBus,
        pushes: &[PendingPush],
        self_email: &str,
        tried: &mut HashSet<i64>,
        synced: &mut Synced,
    ) -> Result<Pushed> {
        let mut state = self.connection.event_state.clone();
        let (limit, budget) = set_limits(self.place.c);
        let mut pushed = Pushed::Nothing;
        let untried = pushes
            .iter()
            .filter(|push| !tried.contains(&push.row.event.id))
            .collect::<Vec<_>>();
        for window in untried.chunks(limit) {
            let ids = window
                .iter()
                .map(|push| push.row.event.id)
                .collect::<Vec<_>>();
            let connection = self.connection.clone();
            // The rows as they are now: an edit made meanwhile goes up as
            // well, and a pull may have linked a new event to the server's.
            // The calendars come along for what the user may change in each,
            // as the pull before this brought them.
            let (rows, occurrences, answers, known) = self
                .db
                .read(move |conn| {
                    let mut rows = Vec::new();
                    for id in ids {
                        rows.push(repo::jmap_calendars::pending_row(conn, &connection, id)?);
                    }
                    // A deletion alone looks at the answers (see `sending_of`).
                    let mut answers = Vec::new();
                    for (row, _) in rows.iter().flatten() {
                        if row.deleted {
                            answers.extend(repo::actions::answers_to(conn, row.event.id)?);
                        }
                    }
                    let occurrences =
                        repo::actions::waiting_occurrences(conn, connection.account_id)?;
                    let known = repo::jmap_calendars::calendars(conn, connection.id)?;
                    Ok((rows, occurrences, answers, known))
                })
                .await?;
            let occurrences = occurrences
                .into_iter()
                .filter_map(|payload| serde_json::from_value::<QueuedOccurrence>(payload).ok())
                .collect::<Vec<_>>();
            let answers = answers
                .into_iter()
                .filter_map(|payload| serde_json::from_value::<QueuedAnswer>(payload).ok())
                .collect::<Vec<_>>();
            let mut outcomes = Vec::new();
            let mut sending = Vec::new();
            for (push, row) in window.iter().zip(rows) {
                tried.insert(push.row.event.id);
                let Some((row, events)) = row else {
                    continue;
                };
                let waiting = occurrences
                    .iter()
                    .filter(|queued| queued.event_id == row.event.id)
                    .cloned()
                    .collect::<Vec<_>>();
                let answers = answers
                    .iter()
                    .filter(|queued| queued.event_id == row.event.id)
                    .cloned()
                    .collect::<Vec<_>>();
                let push = PendingPush {
                    row,
                    ..(*push).clone()
                };
                match sending_of(push, events, &waiting, &answers, self_email, &known) {
                    Plan::Send(item) => sending.push(item),
                    Plan::Record(outcome) => outcomes.push(outcome),
                }
            }
            let mut taken = false;
            // Last first, to take them from the end in order.
            let mut rest = sending;
            rest.reverse();
            // Once the server turned a call down whole, each change goes
            // alone, so that one it can't take holds up no other. Changes
            // whose scheduling messages the server sends go in calls apart.
            let mut alone = false;
            while !rest.is_empty() {
                let mut call: Vec<Sending> = Vec::new();
                let mut size = 0;
                while let Some(item) = rest.pop() {
                    let item_size = item.size();
                    let apart = call
                        .first()
                        .is_some_and(|first| first.schedule != item.schedule);
                    if !call.is_empty() && (alone || apart || size + item_size > budget) {
                        rest.push(item);
                        break;
                    }
                    size += item_size;
                    call.push(item);
                }
                // New events can't overwrite anything, so only changes of
                // the server's events wait for the state they synced to.
                let guarded = call
                    .iter()
                    .any(|item| !matches!(item.kind, SendKind::Create(_)));
                let answer = match (guarded, &state) {
                    (true, None) => Ok(SetAnswer::Outdated),
                    (true, Some(held)) => self.set(&call, Some(held.as_str())).await,
                    (false, _) => self.set(&call, None).await,
                };
                let answer = match answer {
                    Ok(SetAnswer::Done(answer)) => answer,
                    Ok(SetAnswer::Outdated) => {
                        // What of this call went up comes back with the
                        // next pull, and the rest goes again over the events
                        // as it brings them.
                        for item in call.iter().chain(&rest) {
                            tried.remove(&item.push.row.event.id);
                        }
                        self.record(bus, outcomes, synced).await?;
                        return Ok(Pushed::Outdated);
                    }
                    Ok(SetAnswer::Refused { reason, split }) => {
                        if split && call.len() > 1 {
                            alone = true;
                            rest.extend(call.into_iter().rev());
                        } else if self.place.mails && call.iter().all(|item| item.schedule) {
                            // A server that won't send the scheduling
                            // messages may take the changes without them,
                            // and this app tells of them then.
                            rest.extend(call.into_iter().rev().map(Sending::unscheduled));
                        } else {
                            outcomes.extend(
                                call.into_iter()
                                    .map(|item| Outcome::Refused(item.push, reason.clone())),
                            );
                        }
                        continue;
                    }
                    Err(error) => {
                        // What the server took before stays recorded.
                        self.record(bus, outcomes, synced).await?;
                        return Err(error);
                    }
                };
                state = state_after(&answer, state.as_deref(), guarded);
                let mut again = Vec::new();
                for item in call {
                    match result(&answer, &item) {
                        Ok(server) => {
                            taken = true;
                            if let Some((account_id, mail)) = item.owed_mail() {
                                outcomes.push(Outcome::Owed(account_id, mail));
                            }
                            outcomes.extend(taken_outcome(item, &server));
                        }
                        // New events a server refused for members it
                        // doesn't take, such as Cyrus for those of other
                        // vendors, go next without them, and a change it
                        // refused to send the scheduling messages of, as
                        // for a guest it can't reach (noSupportedScheduleMethods),
                        // goes without them.
                        Err(error) => match adapted(&item.kind, &error) {
                            Some(kind) => again.push(Sending { kind, ..item }),
                            None if item.schedule
                                && self.place.mails
                                && unscheduled_may_go(&error) =>
                            {
                                again.push(item.unscheduled());
                            }
                            None => outcomes.push(refusal(item, &error)),
                        },
                    }
                }
                rest.extend(again.into_iter().rev());
            }
            self.record(bus, outcomes, synced).await?;
            pushed = match pushed {
                Pushed::Sent { taken: before } => Pushed::Sent {
                    taken: before || taken,
                },
                _ => Pushed::Sent { taken },
            };
        }
        Ok(pushed)
    }

    /// Sends a CalendarEvent/set call of `sending`, in `state` when given.
    /// The server sends the scheduling messages of the changes when they
    /// are to (see [`Sending`]), which all of them in a call are or none.
    async fn set(&self, sending: &[Sending], state: Option<&str>) -> Result<SetAnswer> {
        let schedule = sending.first().is_some_and(|item| item.schedule);
        let mut create = Map::new();
        let mut update = Map::new();
        let mut destroy = Vec::new();
        for item in sending {
            match &item.kind {
                SendKind::Create(event) => {
                    create.insert(item.creation_id(), Value::Object(event.clone()));
                }
                SendKind::Update { remote_id, patch } => {
                    update.insert(remote_id.clone(), Value::Object(patch.clone()));
                }
                SendKind::Delete {
                    destroy: ids,
                    leave,
                } => {
                    destroy.extend(ids.iter().cloned().map(Value::String));
                    for (id, patch) in leave {
                        update.insert(id.clone(), Value::Object(patch.clone()));
                    }
                }
            }
        }
        let mut arguments =
            json!({"accountId": self.place.remote, "sendSchedulingMessages": schedule});
        if let Some(state) = state {
            arguments["ifInState"] = state.into();
        }
        if !create.is_empty() {
            arguments["create"] = Value::Object(create);
        }
        if !update.is_empty() {
            arguments["update"] = Value::Object(update);
        }
        if !destroy.is_empty() {
            arguments["destroy"] = Value::Array(destroy);
        }
        set_answer(SET, self.place.call(SET, arguments).await?)
    }

    /// Records what became of changes, and tells of those that conflicted.
    async fn record(
        &self,
        bus: &EventBus,
        outcomes: Vec<Outcome>,
        synced: &mut Synced,
    ) -> Result<()> {
        let mut recorded = Vec::new();
        for outcome in outcomes {
            match outcome {
                Outcome::Refused(push, reason) => {
                    tracing::warn!(
                        event_id = push.row.event.id,
                        %reason,
                        "the server refused a change of an event"
                    );
                    synced
                        .calendar_error
                        .get_or_insert_with(|| push_failure(&push, &reason));
                }
                outcome => recorded.push(outcome),
            }
        }
        if recorded.is_empty() {
            return Ok(());
        }
        let connection = self.connection.clone();
        let (conflicts, deleted, owed) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut conflicts = Vec::new();
                let mut deleted = Vec::new();
                let mut owed = false;
                for outcome in recorded {
                    match outcome {
                        Outcome::Owed(account_id, mail) => {
                            crate::calendar_mail::owe(&tx, account_id, &mail)?;
                            owed = true;
                        }
                        Outcome::Uploaded {
                            push,
                            remote_id,
                            body,
                        } => uploaded(&tx, &push, &remote_id, &body)?,
                        Outcome::Agreed {
                            push,
                            remote_id,
                            body,
                        } => {
                            uploaded(&tx, &push, &remote_id, &body)?;
                            // Nothing comes back to read, so the copy here
                            // takes what changed there meanwhile now.
                            deleted.extend(repo::jmap_calendars::settle_row(
                                &tx,
                                &connection,
                                push.row.event.id,
                            )?);
                        }
                        Outcome::Destroyed(event_id) => {
                            repo::calendar::deleted_on_server(&tx, event_id)?;
                        }
                        Outcome::Lost(remote_id) => {
                            repo::jmap_calendars::lost(&tx, connection.id, &remote_id)?;
                        }
                        Outcome::Restored(event_id) => {
                            deleted.extend(repo::jmap_calendars::take_server_copy(
                                &tx,
                                &connection,
                                event_id,
                            )?);
                        }
                        Outcome::ChangedSince(event_id, summary) => {
                            deleted.extend(repo::jmap_calendars::take_server_copy(
                                &tx,
                                &connection,
                                event_id,
                            )?);
                            conflicts.push((event_id, summary, false));
                        }
                        Outcome::MayNotDelete(event_id, summary) => {
                            repo::actions::end_occurrences(&tx, event_id)?;
                            deleted.extend(repo::jmap_calendars::take_server_copy(
                                &tx,
                                &connection,
                                event_id,
                            )?);
                            conflicts.push((event_id, summary, false));
                        }
                        Outcome::Conflict(push) => {
                            keep_conflict_copy(&tx, &push.row)?;
                            let event_id = push.row.event.id;
                            deleted.extend(repo::jmap_calendars::take_server_copy(
                                &tx,
                                &connection,
                                event_id,
                            )?);
                            crate::caldav::gone_dates::kept_with_series(&tx, event_id)?;
                            conflicts.push((event_id, push.row.event.summary, true));
                        }
                        Outcome::MayNotChange(mut push) => {
                            end_dates(&tx, &mut push.row, None)?;
                            keep_conflict_copy(&tx, &push.row)?;
                            let event_id = push.row.event.id;
                            deleted.extend(repo::jmap_calendars::take_server_copy(
                                &tx,
                                &connection,
                                event_id,
                            )?);
                            conflicts.push((event_id, push.row.event.summary, true));
                        }
                        Outcome::Refused(..) => {}
                    }
                }
                tx.commit()?;
                Ok((conflicts, deleted, owed))
            })
            .await?;
        if owed {
            bus.emit(CoreEvent::CalendarMailOwed);
        }
        gone_dates::tell_deleted(bus, deleted);
        for (event_id, summary, kept) in conflicts {
            bus.emit(CoreEvent::CalendarConflict {
                event_id,
                summary,
                kept,
            });
        }
        synced.changed = true;
        Ok(())
    }

    /// Gives the series whose changed or deleted dates failed for good the
    /// server's copy back where the user may not make those changes (see
    /// [`give_dates_back`]): no later one there would make up for them. Those
    /// that change nothing of the server's any more end too. Whether there
    /// were any.
    async fn give_failed_dates_back(&self, bus: &EventBus) -> Result<bool> {
        let connection_id = self.connection.id;
        // Most syncs find none, and need no write.
        let failed = self
            .db
            .read(move |conn| repo::actions::events_with_failed_occurrences(conn, connection_id))
            .await?;
        if failed.is_empty() {
            return Ok(false);
        }
        let connection = self.connection.clone();
        let (given, deleted, settled) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let known = repo::jmap_calendars::calendars(&tx, connection_id)?;
                let mut given = Vec::new();
                let mut deleted = Vec::new();
                let mut settled = false;
                // Read again, as another change of a date may wait by now.
                for event_id in repo::actions::events_with_failed_occurrences(&tx, connection_id)? {
                    let events = repo::jmap_calendars::row_events(&tx, &connection, event_id)?;
                    let Some((_, object, current)) = events.series else {
                        continue;
                    };
                    let server: Map<String, Value> = serde_json::from_str(&object)?;
                    let writable = all_writable(&calendar_ids(&server), &known);
                    match failed_patch(&tx, event_id, &server, current.as_deref())? {
                        // They end without a word, like ones that wait.
                        Some(patch) if patch.is_empty() => {
                            let Some(mut row) = repo::calendar::sync_row_for(&tx, event_id)? else {
                                continue;
                            };
                            if end_dates(&tx, &mut row, current.as_deref())?.any {
                                deleted.extend(repo::jmap_calendars::take_server_copy(
                                    &tx,
                                    &connection,
                                    event_id,
                                )?);
                                settled = true;
                            }
                        }
                        patch
                            if !writable
                                || patch
                                    .as_ref()
                                    .is_some_and(|patch| !origin_takes(&server, patch)) =>
                        {
                            given.extend(give_dates_back(&tx, &connection, event_id)?);
                        }
                        _ => {}
                    }
                }
                tx.commit()?;
                Ok((given, deleted, settled))
            })
            .await?;
        let any = settled || !given.is_empty();
        gone_dates::tell_deleted(bus, deleted);
        for given in given {
            given.tell(bus);
        }
        Ok(any)
    }

    /// Brings the calendars and their events up to date with the server.
    async fn pull(&self) -> Result<Synced> {
        let mut synced = Synced::default();
        let (Some(calendar_state), Some(event_state)) = (
            self.connection.calendar_state.clone(),
            self.connection.event_state.clone(),
        ) else {
            // The first sync, or one after a listing that didn't finish,
            // lists everything.
            let (put, _) = self
                .store_calendars(self.list_calendars().await?, true)
                .await?;
            synced.changed = put.changed;
            let known = self.known_calendars().await?;
            synced.changed |= self.list_events(&known).await?;
            return Ok(synced);
        };
        // One request asks for the changes of both, again with fewer of
        // them when their objects are too large to send at once, and whom the
        // server schedules for, which a shared account's server says otherwise
        // (see [`scheduling`]).
        let mut answers = loop {
            let mut calls = self.change_calls(&CALENDARS, &calendar_state, 0);
            calls.extend(self.change_calls(&EVENTS, &event_state, 3));
            if !self.place.shared {
                calls.push(identities_call(&self.place.remote));
            }
            let answers = self.place.calls(calls).await?;
            if !self.page.smaller_after(gets_of_changes(&answers)) {
                break answers.into_iter();
            }
        };
        let calendars = read_changes(&CALENDARS, &mut answers)?;
        let events = read_changes(&EVENTS, &mut answers)?;
        if let Some(identities) = answers.next() {
            self.keep_scheduling(identities).await?;
        }
        let (put, widened) = match calendars {
            Some(calendars) if !calendars.more => self.store_calendars(calendars, false).await?,
            // Calendars are few, so any doubt lists them again.
            _ => {
                self.store_calendars(self.list_calendars().await?, true)
                    .await?
            }
        };
        synced.changed = put.changed;
        let known = self.known_calendars().await?;
        let events = match events {
            // No change of events tells of those of a calendar that came
            // here with them (see `store_calendars`).
            Some(events) if !widened => events,
            _ => {
                synced.changed |= self.list_events(&known).await?;
                return Ok(synced);
            }
        };
        if !put.new_defaults.is_empty() {
            synced.changed |= self.take_new_defaults(&put.new_defaults, &known).await?;
        }
        if !self
            .follow_events(event_state, events, &known, &mut synced)
            .await?
        {
            synced.changed |= self.list_events(&known).await?;
        }
        Ok(synced)
    }

    /// Keeps whom the server schedules for, by its answer `identities` to
    /// [`identities_call`], when that changed, as once an administrator turns
    /// scheduling on. One that fails to say leaves what it last said.
    async fn keep_scheduling(&self, identities: Answer) -> Result<()> {
        let said = match scheduling_of(identities) {
            Ok(said) => said,
            Err(error) => {
                tracing::debug!(%error, "calendars came without whom their server schedules for");
                return Ok(());
            }
        };
        let connection_id = self.connection.id;
        let kept = self
            .db
            .read(move |conn| repo::caldav::scheduling(conn, connection_id))
            .await?;
        if kept.is_some_and(|(kept, _)| kept == said) {
            return Ok(());
        }
        self.db
            .write(move |conn| {
                if let Some(connection) = repo::caldav::get_connection(conn, connection_id)? {
                    repo::caldav::set_scheduling(conn, &connection, &said, now_ms())?;
                }
                Ok(())
            })
            .await
    }

    /// A /changes call of `kind` since `since` and gets of what it created
    /// and updated, to go at position `first` of a request.
    fn change_calls(&self, kind: &Kind, since: &str, first: usize) -> Vec<(&'static str, Value)> {
        methods::change_calls(kind, &self.place.remote, self.page.get(), since, first)
    }

    /// Every calendar of the account, as changes that leave none out.
    async fn list_calendars(&self) -> Result<Changes> {
        let get = json!({
            "accountId": self.place.remote, "ids": null, "properties": CALENDARS.properties,
        });
        let response = done(self.place.call(CALENDARS.get, get).await?, CALENDARS.get)?;
        Ok(Changes {
            state: text(&response, "state", CALENDARS.get)?,
            objects: list(response),
            created: HashSet::new(),
            destroyed: Vec::new(),
            more: false,
        })
    }

    /// Stores changed calendars, or with `listed`, every one there is.
    /// Returns what that changed, and whether a calendar came here with
    /// events that no change of events tells of: any but one just created,
    /// such as one the user subscribed to again, or one shared with them.
    async fn store_calendars(
        &self,
        calendars: Changes,
        listed: bool,
    ) -> Result<(CalendarsPut, bool)> {
        let Changes {
            objects,
            created,
            destroyed,
            state,
            ..
        } = calendars;
        let connection = self.connection.clone();
        let shared = self.place.shared;
        let (mut put, widened) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let removed = if listed {
                    Removed::Unlisted
                } else {
                    Removed::Destroyed(&destroyed)
                };
                let put = repo::jmap_calendars::put_calendars(&tx, &connection, &objects, removed)?;
                if shared {
                    repo::jmap_calendars::mark_shared_in(&tx, connection.id)?;
                }
                repo::jmap_calendars::set_calendar_state(&tx, connection.id, &state)?;
                // A listing finds those events, and until one finishes, the
                // syncs after list them again.
                let widened = !put.arrived.is_subset(&created);
                if widened {
                    repo::jmap_calendars::set_event_state(&tx, connection.id, None)?;
                }
                tx.commit()?;
                Ok((put, widened))
            })
            .await?;
        gone_dates::tell_deleted(self.bus, std::mem::take(&mut put.deleted));
        Ok((put, widened))
    }

    /// The calendars of the server, as stored.
    async fn known_calendars(&self) -> Result<HashMap<String, Value>> {
        let connection_id = self.connection.id;
        self.db
            .read(move |conn| repo::jmap_calendars::calendars(conn, connection_id))
            .await
    }

    /// Converts again the events that take the default alerts of
    /// `calendars`, which changed. Whether an event reads differently.
    async fn take_new_defaults(
        &self,
        calendars: &HashSet<String>,
        known: &HashMap<String, Value>,
    ) -> Result<bool> {
        let (connection_id, ids) = (self.connection.id, calendars.clone());
        let objects = self
            .db
            .read(move |conn| repo::jmap_calendars::taking_defaults(conn, connection_id, &ids))
            .await?;
        let mut changed = false;
        for chunk in objects.chunks(PAGE) {
            let events = chunk
                .iter()
                .filter_map(|object| serde_json::from_str(object).ok())
                .collect();
            changed |= self
                .store_events(prepare_all(events, known), Vec::new(), None, false)
                .await?
                .changed;
        }
        Ok(changed)
    }

    /// Applies changes of events since `since`, and follows those after
    /// them while the server has more. Returns false when the server can't
    /// tell the changes any more.
    async fn follow_events(
        &self,
        mut since: String,
        mut changes: Changes,
        known: &HashMap<String, Value>,
        synced: &mut Synced,
    ) -> Result<bool> {
        for _ in 0..MAX_CHANGE_PAGES {
            let Changes {
                objects,
                destroyed,
                state,
                more,
                ..
            } = changes;
            let settled = self
                .store_events(
                    prepare_all(objects, known),
                    destroyed,
                    Some(state.clone()),
                    true,
                )
                .await?;
            synced.changed |= settled.changed;
            synced.add_new_events(settled.added);
            if !more {
                return Ok(true);
            }
            if state == since {
                return Err(CoreError::Jmap(
                    "CalendarEvent/changes did not advance its state while reporting more changes"
                        .into(),
                ));
            }
            since = state;
            let mut answers = loop {
                let calls = self.change_calls(&EVENTS, &since, 0);
                let answers = self.place.calls(calls).await?;
                if !self.page.smaller_after(gets_of_changes(&answers)) {
                    break answers.into_iter();
                }
            };
            changes = match read_changes(&EVENTS, &mut answers)? {
                Some(changes) => changes,
                None => return Ok(false),
            };
        }
        Err(CoreError::Jmap(
            "CalendarEvent/changes exceeded the pagination safety limit".into(),
        ))
    }

    /// Lists every event in pages, and removes those the server no longer
    /// has. The state is read first, so changes made while paging come
    /// next time. Events that come or go meanwhile move the pages after
    /// them, so the listing starts over when it finds some did. Positions
    /// aren't checked, as Cyrus answers 0 for every page of a query
    /// without a filter. A page whose events are too large to send at once
    /// comes again with fewer (see [`Page`]).
    async fn list_events(&self, known: &HashMap<String, Value>) -> Result<bool> {
        let remote = &self.place.remote;
        let mut changed = false;
        'restart: for _ in 0..MAX_LISTING_RESTARTS {
            let mut listed: Vec<String> = Vec::new();
            let mut state: Option<String> = None;
            let mut query_state: Option<String> = None;
            let mut expected_total: Option<u64> = None;
            loop {
                let position = listed.len();
                let mut calls = Vec::new();
                if state.is_none() {
                    calls.push((EVENTS.get, json!({"accountId": remote, "ids": []})));
                }
                let query = format!("c{}", calls.len());
                calls.push((
                    QUERY,
                    json!({
                        "accountId": remote, "position": position,
                        "limit": self.page.get(),
                        "calculateTotal": true,
                    }),
                ));
                calls.push((
                    EVENTS.get,
                    json!({
                        "accountId": remote,
                        "#ids": {"resultOf": query, "name": QUERY, "path": "/ids"},
                    }),
                ));
                let answers = self.place.calls(calls).await?;
                // The state read with the first page stays, as it was read
                // before the page.
                let too_large = self.page.smaller_after(answers.last());
                let mut answers = answers.into_iter();
                let mut answer = || answers.next().expect("calls answers every call");
                if state.is_none() {
                    let response = done(answer(), EVENTS.get)?;
                    state = Some(text(&response, "state", EVENTS.get)?);
                }
                if too_large {
                    continue;
                }
                let response = done(answer(), QUERY)?;
                let events = objects(answer(), EVENTS.get)?;
                let page_state = text(&response, "queryState", QUERY)?;
                let total = response["total"].as_u64().ok_or_else(|| {
                    CoreError::Jmap(format!("{QUERY} omitted its requested total"))
                })?;
                let ids = strings(&response["ids"]);
                if expected_total.is_some_and(|known| known != total)
                    || (ids.is_empty() && (position as u64) < total)
                {
                    continue 'restart;
                }
                if query_state
                    .as_ref()
                    .is_some_and(|known| known != &page_state)
                {
                    let since = state.as_deref().expect("read with the first page");
                    if self.events_came_or_went(since).await? {
                        continue 'restart;
                    }
                }
                query_state = Some(page_state);
                expected_total.get_or_insert(total);
                listed.extend(ids);
                changed |= self
                    .store_events(prepare_all(events, known), Vec::new(), None, false)
                    .await?
                    .changed;
                if (listed.len() as u64) < total {
                    continue;
                }
                let listed = listed.into_iter().collect::<HashSet<_>>();
                if listed.len() as u64 != total {
                    continue 'restart;
                }
                let state = state.take().expect("read with the first page");
                let connection = self.connection.clone();
                let pruned = self
                    .db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let mut settled = repo::jmap_calendars::prune(&tx, &connection, &listed)?;
                        repo::jmap_calendars::set_event_state(&tx, connection.id, Some(&state))?;
                        // Events a switch from CalDAV handed over that no
                        // listed event took are gone from the server.
                        let (gone, deleted) =
                            repo::jmap_calendars::settle_switched(&tx, connection.id)?;
                        tx.commit()?;
                        settled.changed |= gone;
                        settled.deleted.extend(deleted);
                        Ok(settled)
                    })
                    .await?;
                gone_dates::tell_deleted(self.bus, pruned.deleted);
                return Ok(changed || pruned.changed);
            }
        }
        Err(CoreError::Jmap(format!(
            "{QUERY} results changed repeatedly while paging; retrying later"
        )))
    }

    /// Whether events came or went since `since`. Changes of events alone
    /// leave the pages of a listing as they were, as do the new states
    /// Cyrus gives events whose alerts it schedules, with no change of
    /// them to tell.
    async fn events_came_or_went(&self, since: &str) -> Result<bool> {
        // No objects come, so a page made smaller for those doesn't matter.
        let most = methods::page_size(self.place.c);
        let changes = json!({
            "accountId": self.place.remote, "sinceState": since, "maxChanges": most,
        });
        Ok(match self.place.call(EVENTS.changes, changes).await? {
            Answer::Done(changes) => {
                changes["hasMoreChanges"].as_bool() == Some(true)
                    || !strings(&changes["created"]).is_empty()
                    || !strings(&changes["destroyed"]).is_empty()
            }
            Answer::Failed { .. } => true,
        })
    }

    /// Stores events the server sent and removes those it destroyed, and
    /// records `state` with them. With `notify`, the events that show for
    /// the first time are told of.
    async fn store_events(
        &self,
        events: Vec<StoredEvent>,
        destroyed: Vec<String>,
        state: Option<String>,
        notify: bool,
    ) -> Result<Settled> {
        if events.is_empty() && destroyed.is_empty() && state.is_none() {
            return Ok(Settled::default());
        }
        let connection = self.connection.clone();
        let mut settled = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let settled = repo::jmap_calendars::put_events(
                    &tx,
                    &connection,
                    &events,
                    &destroyed,
                    notify,
                )?;
                if let Some(state) = &state {
                    repo::jmap_calendars::set_event_state(&tx, connection.id, Some(state))?;
                }
                tx.commit()?;
                Ok(settled)
            })
            .await?;
        gone_dates::tell_deleted(self.bus, std::mem::take(&mut settled.deleted));
        Ok(settled)
    }
}

fn prepare_all(objects: Vec<Value>, known: &HashMap<String, Value>) -> Vec<StoredEvent> {
    objects
        .into_iter()
        .filter_map(|object| prepare(object, known))
        .collect()
}

/// An event the server sent, with the iCalendar it converts to. `known`
/// are the server's calendars, whose default alerts it may take. None when
/// it has no id or UID.
fn prepare(object: Value, known: &HashMap<String, Value>) -> Option<StoredEvent> {
    let Value::Object(mut event) = object else {
        return None;
    };
    let remote_id = event.get("id").and_then(Value::as_str)?.to_owned();
    let Some(uid) = event.get("uid").and_then(Value::as_str).map(str::to_owned) else {
        tracing::warn!(event = %remote_id, "a JMAP calendar event has no UID");
        return None;
    };
    let object = serde_json::to_string(&event).ok()?;
    let calendar_ids = calendar_ids(&event);
    let recurrence_id = event
        .get("recurrenceId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let default_alerts = event.get("useDefaultAlerts").and_then(Value::as_bool) == Some(true);
    if default_alerts {
        take_default_alerts(&mut event, &calendar_ids, known);
    }
    for member in JMAP_MEMBERS {
        event.remove(member);
    }
    // The iCalendar copy is this app's, and the product never goes back to
    // the server (see `jscalendar::changes`). Under Google Calendar's PRODID
    // its DESCRIPTION would read as HTML (see `calendar::from_google`), where
    // the event gives its description a type, plain text by default (RFC
    // 8984 section 4.2.3), which an HTML one converts to STYLED-DESCRIPTION.
    if event
        .get("prodId")
        .and_then(Value::as_str)
        .is_some_and(crate::calendar::from_google)
    {
        event.remove("prodId");
    }
    let ical = match crate::jscalendar::to_icalendar(&event) {
        Ok(ical) => Some(ical),
        Err(error) => {
            tracing::warn!(event = %remote_id, %error, "a JMAP calendar event can't be read");
            None
        }
    };
    Some(StoredEvent {
        remote_id,
        uid,
        recurrence_id,
        calendar_ids,
        default_alerts,
        object,
        ical,
    })
}

/// The calendars an event is in.
fn calendar_ids(event: &Map<String, Value>) -> Vec<String> {
    event
        .get("calendarIds")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, member)| member.as_bool() == Some(true))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Gives an event that takes the default alerts of its calendars those
/// alerts, of every calendar it is in, for events with a time or for those
/// without (draft section 6.1). Its own alerts only keep the dismissals of
/// default alerts, which have the same ids, and the alerts that snooze
/// them (sections 6.2 and 6.3).
fn take_default_alerts(
    event: &mut Map<String, Value>,
    calendar_ids: &[String],
    known: &HashMap<String, Value>,
) {
    let key = if event.get("showWithoutTime").and_then(Value::as_bool) == Some(true) {
        "defaultAlertsWithoutTime"
    } else {
        "defaultAlertsWithTime"
    };
    let own = match event.remove("alerts") {
        Some(Value::Object(own)) => own,
        _ => Map::new(),
    };
    let mut alerts = Map::new();
    for id in calendar_ids {
        let Some(defaults) = known.get(id).and_then(|calendar| calendar[key].as_object()) else {
            continue;
        };
        for (alert_id, alert) in defaults {
            let mut alert = alert.clone();
            if let (Some(alert), Some(acknowledged)) = (
                alert.as_object_mut(),
                own.get(alert_id).and_then(|own| own.get("acknowledged")),
            ) {
                alert.insert("acknowledged".into(), acknowledged.clone());
            }
            alerts.insert(alert_id.clone(), alert);
        }
    }
    for (alert_id, alert) in own {
        let snoozes = alert["relatedTo"].as_object().is_some_and(|related| {
            related.iter().any(|(to, relation)| {
                alerts.contains_key(to) && relation["relation"]["snooze"] == Value::Bool(true)
            })
        });
        if snoozes {
            alerts.entry(alert_id).or_insert(alert);
        }
    }
    if !alerts.is_empty() {
        event.insert("alerts".into(), Value::Object(alerts));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_calendars_take_only_what_is_the_users_own() {
        let object = |value: Value| value.as_object().unwrap().clone();
        let known = HashMap::from([
            (
                "own".to_owned(),
                json!({"myRights": {"mayWriteOwn": true, "mayUpdatePrivate": true}}),
            ),
            (
                "private".to_owned(),
                json!({"myRights": {"mayReadItems": true, "mayUpdatePrivate": true}}),
            ),
            (
                "read".to_owned(),
                json!({"myRights": {"mayReadItems": true, "mayRSVP": true}}),
            ),
        ]);
        let takes = |calendars: &[&str], patch: Value| {
            let ids: Map<String, Value> = calendars
                .iter()
                .map(|id| ((*id).to_owned(), json!(true)))
                .collect();
            let server = object(json!({
                "calendarIds": ids,
                "recurrenceOverrides": {"2026-12-14T09:30:00": {"title": "Retro"}}
            }));
            rights_take(&server, &object(patch), &known)
        };
        let title = json!({"title": "Mine"});
        let alerts = json!({"useDefaultAlerts": false, "alerts": null});
        // The reminders of a single date are the user's own as well.
        let one_date = json!({"recurrenceOverrides/2026-12-14T09:30:00/alerts": {}});
        let both = json!({"alerts": null, "title": "Mine"});
        for patch in [&title, &alerts, &one_date, &both] {
            assert!(takes(&["own"], patch.clone()), "{patch}");
            assert!(!takes(&["read"], patch.clone()), "{patch}");
            // The server tells of a calendar this app doesn't know.
            assert!(takes(&["elsewhere"], patch.clone()), "{patch}");
        }
        assert!(takes(&["private"], alerts.clone()));
        assert!(takes(&["private"], one_date));
        assert!(!takes(&["private"], title.clone()));
        assert!(!takes(&["private"], both));
        // An event in several calendars takes the right in each.
        assert!(!takes(&["own", "private"], title));
        assert!(takes(&["own", "private"], alerts.clone()));
        assert!(!takes(&["own", "read"], alerts));
    }

    fn alert(offset: &str) -> Value {
        json!({"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": offset}})
    }

    fn known() -> HashMap<String, Value> {
        HashMap::from([
            (
                "a".to_owned(),
                json!({
                    "id": "a",
                    "defaultAlertsWithTime": {"k1": alert("-PT10M")},
                    "defaultAlertsWithoutTime": {"k2": alert("-PT15H")},
                }),
            ),
            (
                "b".to_owned(),
                json!({"id": "b", "defaultAlertsWithTime": {"k3": alert("-PT1H")}}),
            ),
        ])
    }

    fn standup() -> Value {
        let mut dismissed = alert("-PT10M");
        dismissed["acknowledged"] = json!("2026-12-10T08:51:00Z");
        json!({
            "@type": "Event", "id": "e1", "uid": "u1@example.com",
            "calendarIds": {"a": true, "b": true}, "isDraft": false, "isOrigin": true,
            "useDefaultAlerts": true, "utcStart": "2026-12-10T08:00:00Z",
            "title": "Standup", "start": "2026-12-10T09:00:00",
            "timeZone": "Europe/Madrid", "duration": "PT15M",
            "alerts": {
                "k1": dismissed,
                "own": alert("-PT5M"),
                "snoozed": {
                    "@type": "Alert",
                    "trigger": {"@type": "AbsoluteTrigger", "when": "2026-12-10T08:55:00Z"},
                    "relatedTo": {"k1": {"@type": "Relation", "relation": {"snooze": true}}},
                },
            },
        })
    }

    /// The event an iCalendar object holds.
    fn read(ical: &str) -> Map<String, Value> {
        let mut events = crate::jscalendar::from_icalendar(ical).unwrap();
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    fn alert_ids(event: &Map<String, Value>) -> Vec<&str> {
        let mut ids = event["alerts"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn events_take_the_default_alerts_of_their_calendars() {
        let prepared = prepare(standup(), &known()).unwrap();
        assert_eq!(
            (prepared.remote_id.as_str(), prepared.uid.as_str()),
            ("e1", "u1@example.com")
        );
        assert_eq!(prepared.calendar_ids, ["a", "b"]);
        assert!(prepared.default_alerts && prepared.recurrence_id.is_none());
        // The event is kept as the server sent it.
        let sent: Value = serde_json::from_str(&prepared.object).unwrap();
        assert_eq!(sent, standup());
        // Its iCalendar has the alerts of both calendars, the dismissal of
        // one of them and its snooze, but not the event's own alert, and
        // none of the members only JMAP has.
        let event = read(&prepared.ical.unwrap());
        assert_eq!(alert_ids(&event), ["k1", "k3", "snoozed"]);
        assert_eq!(
            event["alerts"]["k1"]["acknowledged"],
            "2026-12-10T08:51:00Z"
        );
        assert_eq!(event["alerts"]["k3"]["trigger"]["offset"], "-PT1H");
        for member in JMAP_MEMBERS {
            assert!(!event.contains_key(member), "{member}");
        }
        assert_eq!(event["title"], "Standup");

        // A day takes the alerts for days.
        let mut day = standup();
        day["showWithoutTime"] = json!(true);
        day["start"] = json!("2026-12-10T00:00:00");
        day["duration"] = json!("P1D");
        day.as_object_mut().unwrap().remove("timeZone");
        let event = read(&prepare(day, &known()).unwrap().ical.unwrap());
        assert_eq!(alert_ids(&event), ["k2"]);
        // An event with alerts of its own keeps them.
        let mut own = standup();
        own["useDefaultAlerts"] = json!(false);
        let prepared = prepare(own, &known()).unwrap();
        assert!(!prepared.default_alerts);
        let event = read(&prepared.ical.unwrap());
        assert_eq!(alert_ids(&event), ["k1", "own", "snoozed"]);
    }

    #[test]
    fn new_events_go_again_without_the_vendor_members_refused() {
        let kind = || {
            SendKind::Create(
                json!({"@type": "Event", "title": "Standup", "example.com:mood": "calm"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
        };
        let refused =
            |properties: Value| json!({"type": "invalidProperties", "properties": properties});
        let Some(SendKind::Create(event)) = adapted(&kind(), &refused(json!(["example.com:mood"])))
        else {
            panic!("adapted");
        };
        assert_eq!(
            Value::Object(event),
            json!({"@type": "Event", "title": "Standup"})
        );
        // Not for members of its own, nor for changes of events.
        assert!(adapted(&kind(), &refused(json!(["title", "example.com:mood"]))).is_none());
        // Nor for paths into it, such as an override's, whose keys are
        // times, nor for members it doesn't have.
        let path = "recurrenceOverrides/2026-12-14T09:30:00";
        assert!(adapted(&kind(), &refused(json!([path]))).is_none());
        assert!(adapted(&kind(), &refused(json!(["example.com:tone"]))).is_none());
        assert!(adapted(&kind(), &json!({"type": "forbidden"})).is_none());
        let update = SendKind::Update {
            remote_id: "e1".into(),
            patch: Map::new(),
        };
        assert!(adapted(&update, &refused(json!(["example.com:mood"]))).is_none());
    }

    #[test]
    fn events_without_an_id_or_uid_are_left_out() {
        let mut nameless = standup();
        nameless.as_object_mut().unwrap().remove("uid");
        assert!(prepare(nameless, &known()).is_none());
        let mut idless = standup();
        idless.as_object_mut().unwrap().remove("id");
        assert!(prepare(idless, &known()).is_none());
        assert!(prepare(json!("e1"), &known()).is_none());
        // One that can't be converted is kept, without its iCalendar.
        let mut broken = standup();
        broken["start"] = json!("next Tuesday");
        let prepared = prepare(broken, &known()).unwrap();
        assert!(prepared.ical.is_none());
    }

    #[test]
    fn servers_on_one_site_are_told_apart_from_others() {
        for (a, b, same) in [
            (
                "https://api.example.net",
                "https://caldav.example.net",
                true,
            ),
            (
                "https://jmap.example.com/jmap",
                "https://example.com/dav/",
                true,
            ),
            ("https://example.com", "https://example.org", false),
            ("http://127.0.0.1:8080", "http://127.0.0.1:9090/dav", true),
            ("http://127.0.0.1", "http://127.0.0.2", false),
            ("not an address", "https://example.com", false),
        ] {
            assert_eq!(same_site(a, b), same, "{a} {b}");
        }
    }

    /// A description is plain text unless its type says otherwise (RFC 8984
    /// section 4.2.3), even in an event Google's product wrote, as when a
    /// server kept an invitation from Google, and stays so after an edit here.
    #[test]
    fn a_plain_description_stays_plain_under_googles_product() {
        use crate::calendar::edit::{EditAttendee, EventEdit, edited};
        use crate::calendar::{editor, parse_ics};
        let text = "Discuss the <b>literal</b> syntax\nUse &amp; here";
        for content_type in [None, Some("text/plain")] {
            let mut event = json!({
                "@type": "Event", "id": "e1", "uid": "u1@example.com",
                "calendarIds": {"a": true},
                "prodId": "-//Google Inc//Google Calendar 70.9054//EN",
                "title": "Syntax", "start": "2026-12-10T09:00:00",
                "timeZone": "Europe/Madrid", "duration": "PT1H",
                "description": text,
            });
            if let Some(content_type) = content_type {
                event["descriptionContentType"] = content_type.into();
            }
            let ical = prepare(event, &known()).unwrap().ical.unwrap();
            let shown = parse_ics(&ical).remove(0);
            assert_eq!(shown.description.as_deref(), Some(text), "{ical}");
            assert_eq!(editor::read(&ical, "u1@example.com", None).html, None);

            // Its description edited here, as the event's form saves it.
            let typed = "Use <b>bold</b> &amp; more";
            let changed = edited(
                &ical,
                &EventEdit {
                    uid: &shown.uid,
                    sequence: shown.sequence,
                    stamp_ms: 0,
                    starts_at: shown.starts_at_ms,
                    ends_at: shown.ends_at_ms,
                    all_day: shown.all_day,
                    summary: shown.summary.as_deref(),
                    location: shown.location.as_deref(),
                    description: Some(typed),
                    url: shown.url.as_deref(),
                    join_url: shown.join_url.as_deref(),
                    status: shown.status.as_deref(),
                    rrule: shown.rrule.as_deref(),
                    organizer: shown.organizer.as_deref(),
                    client_schedules: false,
                    attendees: Vec::<EditAttendee<'_>>::new(),
                    google: false,
                },
            )
            .unwrap();
            assert_eq!(
                parse_ics(&changed).remove(0).description.as_deref(),
                Some(typed),
                "{changed}"
            );
            assert_eq!(editor::read(&changed, "u1@example.com", None).html, None);
            // What goes up says so too.
            let back = read(&changed);
            assert_eq!(back["description"], typed);
            assert!(
                back.get("descriptionContentType")
                    .is_none_or(|kind| kind == "text/plain")
            );
        }
        // One whose type is HTML reads as its text, and opens formatted.
        let html = json!({
            "@type": "Event", "id": "e2", "uid": "u2@example.com",
            "calendarIds": {"a": true},
            "prodId": "-//Google Inc//Google Calendar 70.9054//EN",
            "title": "Syntax", "start": "2026-12-10T09:00:00",
            "timeZone": "Europe/Madrid", "duration": "PT1H",
            "description": "<p>Use <b>this</b> &amp; that</p>",
            "descriptionContentType": "text/html",
        });
        let ical = prepare(html, &known()).unwrap().ical.unwrap();
        assert_eq!(
            parse_ics(&ical)
                .remove(0)
                .description
                .as_deref()
                .map(str::trim_end),
            Some("Use this & that")
        );
        assert!(
            editor::read(&ical, "u2@example.com", None)
                .html
                .is_some_and(|html| html.contains("<b>this</b>"))
        );
    }

    #[test]
    fn an_unsent_edit_switched_over_reads_its_server_copy_as_its_calendar_does() {
        let conn = crate::db::testutil::calendar_conn();
        let offer = repo::jmap_calendars::JmapOffer {
            account_id: 1,
            base_url: "https://jmap.example.com".into(),
            remote_account_id: "u1".into(),
        };
        // A copy another product wrote, with markup typed as text.
        let copy = |uid: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example Corp//Calendar//EN\r\n\
                 BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T000000Z\r\n\
                 DTSTART:20261221T090000Z\r\nDTEND:20261221T100000Z\r\nSUMMARY:Syntax\r\n\
                 DESCRIPTION:Use <b>literal</b> &amp\\; here\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let mut switching = Vec::new();
        let mut events = Vec::new();
        for (username, url, uid) in [
            (
                "alice",
                "https://jmap.example.com/dav/work/",
                "a@example.com",
            ),
            (
                "alice@gmail.com",
                "https://apidata.googleusercontent.com/caldav/v2/alice%40gmail.com/events",
                "g@example.com",
            ),
        ] {
            let mut connection = repo::caldav::ConnectionConfig {
                id: 0,
                account_id: 1,
                kind: CalendarConnectionKind::Generic,
                base_url: url.to_owned(),
                username: username.to_owned(),
                principal_url: None,
                home_set_url: None,
                enabled: false,
                last_error: None,
            };
            connection.id = repo::caldav::insert_connection(&conn, &connection).unwrap();
            let calendar = repo::caldav::upsert_calendar_with_initial_enabled(
                &conn,
                &connection,
                url,
                Some(uid),
                None,
                false,
                true,
            )
            .unwrap();
            let ics = copy(uid);
            let event = crate::calendar::parse_ics(&ics).remove(0);
            let href = format!("/{uid}.ics");
            repo::calendar::upsert_remote(&conn, 1, calendar, &href, "\"1\"", &ics, &event)
                .unwrap();
            // Renamed here, which never reached the server.
            conn.execute(
                "UPDATE calendar_events SET dirty = 1, summary = 'Renamed' WHERE ical_uid = ?1",
                [uid],
            )
            .unwrap();
            switching.push(connection);
            events.push(uid);
        }
        take_over(&conn, &offer, &switching).unwrap();
        let description = |uid: &str| -> Option<String> {
            conn.query_row(
                "SELECT description FROM calendar_events
                 WHERE ical_uid = ?1 AND summary = 'Syntax'",
                [uid],
                |row| row.get(0),
            )
            .unwrap()
        };
        // As written, its calendar not being on Google.
        assert_eq!(
            description(events[0]).as_deref(),
            Some("Use <b>literal</b> &amp; here")
        );
        // On Google, whatever its product, read as Google writes it.
        assert_eq!(
            description(events[1]).as_deref(),
            Some("Use literal & here")
        );
    }

    #[test]
    fn a_caldav_server_on_their_site_takes_the_calendars_over_for_the_same_user() {
        let conn = crate::db::testutil::calendar_conn();
        repo::jmap_calendars::offer(&conn, 1, "https://jmap.example.com", "u1").unwrap();
        let logins = vec!["alice".to_owned(), "alice@example.com".to_owned()];
        let caldav =
            |account_id: i64, base_url: &str, username: &str| repo::caldav::ConnectionConfig {
                id: 0,
                account_id,
                kind: CalendarConnectionKind::Generic,
                base_url: base_url.to_owned(),
                username: username.to_owned(),
                principal_url: None,
                home_set_url: None,
                enabled: true,
                last_error: None,
            };
        let elsewhere = caldav(1, "https://caldav.example.org/", "alice");
        let other_account = caldav(2, "https://caldav.example.com/", "alice");
        // A team's calendars on the same server sync beside the user's.
        let someone_else = caldav(1, "https://caldav.example.com/dav/", "team@example.com");
        for connection in [elsewhere, other_account, someone_else] {
            assert!(!give_way(&conn, &connection, &logins).unwrap());
        }
        assert!(
            repo::jmap_calendars::of_account(&conn, 1)
                .unwrap()
                .is_some()
        );
        // The user's address, in any case, is the user as much as the name.
        let mut same = caldav(1, "https://caldav.example.com/dav/", " Alice@Example.com ");
        same.id = repo::caldav::insert_connection(&conn, &same).unwrap();
        assert!(give_way(&conn, &same, &logins).unwrap());
        assert!(
            repo::jmap_calendars::of_account(&conn, 1)
                .unwrap()
                .is_none()
        );
        assert!(!give_way(&conn, &same, &logins).unwrap());
        // What the server offers stays noted, for Settings to offer the switch.
        assert!(
            repo::jmap_calendars::standing_by(&conn, 1, "https://jmap.example.com", "u1").unwrap()
        );
    }

    #[test]
    fn a_caldav_server_that_schedules_for_their_address_has_their_calendars() {
        let jmap = "https://jmap.example.com";
        let logins = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        let same = |url: &str, username: &str, scheduled_for: &[&str], logins: &Vec<String>| {
            let scheduled_for: Vec<String> =
                scheduled_for.iter().map(|a| (*a).to_owned()).collect();
            same_calendars(
                CalendarConnectionKind::Generic,
                url,
                username,
                &scheduled_for,
                jmap,
                logins,
            )
        };
        let jane = logins(&["jane.doe@example.com"]);
        let caldav = "https://cloud.example.com/remote.php/dav/";
        // A user name that is neither the login nor the address, when the
        // server schedules for the address.
        assert!(same(caldav, "jdoe", &["jane.doe@example.com"], &jane));
        assert!(same(caldav, "jdoe", &["Jane.Doe@Example.com "], &jane));
        // Without addresses, as before the connection's first sync or from
        // a server that doesn't schedule, only the login tells.
        assert!(!same(caldav, "jdoe", &[], &jane));
        assert!(same(caldav, "jane.doe@example.com", &[], &jane));
        // Someone with the same name in another domain is someone else.
        let alice = logins(&["alice@example.org"]);
        assert!(!same(caldav, "alice", &["alice@example.net"], &alice));
        // As is a matching address on another site.
        let elsewhere = "https://cloud.example.net/remote.php/dav/";
        assert!(!same(elsewhere, "jdoe", &["jane.doe@example.com"], &jane));
        // Only the whole address matches.
        for address in [
            "jane.doe@example.com.example",
            "xjane.doe@example.com",
            "jane.doe@example",
            "mailto:jane.doe@example.com",
        ] {
            assert!(!same(caldav, "jdoe", &[address], &jane), "{address}");
        }
        // Nothing empty matches, even an empty login.
        let with_empty = logins(&["", "jane.doe@example.com"]);
        assert!(!same(caldav, " ", &[], &with_empty));
        assert!(!same(caldav, "jdoe", &["", " "], &with_empty));
        // A shared mailbox has the logins of the account that opens it
        // too, so the opener's principal has its calendars, as the opener's
        // login does.
        let shared = logins(&["sales@example.com", "jane.doe@example.com"]);
        assert!(same(caldav, "jdoe", &["jane.doe@example.com"], &shared));
        assert!(!same(caldav, "jdoe", &["someone@example.com"], &shared));
    }

    #[test]
    fn the_calendars_give_way_once_the_caldav_server_says_whose_they_are() {
        let conn = crate::db::testutil::calendar_conn();
        repo::jmap_calendars::offer(&conn, 1, "https://jmap.example.com", "u1").unwrap();
        let logins = vec!["jane.doe@example.com".to_owned()];
        let mut connection = repo::caldav::ConnectionConfig {
            id: 0,
            account_id: 1,
            kind: CalendarConnectionKind::Generic,
            base_url: "https://cloud.example.com/remote.php/dav/".to_owned(),
            username: "jdoe".to_owned(),
            principal_url: None,
            home_set_url: None,
            enabled: true,
            last_error: None,
        };
        connection.id = repo::caldav::insert_connection(&conn, &connection).unwrap();
        // Its first sync hasn't told yet whom the principal schedules for.
        assert!(!give_way(&conn, &connection, &logins).unwrap());
        let scheduling = crate::caldav::discovery::Scheduling {
            auto_schedule: true,
            addresses: vec!["jane.doe@example.com".to_owned()],
        };
        assert!(repo::caldav::set_scheduling(&conn, &connection, &scheduling, 1).unwrap());
        // Nor does the address alone tell, but the events in both.
        let jmap = repo::jmap_calendars::of_account(&conn, 1).unwrap().unwrap();
        let sql = |sql: &str| conn.execute_batch(sql).unwrap();
        sql(&format!(
            "INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 1, {}, 'work'), (2, 1, {}, 'https://cloud.example.com/work/')",
            jmap.id, connection.id
        ));
        let event = |calendar: i64, uid: &str| {
            conn.execute(
                "INSERT INTO calendar_events
                     (account_id, ical_uid, starts_at, calendar_id, caldav_href)
                 VALUES (1, ?2, 0, ?1, ?2)",
                rusqlite::params![calendar, uid],
            )
            .unwrap();
        };
        let gives_way = || give_way(&conn, &connection, &logins).unwrap();
        repo::jmap_calendars::set_event_state(&conn, jmap.id, Some("s1")).unwrap();
        assert!(!gives_way(), "both empty");
        for uid in ["e1", "e2", "e3", "e4"] {
            event(1, uid);
            event(2, uid);
        }
        assert!(!gives_way(), "too few to tell");
        event(1, "e5");
        assert!(!gives_way(), "one is on the JMAP server alone");
        event(2, "e5");
        event(2, "e6");
        // Everybody invited to a meeting has it, whatever their server.
        sql(
            "UPDATE calendar_events SET attendees_json = '[{\"email\":\"ana@example.com\"}]'
             WHERE ical_uid = 'e5'",
        );
        assert!(!gives_way(), "an invitation doesn't tell");
        sql("UPDATE calendar_events SET attendees_json = NULL");
        // A change made here has to reach the JMAP server first.
        for (waits, gone) in [
            (
                "UPDATE calendar_events SET dirty = 1 WHERE id = 1",
                "UPDATE calendar_events SET dirty = 0",
            ),
            (
                "UPDATE calendar_events SET deleted = 1 WHERE id = 1",
                "UPDATE calendar_events SET deleted = 0",
            ),
            (
                "INSERT INTO pending_actions (account_id, kind, payload, created_at)
                 VALUES (1, 'cal_answer', '{\"eventId\":1}', 0)",
                "UPDATE pending_actions SET state = 'done'",
            ),
        ] {
            sql(waits);
            assert!(!gives_way(), "{waits}");
            sql(gone);
        }
        for (not_yet, then) in [
            ("event_state = NULL", "event_state = 's1'"),
            ("enabled = 0", "enabled = 1"),
        ] {
            let id = if not_yet.starts_with("event") {
                jmap.id
            } else {
                connection.id
            };
            let set = |what| {
                sql(&format!(
                    "UPDATE calendar_connections SET {what} WHERE id = {id}"
                ))
            };
            set(not_yet);
            assert!(!gives_way(), "{not_yet}");
            set(then);
        }
        sql("UPDATE calendars SET enabled = 0 WHERE id = 2");
        assert!(!gives_way(), "the calendar with them doesn't show");
        sql("UPDATE calendars SET enabled = 1 WHERE id = 2");
        assert!(gives_way());
        assert!(
            repo::jmap_calendars::standing_by(&conn, 1, "https://jmap.example.com", "u1").unwrap()
        );
        // Saved again as it was, the connection keeps what its server said.
        repo::caldav::update_connection(&conn, &connection).unwrap();
        assert!(syncs_the_same(&conn, &connection, "https://jmap.example.com", &logins).unwrap());
        // Signing in as someone else, such as a team, it is someone else
        // until its server says whom it schedules for.
        let team = repo::caldav::ConnectionConfig {
            username: "office".to_owned(),
            ..connection.clone()
        };
        repo::caldav::update_connection(&conn, &team).unwrap();
        assert!(repo::caldav::scheduling(&conn, team.id).unwrap().is_none());
        assert!(!syncs_the_same(&conn, &team, "https://jmap.example.com", &logins).unwrap());
        // A sync that asked as it was, before the edit, doesn't bring the
        // old principal's addresses back.
        assert!(!repo::caldav::set_scheduling(&conn, &connection, &scheduling, 2).unwrap());
        assert!(repo::caldav::scheduling(&conn, team.id).unwrap().is_none());
        assert!(!syncs_the_same(&conn, &team, "https://jmap.example.com", &logins).unwrap());
        // As on another principal or server.
        for moved in [
            repo::caldav::ConnectionConfig {
                principal_url: Some("https://cloud.example.com/principals/office/".to_owned()),
                ..connection.clone()
            },
            repo::caldav::ConnectionConfig {
                base_url: "https://cloud2.example.com/remote.php/dav/".to_owned(),
                ..connection.clone()
            },
        ] {
            repo::caldav::update_connection(&conn, &connection).unwrap();
            assert!(repo::caldav::set_scheduling(&conn, &connection, &scheduling, 1).unwrap());
            repo::caldav::update_connection(&conn, &moved).unwrap();
            assert!(repo::caldav::scheduling(&conn, moved.id).unwrap().is_none());
        }
    }

    /// Of two CalDAV servers that schedule for the user's address, the
    /// calendars give way to the one with the same events, and the other
    /// stays beside it, as nobody compared it.
    #[test]
    fn only_the_caldav_server_with_the_same_events_stands_for_the_calendars() {
        const JMAP: &str = "https://jmap.example.com";
        let conn = crate::db::testutil::calendar_conn();
        repo::jmap_calendars::offer(&conn, 1, JMAP, "u1").unwrap();
        let jmap = repo::jmap_calendars::of_account(&conn, 1).unwrap().unwrap();
        repo::jmap_calendars::set_event_state(&conn, jmap.id, Some("s1")).unwrap();
        let signs_in = SignIn {
            logins: vec!["jane.doe@example.com".to_owned()],
            opened: None,
        };
        let add = |host: &str| {
            let mut connection = repo::caldav::ConnectionConfig {
                id: 0,
                account_id: 1,
                kind: CalendarConnectionKind::Generic,
                base_url: format!("https://{host}.example.com/dav/"),
                username: "jdoe".to_owned(),
                principal_url: None,
                home_set_url: None,
                enabled: true,
                last_error: None,
            };
            connection.id = repo::caldav::insert_connection(&conn, &connection).unwrap();
            let scheduling = Scheduling {
                auto_schedule: true,
                addresses: vec!["jane.doe@example.com".to_owned()],
            };
            assert!(repo::caldav::set_scheduling(&conn, &connection, &scheduling, 1).unwrap());
            connection
        };
        let (cloud, mail) = (add("cloud"), add("mail"));
        let holds = |connection: i64, uids: &[&str]| {
            conn.execute(
                "INSERT INTO calendars (account_id, connection_id, url) VALUES (1, ?1, ?2)",
                rusqlite::params![connection, format!("calendar-{connection}")],
            )
            .unwrap();
            let calendar = conn.last_insert_rowid();
            for uid in uids {
                conn.execute(
                    "INSERT INTO calendar_events
                         (account_id, ical_uid, starts_at, calendar_id, caldav_href)
                     VALUES (1, ?2, 0, ?1, ?2)",
                    rusqlite::params![calendar, uid],
                )
                .unwrap();
            }
        };
        let own = ["e1", "e2", "e3", "e4", "e5"];
        holds(jmap.id, &own);
        holds(mail.id, &own);
        holds(cloud.id, &["other"]);
        let syncs = |at: &str| caldav_syncs(&conn, 1, at, &signs_in).unwrap();
        let same = |connection| syncs_the_same(&conn, connection, JMAP, &signs_in.logins).unwrap();
        assert_eq!(syncs(JMAP), Some(mail.id));
        assert!(!give_way(&conn, &cloud, &signs_in.logins).unwrap());
        assert!(give_way(&conn, &mail, &signs_in.logins).unwrap());
        assert!(same(&mail) && !same(&cloud));
        // The server's calendars are elsewhere now, so they are compared
        // again.
        repo::jmap_calendars::offered_elsewhere(&conn, 1, JMAP, "u1").unwrap();
        assert!(same(&mail));
        repo::jmap_calendars::offered_elsewhere(&conn, 1, JMAP, "u2").unwrap();
        assert!(!same(&mail));
        // The other one doesn't stand for them once that one is gone.
        repo::jmap_calendars::note_gave_way_to(&conn, 1, mail.id).unwrap();
        repo::caldav::remove_connection(&conn, mail.id).unwrap();
        assert_eq!(syncs(JMAP), None);
        // Nor does one that signs in as someone else since.
        repo::jmap_calendars::note_gave_way_to(&conn, 1, cloud.id).unwrap();
        assert!(same(&cloud));
        let office = repo::caldav::ConnectionConfig {
            username: "office".to_owned(),
            ..cloud.clone()
        };
        repo::caldav::update_connection(&conn, &office).unwrap();
        let addresses = Scheduling {
            auto_schedule: true,
            addresses: vec!["jane.doe@example.com".to_owned()],
        };
        assert!(repo::caldav::set_scheduling(&conn, &office, &addresses, 2).unwrap());
        assert!(!same(&office));
    }

    #[test]
    fn an_address_on_a_dav_server_tells_whose_calendar_it_is() {
        let mailbox = |names: &[&str]| Opened {
            by: 2,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        };
        for (names, path, theirs) in [
            // On Stalwart, which calls an account by its address.
            (
                &["ann@example.com"][..],
                "cal/ann%40example.com/default/",
                true,
            ),
            (
                &["Ann@Example.com"],
                "card/ann%40example.com/default/",
                true,
            ),
            (
                &["ann@example.com"],
                "cal/bob%40example.com/default/",
                false,
            ),
            // On Cyrus, by its user's login, which may have a dot too.
            (
                &["user1", "ann@example.com"],
                "calendars/user/user2/user1.Default/",
                true,
            ),
            (
                &["jo.ann@example.com"],
                "calendars/user/bob/jo.ann@example.com.Default/",
                true,
            ),
            (
                &["jo", "jo@example.com"],
                "calendars/user/bob/jo.ann.Default/",
                false,
            ),
            (&["user1"], "calendars/user/user2/Default/", false),
            // By the address, where the server calls it something else.
            (
                &["Help desk", "help@example.com"],
                "calendars/help@example.com/a/",
                true,
            ),
        ] {
            let url = format!("https://dav.example.com/dav/{path}");
            assert_eq!(mailbox(names).has(&url), theirs, "{names:?} {path}");
        }
        assert!(!mailbox(&["ann@example.com"]).has("ann@example.com"));
    }
}
