//! What syncs, and how the app's items become records and back.
//!
//! Each item is one record. Accounts carry their per-account preferences;
//! preferences, signatures, profiles and blocked senders are named records
//! (their record ids derive from their key, so two devices that block the
//! same sender write the same record), templates, snoozes, scheduled sends
//! and reply reminders are records under their own sync id, and each device
//! describes itself in a `device` record under its own device id. Passwords,
//! sign-ins and app keys travel sealed (`sign_ins`, `app_keys`).

use super::store::{
    Incoming, RecordId, UNREADABLE, body_hash, deleted_together, mirrored_deletion, mirrored_entry,
    set_local_hash,
};
use crate::accounts::mailbox_key;
use crate::db::repo;
use crate::error::Result;
use crate::models::{
    AccountConfig, AccountSettings, AuthKind, MailProfile, MailProtocol, PortableAccountConfig,
    Settings, Signature, SignatureDefaults, clean_account_name,
};
use flectar_mail_sync_client::{Entry, Mirrored};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};

pub(crate) const PREF: &str = "pref";
pub(crate) const ACCOUNT: &str = "account";
pub(crate) const SIGNATURE: &str = "signature";
pub(crate) const PROFILE: &str = "profile";
pub(crate) const DEVICE: &str = "device";
pub(crate) const TEMPLATE: &str = "template";
pub(crate) const SNOOZE: &str = "snooze";
pub(crate) const SCHEDULED: &str = "scheduled";
pub(crate) const REMINDER: &str = "reminder";
pub(crate) const SIGN_IN: &str = "signin";
pub(crate) const BLOCK: &str = "block";
pub(crate) const APP_KEYS: &str = "appkeys";

/// The largest template body that syncs.
const MAX_TEMPLATE_BYTES: usize = 192 * 1024;

/// The largest record body that syncs, with room for the rest of the record
/// under the server's 256 KiB limit: one record too large would stop every
/// upload.
const MAX_BODY_BYTES: usize = 250 * 1024;

/// The schema this version writes and reads for `collection`, or `None` for
/// a collection it does not know. A version that adds fields keeps the
/// schema: older versions keep those they don't know when they rewrite a
/// record (see [`keep_unknown_fields`]). That holds for the fields of the
/// record itself and for an account's `settings`, not for what is inside a
/// field, such as `connection` or the value of a preference: there they drop
/// what they don't know. Once they update, they take on what the group has
/// for a new account setting (see [`take_on_new_settings`]), and a preference
/// new to them. A new field anywhere else needs a way of its own for that,
/// or its default goes over what other devices have. One that changes what existing
/// fields mean raises it: records with a newer schema stay unread here, and
/// this device leaves them alone until it updates.
pub(crate) fn schema(collection: &str) -> Option<u32> {
    match collection {
        PREF | ACCOUNT | SIGNATURE | PROFILE | DEVICE | TEMPLATE | SNOOZE | SCHEDULED
        | REMINDER | SIGN_IN | BLOCK | APP_KEYS => Some(1),
        _ => None,
    }
}

/// The schema of a Microsoft 365 shared mailbox's account record. It opens
/// with another account's sign-in, which versions before it don't know of:
/// they would add it as an account that signs in itself and never can, so
/// they leave its record alone.
const SHARED_MAILBOX_SCHEMA: u32 = 2;

/// The schema of a JMAP shared mailbox's account record. It opens with the
/// sign-in of a JMAP account, in that account's session, which versions that
/// know only Microsoft 365 shared mailboxes don't know of. They leave its
/// record alone until they update, and then take it on.
const JMAP_SHARED_MAILBOX_SCHEMA: u32 = 3;
const _: () = assert!(JMAP_SHARED_MAILBOX_SCHEMA > SHARED_MAILBOX_SCHEMA);

/// The schema of the account record of a JMAP shared mailbox the user can't
/// send from. Versions that open only those they can send from would add it
/// and never sync it, so they leave its record alone until they update.
const RECEIVING_SHARED_MAILBOX_SCHEMA: u32 = 4;
const _: () = assert!(RECEIVING_SHARED_MAILBOX_SCHEMA > JMAP_SHARED_MAILBOX_SCHEMA);

/// The newest schema of `collection` this version reads, which for accounts
/// is that of JMAP shared mailboxes the user can't send from.
fn newest_schema(collection: &str) -> Option<u32> {
    match collection {
        ACCOUNT => Some(RECEIVING_SHARED_MAILBOX_SCHEMA),
        _ => schema(collection),
    }
}

/// An account's record, of the schema its kind needs.
fn account_entry(config: &crate::models::AccountConfig, body: Value) -> Entry {
    Entry {
        collection: ACCOUNT.to_owned(),
        schema: if config.jmap_shared_mailbox() && !config.sends_mail() {
            RECEIVING_SHARED_MAILBOX_SCHEMA
        } else if config.jmap_shared_mailbox() {
            JMAP_SHARED_MAILBOX_SCHEMA
        } else if config.is_shared_mailbox() {
            SHARED_MAILBOX_SCHEMA
        } else {
            1
        },
        body,
    }
}

/// Preferences that follow the user to every device: how the app looks and
/// reads, and how mail and contacts behave. Window, notification, sound,
/// battery and storage choices stay per device, as do AI and OAuth app
/// settings, which go with secrets kept on each device, accessibility and
/// update choices, the address given for news about the app, spelling, whose
/// dictionaries differ between devices, and the look, as a system offers only
/// its own.
pub(crate) const SYNCED_PREFERENCES: &[&str] = &[
    "theme",
    "messageAppearance",
    "themePreset",
    "customTheme",
    "showAvatars",
    "groupMailByDate",
    "groupByDate",
    "showTabs",
    "conversationView",
    "keepMessagesOpen",
    "workspaceLayout",
    "monochromeSidebarIcons",
    "sidebarViews",
    "corners",
    "language",
    "timeFormat",
    "firstWeekday",
    "undoSendSeconds",
    "loadRemoteImages",
    "remoteImageSenders",
    "removeLinkTracking",
    "markRead",
    "messageView",
    "readReceipts",
    "listDensity",
    "previewLines",
    "swipeLeftAction",
    "swipeRightAction",
    "composeFont",
    "composeTextSize",
    "composeInWindow",
    "composeMarkdown",
    "replyUnderMessage",
    "sendAndArchive",
    "emptyTrashAfterDays",
    "emptyJunkAfterDays",
    "linkExpiryDays",
    "linkPassword",
    "addInvitations",
    "autoAdvance",
    "selectAdvance",
    "autoLabelsEnabled",
    "contactSuggestAllAccounts",
    "collectOutgoingContacts",
    "collectIncomingContacts",
    "suggestLearnedContacts",
    "showAccountBadges",
    "excludeSpamTrashFromAccountUnread",
    "syncSignIns",
    // Each device uses only the keys set on its own operating system, as
    // keyboards differ between them.
    "keyboardShortcuts",
];

/// What a synced preference is until somebody chooses.
pub(super) fn default_preference(key: &str) -> Option<Value> {
    serde_json::to_value(Settings::default())
        .ok()?
        .get(key)
        .cloned()
}

/// Settings that become records besides the synced preferences: signatures,
/// profiles, and what each account carries.
const SYNCED_SETTINGS: &[&str] = &[
    "signatureList",
    "signatureDefaults",
    "mailProfiles",
    "accountColors",
    "accountThemes",
];

/// Whether a change of settings touches what syncs, so it uploads at once
/// rather than at the next check.
pub(crate) fn synced_settings_changed(previous: &Settings, next: &Settings) -> bool {
    let (Ok(previous), Ok(next)) = (serde_json::to_value(previous), serde_json::to_value(next))
    else {
        return true;
    };
    SYNCED_PREFERENCES
        .iter()
        .chain(SYNCED_SETTINGS)
        .any(|key| previous.get(*key) != next.get(*key))
}

/// Record ids of named items, derived by the sync client from the group's
/// keys, so they are the same on every device.
#[derive(Debug, Default, Clone)]
pub(crate) struct Names {
    ids: HashMap<String, RecordId>,
}

impl Names {
    pub fn insert(&mut self, name: String, id: RecordId) {
        self.ids.insert(name, id);
    }

    pub fn get(&self, name: &str) -> Option<RecordId> {
        self.ids.get(name).copied()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.ids.contains_key(name)
    }
}

pub(crate) fn pref_name(key: &str) -> String {
    format!("{PREF}:{key}")
}

pub(crate) fn signature_name(id: &str) -> String {
    format!("{SIGNATURE}:{id}")
}

pub(crate) fn profile_name(id: &str) -> String {
    format!("{PROFILE}:{id}")
}

/// A blocked sender's name: its address, in the form the block list keeps.
pub(crate) fn block_name(address: &str) -> String {
    format!("{BLOCK}:{address}")
}

/// Every name the app's items currently need an id for: `blocked` lists the
/// blocked senders' addresses.
pub(crate) fn names_needed(settings: &Settings, blocked: &[String]) -> Vec<String> {
    SYNCED_PREFERENCES
        .iter()
        .map(|key| pref_name(key))
        .chain(
            settings
                .signature_list
                .iter()
                .map(|s| signature_name(&s.id)),
        )
        .chain(settings.mail_profiles.iter().map(|p| profile_name(&p.id)))
        .chain(blocked.iter().map(|address| block_name(address)))
        .collect()
}

pub(crate) fn sync_id_bytes(sync_id: &str) -> Option<RecordId> {
    if sync_id.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(sync_id.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn sync_id_hex(id: &RecordId) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Local account ids and their sync ids, both ways.
struct AccountIds {
    by_local: HashMap<i64, String>,
    by_sync: HashMap<String, i64>,
}

fn account_ids(conn: &Connection) -> Result<AccountIds> {
    let mut statement =
        conn.prepare("SELECT id, sync_id FROM accounts WHERE sync_id IS NOT NULL")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut ids = AccountIds {
        by_local: HashMap::new(),
        by_sync: HashMap::new(),
    };
    for row in rows {
        let (local, sync) = row?;
        ids.by_local.insert(local, sync.clone());
        ids.by_sync.insert(sync, local);
    }
    Ok(ids)
}

fn entry(collection: &str, body: Value) -> Entry {
    Entry {
        collection: collection.to_owned(),
        schema: schema(collection).unwrap_or_default(),
        body,
    }
}

/// Account settings each device keeps to itself: how much mail it keeps,
/// for POP3 what it leaves on the server, how often it checks for mail and
/// whether it listens for it, which go with the device's battery and network,
/// whether it shows notifications, and its OpenPGP settings, whose keys only
/// that device has.
const PER_DEVICE_ACCOUNT_SETTINGS: &[&str] = &[
    "mailHistory",
    "download",
    "unsyncedFolders",
    "companyDirectory",
    "keepOnServer",
    "checkInterval",
    "push",
    "notifications",
    "security",
    "archiveRefused",
];

/// Connection settings each device keeps to itself, the proxy and how long
/// to wait for the servers (#252), which go with the device's network.
const PER_DEVICE_CONNECTION_SETTINGS: &[&str] = &["proxy", "serverTimeoutSecs"];

/// The account's synced settings: all but the ones each device keeps to
/// itself. Every field is there, null when empty.
fn account_body(
    config: &crate::models::AccountConfig,
    settings: &Settings,
    sort_order: i64,
) -> Result<Value> {
    let mut body = serde_json::to_value(PortableAccountConfig::from(config))?;
    if let Some(account_settings) = body.get_mut("settings").and_then(Value::as_object_mut) {
        for key in PER_DEVICE_ACCOUNT_SETTINGS {
            account_settings.remove(*key);
        }
        if let Some(connection) = account_settings
            .get_mut("connection")
            .and_then(Value::as_object_mut)
        {
            for key in PER_DEVICE_CONNECTION_SETTINGS {
                connection.remove(*key);
            }
        }
    }
    let key = config.id.to_string();
    let object = body
        .as_object_mut()
        .expect("an account config serializes to an object");
    object.insert("color".into(), json!(settings.account_colors.get(&key)));
    object.insert("theme".into(), json!(settings.account_themes.get(&key)));
    object.insert(
        "signatureDefaults".into(),
        serde_json::to_value(settings.signature_defaults.get(&key))?,
    );
    object.insert("sortOrder".into(), json!(sort_order));
    Ok(body)
}

/// Keep the fields of the server's copy that this version doesn't know, as
/// the protocol asks: a newer version's fields survive this device's
/// rewrite instead of bouncing between versions. Every body this version
/// writes holds all the fields it knows, null when empty, so a field
/// missing from it is one this version doesn't know. Only an account setting
/// that the server's copy lacks too can be one that nobody has chosen yet (see
/// [`leave_out_defaults`]). Each device writes all of its own record.
fn keep_unknown_fields(entry: &mut Entry, mirrored: &Entry) {
    if entry.collection == DEVICE || entry.collection != mirrored.collection || !readable(mirrored)
    {
        return;
    }
    carry_unknown(&mut entry.body, &mirrored.body, &[]);
    if entry.collection == ACCOUNT
        && let (Some(settings), Some(theirs)) = (
            entry.body.get_mut("settings"),
            mirrored.body.get("settings"),
        )
    {
        carry_unknown(settings, theirs, PER_DEVICE_ACCOUNT_SETTINGS);
        leave_out_defaults(settings, theirs);
    }
}

/// Take out of an account's `settings` those that the server's copy lacks and
/// that are still as they start: a device that updates would otherwise send
/// them as if somebody had chosen them, over a choice made elsewhere that it
/// hasn't heard of. One that is chosen goes up, and from then on the server's
/// copy has it, so that going back to the default goes up as well.
fn leave_out_defaults(settings: &mut Value, theirs: &Value) {
    let (Some(settings), Some(theirs)) = (settings.as_object_mut(), theirs.as_object()) else {
        return;
    };
    if settings.keys().all(|key| theirs.contains_key(key)) {
        return;
    }
    // Read without the new ones, they come out as the defaults.
    let known = settings
        .iter()
        .filter(|(key, _)| theirs.contains_key(*key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if let Some(defaults) = all_account_settings(&known) {
        settings.retain(|key, value| theirs.contains_key(key) || defaults.get(key) != Some(value));
    }
}

/// Copy into `local` the fields of `mirrored` it doesn't have, but `skip`.
fn carry_unknown(local: &mut Value, mirrored: &Value, skip: &[&str]) {
    let (Some(local), Some(mirrored)) = (local.as_object_mut(), mirrored.as_object()) else {
        return;
    };
    for (key, value) in mirrored {
        if !local.contains_key(key) && !skip.contains(&key.as_str()) {
            local.insert(key.clone(), value.clone());
        }
    }
}

/// Take on the account settings that this version knows and the one before it
/// here didn't, as the group has them. The mirror kept them all along (see
/// [`keep_unknown_fields`]), while the account's stored settings lack them.
/// Left so, they would read as this version's defaults, which would go to
/// every device as if they had been chosen here.
///
/// Runs whenever the app starts, before anything reads or saves an account's
/// settings: saving them stores the defaults too. Returns how many accounts
/// took something on.
pub(crate) fn take_on_new_settings(conn: &mut Connection) -> Result<usize> {
    let tx = conn.transaction()?;
    let accounts: Vec<(i64, String, String)> = tx
        .prepare("SELECT id, sync_id, settings_json FROM accounts WHERE sync_id IS NOT NULL")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = 0;
    for (account, sync_id, stored) in accounts {
        let (Some(id), Ok(mut stored)) = (
            sync_id_bytes(&sync_id),
            serde_json::from_str::<Map<String, Value>>(&stored),
        ) else {
            continue;
        };
        let Some(written) = all_account_settings(&stored) else {
            continue;
        };
        // One that is left out when empty isn't among them.
        let new: Vec<String> = written
            .keys()
            .filter(|key| {
                !stored.contains_key(*key) && !PER_DEVICE_ACCOUNT_SETTINGS.contains(&key.as_str())
            })
            .cloned()
            .collect();
        if new.is_empty() {
            continue;
        }
        let Some(mirrored) =
            mirrored_entry(&tx, &id)?.filter(|mirrored| mirrored.collection == ACCOUNT)
        else {
            continue;
        };
        // The group's until this device can read it.
        if !readable(&mirrored) {
            set_local_hash(&tx, &id, Some(UNREADABLE))?;
            continue;
        }
        let mut taken = false;
        for key in new {
            if let Some(theirs) = mirrored.body["settings"].get(&key) {
                stored.insert(key, theirs.clone());
                taken = true;
            }
        }
        if !taken {
            continue;
        }
        let settings: AccountSettings = serde_json::from_value(Value::Object(stored))?;
        repo::accounts::set_settings(&tx, account, &settings)?;
        changed += 1;
    }
    tx.commit()?;
    Ok(changed)
}

/// `stored` account settings as this version writes them, with its defaults
/// for those that are missing.
fn all_account_settings(stored: &Map<String, Value>) -> Option<Map<String, Value>> {
    let settings: AccountSettings = serde_json::from_value(Value::Object(stored.clone())).ok()?;
    match serde_json::to_value(settings).ok()? {
        Value::Object(settings) => Some(settings),
        _ => None,
    }
}

/// The app's synced items as records, with this device's own record.
/// `mirror` holds what the server has: references this device cannot follow
/// yet, such as a profile's account that has not arrived, are kept from it.
pub(crate) fn snapshot(
    conn: &Connection,
    names: &Names,
    mirror: &BTreeMap<RecordId, Mirrored>,
    device: (RecordId, Value),
) -> Result<BTreeMap<RecordId, Entry>> {
    let settings = repo::settings::get(conn)?;
    let ids = account_ids(conn)?;
    let mut records = BTreeMap::new();

    let settings_json = serde_json::to_value(&settings)?;
    for key in SYNCED_PREFERENCES {
        if let (Some(id), Some(value)) = (names.get(&pref_name(key)), settings_json.get(*key)) {
            records.insert(id, entry(PREF, json!({"key": key, "value": value})));
        }
    }

    let sort_orders: HashMap<i64, i64> = {
        let mut statement = conn.prepare("SELECT id, sort_order FROM accounts")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for config in repo::accounts::list_configs(conn)? {
        // An account of Outlook on the web needs a browser of its own on each
        // device, and mobile ones have none.
        if matches!(
            config.mail_protocol,
            MailProtocol::Local | MailProtocol::Owa
        ) {
            continue;
        }
        let Some(id) = ids.by_local.get(&config.id).and_then(|s| sync_id_bytes(s)) else {
            continue;
        };
        let sort_order = sort_orders.get(&config.id).copied().unwrap_or_default();
        records.insert(
            id,
            account_entry(&config, account_body(&config, &settings, sort_order)?),
        );
    }

    for signature in &settings.signature_list {
        let (Some(id), Some(account)) = (
            names.get(&signature_name(&signature.id)),
            ids.by_local.get(&signature.account_id),
        ) else {
            continue;
        };
        records.insert(
            id,
            entry(
                SIGNATURE,
                json!({
                    "id": signature.id,
                    "account": account,
                    "name": signature.name,
                    "html": signature.html,
                }),
            ),
        );
    }

    for profile in &settings.mail_profiles {
        let Some(id) = names.get(&profile_name(&profile.id)) else {
            continue;
        };
        let accounts = profile_accounts(
            mirror
                .get(&id)
                .and_then(|mirrored| mirrored.content.entry()),
            profile
                .account_ids
                .iter()
                .filter_map(|account| ids.by_local.get(account)),
            &ids,
        );
        records.insert(
            id,
            entry(
                PROFILE,
                json!({
                    "id": profile.id,
                    "name": profile.name,
                    "color": profile.color,
                    "accounts": accounts,
                }),
            ),
        );
    }

    for (sync_id, body) in template_bodies(conn)? {
        if let Some(id) = sync_id_bytes(&sync_id) {
            records.insert(id, entry(TEMPLATE, body));
        }
    }

    // Each device turns away what blocked senders mail it later, so the list
    // goes everywhere; what one device already moved to Spam moved on the
    // mail server.
    for blocked in repo::blocked::list(conn)? {
        if let Some(id) = names.get(&block_name(&blocked.address)) {
            records.insert(
                id,
                entry(
                    BLOCK,
                    json!({"address": blocked.address, "blockedAt": blocked.blocked_at}),
                ),
            );
        }
    }

    let mut snoozes = conn.prepare(
        "SELECT s.sync_id, a.sync_id, s.anchor, s.wake_at FROM synced_snoozes s
         JOIN accounts a ON a.id = s.account_id WHERE a.sync_id IS NOT NULL",
    )?;
    let rows = snoozes.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let (sync_id, account, anchor, wake_at) = row?;
        let (Some(id), Ok(anchor)) = (
            sync_id_bytes(&sync_id),
            serde_json::from_str::<Value>(&anchor),
        ) else {
            continue;
        };
        records.insert(
            id,
            entry(
                SNOOZE,
                json!({"account": account, "anchor": anchor, "wakeAt": wake_at}),
            ),
        );
    }

    for send in repo::synced_sends::all(conn)? {
        let Some(id) = sync_id_bytes(&send.sync_id) else {
            continue;
        };
        // A send the group has stays shared when its account no longer syncs,
        // as one that another device removed: the devices that keep the
        // account still agree on which of them sends it.
        let named = mirror
            .get(&id)
            .and_then(|mirrored| mirrored.content.entry())
            .and_then(|entry| super::scheduled::parse(&entry.body))
            .map(|record| record.account);
        let own = ids.by_local.get(&send.account_id).map(String::as_str);
        let Some(account) = own.or(named) else {
            continue;
        };
        let (file, preview) = repo::synced_sends::file(conn, &send.sync_id)?;
        // A message in a file never goes into the record, even once fetched
        // here, and nothing larger than a record holds ever does: one record
        // too large would stop every upload.
        let mime = repo::synced_sends::mime(conn, &send.sync_id)?.filter(|mime| {
            file.is_none() && mime.len() <= super::scheduled::MAX_SHARED_MESSAGE_BYTES
        });
        let carried = super::scheduled::Carried {
            mime: mime.as_deref(),
            file: file.as_deref(),
            preview: preview.as_deref(),
        };
        records.insert(
            id,
            entry(SCHEDULED, super::scheduled::body(&send, account, carried)),
        );
    }

    // When it came due stays on each device: every device sees for itself
    // that nobody replied.
    for reminder in repo::reply_reminders::all(conn)? {
        let (Some(id), Some(account)) = (
            sync_id_bytes(&reminder.sync_id),
            ids.by_local.get(&reminder.account_id),
        ) else {
            continue;
        };
        records.insert(
            id,
            entry(
                REMINDER,
                json!({
                    "account": account,
                    "messageId": reminder.message_id,
                    "remindAt": reminder.remind_at,
                }),
            ),
        );
    }

    // Passwords and sign-ins, sealed for the group (sign_ins.rs). Turned
    // off, they go from every device.
    if settings.sync_sign_ins {
        for share in repo::sign_ins::shares(conn)? {
            let (Some(id), Some(account)) = (share.record_id, ids.by_local.get(&share.account_id))
            else {
                continue;
            };
            if let Some(body) = super::sign_ins::body(&share, account) {
                records.insert(id, entry(SIGN_IN, body));
            }
        }
        // App keys, for this kind of device only (app_keys.rs).
        let family = super::sign_ins::this_family();
        for share in repo::app_keys::all(conn)? {
            if share.family != family {
                continue;
            }
            if let (Some(id), Some(body)) = (share.record_id, super::app_keys::body(&share)) {
                records.insert(id, entry(APP_KEYS, body));
            }
        }
    }

    for (id, record) in &mut records {
        if let Some(mirrored) = mirror.get(id).and_then(|mirrored| mirrored.content.entry()) {
            keep_unknown_fields(record, mirrored);
        }
    }
    // An item too large to sync stays as the server has it, so it is neither
    // uploaded nor, for being left out, deleted on the other devices. One
    // the server never had stays on this device.
    let too_large: Vec<RecordId> = records
        .iter()
        .filter(|(_, record)| !fits(record))
        .map(|(id, _)| *id)
        .collect();
    for id in too_large {
        tracing::debug!("an item is too large to sync");
        match mirror
            .get(&id)
            .and_then(|mirrored| mirrored.content.entry().cloned())
        {
            Some(mirrored) => records.insert(id, mirrored),
            None => records.remove(&id),
        };
    }
    records.insert(device.0, entry(DEVICE, device.1));
    Ok(records)
}

/// Whether a record is small enough to sync.
fn fits(record: &Entry) -> bool {
    let limit = match record.collection.as_str() {
        TEMPLATE => MAX_TEMPLATE_BYTES,
        _ => MAX_BODY_BYTES,
    };
    record.body.to_string().len() <= limit
}

/// Templates as record bodies, by sync id. How often each is used stays on
/// this device: counting every use would upload it each time.
fn template_bodies(conn: &Connection) -> Result<Vec<(String, Value)>> {
    let mut statement = conn.prepare(
        "SELECT sync_id, name, shortcut, subject, body_text FROM snippets
         WHERE sync_id IS NOT NULL ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            json!({
                "name": row.get::<_, String>(1)?,
                "shortcut": row.get::<_, Option<String>>(2)?,
                "subject": row.get::<_, Option<String>>(3)?,
                "bodyText": row.get::<_, String>(4)?,
            }),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A profile's accounts by sync id: the ones this device has, plus the
/// mirrored record's accounts it does not have yet, so applying a profile
/// before all its accounts arrived never takes them out of it. Keeps the
/// mirrored order, so an unchanged profile reproduces the mirrored body.
fn profile_accounts<'a>(
    mirrored: Option<&Entry>,
    local: impl Iterator<Item = &'a String>,
    ids: &AccountIds,
) -> Vec<String> {
    let local: Vec<&str> = local.map(String::as_str).collect();
    let mut accounts: Vec<String> = mirrored
        .filter(|entry| entry.collection == PROFILE)
        .and_then(|entry| entry.body.get("accounts"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|account| !ids.by_sync.contains_key(*account) || local.contains(account))
        .map(str::to_owned)
        .collect();
    for account in local {
        if !accounts.iter().any(|kept| kept == account) {
            accounts.push(account.to_owned());
        }
    }
    accounts
}

/// Work the app must do after the transaction that applied records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FollowUp {
    /// Another device changed the user name or a server of the account: what
    /// it is sending can't go on there. Comes before its restart.
    EndSends(i64),
    /// Another device changed how the account connects.
    RestartAccount(i64),
}

/// What became of a record this device was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Taken on: a later change of it here is a local edit.
    Applied,
    /// Taken on with something only this device had, which the next run
    /// uploads.
    Joined,
    /// Needs something that has not arrived yet, such as its account; a
    /// later run tries again.
    Waiting,
    /// Nothing to take on here: another device's own record, or one this
    /// version cannot use. Never treated as this device's item.
    Ignored,
    /// Deleted for the group, and this device has its own: a later look
    /// shares it again if the account it belongs to syncs again.
    Kept,
    /// Written by a newer version in a way this one can't take on: every run
    /// tries it again, and until this device has updated, no change here goes
    /// up over it. Deleted here, the item still goes for the group.
    Unreadable,
}

/// The name that a record's id derives from, for a collection of named ones.
pub(crate) fn record_name(entry: &Entry) -> Option<String> {
    let text = |field: &str| entry.body.get(field).and_then(Value::as_str);
    match entry.collection.as_str() {
        SIGNATURE => text("id").map(signature_name),
        PROFILE => text("id").map(profile_name),
        BLOCK => text("address").map(block_name),
        _ => None,
    }
}

/// What applying records changed.
#[derive(Debug, Default, Clone)]
pub(crate) struct Applied {
    pub settings_changed: bool,
    pub accounts_changed: bool,
    pub follow_ups: Vec<FollowUp>,
    /// Conversations whose state changed here, such as one another device
    /// snoozed: the mail lists show them again.
    pub threads_changed: Vec<i64>,
    /// Sends here that another device says may have gone out.
    pub maybe_sent: Vec<i64>,
    /// Accounts with a send that this device now sends by itself.
    pub sends_due: Vec<i64>,
    /// Another device blocked a sender, or stopped blocking one.
    pub blocked_changed: bool,
    /// Another device chose other folders for an account's roles, such as
    /// Sent (#252): the folder list and every mail list show them again.
    pub folders_changed: bool,
    /// Accounts here that sync again, as another device added them again.
    pub rejoined: Vec<i64>,
    /// Records taken on or left alone: see [`settle`].
    pub settled: Vec<RecordId>,
}

/// Whether this version reads the record, rather than leaving it alone. An
/// account's holds many settings, and one with a value this version doesn't
/// know can't be taken on. Nor may a change here go up, with this device's
/// own value for that setting.
pub(super) fn readable(entry: &Entry) -> bool {
    newest_schema(&entry.collection).is_some_and(|known| entry.schema <= known)
        && (entry.collection != ACCOUNT || PortableAccountConfig::deserialize(&entry.body).is_ok())
}

/// Collections that other records refer to come first, and within one,
/// changes before deletions: an account that moved to another device's id
/// is adopted before the id it leaves is deleted.
fn order(collection: &str, deleted: bool) -> (u8, bool) {
    let rank = match collection {
        ACCOUNT => 0,
        PREF | SIGNATURE | PROFILE | TEMPLATE | SNOOZE | SCHEDULED | REMINDER | BLOCK => 1,
        _ => 2,
    };
    (rank, deleted)
}

/// Apply records to the app: `incoming` from the run, plus every mirrored
/// record this device has not taken on yet, such as one that waited for its
/// account. `local_before` is the app's state when the run started: an item
/// edited here since then keeps the edit, which the next run uploads.
pub(crate) fn apply(
    conn: &Connection,
    incoming: &BTreeMap<RecordId, Incoming>,
    pending_mirror: &BTreeMap<RecordId, Entry>,
    local_before: &BTreeMap<RecordId, Entry>,
    local_now: &BTreeMap<RecordId, Entry>,
) -> Result<Applied> {
    let mut applied = Applied::default();
    let mut settings = repo::settings::get(conn)?;
    let settings_before = serde_json::to_value(&settings)?;

    let mut work: Vec<(RecordId, Option<&Entry>, Option<&Entry>)> = incoming
        .iter()
        .map(|(id, change)| (*id, change.previous.as_ref(), change.next.as_ref()))
        .chain(
            pending_mirror
                .iter()
                .filter(|(id, _)| !incoming.contains_key(*id))
                .map(|(id, entry)| (*id, None, Some(entry))),
        )
        .collect();
    work.sort_by_key(|(_, previous, next)| {
        order(
            next.or(*previous)
                .map_or("", |entry| entry.collection.as_str()),
            next.is_none(),
        )
    });

    for (id, previous, next) in work {
        // Edited here while the run talked to the server: the edit and the
        // other device's change merge, and the next run uploads the result.
        if local_before.get(&id) != local_now.get(&id) {
            if local_now.contains_key(&id) && next.is_some_and(|next| !readable(next)) {
                set_local_hash(conn, &id, Some(UNREADABLE))?;
            }
            if let (Some(next), Some(local)) = (next, local_now.get(&id))
                && readable(next)
                && local.collection == next.collection
            {
                let base = local_before
                    .get(&id)
                    .filter(|before| before.collection == next.collection)
                    .map(|before| &before.body);
                let body = super::merge::body(base, local, next, false);
                let merged = Entry {
                    collection: next.collection.clone(),
                    schema: next.schema,
                    body,
                };
                match isolated(
                    conn,
                    &mut settings,
                    &mut applied,
                    |conn, settings, applied| apply_put(conn, settings, &id, &merged, applied),
                ) {
                    Ok(Outcome::Unreadable) => set_local_hash(conn, &id, Some(UNREADABLE))?,
                    Ok(_) => {}
                    Err(error) => tracing::warn!(%error, "a synced item could not be applied"),
                }
            }
            continue;
        }
        let outcome = isolated(
            conn,
            &mut settings,
            &mut applied,
            |conn, settings, applied| {
                Ok(match (previous, next) {
                    (_, Some(next)) if !readable(next) => Outcome::Unreadable,
                    (_, Some(next)) => apply_put(conn, settings, &id, next, applied)?,
                    (Some(previous), None) if went_with_account(conn, settings, &id, previous)? => {
                        Outcome::Kept
                    }
                    (Some(previous), None) => {
                        apply_delete(conn, settings, &id, previous, true, applied)?;
                        Outcome::Applied
                    }
                    // Deleted while this device was out of the group: its own
                    // copy goes too, rather than coming back for every device.
                    (None, None) => match local_before.get(&id) {
                        Some(own) if went_with_account(conn, settings, &id, own)? => Outcome::Kept,
                        Some(own) => {
                            apply_delete(conn, settings, &id, own, false, applied)?;
                            Outcome::Applied
                        }
                        // What this device keeps in an account that didn't
                        // sync when the run started, if anything.
                        None if belongs_to_account(conn, &id)? => Outcome::Kept,
                        None => Outcome::Applied,
                    },
                })
            },
        )
        // One record this device can't take on must not stop every later
        // sync: it is left alone until it changes again, like a value this
        // version can't use.
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "a synced item could not be applied");
            Outcome::Ignored
        });
        match outcome {
            Outcome::Applied | Outcome::Joined => {
                set_local_hash(conn, &id, next.map(body_hash))?;
            }
            // Not this device's item: it never uploads or deletes it.
            Outcome::Ignored | Outcome::Kept => set_local_hash(conn, &id, None)?,
            Outcome::Waiting => {}
            Outcome::Unreadable => {
                let here = local_now.contains_key(&id);
                set_local_hash(conn, &id, here.then_some(UNREADABLE))?;
            }
        }
        // What an account that syncs again kept here differs from the record,
        // and goes up at the next look.
        let shares_own = next.is_some_and(|entry| entry.collection == ACCOUNT)
            && !applied.rejoined.is_empty()
            && rejoined(conn, &id, &applied)?;
        let unsettled = matches!(
            outcome,
            Outcome::Joined | Outcome::Waiting | Outcome::Kept | Outcome::Unreadable
        );
        if !unsettled && !shares_own {
            applied.settled.push(id);
        }
    }

    if serde_json::to_value(&settings)? != settings_before {
        repo::settings::set(conn, &settings)?;
        applied.settings_changed = true;
    }
    // Snoozes and reply reminders that waited for their conversation's mail.
    applied
        .threads_changed
        .extend(repo::snoozes::attach_waiting(
            conn,
            crate::models::now_ms(),
        )?);
    applied
        .threads_changed
        .extend(repo::reply_reminders::attach_waiting(conn)?);
    Ok(applied)
}

/// Apply one record so that an error undoes only its own changes: to the
/// database, to `settings` and to `applied`.
fn isolated<T>(
    conn: &Connection,
    settings: &mut Settings,
    applied: &mut Applied,
    step: impl FnOnce(&Connection, &mut Settings, &mut Applied) -> Result<T>,
) -> Result<T> {
    conn.execute_batch("SAVEPOINT apply_record")?;
    let (settings_before, applied_before) = (settings.clone(), applied.clone());
    match step(conn, settings, applied) {
        Ok(value) => {
            conn.execute_batch("RELEASE apply_record")?;
            Ok(value)
        }
        Err(error) => {
            conn.execute_batch("ROLLBACK TO apply_record; RELEASE apply_record")?;
            *settings = settings_before;
            *applied = applied_before;
            Err(error)
        }
    }
}

fn apply_put(
    conn: &Connection,
    settings: &mut Settings,
    id: &RecordId,
    entry: &Entry,
    applied: &mut Applied,
) -> Result<Outcome> {
    match entry.collection.as_str() {
        PREF => {
            let (Some(key), Some(value)) = (
                entry.body.get("key").and_then(Value::as_str),
                entry.body.get("value"),
            ) else {
                return Ok(Outcome::Ignored);
            };
            if !SYNCED_PREFERENCES.contains(&key) {
                return Ok(Outcome::Ignored);
            }
            let mut object = serde_json::to_value(&*settings)?;
            if let Some(fields) = object.as_object_mut() {
                fields.insert(key.to_owned(), value.clone());
            }
            match serde_json::from_value::<Settings>(object) {
                Ok(updated) => {
                    *settings = updated;
                    Ok(Outcome::Applied)
                }
                Err(error) => {
                    tracing::warn!(%error, key, "a synced preference does not fit this version");
                    Ok(Outcome::Ignored)
                }
            }
        }
        ACCOUNT => apply_account(conn, settings, id, &entry.body, applied),
        SIGNATURE => {
            let ids = account_ids(conn)?;
            let (Some(signature_id), Some(account), Some(name), Some(html)) = (
                entry.body.get("id").and_then(Value::as_str),
                entry.body.get("account").and_then(Value::as_str),
                entry.body.get("name").and_then(Value::as_str),
                entry.body.get("html").and_then(Value::as_str),
            ) else {
                return Ok(Outcome::Ignored);
            };
            // Its account has not arrived yet; a later run applies it.
            let Some(account_id) = ids.by_sync.get(account).copied() else {
                return Ok(Outcome::Waiting);
            };
            let signature = Signature {
                id: signature_id.to_owned(),
                account_id,
                name: name.to_owned(),
                html: crate::signatures::sanitize_html(html),
            };
            if joining(conn)? || applied.rejoined.contains(&account_id) {
                adopt_signature_twin(settings, &signature);
            }
            match settings
                .signature_list
                .iter_mut()
                .find(|existing| existing.id == signature.id)
            {
                Some(existing) => *existing = signature,
                None => settings.signature_list.push(signature),
            }
            Ok(Outcome::Applied)
        }
        PROFILE => {
            let ids = account_ids(conn)?;
            let (Some(profile_id), Some(name), Some(color)) = (
                entry.body.get("id").and_then(Value::as_str),
                entry.body.get("name").and_then(Value::as_str),
                entry.body.get("color").and_then(Value::as_str),
            ) else {
                return Ok(Outcome::Ignored);
            };
            let account_ids: Vec<i64> = entry
                .body
                .get("accounts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|account| ids.by_sync.get(account.as_str()?).copied())
                .collect();
            let mut profile = MailProfile {
                id: profile_id.to_owned(),
                name: name.to_owned(),
                color: color.to_owned(),
                account_ids,
            };
            if joining(conn)? {
                adopt_profile_twin(settings, &mut profile);
            }
            // The accounts that don't sync are in it on this device only: no
            // other device can say that they left it.
            for account in settings
                .mail_profiles
                .iter()
                .filter(|existing| existing.id == profile.id)
                .flat_map(|existing| &existing.account_ids)
            {
                if !ids.by_local.contains_key(account) && !profile.account_ids.contains(account) {
                    profile.account_ids.push(*account);
                }
            }
            // An account belongs to one profile at most.
            for other in settings
                .mail_profiles
                .iter_mut()
                .filter(|p| p.id != profile.id)
            {
                other
                    .account_ids
                    .retain(|account| !profile.account_ids.contains(account));
            }
            match settings
                .mail_profiles
                .iter_mut()
                .find(|existing| existing.id == profile.id)
            {
                Some(existing) => *existing = profile,
                None => settings.mail_profiles.push(profile),
            }
            Ok(Outcome::Applied)
        }
        TEMPLATE => apply_template(conn, id, &entry.body),
        SNOOZE => apply_snooze(conn, id, &entry.body, applied),
        SCHEDULED => apply_scheduled(conn, id, &entry.body, applied),
        REMINDER => apply_reminder(conn, id, &entry.body, applied),
        SIGN_IN => apply_sign_in(conn, id, &entry.body),
        BLOCK => apply_block(conn, &entry.body, applied),
        APP_KEYS => apply_app_keys(conn, id, &entry.body),
        // Other devices describe themselves; the app reads them from the
        // mirror, and only each device writes its own.
        DEVICE => Ok(Outcome::Ignored),
        _ => Ok(Outcome::Ignored),
    }
}

/// Whether `ours` and `theirs` are one account: over the same protocol, and
/// for a shared mailbox, the same one of the same account. What is shared
/// with one of the user's accounts can be an account of theirs too, which
/// they signed in to on another device, and neither may become the other.
fn same_account(ours: &AccountConfig, theirs: &PortableAccountConfig) -> bool {
    let kind = |config: &PortableAccountConfig| {
        let connection = &config.settings.connection;
        let owner = connection.oauth_login_email.as_deref().map(str::trim);
        let shared = owner
            .filter(|owner| !owner.is_empty())
            .map(|owner| (mailbox_key(owner), config.jmap_account_id.clone()));
        (config.provider, config.mail_protocol, shared)
    };
    kind(&PortableAccountConfig::from(ours)) == kind(theirs)
}

/// Whether an account that signs in here as `here` takes the sign-in of
/// `config` from another device: an Exchange account that signs in with the
/// computer's Kerberos sign-in switches to the password entered on a device
/// without one (#809), whose password arrives as a shared sign-in.
fn takes_password(here: AuthKind, config: &PortableAccountConfig) -> bool {
    here == AuthKind::Device
        && config.auth_kind == AuthKind::Password
        && config.mail_protocol == MailProtocol::Exchange
}

fn apply_account(
    conn: &Connection,
    settings: &mut Settings,
    id: &RecordId,
    body: &Value,
    applied: &mut Applied,
) -> Result<Outcome> {
    let config: PortableAccountConfig = match serde_json::from_value(body.clone()) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "a synced account does not fit this version");
            return Ok(Outcome::Unreadable);
        }
    };
    // A newer version may allow what this one refuses.
    if crate::validate_portable_account(&config).is_err() {
        return Ok(Outcome::Unreadable);
    }
    let mut name = config.name.as_deref().and_then(clean_account_name);
    let sync_id = sync_id_hex(id);
    let mut local = conn
        .query_row(
            "SELECT id FROM accounts WHERE sync_id = ?1",
            params![sync_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    let mut rejoins = false;
    let mut adopted = false;
    let mut outcome = Outcome::Applied;
    if local.is_none() {
        // The same mailbox added on two devices before they synced: they
        // become one account, under one id every device agrees on.
        let existing = match repo::accounts::find_by_mailbox(conn, config.email.trim())? {
            Some(existing) => repo::accounts::get_config(conn, existing.id)?,
            // A JMAP shared mailbox is named after its account until the user
            // may send from it, which only one of the devices may know yet.
            None if config.jmap_account_id.is_some() => repo::accounts::list_configs(conn)?
                .into_iter()
                .find(|ours| ours.jmap_shared_mailbox() && same_account(ours, &config)),
            None => None,
        };
        if let Some(existing) = existing {
            // The same address over another protocol or sign-in, or shared
            // with another account on one of the devices: this device keeps
            // its own account, and the other device its own.
            if existing.auth_kind != config.auth_kind || !same_account(&existing, &config) {
                return Ok(Outcome::Ignored);
            }
            let own: Option<String> = conn.query_row(
                "SELECT sync_id FROM accounts WHERE id = ?1",
                params![existing.id],
                |row| row.get(0),
            )?;
            // Removed on another device, and added again since.
            let removed = match own.as_deref().and_then(sync_id_bytes) {
                Some(own) => mirrored_deletion(conn, &own)?.is_some(),
                None => true,
            };
            rejoins = removed && (own.is_some() || !joining(conn)?);
            // An id the server already has stays unless the other one is
            // smaller: the device with the larger id adopts the smaller and
            // deletes its own, so both end with one account.
            let keep_own = !removed
                && own.as_deref().is_some_and(|own| {
                    own < sync_id.as_str() && server_knows(conn, own).unwrap_or(true)
                });
            if keep_own {
                return Ok(Outcome::Ignored);
            }
            conn.execute(
                "UPDATE accounts SET sync_id = ?1 WHERE id = ?2",
                params![sync_id, existing.id],
            )?;
            local = Some(existing.id);
            adopted = true;
        }
    }
    let local_id = match local {
        Some(local_id) => {
            let Some(current) = repo::accounts::get_config(conn, local_id)? else {
                return Ok(Outcome::Ignored);
            };
            if !same_account(&current, &config)
                || !(current.auth_kind == config.auth_kind
                    || takes_password(current.auth_kind, &config))
            {
                tracing::warn!("a synced account opens another way; keeping this device's");
                return Ok(Outcome::Ignored);
            }
            if rejoins {
                name = name.or_else(|| current.name.clone());
                applied.rejoined.push(local_id);
            }
            let synced = own_where_none_chosen(&current.settings, &config.settings, body)?;
            if synced != config.settings {
                outcome = Outcome::Joined;
            }
            let mut settings_json = merged_account_settings(&current.settings, &synced);
            if adopted {
                // An account set up again on another device comes without
                // favorites. The ones here stay with it.
                for (path, place) in &current.settings.favorite_folders {
                    settings_json
                        .favorite_folders
                        .entry(path.clone())
                        .or_insert_with(|| {
                            outcome = Outcome::Joined;
                            *place
                        });
                }
            }
            let elsewhere = current.username != config.username
                || current.jmap_url != config.jmap_url
                || current.ews_url != config.ews_url
                || current.incoming_host != config.incoming_host
                || current.incoming_port != config.incoming_port
                || current.smtp_host != config.smtp_host
                || current.smtp_port != config.smtp_port;
            let reconnect = elsewhere
                || current.auth_kind != config.auth_kind
                || current.settings.connection != config.settings.connection;
            conn.execute(
                "UPDATE accounts SET display_name = ?1, username = ?2, jmap_url = ?3,
                        ews_url = ?4, incoming_host = ?5, incoming_port = ?6, smtp_host = ?7,
                        smtp_port = ?8, settings_json = ?9, name = ?10, auth_kind = ?12
                 WHERE id = ?11",
                params![
                    config.display_name,
                    config.username.trim(),
                    config.jmap_url.trim(),
                    config.ews_url.trim(),
                    config.incoming_host.trim(),
                    config.incoming_port,
                    config.smtp_host.trim(),
                    config.smtp_port,
                    serde_json::to_string(&settings_json)?,
                    name,
                    local_id,
                    config.auth_kind
                ],
            )?;
            if elsewhere {
                applied.follow_ups.push(FollowUp::EndSends(local_id));
            }
            if reconnect {
                applied.follow_ups.push(FollowUp::RestartAccount(local_id));
            }
            // Folders chosen for roles on another device take them here at
            // once, rather than at the next reading of the folder list.
            if config.mail_protocol == MailProtocol::Imap
                && settings_json.folder_roles != current.settings.folder_roles
            {
                repo::folders::apply_chosen_roles(conn, local_id, &settings_json.folder_roles)?;
                applied.folders_changed = true;
            }
            // So do the folders hidden there (#253), and the favorites.
            if settings_json.hidden_folders != current.settings.hidden_folders
                || settings_json.favorite_folders != current.settings.favorite_folders
            {
                applied.folders_changed = true;
            }
            local_id
        }
        None => {
            // A new POP3 account keeps all mail on the server until the user
            // chooses otherwise here: another device may still need it.
            let mut account_settings = config.settings.clone();
            account_settings.company_directory = false;
            account_settings.keep_on_server = Default::default();
            // Signing and encrypting need this device's own keys.
            account_settings.security = Default::default();
            let local_id = repo::accounts::insert_with_sync_state(
                conn,
                &repo::accounts::NewAccount {
                    email: config.email.trim(),
                    display_name: config.display_name.as_deref(),
                    avatar_url: None,
                    provider: config.provider,
                    auth_kind: config.auth_kind,
                    mail_protocol: config.mail_protocol,
                    username: config.username.trim(),
                    jmap_url: config.jmap_url.trim(),
                    // A JMAP shared mailbox's account in its owner's Session.
                    jmap_account_id: config.jmap_account_id.as_deref(),
                    ews_url: config.ews_url.trim(),
                    incoming_host: config.incoming_host.trim(),
                    incoming_port: config.incoming_port,
                    smtp_host: config.smtp_host.trim(),
                    smtp_port: config.smtp_port,
                },
                &account_settings,
                // Signed out until its password or sign-in arrives, or the
                // user signs in here. One that signs in with the computer's
                // Kerberos sign-in tries this computer's at once.
                if config.auth_kind == AuthKind::Device {
                    "idle"
                } else {
                    "needs_reauth"
                },
            )?;
            conn.execute(
                "UPDATE accounts SET sync_id = ?1, name = ?2 WHERE id = ?3",
                params![sync_id, name, local_id],
            )?;
            if config.auth_kind == AuthKind::Device {
                applied.follow_ups.push(FollowUp::RestartAccount(local_id));
            }
            local_id
        }
    };
    if let Some(sort_order) = body.get("sortOrder").and_then(Value::as_i64) {
        conn.execute(
            "UPDATE accounts SET sort_order = ?1 WHERE id = ?2",
            params![sort_order, local_id],
        )?;
    }
    let key = local_id.to_string();
    let text = |field: &str| body.get(field).and_then(Value::as_str).map(str::to_owned);
    let defaults = body
        .get("signatureDefaults")
        .and_then(|value| serde_json::from_value::<SignatureDefaults>(value.clone()).ok());
    // An account that was added again has none of its own yet: what it had on
    // this device stays, and goes to the others.
    let keeps = |theirs: bool| rejoins && !theirs;
    if !keeps(text("color").is_some()) {
        set_or_remove(&mut settings.account_colors, &key, text("color"));
    }
    if !keeps(text("theme").is_some()) {
        set_or_remove(&mut settings.account_themes, &key, text("theme"));
    }
    if !keeps(defaults.is_some()) {
        match defaults {
            Some(defaults) => {
                settings.signature_defaults.insert(key, defaults);
            }
            None => {
                settings.signature_defaults.remove(&key);
            }
        }
    }
    applied.accounts_changed = true;
    Ok(outcome)
}

/// Create or update a template from another device. Shortcuts are unique:
/// when two templates claim one, the one with the smaller sync id keeps it,
/// on every device.
fn apply_template(conn: &Connection, id: &RecordId, body: &Value) -> Result<Outcome> {
    let (Some(name), Some(body_text)) = (
        body.get("name").and_then(Value::as_str),
        body.get("bodyText").and_then(Value::as_str),
    ) else {
        return Ok(Outcome::Ignored);
    };
    let subject = body.get("subject").and_then(Value::as_str);
    let mut shortcut = body
        .get("shortcut")
        .and_then(Value::as_str)
        .filter(|shortcut| !shortcut.is_empty());
    let sync_id = sync_id_hex(id);
    if joining(conn)? {
        adopt_template_twin(conn, &sync_id, name, subject, body_text)?;
    }
    if let Some(wanted) = shortcut {
        let holder: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT id, sync_id FROM snippets
                 WHERE shortcut = ?1 AND (sync_id IS NULL OR sync_id <> ?2)",
                params![wanted, sync_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((holder, holder_sync_id)) = holder {
            if holder_sync_id.is_some_and(|other| other < sync_id) {
                shortcut = None;
            } else {
                conn.execute(
                    "UPDATE snippets SET shortcut = NULL WHERE id = ?1",
                    params![holder],
                )?;
            }
        }
    }
    let updated = conn.execute(
        "UPDATE snippets SET name = ?2, shortcut = ?3, subject = ?4, body_text = ?5
         WHERE sync_id = ?1",
        params![sync_id, name, shortcut, subject, body_text],
    )?;
    if updated == 0 {
        conn.execute(
            "INSERT INTO snippets (name, shortcut, subject, body_text, sync_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name, shortcut, subject, body_text, sync_id],
        )?;
    }
    Ok(Outcome::Applied)
}

/// Whether this device is joining a group: its first run takes the group's
/// items before it uploads any of its own.
fn joining(conn: &Connection) -> Result<bool> {
    Ok(conn
        .query_row("SELECT adopting FROM device_sync WHERE id = 1", [], |row| {
            row.get(0)
        })
        .optional()?
        .unwrap_or(false))
}

/// Joining a group, the same template made here becomes the group's, rather
/// than both syncing.
fn adopt_template_twin(
    conn: &Connection,
    sync_id: &str,
    name: &str,
    subject: Option<&str>,
    body_text: &str,
) -> Result<()> {
    let known: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM snippets WHERE sync_id = ?1)",
        params![sync_id],
        |row| row.get(0),
    )?;
    if known {
        return Ok(());
    }
    let mut statement = conn.prepare(
        "SELECT id, sync_id FROM snippets
         WHERE name = ?1 AND subject IS ?2 AND body_text = ?3 ORDER BY id",
    )?;
    let twins = statement
        .query_map(params![name, subject, body_text], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (twin, twin_sync_id) in twins {
        if let Some(twin_sync_id) = twin_sync_id
            && server_knows(conn, &twin_sync_id)?
        {
            continue;
        }
        conn.execute(
            "UPDATE snippets SET sync_id = ?1 WHERE id = ?2",
            params![sync_id, twin],
        )?;
        break;
    }
    Ok(())
}

/// Joining a group, the same signature made here takes the group's id, and
/// so do the defaults that name it.
fn adopt_signature_twin(settings: &mut Settings, signature: &Signature) {
    if settings
        .signature_list
        .iter()
        .any(|existing| existing.id == signature.id)
    {
        return;
    }
    let Some(twin) = settings.signature_list.iter_mut().find(|existing| {
        existing.account_id == signature.account_id
            && existing.name == signature.name
            && existing.html == signature.html
    }) else {
        return;
    };
    let old = std::mem::replace(&mut twin.id, signature.id.clone());
    for defaults in settings.signature_defaults.values_mut() {
        for named in [&mut defaults.new_id, &mut defaults.reply_id] {
            if named.as_deref() == Some(old.as_str()) {
                *named = Some(signature.id.clone());
            }
        }
    }
}

/// Joining a group, the profile of the same name made here becomes the
/// group's: it takes the group's id and keeps its own accounts too.
fn adopt_profile_twin(settings: &mut Settings, profile: &mut MailProfile) {
    if settings
        .mail_profiles
        .iter()
        .any(|existing| existing.id == profile.id)
    {
        return;
    }
    let name = profile.name.trim().to_lowercase();
    let Some(twin) = settings
        .mail_profiles
        .iter_mut()
        .find(|existing| existing.name.trim().to_lowercase() == name)
    else {
        return;
    };
    let old = std::mem::replace(&mut twin.id, profile.id.clone());
    for account in &twin.account_ids {
        if !profile.account_ids.contains(account) {
            profile.account_ids.push(*account);
        }
    }
    if settings.active_mail_profile.as_deref() == Some(old.as_str()) {
        settings.active_mail_profile = Some(profile.id.clone());
    }
}

/// Snooze a conversation as another device did. The shared snooze is kept
/// even before the conversation's mail arrives here; it snoozes it then.
fn apply_snooze(
    conn: &Connection,
    id: &RecordId,
    body: &Value,
    applied: &mut Applied,
) -> Result<Outcome> {
    let (Some(account), Some(anchor), Some(wake_at)) = (
        body.get("account").and_then(Value::as_str),
        body.get("anchor").filter(|anchor| anchor.is_object()),
        body.get("wakeAt").and_then(Value::as_i64),
    ) else {
        return Ok(Outcome::Ignored);
    };
    let Some(account_id) = account_ids(conn)?.by_sync.get(account).copied() else {
        return Ok(Outcome::Waiting);
    };
    // Already over: taken on as gone, so this device removes it everywhere.
    if wake_at <= crate::models::now_ms() {
        return Ok(Outcome::Applied);
    }
    let sync_id = sync_id_hex(id);
    conn.execute(
        "INSERT INTO synced_snoozes (sync_id, account_id, anchor, wake_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(sync_id) DO UPDATE SET
           account_id = excluded.account_id, anchor = excluded.anchor,
           wake_at = excluded.wake_at",
        params![sync_id, account_id, anchor.to_string(), wake_at],
    )?;
    if let Some(thread) = repo::snoozes::attach(conn, &sync_id, account_id, anchor, wake_at)? {
        applied.threads_changed.push(thread);
    }
    Ok(Outcome::Applied)
}

/// Take on a reply reminder another device set or moved. It is kept before
/// its message arrives here, and its conversation comes back then if nobody
/// replied.
/// Another device's password or sign-in: kept sealed until the install step
/// moves it into the credential store (sign_ins.rs).
/// A sender blocked on another device: this device turns away what they
/// mail it from now on. Mail from them already in an inbox here stays there,
/// as the device that blocked them moved what it had, and moving it again
/// here could not be undone from there.
fn apply_block(conn: &Connection, body: &Value, applied: &mut Applied) -> Result<Outcome> {
    let (Some(address), Some(blocked_at)) = (
        body.get("address")
            .and_then(Value::as_str)
            .and_then(repo::blocked::normalized),
        body.get("blockedAt").and_then(Value::as_i64),
    ) else {
        return Ok(Outcome::Ignored);
    };
    if repo::blocked::put(conn, &address, blocked_at)? {
        applied.blocked_changed = true;
    }
    Ok(Outcome::Applied)
}

fn apply_sign_in(conn: &Connection, id: &RecordId, body: &Value) -> Result<Outcome> {
    let Some(record) = super::sign_ins::parse(body) else {
        return Ok(Outcome::Ignored);
    };
    let Some(account_id) = account_ids(conn)?.by_sync.get(record.account).copied() else {
        return Ok(Outcome::Waiting);
    };
    let kept = repo::sign_ins::share_of_record(conn, id)?.is_some();
    match record.sealed {
        Some(sealed) => {
            // Only a device of the kind it was made for takes it on.
            if super::sign_ins::works_here(conn, account_id, record.kind, record.family)? {
                repo::sign_ins::put_arrival(
                    conn,
                    &repo::sign_ins::Arrival {
                        account_id,
                        kind: record.kind.as_str().into(),
                        family: record.family.into(),
                        record_id: *id,
                        sealed: sealed.clone(),
                    },
                )?;
            }
            if kept {
                repo::sign_ins::follow_record(conn, id, &sealed)?;
            }
        }
        // It stopped working on another device: this one says so too, and
        // one whose sign-in works shares that one instead.
        None if kept => {
            repo::sign_ins::follow_stale(conn, id, record.rejected.as_deref())?;
        }
        None => {}
    }
    // Only a record this device keeps a share of is its item. It never
    // uploads or deletes the others: those of other kinds of device, and
    // those it hasn't taken on yet.
    Ok(if kept {
        Outcome::Applied
    } else {
        Outcome::Ignored
    })
}

/// App keys another device shared: only devices of the kind they're for
/// take them on, and never upload or delete the others.
fn apply_app_keys(conn: &Connection, id: &RecordId, body: &Value) -> Result<Outcome> {
    let Some(record) = super::app_keys::parse(body) else {
        return Ok(Outcome::Ignored);
    };
    if record.family != super::sign_ins::this_family() {
        return Ok(Outcome::Ignored);
    }
    repo::app_keys::arrive(
        conn,
        record.provider.as_str(),
        record.family,
        id,
        &record.sealed,
    )?;
    Ok(Outcome::Applied)
}

fn apply_reminder(
    conn: &Connection,
    id: &RecordId,
    body: &Value,
    applied: &mut Applied,
) -> Result<Outcome> {
    let (Some(account), Some(message_id), Some(remind_at)) = (
        body.get("account").and_then(Value::as_str),
        body.get("messageId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty()),
        body.get("remindAt").and_then(Value::as_i64),
    ) else {
        return Ok(Outcome::Ignored);
    };
    let Some(account_id) = account_ids(conn)?.by_sync.get(account).copied() else {
        return Ok(Outcome::Waiting);
    };
    if let Some(thread) = repo::reply_reminders::put_shared(
        conn,
        &sync_id_hex(id),
        account_id,
        message_id,
        remind_at,
    )? {
        applied.threads_changed.push(thread);
    }
    Ok(Outcome::Applied)
}

/// Take on a send another device scheduled, claimed or finished.
fn apply_scheduled(
    conn: &Connection,
    id: &RecordId,
    body: &Value,
    applied: &mut Applied,
) -> Result<Outcome> {
    let Some(record) = super::scheduled::parse(body) else {
        return Ok(Outcome::Ignored);
    };
    let sync_id = sync_id_hex(id);
    let account_id = match account_ids(conn)?.by_sync.get(record.account) {
        Some(account_id) => *account_id,
        // Its account no longer syncs here.
        None => match repo::synced_sends::get(conn, &sync_id)? {
            Some(send) => send.account_id,
            None => return Ok(Outcome::Waiting),
        },
    };
    let shared = repo::synced_sends::Shared {
        account_id,
        message_id: record.message_id,
        send_at: record.send_at,
        origin: record.origin,
        draft_ref: record.draft,
        state: record.state,
        error: record.error,
        claimed_by: record.claim.map(|(device, _)| device),
        claim_until: record.claim.map(|(_, until)| until),
        sending: record.sending,
    };
    let held = repo::synced_sends::get(conn, &sync_id)?.and_then(|send| send.action_id);
    if let Some(thread) = super::scheduled::put(conn, &sync_id, &shared, crate::models::now_ms())? {
        applied.threads_changed.push(thread);
    }
    // One that went out may have an older text than the draft here.
    if shared.error == Some(super::scheduled::MAYBE_SENT)
        || shared.state == repo::synced_sends::SENT
    {
        let untold = repo::actions::untold_uncertain_sends(conn)?.into_iter();
        let untold = untold.map(|send| send.action_id);
        applied
            .maybe_sent
            .extend(untold.filter(|send| Some(*send) == held));
    }
    // An IMAP or POP3 message travels with its schedule, or in a file. A
    // message in a file stays here once fetched, while the record names that
    // file: another one holds the message as it was edited since.
    let file = record.file_ref();
    let (fetched_from, _) = repo::synced_sends::file(conn, &sync_id)?;
    match record.message() {
        Some(mime) => repo::synced_sends::put_mime(conn, &sync_id, Some(&mime))?,
        None if file.is_some() && file == fetched_from => {}
        None => repo::synced_sends::put_mime(conn, &sync_id, None)?,
    }
    repo::synced_sends::put_file(
        conn,
        &sync_id,
        file.as_deref(),
        record.preview_bytes().as_deref(),
    )?;
    Ok(Outcome::Applied)
}

/// Whether the server has seen the record with this sync id: it is mirrored,
/// even as a deletion, or waiting to upload.
fn server_knows(conn: &Connection, sync_id: &str) -> Result<bool> {
    let Some(id) = sync_id_bytes(sync_id) else {
        return Ok(false);
    };
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM device_sync_mirror WHERE record_id = ?1)
             OR EXISTS (SELECT 1 FROM device_sync_outbox WHERE record_id = ?1)",
        params![&id[..]],
        |row| row.get(0),
    )?)
}

fn set_or_remove(
    map: &mut std::collections::HashMap<String, String>,
    key: &str,
    value: Option<String>,
) {
    match value {
        Some(value) => {
            map.insert(key.to_owned(), value);
        }
        None => {
            map.remove(key);
        }
    }
}

/// The synced account settings over this device's own mail history, POP3
/// retention and OpenPGP settings, and over whether the user can send from
/// it, which this device asks the server itself.
fn merged_account_settings(current: &AccountSettings, synced: &AccountSettings) -> AccountSettings {
    let mut merged = AccountSettings {
        mail_history: current.mail_history,
        download: current.download,
        unsynced_folders: current.unsynced_folders.clone(),
        company_directory: current.company_directory
            && current.microsoft_tenant == synced.microsoft_tenant,
        keep_on_server: current.keep_on_server,
        check_interval: current.check_interval,
        push: current.push,
        notifications: current.notifications,
        security: current.security.clone(),
        receives_only: current.receives_only,
        archive_refused: current.archive_refused.clone(),
        // Mail stays in those folders whatever a device that never had the
        // choice says.
        archived_by_date: current.archived_by_date || synced.archived_by_date,
        ..synced.clone()
    };
    merged.connection.proxy = current.connection.proxy.clone();
    merged.connection.server_timeout_secs = current.connection.server_timeout_secs;
    merged
}

/// The settings `synced` of an account's record `body`, with this device's own
/// for those that the record lacks: nobody in the group has chosen there (see
/// [`leave_out_defaults`]), so a choice made here stays, and goes up.
fn own_where_none_chosen(
    own: &AccountSettings,
    synced: &AccountSettings,
    body: &Value,
) -> Result<AccountSettings> {
    let own = serde_json::to_value(own)?;
    let mut settings = serde_json::to_value(synced)?;
    // One that is left out when empty isn't among them.
    for (key, value) in settings.as_object_mut().into_iter().flatten() {
        if body["settings"].get(key).is_none()
            && !PER_DEVICE_ACCOUNT_SETTINGS.contains(&key.as_str())
            && let Some(own) = own.get(key)
        {
            *value = own.clone();
        }
    }
    Ok(serde_json::from_value(settings)?)
}

/// After a run's records are applied: each record taken on or left alone
/// keeps the hash of the item as this device now has it, from `local`, a
/// snapshot taken after applying. An item this device keeps its own way,
/// such as an account it uses over another protocol, is then not sent back
/// over the other device's, and one it can't show yet isn't deleted for
/// missing.
pub(crate) fn settle(
    conn: &Connection,
    settled: &[RecordId],
    local: &BTreeMap<RecordId, Entry>,
) -> Result<()> {
    for id in settled {
        set_local_hash(conn, id, local.get(id).map(body_hash))?;
    }
    Ok(())
}

/// Whether a record that was deleted belongs to an account: a signature, a
/// snooze or a reminder.
fn belongs_to_account(conn: &Connection, id: &RecordId) -> Result<bool> {
    Ok(mirrored_deletion(conn, id)?.is_some_and(|(collection, _)| {
        matches!(collection.as_str(), SIGNATURE | SNOOZE | REMINDER)
    }))
}

/// Whether a record was deleted because its account went from another device,
/// and not because somebody deleted it there: this device, which keeps the
/// account, then keeps it too. `previous` is the record as it was.
///
/// The device that removed the account deleted both together. One that keeps
/// the account deletes the record later, once it knows that the account no
/// longer syncs. Both show in the deletions the server has, whichever of them
/// came here first.
fn went_with_account(
    conn: &Connection,
    settings: &Settings,
    id: &RecordId,
    previous: &Entry,
) -> Result<bool> {
    let account = previous.body.get("account").and_then(Value::as_str);
    let Some((account, account_id)) =
        account.and_then(|account| Some((account, sync_id_bytes(account)?)))
    else {
        return Ok(false);
    };
    let sync_id = sync_id_hex(id);
    let held_by = |sql: &str| {
        conn.query_row(sql, params![sync_id], |row| row.get::<_, i64>(0))
            .optional()
    };
    let holder = match previous.collection.as_str() {
        SIGNATURE => settings
            .signature_list
            .iter()
            .find(|signature| {
                previous.body.get("id").and_then(Value::as_str) == Some(signature.id.as_str())
            })
            .map(|signature| signature.account_id),
        SNOOZE => held_by("SELECT account_id FROM synced_snoozes WHERE sync_id = ?1")?,
        REMINDER => held_by("SELECT account_id FROM reply_reminders WHERE sync_id = ?1")?,
        _ => return Ok(false),
    };
    let (Some(holder), Some((_, account_gone)), Some((_, gone))) = (
        holder,
        mirrored_deletion(conn, &account_id)?,
        mirrored_deletion(conn, id)?,
    ) else {
        return Ok(false);
    };
    if deleted_together(&account_gone, &gone) {
        return Ok(true);
    }
    let syncs_as: Option<String> = conn.query_row(
        "SELECT sync_id FROM accounts WHERE id = ?1",
        params![holder],
        |row| row.get(0),
    )?;
    Ok(gone > account_gone && syncs_as.is_none_or(|sync_id| sync_id == account))
}

/// Delete what somebody deleted for good while this device was away: it had
/// gone with its account before, stayed here, and was shared again by another
/// device that kept it. `after` is the app's state now.
pub(crate) fn drop_deleted_again(
    conn: &Connection,
    deleted_again: &[RecordId],
    local_before: &BTreeMap<RecordId, Entry>,
    after: &BTreeMap<RecordId, Entry>,
) -> Result<Applied> {
    let mut applied = Applied::default();
    let mut settings = repo::settings::get(conn)?;
    for id in deleted_again {
        let Some(own) = after.get(id).filter(|_| !local_before.contains_key(id)) else {
            continue;
        };
        if !belongs_to_account(conn, id)? || went_with_any_account(conn, id)? {
            continue;
        }
        apply_delete(conn, &mut settings, id, own, false, &mut applied)?;
        applied.settings_changed |= own.collection == SIGNATURE;
    }
    if applied.settings_changed {
        repo::settings::set(conn, &settings)?;
    }
    Ok(applied)
}

/// Whether a device deleted an account together with this record.
fn went_with_any_account(conn: &Connection, id: &RecordId) -> Result<bool> {
    let Some((_, gone)) = mirrored_deletion(conn, id)? else {
        return Ok(false);
    };
    let mut accounts = conn.prepare(
        "SELECT record_id FROM device_sync_mirror WHERE collection = ?1 AND body IS NULL",
    )?;
    let accounts = accounts
        .query_map(params![ACCOUNT], |row| row.get::<_, RecordId>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for account in accounts {
        if let Some((_, account_gone)) = mirrored_deletion(conn, &account)?
            && deleted_together(&account_gone, &gone)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the account of this record is one of those that sync again.
fn rejoined(conn: &Connection, id: &RecordId, applied: &Applied) -> Result<bool> {
    let local: Option<i64> = conn
        .query_row(
            "SELECT id FROM accounts WHERE sync_id = ?1",
            params![sync_id_hex(id)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(local.is_some_and(|local| applied.rejoined.contains(&local)))
}

/// Take on that the record is gone from the group. `last` says whether
/// `previous` is the last version it had there.
fn apply_delete(
    conn: &Connection,
    settings: &mut Settings,
    id: &RecordId,
    previous: &Entry,
    last: bool,
    applied: &mut Applied,
) -> Result<()> {
    match previous.collection.as_str() {
        // Removed on another device. Sync alone never removes an account,
        // its sign-in or its mail here: the account stays, synced no more,
        // for the user to remove here too if they want, and so does what
        // belongs to it (see `went_with_account`). Added again on any device,
        // it syncs again (see `apply_account`).
        ACCOUNT => {
            if let Some(local_id) = conn
                .query_row(
                    "SELECT id FROM accounts WHERE sync_id = ?1",
                    params![sync_id_hex(id)],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
            {
                conn.execute(
                    "UPDATE accounts SET sync_id = NULL WHERE id = ?1",
                    params![local_id],
                )?;
                applied.accounts_changed = true;
            }
        }
        SIGNATURE => {
            if let Some(signature_id) = previous.body.get("id").and_then(Value::as_str) {
                settings
                    .signature_list
                    .retain(|signature| signature.id != signature_id);
                for defaults in settings.signature_defaults.values_mut() {
                    if defaults.new_id.as_deref() == Some(signature_id) {
                        defaults.new_id = None;
                    }
                    if defaults.reply_id.as_deref() == Some(signature_id) {
                        defaults.reply_id = None;
                    }
                }
            }
        }
        PROFILE => {
            if let Some(profile_id) = previous.body.get("id").and_then(Value::as_str) {
                settings
                    .mail_profiles
                    .retain(|profile| profile.id != profile_id);
                if settings.active_mail_profile.as_deref() == Some(profile_id) {
                    settings.active_mail_profile = None;
                }
            }
        }
        TEMPLATE => {
            conn.execute(
                "DELETE FROM snippets WHERE sync_id = ?1",
                params![sync_id_hex(id)],
            )?;
        }
        SNOOZE => {
            let sync_id = sync_id_hex(id);
            let thread: Option<i64> = conn
                .query_row(
                    "SELECT thread_id FROM synced_snoozes WHERE sync_id = ?1",
                    params![sync_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            conn.execute(
                "DELETE FROM synced_snoozes WHERE sync_id = ?1",
                params![sync_id],
            )?;
            if let Some(thread) = thread {
                // Unsnoozed, archived or woken on another device.
                repo::snoozes::clear_local(conn, thread)?;
                let woke_at = previous
                    .body
                    .get("wakeAt")
                    .and_then(Value::as_i64)
                    .filter(|wake_at| *wake_at <= crate::models::now_ms() + 60_000);
                if let Some(wake_at) = woke_at {
                    repo::snoozes::mark_woken(conn, thread, wake_at)?;
                }
                applied.threads_changed.push(thread);
            }
        }
        SCHEDULED => {
            let last = super::scheduled::parse(&previous.body).filter(|_| last);
            let now = crate::models::now_ms();
            let removed = super::scheduled::remove(
                conn,
                &sync_id_hex(id),
                last.as_ref(),
                &applied.rejoined,
                now,
            )?;
            applied.threads_changed.extend(removed.thread);
            applied.sends_due.extend(removed.nudge);
            applied.maybe_sent.extend(removed.maybe_sent);
        }
        // Dismissed, or answered, on another device.
        REMINDER => {
            if let Some(thread) = repo::reply_reminders::delete(conn, &sync_id_hex(id))? {
                applied.threads_changed.push(thread);
            }
        }
        // Unblocked on another device. What is in Spam stays, as when this
        // device unblocks.
        BLOCK => {
            if let Some(address) = previous
                .body
                .get("address")
                .and_then(Value::as_str)
                .and_then(repo::blocked::normalized)
                && repo::blocked::unblock(conn, &address)?
            {
                applied.blocked_changed = true;
            }
        }
        // Turned off, or its account went. Credentials already stored here
        // stay: they are this device's sign-in now.
        SIGN_IN => {
            repo::sign_ins::drop_arrivals_of_record(conn, id)?;
            repo::sign_ins::forget_record(conn, id)?;
        }
        // The keys already in this device's settings stay.
        APP_KEYS => repo::app_keys::forget_record(conn, id)?,
        // Preferences are never deleted, and device records go with their
        // device.
        _ => {}
    }
    Ok(())
}

/// The other devices' own records, by device id.
pub(crate) fn device_records(
    mirror: &BTreeMap<RecordId, Entry>,
) -> HashMap<RecordId, Map<String, Value>> {
    mirror
        .iter()
        .filter(|(_, entry)| entry.collection == DEVICE)
        .filter_map(|(id, entry)| Some((*id, entry.body.as_object()?.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::models::{AuthKind, Favorite, Provider};
    use flectar_mail_sync_client::{Clock, Content};

    fn account(conn: &Connection, email: &str, sync_id: &str) -> i64 {
        let id = repo::accounts::insert(
            conn,
            &repo::accounts::NewAccount {
                email,
                display_name: None,
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Imap,
                username: email,
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "imap.example.com",
                incoming_port: 993,
                smtp_host: "smtp.example.com",
                smtp_port: 465,
            },
            &testutil::account_settings(),
        )
        .unwrap();
        conn.execute(
            "UPDATE accounts SET sync_id = ?1 WHERE id = ?2",
            params![sync_id, id],
        )
        .unwrap();
        id
    }

    /// What the server has for `id`: a record, or a deletion.
    fn mirror_row(conn: &Connection, id: &RecordId, entry: &Entry) {
        conn.execute(
            "INSERT OR REPLACE INTO device_sync_mirror
               (record_id, seq, stamp_ms, stamp_counter, stamp_device, collection, schema, body)
             VALUES (?1, 1, 1, 0, ?2, ?3, ?4, ?5)",
            params![
                &id[..],
                &[9u8; 16][..],
                entry.collection,
                i64::from(entry.schema),
                entry.body.to_string()
            ],
        )
        .unwrap();
    }

    fn test_stamp() -> flectar_mail_sync_client::Stamp {
        flectar_mail_sync_client::Stamp {
            ms: 1,
            counter: 0,
            device: [9; 16],
        }
    }

    /// The server has the record, deleted by a member.
    fn mirror_deletion(conn: &Connection, id: &RecordId, collection: &str) {
        conn.execute(
            "INSERT OR REPLACE INTO device_sync_mirror
               (record_id, seq, stamp_ms, stamp_counter, stamp_device, collection)
             VALUES (?1, 1, 1, 0, ?2, ?3)",
            params![&id[..], &[9u8; 16][..], collection],
        )
        .unwrap();
    }

    fn sync_id_of(conn: &Connection, account: i64) -> String {
        conn.query_row(
            "SELECT sync_id FROM accounts WHERE id = ?1",
            params![account],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn other_devices_records_are_never_this_devices_items() {
        let conn = testutil::conn();
        let phone = [7u8; 16];
        let mut waiting = BTreeMap::new();
        waiting.insert(
            phone,
            entry(DEVICE, json!({"name": "Phone", "platform": "android"})),
        );
        apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        // So this device never deletes it for being missing from its items.
        let clock = Clock::new([1; 16], None);
        assert_eq!(
            super::super::store::track(&conn, &BTreeMap::new(), &clock).unwrap(),
            0
        );
    }

    #[test]
    fn profiles_keep_accounts_this_device_does_not_have_yet() {
        let conn = testutil::conn();
        let known = "aa".repeat(16);
        let missing = "bb".repeat(16);
        let local = account(&conn, "me@example.com", &known);
        let mut settings = repo::settings::get(&conn).unwrap();
        settings.mail_profiles.push(MailProfile {
            id: "profile-1".into(),
            name: "Work".into(),
            color: "#8b5cf6".into(),
            account_ids: vec![local],
        });
        repo::settings::set(&conn, &settings).unwrap();
        let profile = [3u8; 16];
        let mut names = Names::default();
        names.insert(profile_name("profile-1"), profile);
        let mut mirror = BTreeMap::new();
        mirror.insert(
            profile,
            Mirrored {
                seq: 1,
                stamp: test_stamp(),
                content: Content::Entry(entry(
                    PROFILE,
                    json!({"id": "profile-1", "name": "Work", "color": "#8b5cf6",
                           "accounts": [missing, known]}),
                )),
                compacted: false,
            },
        );
        let records = snapshot(&conn, &names, &mirror, ([1; 16], json!({}))).unwrap();
        assert_eq!(records[&profile].body["accounts"], json!([missing, known]));
    }

    /// Versions before shared mailboxes leave their records alone, and
    /// others' records stay readable to them.
    #[test]
    fn shared_mailboxes_sync_under_a_schema_of_their_own() {
        let conn = testutil::conn();
        let sync_id = "cd".repeat(16);
        let local = account(&conn, "sales@contoso.test", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        assert_eq!(own_record(&conn, id, None).schema, 1);

        let mut config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        config.settings.connection.oauth_login_email = Some("megan@contoso.test".into());
        repo::accounts::set_settings(&conn, local, &config.settings).unwrap();
        let record = own_record(&conn, id, None);
        assert_eq!(record.schema, SHARED_MAILBOX_SCHEMA);
        assert_eq!(
            record.body["settings"]["connection"]["oauthLoginEmail"],
            "megan@contoso.test"
        );
        assert!(readable(&record));

        // A JMAP one has a schema of its own, which versions that know only
        // Microsoft 365 shared mailboxes leave alone.
        config.mail_protocol = MailProtocol::Jmap;
        config.jmap_account_id = Some("t1".into());
        assert_eq!(
            account_entry(&config, json!({})).schema,
            JMAP_SHARED_MAILBOX_SCHEMA
        );
        let body = record.body.clone();
        assert!(readable(&account_entry(&config, body.clone())));
        // So has one the user can't send from, which versions that know only
        // those they can send from leave alone.
        config.settings.receives_only = true;
        assert_eq!(
            account_entry(&config, json!({})).schema,
            RECEIVING_SHARED_MAILBOX_SCHEMA
        );
        assert!(readable(&account_entry(&config, body)));
        assert!(!readable(&Entry {
            schema: RECEIVING_SHARED_MAILBOX_SCHEMA + 1,
            ..record
        }));
    }

    /// The schema of a shared mailbox's record goes up and down with
    /// whether the user can send from it.
    #[test]
    fn a_shared_mailbox_syncs_on_when_it_starts_or_stops_sending() {
        use super::super::store::track;
        let conn = testutil::conn();
        let sync_id = "ce".repeat(16);
        let local = account(&conn, "team@example.com", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        conn.execute(
            "UPDATE accounts SET mail_protocol = 'jmap', jmap_account_id = 't1'",
            [],
        )
        .unwrap();
        let mut config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        config.settings.connection.oauth_login_email = Some("me@example.com".into());
        for receives_only in [true, false] {
            // As every device had it, with a newer version's field.
            config.settings.receives_only = receives_only;
            let mut body = account_body(&config, &Settings::default(), 0).unwrap();
            body["vacationReply"] = json!("Away until Monday");
            let before = account_entry(&config, body);
            mirror_row(&conn, &id, &before);
            set_local_hash(&conn, &id, Some(body_hash(&before))).unwrap();

            config.settings.receives_only = !receives_only;
            repo::accounts::set_settings(&conn, local, &config.settings).unwrap();
            let ours = own_record(&conn, id, Some(&before));
            assert_ne!(ours.schema, before.schema);
            assert_eq!(ours.body["vacationReply"], "Away until Monday");
            let records = BTreeMap::from([(id, ours)]);
            let clock = Clock::new([1; 16], None);
            assert_eq!(track(&conn, &records, &clock).unwrap(), 1);

            // Another device that hasn't noticed yet doesn't change it back.
            apply_incoming(
                &conn,
                id,
                Incoming {
                    previous: None,
                    next: Some(before),
                },
            );
            let kept = repo::accounts::get_config(&conn, local).unwrap().unwrap();
            assert_eq!(kept.settings.receives_only, !receives_only);
        }
    }

    #[test]
    fn records_from_a_newer_version_are_left_alone() {
        let conn = testutil::conn();
        let id = [5u8; 16];
        let newer = Entry {
            collection: PREF.into(),
            schema: 2,
            body: json!({"key": "theme", "value": "dark", "since": "v2"}),
        };
        mirror_row(&conn, &id, &newer);
        let mut local = BTreeMap::new();
        local.insert(id, entry(PREF, json!({"key": "theme", "value": "light"})));
        let clock = Clock::new([1; 16], None);
        assert_eq!(
            super::super::store::track(&conn, &local, &clock).unwrap(),
            0
        );
    }

    #[test]
    fn an_item_deleted_here_goes_for_the_group_though_its_record_cant_be_read() {
        use super::super::store::{load_local_hashes, load_mirror, load_outbox};
        use super::super::store::{taken_on, track, untracked};
        let conn = testutil::conn();
        let id = [0xab; 16];
        template(&conn, "Thanks", None, &sync_id_hex(&id));
        let clock = Clock::new([1; 16], None);
        let local = || {
            let mirror = load_mirror(&conn).unwrap();
            let own = ([1; 16], json!({}));
            let mut local = snapshot(&conn, &Names::default(), &mirror, own).unwrap();
            local.retain(|_, entry| entry.collection == TEMPLATE);
            (local, mirror)
        };
        assert_eq!(track(&conn, &local().0, &clock).unwrap(), 1);
        conn.execute("DELETE FROM device_sync_outbox", []).unwrap();

        // A newer version wrote it, also over a record that isn't here.
        let mut newer = local().0[&id].clone();
        newer.schema = 2;
        let elsewhere = [0xcd; 16];
        let mut incoming = BTreeMap::new();
        for id in [id, elsewhere] {
            mirror_row(&conn, &id, &newer);
            let next = Some(newer.clone());
            let previous = None;
            incoming.insert(id, Incoming { previous, next });
        }
        let before = local().0;
        let applied = apply(&conn, &incoming, &BTreeMap::new(), &before, &before).unwrap();
        settle(&conn, &applied.settled, &before).unwrap();
        // The next run looks at both again.
        let hashes = load_local_hashes(&conn).unwrap();
        assert!(!taken_on(&hashes, &id) && !taken_on(&hashes, &elsewhere));

        // Until then a check finds nothing, nor after a change here.
        for change in ["name", "'Cheers'"] {
            let sql = format!("UPDATE snippets SET name = {change}");
            conn.execute(&sql, []).unwrap();
            let (here, mirror) = local();
            assert!(!untracked(&conn, &here, &mirror).unwrap());
            assert_eq!(track(&conn, &here, &clock).unwrap(), 0);
        }

        conn.execute("DELETE FROM snippets", []).unwrap();
        let (here, mirror) = local();
        assert!(untracked(&conn, &here, &mirror).unwrap());
        assert_eq!(track(&conn, &here, &clock).unwrap(), 1);
        let outbox = load_outbox(&conn).unwrap();
        assert!(outbox[&id].content.is_deleted());
        assert!(!outbox.contains_key(&elsewhere));
    }

    /// What this device makes of `id`, given what the server has.
    fn own_record(conn: &Connection, id: RecordId, mirrored: Option<&Entry>) -> Entry {
        let mut mirror = BTreeMap::new();
        if let Some(mirrored) = mirrored {
            mirror.insert(
                id,
                Mirrored {
                    seq: 1,
                    stamp: test_stamp(),
                    content: Content::Entry(mirrored.clone()),
                    compacted: false,
                },
            );
        }
        let names = Names::default();
        snapshot(conn, &names, &mirror, ([1; 16], json!({}))).unwrap()[&id].clone()
    }

    #[test]
    fn fields_from_a_newer_version_survive_a_change_here() {
        let conn = testutil::conn();
        let sync_id = "ab".repeat(16);
        let local = account(&conn, "ada@example.com", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        // A newer version added a field to accounts, and one to their
        // settings.
        let mut theirs = own_record(&conn, id, None);
        theirs.body["vacationReply"] = json!("Away until Monday");
        theirs.body["settings"]["archiveAfterDays"] = json!(30);

        repo::accounts::set_name(&conn, local, Some("Ada")).unwrap();
        let ours = own_record(&conn, id, Some(&theirs));
        assert_eq!(ours.body["name"], "Ada");
        assert_eq!(ours.body["vacationReply"], "Away until Monday");
        assert_eq!(ours.body["settings"]["archiveAfterDays"], 30);

        // Unchanged here, it is the server's copy, so it isn't uploaded.
        repo::accounts::set_name(&conn, local, None).unwrap();
        assert_eq!(own_record(&conn, id, Some(&theirs)), theirs);
    }

    #[test]
    fn a_field_emptied_here_stays_empty() {
        let conn = testutil::conn();
        let sync_id = "cd".repeat(16);
        account(&conn, "bo@example.com", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        let mut theirs = own_record(&conn, id, None);
        theirs.body["color"] = json!("#ef4444");
        // Settings each device keeps to itself never travel, even when a
        // copy on the server has them.
        theirs.body["settings"]["keepOnServer"] = json!("untilDeleted");
        let ours = own_record(&conn, id, Some(&theirs));
        assert!(ours.body["color"].is_null());
        assert!(ours.body["settings"].get("keepOnServer").is_none());
    }

    /// How an account archives goes to its other devices, and a version that
    /// doesn't know of it keeps it when it writes the account back. What the
    /// server refused this device is its own.
    #[test]
    fn archiving_by_date_travels_and_outlives_older_versions() {
        use crate::archive_by_date::ArchiveBy;
        let conn = testutil::conn();
        let sync_id = "ab".repeat(16);
        let local = account(&conn, "ada@example.com", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        let mut config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        config.settings.archive_by = ArchiveBy::Month;
        config.settings.archived_by_date = true;
        config.settings.archive_refused = Some("No folders in here".into());
        repo::accounts::set_settings(&conn, local, &config.settings).unwrap();
        let theirs = own_record(&conn, id, None);
        let settings = theirs.body["settings"].as_object().unwrap();
        assert_eq!(settings["archiveBy"], "month");
        assert_eq!(settings["archivedByDate"], true);
        assert!(!settings.contains_key("archiveRefused"));

        // An older version writes what it knows.
        let mut older = theirs.clone();
        older.body["name"] = json!("Ada");
        let known = older.body["settings"].as_object_mut().unwrap();
        known.remove("archiveBy");
        known.remove("archivedByDate");
        keep_unknown_fields(&mut older, &theirs);
        assert_eq!(older.body["settings"], theirs.body["settings"]);

        let merged = merged_account_settings(&testutil::account_settings(), &config.settings);
        assert_eq!(merged.archive_by, ArchiveBy::Month);
        assert!(merged.archived_by_date);
        assert_eq!(merged.archive_refused, None);
        let merged = merged_account_settings(&config.settings, &testutil::account_settings());
        assert_eq!(merged.archive_by, ArchiveBy::OneFolder);
        assert!(merged.archived_by_date);
    }

    /// Fails when a synced type gets a new field. In an account's settings it
    /// has to be written always. In the types after that, versions that don't
    /// know the field drop it, and its default goes over what other devices
    /// have when one updates (see [`schema`]): it needs an answer to both
    /// before it is added here.
    #[test]
    fn new_fields_in_synced_types_need_a_thought() {
        use crate::models::{AutomaticCopies, CustomTheme};
        // The names of a type's fields, as they are written.
        fn fields(value: &dyn std::fmt::Debug) -> Vec<String> {
            format!("{value:#?}")
                .lines()
                .filter_map(|line| line.strip_prefix("    ")?.split_once(": "))
                .filter(|(name, _)| name.starts_with(|first: char| first.is_ascii_lowercase()))
                .map(|(name, _)| {
                    let mut words = name.split('_');
                    let first = words.next().unwrap_or_default().to_owned();
                    words.fold(first, |name, word| {
                        name + &word[..1].to_uppercase() + &word[1..]
                    })
                })
                .collect()
        }
        let settings = testutil::account_settings();
        let written = serde_json::to_value(&settings).unwrap();
        let left_out: Vec<String> = fields(&settings)
            .into_iter()
            .filter(|field| written.get(field).is_none())
            .collect();
        assert_eq!(
            left_out,
            ["archiveRefused", "microsoftTenant", "companyDirectory"]
        );

        assert_eq!(
            fields(&settings.connection).join(" "),
            "incomingSecurity smtpSecurity trustedCertificatePem certificateExceptions \
             dheServers proxy incomingLogin smtpLogin smtpUsername serverTimeoutSecs \
             oauthLoginEmail"
        );
        assert_eq!(fields(&AutomaticCopies::default()), ["cc", "bcc"]);
        assert_eq!(fields(&SignatureDefaults::default()), ["newId", "replyId"]);
        assert_eq!(
            fields(&CustomTheme::default()).join(" "),
            "lightPrimary lightPageBackground lightSurface lightText lightBorder darkPrimary \
             darkPageBackground darkSurface darkText darkBorder"
        );
    }

    /// An account that archives by month in the group, on a device whose
    /// version before didn't know that setting. Returns the account's id here
    /// and its record.
    fn updated_device(conn: &Connection) -> (i64, RecordId, Entry) {
        let sync_id = "ab".repeat(16);
        let local = account(conn, "ada@example.com", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        let mut config = repo::accounts::get_config(conn, local).unwrap().unwrap();
        config.settings.archive_by = crate::archive_by_date::ArchiveBy::Month;
        config.settings.archived_by_date = true;
        repo::accounts::set_settings(conn, local, &config.settings).unwrap();
        let theirs = own_record(conn, id, None);
        mirror_row(conn, &id, &theirs);
        set_local_hash(conn, &id, Some(body_hash(&theirs))).unwrap();
        conn.execute(
            "UPDATE accounts SET settings_json = json_remove(settings_json, '$.archiveBy',
                    '$.archivedByDate', '$.unsyncedFolders')",
            [],
        )
        .unwrap();
        (local, id, theirs)
    }

    /// How many changes of the account go up at the next look, and what the
    /// first says of archiving.
    fn goes_up(conn: &Connection, id: RecordId) -> (usize, Option<Value>) {
        use super::super::store::{load_mirror, load_outbox, track, untracked};
        let mirror = load_mirror(conn).unwrap();
        let local = snapshot(conn, &Names::default(), &mirror, ([1; 16], json!({}))).unwrap();
        let account = BTreeMap::from([(id, local[&id].clone())]);
        let found = untracked(conn, &account, &mirror).unwrap();
        let queued = track(conn, &account, &Clock::new([1; 16], None)).unwrap();
        assert_eq!(found, queued > 0);
        let waiting = load_outbox(conn).unwrap().remove(&id);
        let body = waiting.and_then(|pending| pending.content.into_entry());
        let archive_by = body.map(|entry| entry.body["settings"]["archiveBy"].clone());
        (queued, archive_by)
    }

    #[test]
    fn an_updated_device_takes_on_an_account_setting_new_to_it() {
        use crate::archive_by_date::ArchiveBy;
        let mut conn = testutil::conn();
        let (local, id, mut theirs) = updated_device(&conn);
        // What a device keeps to itself stays out of it.
        theirs.body["settings"]["unsyncedFolders"] = json!(["Theirs"]);
        mirror_row(&conn, &id, &theirs);

        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 1);
        let mut settings = repo::accounts::get_config(&conn, local)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(settings.archive_by, ArchiveBy::Month);
        assert!(settings.archived_by_date);
        assert!(settings.unsynced_folders.is_empty());
        assert_eq!(goes_up(&conn, id), (0, None));
        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 0);

        // Going back to the default is a choice from then on.
        settings.archive_by = ArchiveBy::OneFolder;
        repo::accounts::set_settings(&conn, local, &settings).unwrap();
        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 0);
        assert_eq!(goes_up(&conn, id), (1, Some(json!("oneFolder"))));
    }

    #[test]
    fn a_new_account_setting_goes_up_with_what_was_changed_before_the_update() {
        let mut conn = testutil::conn();
        let (_, id, _) = updated_device(&conn);
        conn.execute("UPDATE accounts SET name = 'Office'", [])
            .unwrap();
        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 1);
        assert_eq!(goes_up(&conn, id), (1, Some(json!("month"))));
    }

    #[test]
    fn an_account_setting_an_updated_device_cannot_read_is_left_alone() {
        let mut conn = testutil::conn();
        let (local, id, mut theirs) = updated_device(&conn);
        theirs.body["settings"]["archiveBy"] = json!("decade");
        mirror_row(&conn, &id, &theirs);
        set_local_hash(&conn, &id, Some(body_hash(&theirs))).unwrap();
        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 0);
        let config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        assert!(!config.settings.archived_by_date);
        assert_eq!(goes_up(&conn, id), (0, None));

        // Nor after the next run, which looks at the record again, when
        // something else of the account changes here.
        let run = || {
            let mirror = super::super::store::load_mirror(&conn).unwrap();
            let local = || {
                let own = ([1; 16], json!({}));
                snapshot(&conn, &Names::default(), &mirror, own).unwrap()
            };
            let waiting = BTreeMap::from([(id, theirs.clone())]);
            let applied = apply(&conn, &BTreeMap::new(), &waiting, &local(), &local()).unwrap();
            settle(&conn, &applied.settled, &local()).unwrap();
        };
        run();
        let mut settings = config.settings;
        settings.sender_name = Some("Ada".into());
        repo::accounts::set_settings(&conn, local, &settings).unwrap();
        assert_eq!(goes_up(&conn, id), (0, None));
        run();
        assert_eq!(goes_up(&conn, id), (0, None));

        // The record arrives while the account changes here.
        set_local_hash(&conn, &id, Some(body_hash(&theirs))).unwrap();
        let before = BTreeMap::from([(id, own_record(&conn, id, None))]);
        repo::accounts::set_name(&conn, local, Some("Home")).unwrap();
        let now = BTreeMap::from([(id, own_record(&conn, id, None))]);
        let (previous, next) = (None, Some(theirs.clone()));
        let incoming = BTreeMap::from([(id, Incoming { previous, next })]);
        apply(&conn, &incoming, &BTreeMap::new(), &before, &now).unwrap();
        let hashes = super::super::store::load_local_hashes(&conn).unwrap();
        assert_eq!(hashes.get(&id), Some(&UNREADABLE));

        // A change that waited before the update goes up as it is.
        let mut waiting = theirs.clone();
        waiting.body["name"] = json!("Office");
        conn.execute(
            "INSERT INTO device_sync_outbox (record_id, base_seq, stamp_ms, stamp_counter,
               stamp_device, collection, schema, body) VALUES (?1, 1, 2, 0, ?1, ?2, 1, ?3)",
            params![&id[..], ACCOUNT, waiting.body.to_string()],
        )
        .unwrap();
        let mirror = super::super::store::load_mirror(&conn).unwrap();
        let here = snapshot(&conn, &Names::default(), &mirror, ([1; 16], json!({}))).unwrap();
        let clock = Clock::new([1; 16], None);
        super::super::store::track_only(&conn, &here, &clock).unwrap();
        let outbox = super::super::store::load_outbox(&conn).unwrap();
        assert_eq!(outbox[&id].content.entry(), Some(&waiting));
    }

    #[test]
    fn an_account_record_this_version_refuses_is_left_alone() {
        let conn = testutil::conn();
        let (_, id, mut theirs) = updated_device(&conn);
        theirs.body["username"] = json!("a".repeat(600));
        assert!(readable(&theirs));
        mirror_row(&conn, &id, &theirs);
        let next = Some(theirs);
        let previous = None;
        let applied = apply_incoming(&conn, id, Incoming { previous, next });
        assert!(applied.settled.is_empty());
        conn.execute("UPDATE accounts SET name = 'Office'", [])
            .unwrap();
        assert_eq!(goes_up(&conn, id), (0, None));
    }

    /// The group's record lacks a setting that is new to this device, too:
    /// nobody has chosen, or this device hasn't heard of it yet.
    #[test]
    fn an_account_setting_goes_up_once_somebody_chooses() {
        use crate::archive_by_date::ArchiveBy;
        let mut conn = testutil::conn();
        let (local, id, chosen) = updated_device(&conn);
        let mut before = chosen.clone();
        let settings = before.body["settings"].as_object_mut().unwrap();
        settings.remove("archiveBy");
        settings.remove("archivedByDate");
        mirror_row(&conn, &id, &before);
        set_local_hash(&conn, &id, Some(body_hash(&before))).unwrap();

        // An update alone sends nothing.
        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 0);
        assert_eq!(goes_up(&conn, id), (0, None));

        // With another change here, a choice made elsewhere still counts,
        // whichever is newer.
        let config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        let mut settings = config.settings;
        settings.sender_name = Some("Ada".into());
        repo::accounts::set_settings(&conn, local, &settings).unwrap();
        let ours = own_record(&conn, id, Some(&before));
        assert_eq!(ours.body["settings"].get("archiveBy"), None);
        let mut both = chosen.clone();
        both.body["settings"]["senderName"] = json!("Ada");
        for newer in [false, true] {
            let merge = super::super::merge::body;
            assert_eq!(merge(Some(&before.body), &ours, &chosen, newer), both.body);
            assert_eq!(merge(Some(&before.body), &chosen, &ours, newer), both.body);
        }

        settings.archive_by = ArchiveBy::Year;
        repo::accounts::set_settings(&conn, local, &settings).unwrap();
        assert_eq!(goes_up(&conn, id), (1, Some(json!("year"))));
    }

    /// A device joins a group in which nobody has chosen how to archive.
    #[test]
    fn a_joining_device_keeps_and_shares_a_choice_the_group_doesnt_have() {
        use crate::archive_by_date::ArchiveBy;
        let conn = testutil::conn();
        let (local, id, chosen) = updated_device(&conn);
        let config = || repo::accounts::get_config(&conn, local).unwrap().unwrap();
        let mut settings = config().settings;
        settings.archive_by = ArchiveBy::Month;
        settings.archived_by_date = true;
        settings.sender_name = Some("Mine".into());
        repo::accounts::set_settings(&conn, local, &settings).unwrap();
        let mut group = chosen.clone();
        let theirs = group.body["settings"].as_object_mut().unwrap();
        theirs.remove("archiveBy");
        theirs.remove("archivedByDate");
        let take_on = |record: &Entry| {
            mirror_row(&conn, &id, record);
            let next = Some(record.clone());
            let previous = None;
            let applied = apply_incoming(&conn, id, Incoming { previous, next });
            settle(
                &conn,
                &applied.settled,
                &BTreeMap::from([(id, own_record(&conn, id, Some(record)))]),
            )
            .unwrap();
            config().settings
        };

        // What the group has counts, and what it lacks goes up.
        let joined = take_on(&group);
        assert_eq!(joined.archive_by, ArchiveBy::Month);
        assert_eq!(joined.sender_name, None);
        assert_eq!(goes_up(&conn, id), (1, Some(json!("month"))));
        conn.execute("DELETE FROM device_sync_outbox", []).unwrap();

        // Once somebody in the group has chosen, that counts.
        let mut back = chosen.clone();
        back.body["settings"]["archiveBy"] = json!("oneFolder");
        assert_eq!(take_on(&back).archive_by, ArchiveBy::OneFolder);
        assert_eq!(goes_up(&conn, id), (0, None));
        // Without a choice on either side nothing goes up.
        settings.archive_by = ArchiveBy::OneFolder;
        settings.archived_by_date = false;
        repo::accounts::set_settings(&conn, local, &settings).unwrap();
        take_on(&group);
        assert_eq!(goes_up(&conn, id), (0, None));
    }

    /// An account that this device keeps its own way, as the group's record
    /// opens it with another sign-in.
    #[test]
    fn an_update_leaves_the_groups_record_of_an_account_kept_another_way() {
        let mut conn = testutil::conn();
        let (local, id, _) = updated_device(&conn);
        let mut ours = own_record(&conn, id, None);
        let mut theirs = ours.clone();
        theirs.body["authKind"] = json!("oauth2");
        for record in [&mut ours, &mut theirs] {
            let settings = record.body["settings"].as_object_mut().unwrap();
            settings.remove("archiveBy");
            settings.remove("archivedByDate");
        }
        mirror_row(&conn, &id, &theirs);
        // What the version before settled on.
        set_local_hash(&conn, &id, Some(body_hash(&ours))).unwrap();

        assert_eq!(take_on_new_settings(&mut conn).unwrap(), 0);
        assert_eq!(goes_up(&conn, id), (0, None));
        let config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        assert_eq!(config.auth_kind, AuthKind::Password);
    }

    /// The shared accounts a JMAP account declined travel even when none is
    /// left, or the copy on the server would decline one added again here.
    #[test]
    fn declined_shared_accounts_emptied_here_stay_empty() {
        let conn = testutil::conn();
        let sync_id = "ef".repeat(16);
        let local = account(&conn, "me@example.test", &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        let mut config = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        config.settings.declined_shared_accounts.insert("t1".into());
        repo::accounts::set_settings(&conn, local, &config.settings).unwrap();
        let theirs = own_record(&conn, id, None);
        assert_eq!(
            theirs.body["settings"]["declinedSharedAccounts"],
            json!(["t1"])
        );

        config.settings.declined_shared_accounts.clear();
        repo::accounts::set_settings(&conn, local, &config.settings).unwrap();
        let ours = own_record(&conn, id, Some(&theirs));
        assert_eq!(ours.body["settings"]["declinedSharedAccounts"], json!([]));
    }

    #[test]
    fn a_preference_this_version_cannot_read_is_left_alone() {
        let conn = testutil::conn();
        let id = [6u8; 16];
        let mut names = Names::default();
        names.insert(pref_name("timeFormat"), id);
        let newer = entry(PREF, json!({"key": "timeFormat", "value": "decimal"}));
        mirror_row(&conn, &id, &newer);
        let mut mirror = BTreeMap::new();
        let local = snapshot(&conn, &names, &mirror, ([1; 16], json!({}))).unwrap();
        let incoming = BTreeMap::from([(
            id,
            Incoming {
                previous: None,
                next: Some(newer.clone()),
            },
        )]);
        let applied = apply(&conn, &incoming, &BTreeMap::new(), &local, &local).unwrap();
        mirror.insert(
            id,
            Mirrored {
                seq: 1,
                stamp: test_stamp(),
                content: Content::Entry(newer),
                compacted: false,
            },
        );
        let after = snapshot(&conn, &names, &mirror, ([1; 16], json!({}))).unwrap();
        settle(&conn, &applied.settled, &after).unwrap();
        assert_eq!(
            repo::settings::get(&conn).unwrap().time_format,
            crate::models::TimeFormat::Automatic
        );
        // This device keeps its own choice, without putting it over the
        // newer one on every other device.
        let pref = BTreeMap::from([(id, after[&id].clone())]);
        let clock = Clock::new([1; 16], None);
        assert_eq!(super::super::store::track(&conn, &pref, &clock).unwrap(), 0);
    }

    /// A version that didn't know a preference left another device's value
    /// alone, keeping no hash for it. Updated, the device takes that value
    /// on instead of putting its own default over every device's (#1125).
    #[test]
    fn an_updated_device_takes_on_the_value_of_a_preference_new_to_it() {
        use super::super::store::{load_mirror, track, untracked};
        let conn = testutil::conn();
        let id = [7u8; 16];
        let mut names = Names::default();
        names.insert(pref_name("removeLinkTracking"), id);
        let theirs = entry(PREF, json!({"key": "removeLinkTracking", "value": false}));
        mirror_row(&conn, &id, &theirs);
        let mirror = load_mirror(&conn).unwrap();
        let before = snapshot(&conn, &names, &mirror, ([1; 16], json!({}))).unwrap();
        let pref = BTreeMap::from([(id, before[&id].clone())]);
        assert_eq!(pref[&id].body["value"], true);

        // Nothing goes up, and a check that doesn't pull finds nothing to do.
        let clock = Clock::new([1; 16], None);
        assert!(!untracked(&conn, &pref, &mirror).unwrap());
        assert_eq!(track(&conn, &pref, &clock).unwrap(), 0);

        // The next pull takes it on with the other records this device
        // hasn't taken on yet.
        let waiting = BTreeMap::from([(id, theirs)]);
        let applied = apply(&conn, &BTreeMap::new(), &waiting, &before, &before).unwrap();
        let after = snapshot(&conn, &names, &mirror, ([1; 16], json!({}))).unwrap();
        settle(&conn, &applied.settled, &after).unwrap();
        assert!(applied.settings_changed);
        assert!(!repo::settings::get(&conn).unwrap().remove_link_tracking);
        let pref = BTreeMap::from([(id, after[&id].clone())]);
        assert!(!untracked(&conn, &pref, &mirror).unwrap());
        assert_eq!(track(&conn, &pref, &clock).unwrap(), 0);

        // From then on, a change here goes up as usual.
        let mut settings = repo::settings::get(&conn).unwrap();
        settings.remove_link_tracking = true;
        repo::settings::set(&conn, &settings).unwrap();
        let edited = snapshot(&conn, &names, &mirror, ([1; 16], json!({}))).unwrap();
        let pref = BTreeMap::from([(id, edited[&id].clone())]);
        assert!(untracked(&conn, &pref, &mirror).unwrap());
        assert_eq!(track(&conn, &pref, &clock).unwrap(), 1);
    }

    #[test]
    fn one_mailbox_added_on_two_devices_ends_under_the_smaller_id() {
        let smaller = "11".repeat(16);
        let larger = "ff".repeat(16);
        let remote = |conn: &Connection, local: i64| {
            let config = repo::accounts::get_config(conn, local).unwrap().unwrap();
            let settings = repo::settings::get(conn).unwrap();
            entry(ACCOUNT, account_body(&config, &settings, 0).unwrap())
        };

        // This device's id is the larger one: it adopts the other device's.
        let conn = testutil::conn();
        let local = account(&conn, "me@example.com", &larger);
        mirror_deletion(&conn, &sync_id_bytes(&larger).unwrap(), ACCOUNT);
        let mut waiting = BTreeMap::new();
        waiting.insert(sync_id_bytes(&smaller).unwrap(), remote(&conn, local));
        apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(sync_id_of(&conn, local), smaller);

        // This device's id is the smaller one: it keeps it, and the other
        // device adopts it.
        let conn = testutil::conn();
        let local = account(&conn, "me@example.com", &smaller);
        mirror_row(
            &conn,
            &sync_id_bytes(&smaller).unwrap(),
            &remote(&conn, local),
        );
        let mut waiting = BTreeMap::new();
        waiting.insert(sync_id_bytes(&larger).unwrap(), remote(&conn, local));
        apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(sync_id_of(&conn, local), smaller);
    }

    #[test]
    fn an_account_and_a_mailbox_shared_at_its_address_stay_apart() {
        let (ours, theirs) = ("ff".repeat(16), "11".repeat(16));
        for shared_here in [false, true] {
            let conn = testutil::conn();
            let local = account(&conn, "team@example.com", &ours);
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'jmap', jmap_account_id = 't1'",
                [],
            )
            .unwrap();
            let own = repo::accounts::get_config(&conn, local).unwrap().unwrap();
            let mut shared = own.clone();
            shared.settings.connection.oauth_login_email = Some("me@example.com".into());
            let (here, there) = if shared_here {
                (shared, own)
            } else {
                (own, shared)
            };
            repo::accounts::set_settings(&conn, local, &here.settings).unwrap();
            let body = account_body(&there, &Settings::default(), 0).unwrap();
            // Found by its address, or under the id both had before.
            for id in [&theirs, &ours] {
                let applied = apply_incoming(
                    &conn,
                    sync_id_bytes(id).unwrap(),
                    Incoming {
                        previous: None,
                        next: Some(account_entry(&there, body.clone())),
                    },
                );
                assert!(!applied.accounts_changed);
                assert_eq!(repo::accounts::list(&conn).unwrap().len(), 1);
                assert_eq!(sync_id_of(&conn, local), ours);
                let kept = repo::accounts::get_config(&conn, local).unwrap().unwrap();
                assert_eq!(kept.settings, here.settings);
            }
        }
    }

    /// A JMAP shared mailbox is named after its account until the user may
    /// send from it, which one of two devices can know before the other.
    #[test]
    fn a_mailbox_shared_under_two_names_becomes_one_account() {
        let (ours, theirs, another) = ("ff".repeat(16), "11".repeat(16), "22".repeat(16));
        let conn = testutil::conn();
        let local = account(&conn, "team", &ours);
        conn.execute(
            "UPDATE accounts SET mail_protocol = 'jmap', jmap_account_id = 't1'",
            [],
        )
        .unwrap();
        let mut here = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        here.settings.connection.oauth_login_email = Some("me@example.com".into());
        repo::accounts::set_settings(&conn, local, &here.settings).unwrap();
        let mut there = here.clone();
        there.email = "team@example.com".into();
        // Another mailbox shared with the same account stays its own.
        let mut other = there.clone();
        other.email = "sales@example.com".into();
        other.jmap_account_id = Some("t2".into());
        for (record, id, accounts) in [(&there, &theirs, 1), (&other, &another, 2)] {
            let body = account_body(record, &Settings::default(), 0).unwrap();
            let applied = apply_incoming(
                &conn,
                sync_id_bytes(id).unwrap(),
                Incoming {
                    previous: None,
                    next: Some(account_entry(record, body)),
                },
            );
            assert!(applied.accounts_changed);
            assert_eq!(repo::accounts::list(&conn).unwrap().len(), accounts);
        }
        assert_eq!(sync_id_of(&conn, local), theirs);
        let kept = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        assert_eq!(kept.email, "team");
    }

    /// A folder hidden on another device hides here too, as soon as its
    /// account's record comes (#253).
    #[test]
    fn folders_hidden_on_another_device_hide_here() {
        let conn = testutil::conn();
        let sync_id = "cd".repeat(16);
        let local = account(&conn, "me@example.com", &sync_id);
        let notes = repo::folders::upsert(&conn, local, "Notes", Some("/"), None).unwrap();
        let id = sync_id_bytes(&sync_id).unwrap();
        let settings = repo::settings::get(&conn).unwrap();
        let shown = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        let mut hidden = shown.clone();
        hidden.settings.hidden_folders.insert("Notes".into());
        let record = |config: &crate::models::AccountConfig| {
            entry(ACCOUNT, account_body(config, &settings, 0).unwrap())
        };
        assert_eq!(record(&shown).body["settings"]["hiddenFolders"], json!([]));

        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(record(&shown)),
                next: Some(record(&hidden)),
            },
        );
        assert!(applied.folders_changed);
        assert!(
            repo::folders::hidden_ids(&conn, Some(local))
                .unwrap()
                .contains(&notes)
        );

        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(record(&hidden)),
                next: Some(record(&shown)),
            },
        );
        assert!(applied.folders_changed);
        assert!(
            repo::folders::hidden_ids(&conn, Some(local))
                .unwrap()
                .is_empty()
        );
    }

    /// Two devices that each add a favorite both get both, and one that
    /// takes a favorite off leaves the other's (#1486).
    #[test]
    fn favorites_from_two_devices_join() {
        let conn = testutil::conn();
        let sync_id = "ab".repeat(16);
        let local = account(&conn, "me@example.com", &sync_id);
        for path in ["Notes", "Travel", "Work"] {
            repo::folders::upsert(&conn, local, path, Some("/"), None).unwrap();
        }
        let id = sync_id_bytes(&sync_id).unwrap();
        let before = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        let with = |favorites: &[(&str, i64)]| {
            let mut config = before.clone();
            config.settings.favorite_folders = favorites
                .iter()
                .map(|(path, place)| ((*path).to_owned(), *place))
                .collect();
            entry(
                ACCOUNT,
                account_body(&config, &Settings::default(), 0).unwrap(),
            )
        };
        assert_eq!(with(&[]).body["settings"]["favoriteFolders"], json!({}));

        let base = with(&[("Notes", 5)]);
        let here = with(&[("Notes", 5), ("Travel", 10)]);
        let there = with(&[("Work", 10)]);
        for newer in [false, true] {
            let merged = crate::device_sync::merge::body(Some(&base.body), &here, &there, newer);
            let applied = apply_incoming(
                &conn,
                id,
                Incoming {
                    previous: Some(base.clone()),
                    next: Some(entry(ACCOUNT, merged)),
                },
            );
            assert_eq!(applied.folders_changed, !newer);
            let shown = repo::favorite_folders::list(&conn)
                .unwrap()
                .into_iter()
                .map(|favorite| match favorite {
                    Favorite::Folder(id) => repo::folders::get(&conn, id).unwrap().unwrap().path,
                    Favorite::Label(_) => unreachable!("no Gmail account here"),
                })
                .collect::<Vec<_>>();
            assert_eq!(shown, ["Travel", "Work"]);
        }
    }

    /// An account set up again on another device comes without favorites.
    /// The ones here stay, and go up with the next run (#1486).
    #[test]
    fn an_account_set_up_again_elsewhere_keeps_the_favorites_here() {
        let conn = testutil::conn();
        let local = account(&conn, "me@example.com", &"ab".repeat(16));
        conn.execute("UPDATE accounts SET sync_id = NULL", [])
            .unwrap();
        let fresh = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        let mut config = fresh.clone();
        config.settings.favorite_folders = BTreeMap::from([("Notes".to_owned(), 5)]);
        repo::accounts::set_settings(&conn, local, &config.settings).unwrap();
        let id = sync_id_bytes(&"cd".repeat(16)).unwrap();
        let record = entry(
            ACCOUNT,
            account_body(&fresh, &Settings::default(), 0).unwrap(),
        );

        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: None,
                next: Some(record.clone()),
            },
        );

        let kept = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        assert_eq!(
            kept.settings.favorite_folders,
            config.settings.favorite_folders
        );
        assert!(!applied.settled.contains(&id));
        assert_eq!(
            super::super::store::load_local_hashes(&conn)
                .unwrap()
                .get(&id),
            Some(&body_hash(&record))
        );
    }

    /// Folders chosen for roles on another device take them here at once,
    /// and going back to the server's suggestion travels too (#252).
    #[test]
    fn folders_chosen_for_roles_on_another_device_take_them_here() {
        use crate::models::roles;
        let conn = testutil::conn();
        let sync_id = "ab".repeat(16);
        let local = account(&conn, "me@example.com", &sync_id);
        let sent =
            repo::folders::upsert(&conn, local, "Sent", Some("/"), Some(roles::SENT)).unwrap();
        let sent_items =
            repo::folders::upsert(&conn, local, "Sent Items", Some("/"), None).unwrap();
        let id = sync_id_bytes(&sync_id).unwrap();
        let settings = repo::settings::get(&conn).unwrap();
        let automatic = repo::accounts::get_config(&conn, local).unwrap().unwrap();
        let mut chosen = automatic.clone();
        chosen
            .settings
            .folder_roles
            .insert(roles::SENT.into(), "Sent Items".into());
        let record = |config: &crate::models::AccountConfig| {
            entry(ACCOUNT, account_body(config, &settings, 0).unwrap())
        };
        assert_eq!(
            record(&automatic).body["settings"]["folderRoles"],
            json!({})
        );

        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(record(&automatic)),
                next: Some(record(&chosen)),
            },
        );
        assert!(applied.folders_changed);
        assert_eq!(
            repo::folders::by_role(&conn, local, roles::SENT)
                .unwrap()
                .unwrap()
                .id,
            sent_items
        );

        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(record(&chosen)),
                next: Some(record(&automatic)),
            },
        );
        assert!(applied.folders_changed);
        assert_eq!(
            repo::folders::by_role(&conn, local, roles::SENT)
                .unwrap()
                .unwrap()
                .id,
            sent
        );
        // Nothing else changed.
        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(record(&automatic)),
                next: Some(record(&automatic)),
            },
        );
        assert!(!applied.folders_changed);
    }

    fn template(conn: &Connection, name: &str, shortcut: Option<&str>, sync_id: &str) {
        conn.execute(
            "INSERT INTO snippets (name, shortcut, subject, body_text, sync_id)
             VALUES (?1, ?2, 'Hello', 'Thanks!', ?3)",
            params![name, shortcut, sync_id],
        )
        .unwrap();
    }

    fn shortcut_of(conn: &Connection, sync_id: &str) -> Option<String> {
        conn.query_row(
            "SELECT shortcut FROM snippets WHERE sync_id = ?1",
            params![sync_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn a_template_too_large_to_sync_is_not_deleted_elsewhere() {
        let conn = testutil::conn();
        let sync_id = "ab".repeat(16);
        template(&conn, "Thanks", Some("ty"), &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        let synced = own_record(&conn, id, None);
        mirror_row(&conn, &id, &synced);
        let clock = Clock::new([1; 16], None);
        super::super::store::set_local_hash(&conn, &id, Some(body_hash(&synced))).unwrap();

        // Edited here past what a record holds, it stays as the other
        // devices have it.
        conn.execute(
            "UPDATE snippets SET body_text = ?1 WHERE sync_id = ?2",
            params!["x".repeat(MAX_TEMPLATE_BYTES), sync_id],
        )
        .unwrap();
        let local = own_record(&conn, id, Some(&synced));
        assert_eq!(local, synced);
        let records = BTreeMap::from([(id, local)]);
        assert_eq!(
            super::super::store::track(&conn, &records, &clock).unwrap(),
            0
        );

        // One the server never had stays here.
        let other = "cd".repeat(16);
        template(&conn, "Huge", None, &other);
        conn.execute(
            "UPDATE snippets SET body_text = ?1 WHERE sync_id = ?2",
            params!["x".repeat(MAX_TEMPLATE_BYTES), other],
        )
        .unwrap();
        let records = snapshot(
            &conn,
            &Names::default(),
            &BTreeMap::new(),
            ([1; 16], json!({})),
        )
        .unwrap();
        assert!(!records.contains_key(&sync_id_bytes(&other).unwrap()));
    }

    #[test]
    fn an_edit_made_during_a_run_keeps_the_other_devices_change() {
        let conn = testutil::conn();
        let sync_id = "ab".repeat(16);
        template(&conn, "Thanks", Some("ty"), &sync_id);
        let id = sync_id_bytes(&sync_id).unwrap();
        let synced = own_record(&conn, id, None);
        let local_before = BTreeMap::from([(id, synced.clone())]);
        // While the run talks to the server, the subject changes here...
        conn.execute(
            "UPDATE snippets SET subject = 'Hi' WHERE sync_id = ?1",
            params![sync_id],
        )
        .unwrap();
        let local_now = BTreeMap::from([(id, own_record(&conn, id, None))]);
        // ...and the run brings the name another device gave it.
        let mut renamed = synced.clone();
        renamed.body["name"] = json!("Thank you");
        let incoming = BTreeMap::from([(
            id,
            Incoming {
                previous: Some(synced),
                next: Some(renamed),
            },
        )]);
        apply(
            &conn,
            &incoming,
            &BTreeMap::new(),
            &local_before,
            &local_now,
        )
        .unwrap();
        let (name, subject): (String, String) = conn
            .query_row(
                "SELECT name, subject FROM snippets WHERE sync_id = ?1",
                params![sync_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((name.as_str(), subject.as_str()), ("Thank you", "Hi"));
    }

    #[test]
    fn joining_a_group_takes_its_copy_of_items_made_here_too() {
        let conn = testutil::conn();
        conn.execute(
            "INSERT INTO device_sync (id, server_url, chain, adopting, created_at)
             VALUES (1, 'https://sync.example', '{}', 1, 0)",
            [],
        )
        .unwrap();
        template(&conn, "Thanks", Some("ty"), &"ab".repeat(16));
        let account_id = account(&conn, "me@example.com", &"e".repeat(32));
        let html = crate::signatures::sanitize_html("<p>Ada</p>");
        let mut settings = repo::settings::get(&conn).unwrap();
        settings.signature_list.push(Signature {
            id: "mine".into(),
            account_id,
            name: "Work".into(),
            html: html.clone(),
        });
        settings.signature_defaults.insert(
            account_id.to_string(),
            SignatureDefaults {
                new_id: Some("mine".into()),
                reply_id: None,
            },
        );
        settings.mail_profiles.push(MailProfile {
            id: "my-work".into(),
            name: "Work".into(),
            color: "#8b5cf6".into(),
            account_ids: vec![account_id],
        });
        settings.active_mail_profile = Some("my-work".into());
        repo::settings::set(&conn, &settings).unwrap();

        let group_template = "cd".repeat(16);
        let waiting = BTreeMap::from([
            (
                sync_id_bytes(&group_template).unwrap(),
                entry(
                    TEMPLATE,
                    json!({"name": "Thanks", "shortcut": "ty", "subject": "Hello",
                           "bodyText": "Thanks!"}),
                ),
            ),
            (
                [7; 16],
                entry(
                    SIGNATURE,
                    json!({"id": "theirs", "account": "e".repeat(32), "name": "Work",
                           "html": html}),
                ),
            ),
            (
                [8; 16],
                entry(
                    PROFILE,
                    json!({"id": "their-work", "name": "work", "color": "#8b5cf6",
                           "accounts": []}),
                ),
            ),
        ]);
        apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();

        assert_eq!(repo::snippets::list(&conn).unwrap().len(), 1);
        assert_eq!(shortcut_of(&conn, &group_template).as_deref(), Some("ty"));
        let settings = repo::settings::get(&conn).unwrap();
        let signatures: Vec<&str> = settings
            .signature_list
            .iter()
            .map(|signature| signature.id.as_str())
            .collect();
        assert_eq!(signatures, ["theirs"]);
        assert_eq!(
            settings.signature_defaults[&account_id.to_string()]
                .new_id
                .as_deref(),
            Some("theirs")
        );
        assert_eq!(settings.mail_profiles.len(), 1);
        assert_eq!(settings.mail_profiles[0].id, "their-work");
        assert_eq!(settings.mail_profiles[0].account_ids, [account_id]);
        assert_eq!(settings.active_mail_profile.as_deref(), Some("their-work"));
    }

    #[test]
    fn one_item_that_cannot_be_applied_leaves_the_others_and_later_syncs_alone() {
        let conn = testutil::conn();
        conn.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON snippets
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        // The template comes first, so the preference after it shows that
        // the run carries on past the one that failed.
        let template = [1u8; 16];
        let theme = [4u8; 16];
        let waiting = BTreeMap::from([
            (
                template,
                entry(
                    TEMPLATE,
                    json!({"name": "Thanks", "shortcut": null, "subject": null,
                           "bodyText": "Thanks!"}),
                ),
            ),
            (
                theme,
                entry(PREF, json!({"key": "theme", "value": "carbon"})),
            ),
        ]);
        let applied = apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(repo::snippets::list(&conn).unwrap().is_empty());
        assert_eq!(repo::settings::get(&conn).unwrap().theme, "carbon");
        assert_eq!(applied.settled.len(), 2, "neither comes back every sync");
    }

    #[test]
    fn templates_travel_between_devices_and_go_when_deleted() {
        let laptop = testutil::conn();
        let sync_id = "ab".repeat(16);
        template(&laptop, "Thanks", Some("ty"), &sync_id);
        let records = snapshot(
            &laptop,
            &Names::default(),
            &BTreeMap::new(),
            ([1; 16], json!({})),
        )
        .unwrap();
        let id = sync_id_bytes(&sync_id).unwrap();
        assert_eq!(records[&id].collection, TEMPLATE);
        assert_eq!(
            records[&id].body,
            json!({"name": "Thanks", "shortcut": "ty", "subject": "Hello", "bodyText": "Thanks!"})
        );

        let phone = testutil::conn();
        let mut waiting = BTreeMap::new();
        waiting.insert(id, records[&id].clone());
        apply(
            &phone,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let templates = repo::snippets::list(&phone).unwrap();
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "Thanks");
        assert_eq!(shortcut_of(&phone, &sync_id).as_deref(), Some("ty"));

        let mut incoming = BTreeMap::new();
        incoming.insert(
            id,
            Incoming {
                previous: Some(records[&id].clone()),
                next: None,
            },
        );
        apply(
            &phone,
            &incoming,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(repo::snippets::list(&phone).unwrap().is_empty());
    }

    #[test]
    fn the_template_with_the_smaller_id_keeps_a_shared_shortcut() {
        let smaller = "11".repeat(16);
        let larger = "ff".repeat(16);
        let incoming = |sync_id: &str| {
            let mut waiting = BTreeMap::new();
            waiting.insert(
                sync_id_bytes(sync_id).unwrap(),
                entry(
                    TEMPLATE,
                    json!({"name": "Hi", "shortcut": "hi", "subject": null, "bodyText": "Hi!"}),
                ),
            );
            waiting
        };

        let conn = testutil::conn();
        template(&conn, "Hello", Some("hi"), &larger);
        apply(
            &conn,
            &BTreeMap::new(),
            &incoming(&smaller),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(shortcut_of(&conn, &smaller).as_deref(), Some("hi"));
        assert_eq!(shortcut_of(&conn, &larger), None);

        let conn = testutil::conn();
        template(&conn, "Hello", Some("hi"), &smaller);
        apply(
            &conn,
            &BTreeMap::new(),
            &incoming(&larger),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(shortcut_of(&conn, &smaller).as_deref(), Some("hi"));
        assert_eq!(shortcut_of(&conn, &larger), None);
    }

    /// A device with account 1 under `account` and, unless `None`, a
    /// conversation holding the message `message_id`. Returns the
    /// conversation's local id.
    fn device_with(
        account: &str,
        message_id: Option<&str>,
        local_ids_from: i64,
    ) -> (Connection, Option<i64>) {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "UPDATE accounts SET sync_id = ?1 WHERE id = 1",
            params![account],
        )
        .unwrap();
        // Local ids differ between devices.
        conn.execute(
            "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'threads'",
            params![local_ids_from],
        )
        .unwrap();
        let thread = message_id.map(|message_id| conversation(&conn, message_id, local_ids_from));
        (conn, thread)
    }

    fn conversation(conn: &Connection, message_id: &str, thread_id: i64) -> i64 {
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (?1, 1, 'plans', 0, 1000)",
            params![thread_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_automated, is_draft, is_outgoing)
             VALUES (?1, 1, 1, ?1, ?2, 'Plans', 'ann@example.com', 1000, 1, 0, 0, 0)",
            params![thread_id, message_id],
        )
        .unwrap();
        thread_id
    }

    fn snoozed_until(conn: &Connection, thread: i64) -> Option<i64> {
        conn.query_row(
            "SELECT wake_at FROM snoozes WHERE thread_id = ?1",
            params![thread],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    }

    fn snooze_records(conn: &Connection) -> Vec<(RecordId, Entry)> {
        snapshot(
            conn,
            &Names::default(),
            &BTreeMap::new(),
            ([1; 16], json!({})),
        )
        .unwrap()
        .into_iter()
        .filter(|(_, entry)| entry.collection == SNOOZE)
        .collect()
    }

    #[test]
    fn a_synced_snooze_change_supersedes_a_queued_wake() {
        let (conn, thread) = device_with(&"cc".repeat(16), Some("plans@team.example"), 10);
        let thread = thread.unwrap();
        repo::snoozes::set(&conn, thread, 1, 1_000, None).unwrap();
        let (thread, due) = repo::snoozes::woken(&conn, 1_500).unwrap()[0];

        let (id, mut record) = snooze_records(&conn).remove(0);
        let later = crate::models::now_ms() + 3_600_000;
        record.body["wakeAt"] = json!(later);
        // The other device has a newer message in the same conversation.
        record.body["anchor"]["messageId"] = json!("reply@team.example");
        let mut applied = Applied::default();
        apply_snooze(&conn, &id, &record.body, &mut applied).unwrap();

        assert_eq!(applied.threads_changed, [thread]);
        assert!(!repo::snoozes::wake(&conn, thread, due).unwrap());
        assert_eq!(snoozed_until(&conn, thread), Some(later));
        assert_eq!(snooze_records(&conn), [(id, record)]);
    }

    #[test]
    fn a_synced_snooze_cannot_reuse_another_accounts_thread() {
        let (conn, thread) = device_with(&"cc".repeat(16), Some("plans@team.example"), 10);
        let thread = thread.unwrap();
        repo::snoozes::set(&conn, thread, 1, 1_000, None).unwrap();
        let other = "dd".repeat(16);
        account(&conn, "other@team.example", &other);
        let (id, mut record) = snooze_records(&conn).remove(0);
        record.body["account"] = json!(other);
        record.body["wakeAt"] = json!(crate::models::now_ms() + 3_600_000);
        let mut applied = Applied::default();
        apply_snooze(&conn, &id, &record.body, &mut applied).unwrap();

        assert!(applied.threads_changed.is_empty());
        assert_eq!(snoozed_until(&conn, thread), Some(1_000));
    }

    #[test]
    fn snoozes_follow_the_conversation_to_other_devices() {
        let account = "cc".repeat(16);
        let (laptop, laptop_thread) = device_with(&account, Some("plans@example.com"), 10);
        let laptop_thread = laptop_thread.unwrap();
        let wake_at = crate::models::now_ms() + 3_600_000;
        repo::snoozes::set(&laptop, laptop_thread, 1, wake_at, Some(1)).unwrap();
        let records = snooze_records(&laptop);
        assert_eq!(records.len(), 1);
        let (id, record) = records[0].clone();
        assert_eq!(record.body["anchor"]["messageId"], "plans@example.com");
        assert_eq!(record.body["wakeAt"], wake_at);

        // The phone has the conversation under another local id.
        let (phone, phone_thread) = device_with(&account, Some("plans@example.com"), 500);
        let phone_thread = phone_thread.unwrap();
        let mut waiting = BTreeMap::new();
        waiting.insert(id, record.clone());
        let applied = apply(
            &phone,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(snoozed_until(&phone, phone_thread), Some(wake_at));
        assert_eq!(applied.threads_changed, [phone_thread]);
        // It reproduces the record it took on, so nothing uploads again.
        assert_eq!(snooze_records(&phone), [(id, record.clone())]);

        // Unsnoozed on the laptop: it ends here too.
        let mut incoming = BTreeMap::new();
        incoming.insert(
            id,
            Incoming {
                previous: Some(record),
                next: None,
            },
        );
        apply(
            &phone,
            &incoming,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(snoozed_until(&phone, phone_thread), None);
        assert!(snooze_records(&phone).is_empty());
    }

    #[test]
    fn what_ends_here_by_itself_stays_for_the_group_if_its_record_cant_be_read() {
        use super::super::store::{load_mirror, load_outbox, track};
        let (conn, thread) = device_with(&"cc".repeat(16), Some("plans@example.com"), 10);
        let thread = thread.unwrap();
        let local = || {
            let mirror = load_mirror(&conn).unwrap();
            let own = ([1; 16], json!({}));
            let mut local = snapshot(&conn, &Names::default(), &mirror, own).unwrap();
            local.retain(|_, entry| {
                [SNOOZE, REMINDER, SCHEDULED].contains(&entry.collection.as_str())
            });
            local
        };
        // A newer version wrote each of them, with a later time.
        let moved = || {
            for (id, mut entry) in local() {
                entry.schema = 99;
                mirror_row(&conn, &id, &entry);
                set_local_hash(&conn, &id, Some(UNREADABLE)).unwrap();
            }
        };
        let deleted = || {
            track(&conn, &local(), &Clock::new([1; 16], None)).unwrap();
            load_outbox(&conn).unwrap().len()
        };

        // Two snoozes and two reminders, one of each without its mail, and a
        // message that another device sent.
        repo::snoozes::set(&conn, thread, 1, 1_000, None).unwrap();
        conn.execute(
            "INSERT INTO synced_snoozes (sync_id, account_id, anchor, wake_at)
             VALUES (?1, 1, '{}', 1000)",
            params!["ab".repeat(16)],
        )
        .unwrap();
        for message in ["plans@example.com", "elsewhere@example.com"] {
            repo::reply_reminders::set(&conn, 1, message, 1_000).unwrap();
        }
        let send = repo::synced_sends::Shared {
            account_id: 1,
            message_id: "sent@example.com",
            send_at: 1_000,
            origin: &"09".repeat(16),
            draft_ref: Some("v1"),
            state: "sent",
            error: None,
            claimed_by: None,
            claim_until: None,
            sending: None,
        };
        repo::synced_sends::put_shared(&conn, &"cd".repeat(16), &send, 0).unwrap();
        moved();
        assert_eq!(local().len(), 5);

        repo::snoozes::wake(&conn, thread, 1_000).unwrap();
        repo::snoozes::drop_expired(&conn, 2_000).unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
               from_addr, date, is_read, is_draft, is_outgoing)
             SELECT thread_id, 1, folder_id, 900, 'reply@example.com', 'Re: Plans',
                    'client@example.com', date + 1, 0, 0, 0
             FROM messages WHERE thread_id = ?1",
            params![thread],
        )
        .unwrap();
        repo::reply_reminders::check(&conn, 2_000).unwrap();
        repo::reply_reminders::drop_stale(&conn, 2_000).unwrap();
        repo::synced_sends::prune_finished(&conn, 1).unwrap();
        assert!(local().is_empty());
        assert_eq!(deleted(), 0);

        // What the user ends still goes for the group, a message cancelled
        // here once it is forgotten.
        repo::snoozes::set(&conn, thread, 1, 3_000, None).unwrap();
        let cancelled = repo::synced_sends::Shared {
            message_id: "cancelled@example.com",
            state: "cancelled",
            ..send
        };
        repo::synced_sends::put_shared(&conn, &"ef".repeat(16), &cancelled, 0).unwrap();
        moved();
        repo::snoozes::clear(&conn, thread).unwrap();
        repo::synced_sends::prune_finished(&conn, 1).unwrap();
        assert!(local().is_empty());
        assert_eq!(deleted(), 2);
    }

    fn reminder_records(conn: &Connection) -> Vec<(RecordId, Entry)> {
        snapshot(
            conn,
            &Names::default(),
            &BTreeMap::new(),
            ([1; 16], json!({})),
        )
        .unwrap()
        .into_iter()
        .filter(|(_, entry)| entry.collection == REMINDER)
        .collect()
    }

    #[test]
    fn reply_reminders_reach_every_device_and_end_everywhere() {
        let account = "cc".repeat(16);
        let (laptop, _) = device_with(&account, Some("plans@example.com"), 10);
        let remind_at = crate::models::now_ms() + 3_600_000;
        repo::reply_reminders::set(&laptop, 1, "plans@example.com", remind_at).unwrap();
        let records = reminder_records(&laptop);
        assert_eq!(records.len(), 1);
        let (id, record) = records[0].clone();
        assert_eq!(
            record.body,
            json!({"account": account, "messageId": "plans@example.com", "remindAt": remind_at})
        );

        // The phone has no copy of the message yet: it keeps the reminder,
        // without re-uploading it, and finds the conversation once it comes.
        let (phone, _) = device_with(&account, None, 500);
        let mut waiting = BTreeMap::new();
        waiting.insert(id, record.clone());
        apply(
            &phone,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(reminder_records(&phone), [(id, record.clone())]);
        let thread = conversation(&phone, "plans@example.com", 600);
        let applied = apply(
            &phone,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(applied.threads_changed, [thread]);

        // Dismissed on the laptop: it ends on the phone too.
        let mut incoming = BTreeMap::new();
        incoming.insert(
            id,
            Incoming {
                previous: Some(record),
                next: None,
            },
        );
        let applied = apply(
            &phone,
            &incoming,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(applied.threads_changed, [thread]);
        assert!(reminder_records(&phone).is_empty());
    }

    #[test]
    fn a_fetched_message_stays_while_its_record_names_its_file() {
        let account = "cc".repeat(16);
        let (phone, _) = device_with(&account, None, 10);
        let id = [5u8; 16];
        let sync_id = sync_id_hex(&id);
        let record = |file: u8, claim: Value| {
            let file = super::super::scheduled::FileRef {
                id: [file; 16],
                key: [4; 32],
                size: 9000,
            };
            entry(
                SCHEDULED,
                json!({
                    "account": account, "messageId": "plans@example.com",
                    "sendAt": 4_000_000_000_000_i64, "origin": "aa", "draft": "v1",
                    "state": "scheduled", "error": null, "claim": claim,
                    "file": serde_json::from_str::<Value>(&file.to_json()).unwrap(),
                }),
            )
        };
        let change = |previous: Option<Entry>, next: Entry| {
            let mut incoming = BTreeMap::new();
            incoming.insert(
                id,
                Incoming {
                    previous,
                    next: Some(next),
                },
            );
            apply(
                &phone,
                &incoming,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .unwrap();
        };
        let fetched = || repo::synced_sends::mime(&phone, &sync_id).unwrap();

        let first = record(3, Value::Null);
        change(None, first.clone());
        assert_eq!(fetched(), None);
        repo::synced_sends::put_mime(&phone, &sync_id, Some(b"Subject: Plans")).unwrap();

        // Claimed: the record still names the file it came from.
        let claimed = record(3, json!({"device": "bb", "until": 1}));
        change(Some(first), claimed.clone());
        assert_eq!(fetched().as_deref(), Some(&b"Subject: Plans"[..]));

        // Stored again after an edit: the copy here is out of date.
        change(Some(claimed), record(8, Value::Null));
        assert_eq!(fetched(), None);
    }

    /// Another device says that a send waiting here may have gone out: the app
    /// hears of it at once, and only once the user hasn't been told (#1621).
    #[test]
    fn a_send_another_device_calls_uncertain_is_told_of_here() {
        let account = "cc".repeat(16);
        let (phone, _) = device_with(&account, Some("plans@example.com"), 10);
        phone
            .execute("UPDATE messages SET is_draft = 1", [])
            .unwrap();
        let draft = phone
            .query_row("SELECT id FROM messages", [], |row| row.get::<_, i64>(0))
            .unwrap();
        let id = [5u8; 16];
        let record = |state: &str, error: Value| {
            entry(
                SCHEDULED,
                json!({
                    "account": account, "messageId": "plans@example.com",
                    "sendAt": 4_000_000_000_000_i64, "origin": "aa", "draft": "v1",
                    "state": state, "error": error, "claim": null,
                }),
            )
        };
        let change = |next: Entry| {
            let next = Some(next);
            let incoming = BTreeMap::from([(
                id,
                Incoming {
                    previous: None,
                    next,
                },
            )]);
            let none = BTreeMap::new();
            apply(&phone, &incoming, &none, &BTreeMap::new(), &BTreeMap::new())
                .unwrap()
                .maybe_sent
        };
        assert!(change(record("scheduled", Value::Null)).is_empty());
        let payload = json!({"draftId": draft});
        let held = Some(4_000_000_000_000);
        let send =
            repo::actions::enqueue(&phone, 1, "send", Some(draft), None, &payload, held).unwrap();
        repo::synced_sends::set_action(&phone, &sync_id_hex(&id), Some(send)).unwrap();

        let failed = record("failed", json!(super::super::scheduled::MAYBE_SENT));
        assert_eq!(change(failed.clone()), [send]);
        repo::actions::told_of_uncertain_send(&phone, send).unwrap();
        assert!(change(failed).is_empty());
    }

    /// Another device says that the message went out, before the server had the
    /// newer text here: the app hears that it may have.
    #[test]
    fn a_send_of_a_newer_text_than_the_one_sent_is_told_of_here() {
        let account = "cc".repeat(16);
        let (phone, _) = device_with(&account, Some("plans@example.com"), 10);
        phone
            .execute("UPDATE messages SET is_draft = 1", [])
            .unwrap();
        let draft = phone
            .query_row("SELECT id FROM messages", [], |row| row.get::<_, i64>(0))
            .unwrap();
        let id = [5u8; 16];
        let change = |state: &str| {
            let body = json!({
                "account": account, "messageId": "plans@example.com",
                "sendAt": 4_000_000_000_000_i64, "origin": "aa", "draft": "v1",
                "state": state, "error": null, "claim": null,
            });
            let mut applied = Applied::default();
            apply_scheduled(&phone, &id, &body, &mut applied).unwrap();
            applied.maybe_sent
        };
        assert!(change("scheduled").is_empty());
        let payload = json!({"draftId": draft});
        let queue = |kind| {
            repo::actions::enqueue(&phone, 1, kind, Some(draft), None, &payload, None).unwrap()
        };
        queue("save_draft");
        let send = queue("send");
        repo::synced_sends::set_action(&phone, &sync_id_hex(&id), Some(send)).unwrap();
        assert_eq!(change("sent"), [send]);
    }

    /// A shared mailbox that its server no longer shares goes from one device
    /// after the other. What a device scheduled in it is that device's to end,
    /// so no other one deletes it (#1494), and it stays shared until then.
    #[test]
    fn a_send_another_device_scheduled_stays_when_its_mailbox_goes_here() {
        const OWN: RecordId = [1; 16];
        for heard_from_another in [false, true] {
            let conn = testutil::conn();
            let owner = account(&conn, "me@example.com", &"ab".repeat(16));
            let shared = "cd".repeat(16);
            let mailbox = account(&conn, "team@example.com", &shared);
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'jmap', jmap_account_id = 't1',
                        settings_json = json_set(settings_json,
                            '$.connection.oauthLoginEmail', 'me@example.com')
                 WHERE id = ?1",
                [mailbox],
            )
            .unwrap();
            let config = |id| repo::accounts::get_config(&conn, id).unwrap().unwrap();
            assert!(config(mailbox).jmap_shared_mailbox());
            let (theirs, ours) = ([5u8; 16], [6u8; 16]);
            for (id, origin) in [(theirs, [9; 16]), (ours, OWN)] {
                let send = repo::synced_sends::Shared {
                    account_id: mailbox,
                    message_id: "plans@example.com",
                    send_at: 4_000_000_000_000,
                    origin: &sync_id_hex(&origin),
                    draft_ref: Some("E1"),
                    state: "scheduled",
                    error: None,
                    claimed_by: None,
                    claim_until: None,
                    sending: None,
                };
                repo::synced_sends::put_shared(&conn, &sync_id_hex(&id), &send, 0).unwrap();
            }
            let local = || {
                let mirror = super::super::store::load_mirror(&conn).unwrap();
                snapshot(&conn, &Names::default(), &mirror, (OWN, json!({}))).unwrap()
            };
            let clock = Clock::new(OWN, None);
            let track = || super::super::store::track(&conn, &local(), &clock).unwrap();
            // The server has all of it.
            track();
            for (id, entry) in &local() {
                mirror_row(&conn, id, entry);
            }
            conn.execute("DELETE FROM device_sync_outbox", []).unwrap();
            assert_eq!(track(), 0);

            if heard_from_another {
                let id = sync_id_bytes(&shared).unwrap();
                let previous = local().remove(&id);
                let next = None;
                apply_incoming(&conn, id, Incoming { previous, next });
                assert_eq!(track(), 0);
                repo::accounts::delete(&conn, mailbox).unwrap();
            } else {
                let group = super::super::GroupView {
                    me: Some(sync_id_hex(&OWN)),
                    reach: super::super::scheduled::Reach::Usable,
                    others: true,
                };
                let (mailbox, owner) = (config(mailbox), config(owner));
                crate::unshared_drafts::move_unsent(&conn, &mailbox, &owner, &group).unwrap();
                // A run before the mailbox is gone doesn't take it on again.
                let server_has = super::super::store::mirrored_entry(&conn, &theirs).unwrap();
                let waiting = BTreeMap::from([(theirs, server_has.unwrap())]);
                let now = local();
                apply(&conn, &BTreeMap::new(), &waiting, &now, &now).unwrap();
                repo::accounts::delete(&conn, mailbox.id).unwrap();
            }
            track();
            let outbox = super::super::store::load_outbox(&conn).unwrap();
            assert!(!outbox.contains_key(&theirs), "{heard_from_another}");
            // This device's own goes from the others with its mailbox.
            assert!(outbox[&ours].content.entry().is_none());
        }
    }

    /// An account in which this device, `OWN`, and another one scheduled a
    /// message each, which the server has.
    struct Shared {
        conn: Connection,
        account: i64,
        clock: Clock,
    }

    impl Shared {
        const OWN: RecordId = [1; 16];
        const ACCOUNT: RecordId = [0xcc; 16];
        const THEIRS: RecordId = [5; 16];
        const OURS: RecordId = [6; 16];

        fn new() -> Self {
            let conn = testutil::conn();
            let account = account(&conn, "me@example.com", &sync_id_hex(&Self::ACCOUNT));
            for (id, origin) in [(Self::THEIRS, [9; 16]), (Self::OURS, Self::OWN)] {
                let send = repo::synced_sends::Shared {
                    account_id: account,
                    message_id: "plans@example.com",
                    send_at: 4_000_000_000_000,
                    origin: &sync_id_hex(&origin),
                    draft_ref: Some("v1"),
                    state: "scheduled",
                    error: None,
                    claimed_by: None,
                    claim_until: None,
                    sending: None,
                };
                repo::synced_sends::put_shared(&conn, &sync_id_hex(&id), &send, 0).unwrap();
            }
            let clock = Clock::new(Self::OWN, None);
            let shared = Self {
                conn,
                account,
                clock,
            };
            shared.track();
            for (id, entry) in &shared.local() {
                mirror_row(&shared.conn, id, entry);
            }
            shared
                .conn
                .execute("DELETE FROM device_sync_outbox", [])
                .unwrap();
            assert_eq!(shared.track(), 0);
            shared
        }

        fn local(&self) -> BTreeMap<RecordId, Entry> {
            let mirror = super::super::store::load_mirror(&self.conn).unwrap();
            let own = (Self::OWN, json!({}));
            snapshot(&self.conn, &Names::default(), &mirror, own).unwrap()
        }

        fn track(&self) -> usize {
            super::super::store::track(&self.conn, &self.local(), &self.clock).unwrap()
        }

        /// What waits to go up of a record: `None` for nothing, and a
        /// deletion without an entry.
        fn waiting(&self, id: &RecordId) -> Option<Option<Entry>> {
            let mut outbox = super::super::store::load_outbox(&self.conn).unwrap();
            Some(outbox.remove(id)?.content.into_entry())
        }
    }

    #[test]
    fn scheduled_mail_stays_shared_when_another_device_removes_its_account() {
        let shared = Shared::new();
        let previous = shared.local().remove(&Shared::ACCOUNT);
        let removed = Incoming {
            previous,
            next: None,
        };
        apply_incoming(&shared.conn, Shared::ACCOUNT, removed);
        let local = shared.local();
        assert!(!local.contains_key(&Shared::ACCOUNT));
        assert!(local.contains_key(&Shared::THEIRS) && local.contains_key(&Shared::OURS));
        assert_eq!(shared.track(), 0, "nothing changes for the others");

        // Another device that keeps the account claims this device's.
        let previous = local.get(&Shared::OURS).cloned();
        let mut next = previous.clone().unwrap();
        next.body["claim"] = json!({"device": "bb", "until": 9});
        let claimed = Incoming {
            previous,
            next: Some(next),
        };
        apply_incoming(&shared.conn, Shared::OURS, claimed);
        let get = |id: &RecordId| {
            repo::synced_sends::get(&shared.conn, &sync_id_hex(id))
                .unwrap()
                .unwrap()
        };
        assert_eq!(get(&Shared::OURS).claimed_by.as_deref(), Some("bb"));

        // One cancelled here is cancelled there.
        let theirs = get(&Shared::THEIRS).sync_id;
        repo::synced_sends::set_state(&shared.conn, &theirs, "cancelled", None, 1).unwrap();
        shared.track();
        let cancelled = shared.waiting(&Shared::THEIRS).unwrap().unwrap();
        assert_eq!(cancelled.body["state"], "cancelled");
    }

    #[test]
    fn a_send_that_went_with_an_account_added_again_since_may_have_gone_out() {
        const AGAIN: RecordId = [0xdd; 16];
        let shared = Shared::new();
        let conn = &shared.conn;
        let ours = sync_id_hex(&Shared::OURS);
        let held = Some(repo::actions::HELD);
        let payload = json!({});
        let send = repo::actions::enqueue(conn, shared.account, "send", None, None, &payload, held);
        let send = send.unwrap();
        repo::synced_sends::set_action(conn, &ours, Some(send)).unwrap();

        // All of it happened while this device was away.
        let before = shared.local();
        let account = before[&Shared::ACCOUNT].clone();
        mirror_deletion(conn, &Shared::ACCOUNT, ACCOUNT);
        mirror_deletion(conn, &Shared::OURS, SCHEDULED);
        mirror_row(conn, &AGAIN, &account);
        let change = |next| Incoming {
            previous: None,
            next,
        };
        let incoming = BTreeMap::from([
            (Shared::ACCOUNT, change(None)),
            (Shared::OURS, change(None)),
            (AGAIN, change(Some(account))),
        ]);
        let applied = apply(conn, &incoming, &BTreeMap::new(), &before, &before).unwrap();
        assert_eq!(applied.rejoined, [shared.account]);
        assert_eq!(applied.maybe_sent, [send]);
        let state: String = conn
            .query_row(
                "SELECT state FROM pending_actions WHERE id = ?1",
                params![send],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "failed");
    }

    #[test]
    fn removing_an_account_here_leaves_the_other_devices_their_scheduled_mail() {
        let shared = Shared::new();
        repo::accounts::delete(&shared.conn, shared.account).unwrap();
        shared.track();
        assert_eq!(shared.waiting(&Shared::THEIRS), None);
        assert_eq!(shared.waiting(&Shared::OURS), Some(None), "its own goes");
        assert_eq!(shared.waiting(&Shared::ACCOUNT), Some(None));
    }

    #[test]
    fn a_scheduled_message_goes_with_its_account_though_its_record_cant_be_read() {
        let shared = Shared::new();
        let before = shared.local();
        let mut incoming = BTreeMap::new();
        for id in [Shared::OURS, Shared::THEIRS] {
            let mut newer = before[&id].clone();
            newer.schema = 2;
            mirror_row(&shared.conn, &id, &newer);
            let (previous, next) = (Some(before[&id].clone()), Some(newer));
            incoming.insert(id, Incoming { previous, next });
        }
        let applied = apply(&shared.conn, &incoming, &BTreeMap::new(), &before, &before).unwrap();
        settle(&shared.conn, &applied.settled, &before).unwrap();
        assert_eq!(shared.track(), 0);

        repo::accounts::delete(&shared.conn, shared.account).unwrap();
        shared.track();
        assert_eq!(shared.waiting(&Shared::OURS), Some(None));
        assert_eq!(shared.waiting(&Shared::THEIRS), None, "it's theirs to end");
    }

    #[test]
    fn a_send_cancelled_here_just_before_its_account_goes_is_cancelled_there() {
        let shared = Shared::new();
        let theirs = sync_id_hex(&Shared::THEIRS);
        repo::synced_sends::set_state(&shared.conn, &theirs, "cancelled", None, 1).unwrap();
        let queue = |account| {
            let accounts = [account];
            let device = Shared::OWN;
            super::super::scheduled::queue_changes(&shared.conn, &accounts, device, &shared.clock)
                .unwrap();
        };
        queue(shared.account + 1);
        assert_eq!(shared.waiting(&Shared::THEIRS), None, "another account's");
        queue(shared.account);
        assert_eq!(shared.waiting(&Shared::ACCOUNT), None);
        repo::accounts::delete(&shared.conn, shared.account).unwrap();
        shared.track();
        let cancelled = shared.waiting(&Shared::THEIRS).unwrap().unwrap();
        assert_eq!(cancelled.body["state"], "cancelled");
    }

    #[test]
    fn a_snooze_waits_for_its_conversations_mail() {
        let account = "cc".repeat(16);
        let (laptop, thread) = device_with(&account, Some("plans@example.com"), 10);
        let wake_at = crate::models::now_ms() + 3_600_000;
        repo::snoozes::set(&laptop, thread.unwrap(), 1, wake_at, Some(1)).unwrap();
        let (id, record) = snooze_records(&laptop).remove(0);

        let (phone, _) = device_with(&account, None, 500);
        let mut waiting = BTreeMap::new();
        waiting.insert(id, record.clone());
        apply(
            &phone,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        // Kept, so the phone neither drops nor re-uploads it.
        assert_eq!(snooze_records(&phone), [(id, record)]);

        // The mail arrives; the next run snoozes it.
        let thread = conversation(&phone, "plans@example.com", 600);
        let snoozed = repo::snoozes::attach_waiting(&phone, crate::models::now_ms()).unwrap();
        assert_eq!(snoozed, [thread]);
        assert_eq!(snoozed_until(&phone, thread), Some(wake_at));
    }

    #[test]
    fn a_snooze_that_already_ended_is_removed_everywhere() {
        let account = "cc".repeat(16);
        let (phone, thread) = device_with(&account, Some("plans@example.com"), 10);
        let id = [4u8; 16];
        let mut waiting = BTreeMap::new();
        waiting.insert(
            id,
            entry(
                SNOOZE,
                json!({"account": account, "anchor": {"messageId": "plans@example.com"},
                       "wakeAt": crate::models::now_ms() - 1_000}),
            ),
        );
        apply(
            &phone,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(snoozed_until(&phone, thread.unwrap()), None);
        // Taken on but not kept: the next check uploads its deletion.
        let clock = Clock::new([1; 16], None);
        let local = snapshot(
            &phone,
            &Names::default(),
            &BTreeMap::new(),
            ([1; 16], json!({})),
        )
        .unwrap();
        super::super::store::track(&phone, &local, &clock).unwrap();
        let deleted: i64 = phone
            .query_row(
                "SELECT COUNT(*) FROM device_sync_outbox WHERE record_id = ?1 AND body IS NULL",
                params![&id[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(deleted, 1);
    }

    #[test]
    fn two_snoozes_of_one_conversation_keep_the_smaller_id() {
        let account = "cc".repeat(16);
        let (phone, thread) = device_with(&account, Some("plans@example.com"), 10);
        let thread = thread.unwrap();
        let soon = crate::models::now_ms() + 3_600_000;
        let later = soon + 3_600_000;
        let record = |wake_at: i64| {
            entry(
                SNOOZE,
                json!({"account": account, "anchor": {"messageId": "plans@example.com"},
                       "wakeAt": wake_at}),
            )
        };
        let mut waiting = BTreeMap::new();
        waiting.insert([0xee; 16], record(later));
        waiting.insert([0x22; 16], record(soon));
        apply(
            &phone,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(snoozed_until(&phone, thread), Some(soon));
        let kept: Vec<RecordId> = snooze_records(&phone)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(kept, [[0x22; 16]]);
    }

    #[test]
    fn sign_ins_for_another_kind_of_device_are_left_alone() {
        let conn = testutil::conn();
        account(&conn, "me@example.com", &"a".repeat(32));
        let body = json!({
            "account": "a".repeat(32),
            "kind": "oauth",
            "family": "elsewhere",
            "sealed": {"epoch": 1, "data": "AAAA"},
        });
        let mut waiting = BTreeMap::new();
        waiting.insert([5; 16], entry(SIGN_IN, body));
        apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(repo::sign_ins::arrivals(&conn).unwrap().is_empty());
        // Nor does this device delete it for having no share of it.
        let clock = Clock::new([1; 16], None);
        assert_eq!(
            super::super::store::track(&conn, &BTreeMap::new(), &clock).unwrap(),
            0
        );
    }

    #[test]
    fn a_kept_sign_in_follows_what_the_group_has() {
        use base64::Engine as _;
        let conn = testutil::conn();
        let account = account(&conn, "me@example.com", &"a".repeat(32));
        let id = [6; 16];
        let share = repo::sign_ins::Share {
            account_id: account,
            kind: "password".into(),
            family: "any".into(),
            record_id: Some(id),
            sealed: Some(r#"{"epoch":1,"data":"AAAA"}"#.into()),
            fingerprint: Some(vec![1; 32]),
            ..Default::default()
        };
        repo::sign_ins::put_share(&conn, &share).unwrap();
        let local = |conn: &Connection| -> BTreeMap<RecordId, Entry> {
            let share = repo::sign_ins::share_of_record(conn, &id).unwrap().unwrap();
            super::super::sign_ins::body(&share, &"a".repeat(32))
                .map(|body| (id, entry(SIGN_IN, body)))
                .into_iter()
                .collect()
        };
        // In step with the server.
        let ours = local(&conn)[&id].clone();
        set_local_hash(&conn, &id, Some(body_hash(&ours))).unwrap();
        mirror_row(&conn, &id, &ours);
        let clock = Clock::new([1; 16], None);
        let take = |previous: &Entry, next: &Entry| {
            let mut incoming = BTreeMap::new();
            incoming.insert(
                id,
                Incoming {
                    previous: Some(previous.clone()),
                    next: Some(next.clone()),
                },
            );
            let before = local(&conn);
            apply(&conn, &incoming, &BTreeMap::new(), &before, &before).unwrap();
            mirror_row(&conn, &id, next);
        };

        // Another device found it stale: this one says so too, instead of
        // sending its own back.
        let rejected = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        let stale = entry(
            SIGN_IN,
            json!({
                "account": "a".repeat(32), "kind": "password", "family": "any",
                "stale": true, "rejected": rejected, "sealed": null,
            }),
        );
        take(&ours, &stale);
        assert_eq!(
            super::super::store::track(&conn, &local(&conn), &clock).unwrap(),
            0
        );

        // One that works arrives: this device keeps it, and installs it.
        let working = entry(
            SIGN_IN,
            json!({
                "account": "a".repeat(32), "kind": "password", "family": "any",
                "stale": false, "rejected": null, "sealed": {"epoch": 1, "data": "BBBB"},
            }),
        );
        take(&stale, &working);
        assert_eq!(
            super::super::store::track(&conn, &local(&conn), &clock).unwrap(),
            0
        );
        assert_eq!(repo::sign_ins::arrivals(&conn).unwrap().len(), 1);
    }

    #[test]
    fn app_keys_for_another_kind_of_device_are_left_alone() {
        let conn = testutil::conn();
        let body = json!({
            "provider": "gmail",
            "family": "elsewhere",
            "sealed": {"epoch": 1, "data": "AAAA"},
        });
        let mut waiting = BTreeMap::new();
        waiting.insert([7; 16], entry(APP_KEYS, body));
        apply(
            &conn,
            &BTreeMap::new(),
            &waiting,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(repo::app_keys::all(&conn).unwrap().is_empty());
        // Nor does this device delete them for having none.
        let clock = Clock::new([1; 16], None);
        assert_eq!(
            super::super::store::track(&conn, &BTreeMap::new(), &clock).unwrap(),
            0
        );
    }

    #[test]
    fn app_keys_of_this_kind_arrive_and_are_followed() {
        let conn = testutil::conn();
        let id = [8; 16];
        let names = Names::default();
        let mirror = BTreeMap::new();
        let local = |conn: &Connection| {
            snapshot(conn, &names, &mirror, ([1; 16], json!({})))
                .unwrap()
                .remove(&id)
        };
        assert_eq!(local(&conn), None, "nothing to share yet");

        let next = entry(
            APP_KEYS,
            json!({
                "provider": "microsoft",
                "family": super::super::sign_ins::this_family(),
                "sealed": {"epoch": 1, "data": "BBBB"},
            }),
        );
        let mut incoming = BTreeMap::new();
        incoming.insert(
            id,
            Incoming {
                previous: None,
                next: Some(next.clone()),
            },
        );
        apply(
            &conn,
            &incoming,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let share = repo::app_keys::all(&conn).unwrap().remove(0);
        assert_eq!(
            share.arrived.as_deref(),
            Some(r#"{"epoch":1,"data":"BBBB"}"#)
        );
        // This device has what the group has, so it sends nothing back.
        assert_eq!(local(&conn), Some(next.clone()));
        mirror_row(&conn, &id, &next);
        let clock = Clock::new([1; 16], None);
        let ours = local(&conn).map(|entry| (id, entry)).into_iter().collect();
        assert_eq!(super::super::store::track(&conn, &ours, &clock).unwrap(), 0);

        // With sign-ins no longer syncing, it goes from the group.
        let mut settings = repo::settings::get(&conn).unwrap();
        settings.sync_sign_ins = false;
        repo::settings::set(&conn, &settings).unwrap();
        assert_eq!(local(&conn), None);
    }

    #[test]
    fn openpgp_settings_stay_on_their_device() {
        let conn = testutil::conn();
        let id = account(&conn, "me@example.com", &"a".repeat(32));
        let mut config = repo::accounts::get_config(&conn, id).unwrap().unwrap();
        config.settings.security.sign_by_default = true;
        config.settings.security.signing_fingerprint = "F".repeat(40);
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert!(body["settings"].get("security").is_none(), "{body}");

        // Another device's settings leave this device's own alone.
        let mut synced = config.settings.clone();
        synced.security = Default::default();
        let mut current = config.settings.clone();
        current.security.require_encryption = true;
        assert_eq!(
            merged_account_settings(&current, &synced).security,
            current.security
        );
    }

    #[test]
    fn an_account_name_reaches_the_other_devices() {
        let sync_id = "e1".repeat(16);
        let id = sync_id_bytes(&sync_id).unwrap();
        // Named on one device.
        let named = testutil::conn();
        let there = account(&named, "me@example.com", &sync_id);
        repo::accounts::set_name(&named, there, Some("Shop")).unwrap();
        let config = repo::accounts::get_config(&named, there).unwrap().unwrap();
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert_eq!(body["name"], "Shop");

        // The other device takes the name, kept on one line.
        let conn = testutil::conn();
        let here = account(&conn, "me@example.com", &sync_id);
        let previous = entry(ACCOUNT, {
            let config = repo::accounts::get_config(&conn, here).unwrap().unwrap();
            account_body(&config, &Settings::default(), 0).unwrap()
        });
        let mut next = body.clone();
        next["name"] = json!("  Corner\n shop ");
        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(previous.clone()),
                next: Some(entry(ACCOUNT, next)),
            },
        );
        assert!(applied.accounts_changed);
        let account = repo::accounts::get(&conn, here).unwrap().unwrap();
        assert_eq!(account.name.as_deref(), Some("Corner shop"));

        // Taken away there, it goes here too.
        let mut next = body;
        next["name"] = Value::Null;
        apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(previous),
                next: Some(entry(ACCOUNT, next)),
            },
        );
        assert_eq!(
            repo::accounts::get(&conn, here).unwrap().unwrap().name,
            None
        );
    }

    /// An Exchange account that signs in with the computer's Kerberos
    /// sign-in.
    fn device_account(conn: &Connection, sync_id: &str) -> i64 {
        exchange_account(conn, sync_id, AuthKind::Device, "ana@CORP.EXAMPLE.COM")
    }

    /// An Exchange account that signs in as `auth_kind`, with `username`.
    fn exchange_account(
        conn: &Connection,
        sync_id: &str,
        auth_kind: AuthKind,
        username: &str,
    ) -> i64 {
        let id = repo::accounts::insert(
            conn,
            &repo::accounts::NewAccount {
                email: "ana@example.com",
                display_name: None,
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind,
                mail_protocol: MailProtocol::Exchange,
                username,
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "https://mail.example.com/EWS/Exchange.asmx",
                incoming_host: "",
                incoming_port: 0,
                smtp_host: "",
                smtp_port: 0,
            },
            &testutil::account_settings(),
        )
        .unwrap();
        conn.execute(
            "UPDATE accounts SET sync_id = ?1 WHERE id = ?2",
            params![sync_id, id],
        )
        .unwrap();
        id
    }

    /// What an account is sending ends when another device changed its user
    /// name or a server, before the account starts over there. A change of the
    /// connection alone reaches the same server, where it goes on (#1443).
    #[test]
    fn an_account_moved_to_another_server_ends_its_sends_first() {
        let sync_id = "e6".repeat(16);
        let id = sync_id_bytes(&sync_id).unwrap();
        let other_security = json!(crate::models::ConnectionSecurity::Starttls);
        for (field, value, ends) in [
            ("username", json!("other"), true),
            ("smtpHost", json!("smtp.elsewhere.example"), true),
            ("incomingHost", json!("imap.elsewhere.example"), true),
            ("smtpSecurity", other_security, false),
        ] {
            let conn = testutil::conn();
            let here = account(&conn, "ana@example.com", &sync_id);
            let config = repo::accounts::get_config(&conn, here).unwrap().unwrap();
            let before = account_body(&config, &Settings::default(), 0).unwrap();
            let mut after = before.clone();
            let changed = if ends {
                &mut after[field]
            } else {
                &mut after["settings"]["connection"][field]
            };
            assert!(!changed.is_null() && *changed != value, "{field}");
            *changed = value;
            let applied = apply_incoming(
                &conn,
                id,
                Incoming {
                    previous: Some(entry(ACCOUNT, before)),
                    next: Some(entry(ACCOUNT, after)),
                },
            );
            let restarts = FollowUp::RestartAccount(here);
            let expected = if ends {
                vec![FollowUp::EndSends(here), restarts]
            } else {
                vec![restarts]
            };
            assert_eq!(applied.follow_ups, expected, "{field}");
        }
    }

    #[test]
    fn an_account_signed_in_with_kerberos_arrives_ready_to_try_this_computers() {
        let sync_id = "e5".repeat(16);
        let id = sync_id_bytes(&sync_id).unwrap();
        let there = testutil::conn();
        let account = device_account(&there, &sync_id);
        let config = repo::accounts::get_config(&there, account)
            .unwrap()
            .unwrap();
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert_eq!(body["authKind"], "device");

        let conn = testutil::conn();
        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: None,
                next: Some(entry(ACCOUNT, body)),
            },
        );
        let here: i64 = conn
            .query_row(
                "SELECT id FROM accounts WHERE sync_id = ?1",
                params![sync_id],
                |row| row.get(0),
            )
            .unwrap();
        let account = repo::accounts::get(&conn, here).unwrap().unwrap();
        // It tries this computer's sign-in at once, which a device without
        // one turns into Sign-in required.
        assert_eq!(
            (account.auth_kind, account.sync_state.as_str()),
            (AuthKind::Device, "idle")
        );
        assert!(
            applied
                .follow_ups
                .iter()
                .any(|follow_up| matches!(follow_up, FollowUp::RestartAccount(id) if *id == here)),
            "{:?}",
            applied.follow_ups
        );
    }

    #[test]
    fn an_account_signed_in_at_its_organizations_page_arrives_signed_out() {
        let sync_id = "e7".repeat(16);
        let id = sync_id_bytes(&sync_id).unwrap();
        let there = testutil::conn();
        let account = exchange_account(&there, &sync_id, AuthKind::Oauth2, "ana@example.com");
        let config = repo::accounts::get_config(&there, account)
            .unwrap()
            .unwrap();
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert_eq!(body["authKind"], "oauth2");

        let conn = testutil::conn();
        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: None,
                next: Some(entry(ACCOUNT, body)),
            },
        );
        assert!(applied.accounts_changed);
        let here: i64 = conn
            .query_row(
                "SELECT id FROM accounts WHERE sync_id = ?1",
                params![sync_id],
                |row| row.get(0),
            )
            .unwrap();
        let account = repo::accounts::get(&conn, here).unwrap().unwrap();
        // Its sign-in stays on the device that made it, so the account waits
        // until the user signs in at the organization's page here too.
        assert_eq!(
            (
                account.provider,
                account.auth_kind,
                account.sync_state.as_str()
            ),
            (Provider::Generic, AuthKind::Oauth2, "needs_reauth")
        );
        assert!(
            !applied
                .follow_ups
                .iter()
                .any(|follow_up| matches!(follow_up, FollowUp::RestartAccount(id) if *id == here)),
            "{:?}",
            applied.follow_ups
        );
    }

    #[test]
    fn an_account_signed_in_with_kerberos_takes_the_password_set_elsewhere() {
        let sync_id = "e6".repeat(16);
        let id = sync_id_bytes(&sync_id).unwrap();
        let conn = testutil::conn();
        let here = device_account(&conn, &sync_id);
        let body = {
            let config = repo::accounts::get_config(&conn, here).unwrap().unwrap();
            account_body(&config, &Settings::default(), 0).unwrap()
        };
        // A device without the sign-in signed the account in with its
        // password, and its user name.
        let mut with_password = body.clone();
        with_password["authKind"] = json!("password");
        with_password["username"] = json!("CORP\\ana");
        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(entry(ACCOUNT, body.clone())),
                next: Some(entry(ACCOUNT, with_password.clone())),
            },
        );
        assert!(
            applied
                .follow_ups
                .iter()
                .any(|follow_up| matches!(follow_up, FollowUp::RestartAccount(id) if *id == here)),
            "{:?}",
            applied.follow_ups
        );
        let config = repo::accounts::get_config(&conn, here).unwrap().unwrap();
        assert_eq!(
            (config.auth_kind, config.username.as_str()),
            (AuthKind::Password, "CORP\\ana")
        );

        // An account that signs in with a password never switches to a
        // computer's Kerberos sign-in from elsewhere.
        apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(entry(ACCOUNT, with_password)),
                next: Some(entry(ACCOUNT, body)),
            },
        );
        let config = repo::accounts::get_config(&conn, here).unwrap().unwrap();
        assert_eq!(config.auth_kind, AuthKind::Password);
    }

    #[test]
    fn synced_certificate_exceptions_are_checked_before_they_apply() {
        let sync_id = "e2".repeat(16);
        let id = sync_id_bytes(&sync_id).unwrap();
        let conn = testutil::conn();
        let here = account(&conn, "me@example.com", &sync_id);
        let exceptions = |conn: &Connection| {
            repo::accounts::get_config(conn, here)
                .unwrap()
                .unwrap()
                .settings
                .connection
                .certificate_exceptions
        };
        let body = {
            let config = repo::accounts::get_config(&conn, here).unwrap().unwrap();
            account_body(&config, &Settings::default(), 0).unwrap()
        };
        let previous = entry(ACCOUNT, body.clone());
        let exception = json!({
            "host": "imap.example.com",
            "port": 993,
            "sha256": "a".repeat(64),
            "names": ["*.provider.example"],
            "issuer": "Provider CA",
        });

        // A digest no certificate has: the record is ignored.
        let mut damaged = exception.clone();
        damaged["sha256"] = json!("not a digest");
        let mut invalid = body.clone();
        invalid["settings"]["connection"]["certificateExceptions"] = json!([damaged]);
        apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(previous.clone()),
                next: Some(entry(ACCOUNT, invalid)),
            },
        );
        assert!(exceptions(&conn).is_empty());

        let mut valid = body;
        valid["settings"]["connection"]["certificateExceptions"] = json!([exception]);
        apply_incoming(
            &conn,
            id,
            Incoming {
                previous: Some(previous),
                next: Some(entry(ACCOUNT, valid)),
            },
        );
        assert_eq!(
            exceptions(&conn),
            [crate::models::CertificateException {
                host: "imap.example.com".into(),
                port: 993,
                sha256: "a".repeat(64),
                names: vec!["*.provider.example".into()],
                organization: None,
                issuer: "Provider CA".into(),
                not_after: None,
            }]
        );
    }

    #[test]
    fn checking_notification_and_proxy_settings_stay_on_their_device() {
        use crate::models::CheckInterval;
        use crate::net::proxy::AccountProxy;
        let conn = testutil::conn();
        let id = account(&conn, "me@example.com", &"b".repeat(32));
        let mut config = repo::accounts::get_config(&conn, id).unwrap().unwrap();
        config.settings.check_interval = CheckInterval::Minutes(30);
        config.settings.push = false;
        config.settings.notifications = false;
        config.settings.connection.proxy = AccountProxy::Direct;
        config.settings.connection.server_timeout_secs = Some(120);
        config.settings.download = crate::models::DownloadPolicy::Everything;
        config.settings.unsynced_folders.insert("Archive".into());
        config.settings.company_directory = true;
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert!(body["settings"].get("checkInterval").is_none(), "{body}");
        assert!(body["settings"].get("download").is_none(), "{body}");
        assert!(body["settings"].get("unsyncedFolders").is_none(), "{body}");
        assert!(body["settings"].get("companyDirectory").is_none());
        assert!(body["settings"].get("push").is_none(), "{body}");
        assert!(body["settings"].get("notifications").is_none(), "{body}");
        assert!(
            body["settings"]["connection"].get("proxy").is_none(),
            "{body}"
        );
        assert!(
            body["settings"]["connection"]
                .get("serverTimeoutSecs")
                .is_none(),
            "{body}"
        );

        // Another device's choices leave this device's own alone.
        let mut synced = config.settings.clone();
        synced.check_interval = CheckInterval::App;
        synced.push = true;
        synced.notifications = true;
        synced.connection.proxy = AccountProxy::App;
        synced.connection.server_timeout_secs = None;
        synced.download = crate::models::DownloadPolicy::Headers;
        synced.unsynced_folders.clear();
        synced.company_directory = false;
        let merged = merged_account_settings(&config.settings, &synced);
        assert_eq!(merged.download, crate::models::DownloadPolicy::Everything);
        assert_eq!(merged.unsynced_folders, config.settings.unsynced_folders);
        assert!(merged.company_directory);
        let mut other = synced.clone();
        other.microsoft_tenant = Some("another-tenant".into());
        assert!(!merged_account_settings(&config.settings, &other).company_directory);
        assert!(!merged_account_settings(&synced, &config.settings).company_directory);
        assert_eq!(merged.check_interval, CheckInterval::Minutes(30));
        assert!(!merged.push);
        assert!(!merged.notifications);
        assert_eq!(merged.connection.proxy, AccountProxy::Direct);
        assert_eq!(merged.connection.server_timeout_secs, Some(120));
    }

    /// The name chosen for the sign-in address goes to the user's other
    /// devices, and so does clearing it (#1219).
    #[test]
    fn the_sign_in_address_name_travels_with_the_account() {
        let conn = testutil::conn();
        let id = account(&conn, "me@example.com", &"b".repeat(32));
        let mut config = repo::accounts::get_config(&conn, id).unwrap().unwrap();
        config.settings.sender_name = Some("Alex Rivera".into());
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert_eq!(body["settings"]["senderName"], "Alex Rivera", "{body}");
        let here = config.settings.clone();
        let mut synced = here.clone();
        synced.sender_name = Some("Alex R.".into());
        assert_eq!(
            merged_account_settings(&here, &synced)
                .sender_name
                .as_deref(),
            Some("Alex R.")
        );

        // A cleared name is written as null, so the server's copy of the old
        // one isn't carried over as a field this version doesn't know.
        config.settings.sender_name = None;
        let body = account_body(&config, &Settings::default(), 0).unwrap();
        assert!(body["settings"]["senderName"].is_null(), "{body}");
        assert!(
            body["settings"]
                .as_object()
                .unwrap()
                .contains_key("senderName")
        );
        synced.sender_name = None;
        assert_eq!(merged_account_settings(&here, &synced).sender_name, None);
    }

    #[test]
    fn an_account_removed_elsewhere_stays_here_synced_no_more() {
        let conn = testutil::conn();
        let removed = |sync: &str| {
            let mut incoming = BTreeMap::new();
            incoming.insert(
                sync_id_bytes(sync).unwrap(),
                Incoming {
                    previous: Some(entry(ACCOUNT, json!({"email": "me@example.com"}))),
                    next: None,
                },
            );
            apply(
                &conn,
                &incoming,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .unwrap()
        };

        for (email, protocol, sync_id) in [
            ("imap@example.com", "imap", "c".repeat(32)),
            ("pop@example.com", "pop3", "b".repeat(32)),
        ] {
            let local = account(&conn, email, &sync_id);
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?2 WHERE id = ?1",
                params![local, protocol],
            )
            .unwrap();
            let applied = removed(&sync_id);
            assert!(applied.follow_ups.is_empty(), "nothing goes");
            assert!(applied.accounts_changed);
            let (sync_id, pending): (Option<String>, i64) = conn
                .query_row(
                    "SELECT sync_id, (SELECT COUNT(*) FROM cross_store_operations
                                      WHERE account_id = ?1)
                     FROM accounts WHERE id = ?1",
                    params![local],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!((sync_id, pending), (None, 0), "it stays, synced no more");
        }
    }

    /// A device that keeps an account with a signature, a snooze and a
    /// reminder, all of which the group has.
    struct Keeper {
        conn: Connection,
        account: i64,
        names: Names,
        clock: Clock,
    }

    impl Keeper {
        const ACCOUNT: RecordId = [0xcc; 16];
        /// The id of the account once another device added it again.
        const AGAIN: RecordId = [0xdd; 16];
        const SIGNATURE: RecordId = [4; 16];
        const THEIR_SIGNATURE: RecordId = [5; 16];

        fn new() -> Self {
            let (conn, thread) =
                device_with(&sync_id_hex(&Self::ACCOUNT), Some("plans@example.com"), 7);
            let account = 1;
            conn.execute(
                "INSERT INTO device_sync (id, server_url, chain, adopting, created_at)
                 VALUES (1, 'https://sync.example', '{}', 0, 0)",
                [],
            )
            .unwrap();
            let later = crate::models::now_ms() + 86_400_000;
            repo::snoozes::set(&conn, thread.unwrap(), account, later, None).unwrap();
            repo::reply_reminders::set(&conn, account, "sent@example.com", later).unwrap();
            let mut settings = repo::settings::get(&conn).unwrap();
            settings.signature_list.push(Signature {
                id: "mine".into(),
                account_id: account,
                name: "Work".into(),
                html: crate::signatures::sanitize_html("<p>Ada</p>"),
            });
            let defaults = SignatureDefaults {
                new_id: Some("mine".into()),
                reply_id: Some("mine".into()),
            };
            settings
                .signature_defaults
                .insert(account.to_string(), defaults);
            settings
                .account_colors
                .insert(account.to_string(), "#123456".into());
            repo::settings::set(&conn, &settings).unwrap();
            let mut names = Names::default();
            names.insert(signature_name("mine"), Self::SIGNATURE);
            names.insert(signature_name("theirs"), Self::THEIR_SIGNATURE);
            let keeper = Self {
                conn,
                account,
                names,
                clock: Clock::new([1; 16], None),
            };
            keeper.track();
            for (id, entry) in &keeper.local() {
                mirror_row(&keeper.conn, id, entry);
            }
            keeper
                .conn
                .execute("DELETE FROM device_sync_outbox", [])
                .unwrap();
            assert_eq!(keeper.track(), 0);
            keeper
        }

        fn local(&self) -> BTreeMap<RecordId, Entry> {
            let mirror = super::super::store::load_mirror(&self.conn).unwrap();
            snapshot(&self.conn, &self.names, &mirror, ([1; 16], json!({}))).unwrap()
        }

        fn track(&self) -> usize {
            super::super::store::track(&self.conn, &self.local(), &self.clock).unwrap()
        }

        /// The account's records, itself first.
        fn records(&self) -> Vec<(RecordId, Entry)> {
            let mut records: Vec<_> = self
                .local()
                .into_iter()
                .filter(|(_, entry)| {
                    [ACCOUNT, SIGNATURE, SNOOZE, REMINDER].contains(&entry.collection.as_str())
                })
                .collect();
            records.sort_by_key(|(_, entry)| entry.collection != ACCOUNT);
            assert_eq!(records.len(), 4);
            records
        }

        /// Take on a run in which `device` deleted each record at its time.
        fn deleted(&self, records: &[(RecordId, Entry, u64)], device: u8, known: bool) {
            let before = self.local();
            let mut incoming = BTreeMap::new();
            for (id, entry, ms) in records {
                let ms = i64::try_from(*ms).unwrap();
                mirror_deletion(&self.conn, id, &entry.collection);
                self.conn
                    .execute(
                        "UPDATE device_sync_mirror SET stamp_ms = ?2, stamp_device = ?3
                         WHERE record_id = ?1",
                        params![&id[..], ms, &[device; 16][..]],
                    )
                    .unwrap();
                let previous = known.then(|| entry.clone());
                let change = Incoming {
                    previous,
                    next: None,
                };
                incoming.insert(*id, change);
            }
            self.run(&incoming, &before);
        }

        fn run(
            &self,
            incoming: &BTreeMap<RecordId, Incoming>,
            before: &BTreeMap<RecordId, Entry>,
        ) -> Applied {
            let applied = apply(&self.conn, incoming, &BTreeMap::new(), before, before).unwrap();
            settle(&self.conn, &applied.settled, &self.local()).unwrap();
            applied
        }

        /// Another device added the account again.
        fn added_again(&self, body: Value) -> Applied {
            let config = repo::accounts::get_config(&self.conn, self.account)
                .unwrap()
                .unwrap();
            let mut account = account_body(&config, &Settings::default(), 0).unwrap();
            for (key, value) in body.as_object().unwrap() {
                account[key] = value.clone();
            }
            let account = entry(ACCOUNT, account);
            mirror_row(&self.conn, &Self::AGAIN, &account);
            let change = Incoming {
                previous: None,
                next: Some(account),
            };
            let before = self.local();
            self.run(&BTreeMap::from([(Self::AGAIN, change)]), &before)
        }

        /// How many of the signature, its two places as default, the snooze
        /// for the group and here, and the reminder are left.
        fn left(&self) -> [usize; 5] {
            let settings = repo::settings::get(&self.conn).unwrap();
            let defaults = settings
                .signature_defaults
                .get(&self.account.to_string())
                .cloned()
                .unwrap_or_default();
            let count = |table: &str| {
                let sql = format!("SELECT count(*) FROM {table}");
                let count: i64 = self.conn.query_row(&sql, [], |row| row.get(0)).unwrap();
                usize::try_from(count).unwrap()
            };
            [
                settings.signature_list.len(),
                [defaults.new_id, defaults.reply_id]
                    .iter()
                    .flatten()
                    .count(),
                count("synced_snoozes"),
                count("snoozes"),
                count("reply_reminders"),
            ]
        }
    }

    const ALL: [usize; 5] = [1, 2, 1, 1, 1];

    fn at(records: &[(RecordId, Entry)], ms: u64) -> Vec<(RecordId, Entry, u64)> {
        records
            .iter()
            .map(|(id, entry)| (*id, entry.clone(), ms))
            .collect()
    }

    #[test]
    fn what_belongs_to_an_account_stays_when_the_account_goes_elsewhere() {
        // What each run brings, by when each was deleted: the account's own
        // deletion first and last in one upload, and in an upload before that
        // of the rest. A full read brings deletions of records this device
        // no longer knows from the group.
        for known in [true, false] {
            for (account_at, rest_at) in [(50_000, 50_003), (50_003, 50_000)] {
                let keeper = Keeper::new();
                let records = keeper.records();
                let mut all = at(&records[..1], account_at);
                all.extend(at(&records[1..], rest_at));
                keeper.deleted(&all, 9, known);
                assert_eq!(keeper.left(), ALL, "{known} {account_at}");
                assert_eq!(keeper.track(), 0, "it says nothing of them to the group");
            }
        }
        let keeper = Keeper::new();
        let records = keeper.records();
        keeper.deleted(&at(&records[..1], 50_000), 9, true);
        keeper.deleted(&at(&records[1..], 50_003), 9, true);
        assert_eq!(keeper.left(), ALL);
        assert_eq!(keeper.track(), 0);

        // Another device that keeps the account hears of it first, and takes
        // the records out of the group much later.
        let keeper = Keeper::new();
        let records = keeper.records();
        keeper.deleted(&at(&records[..1], 50_000), 9, true);
        keeper.deleted(&at(&records[1..], 90_000), 8, true);
        assert_eq!(keeper.left(), ALL);
    }

    #[test]
    fn what_belongs_to_an_account_goes_when_somebody_deletes_it_elsewhere() {
        for known in [true, false] {
            let keeper = Keeper::new();
            let records = keeper.records();
            keeper.deleted(&at(&records[1..], 50_000), 9, known);
            assert_eq!(keeper.left(), [0; 5]);
        }
        // Also when the account goes afterwards, both heard of in one run.
        let keeper = Keeper::new();
        let records = keeper.records();
        let mut all = at(&records[..1], 90_000);
        all.extend(at(&records[1..], 50_000));
        keeper.deleted(&all, 9, true);
        assert_eq!(keeper.left(), [0; 5]);
    }

    #[test]
    fn what_stayed_with_an_account_is_shared_once_the_account_is_added_again() {
        let keeper = Keeper::new();
        let records = keeper.records();
        keeper.deleted(&at(&records, 50_000), 9, true);
        let applied = keeper.added_again(json!({}));
        assert_eq!(applied.rejoined, [keeper.account]);
        assert_eq!(keeper.left(), ALL);
        keeper.track();
        let outbox = super::super::store::load_outbox(&keeper.conn).unwrap();
        let again = sync_id_hex(&Keeper::AGAIN);
        for (id, _) in &records[1..] {
            let shared = outbox[id].content.entry().unwrap();
            assert_eq!(shared.body["account"], json!(again));
        }
        let account = outbox[&Keeper::AGAIN].content.entry().unwrap();
        assert_eq!(account.body["color"], json!("#123456"));
        assert_eq!(account.body["signatureDefaults"]["newId"], json!("mine"));
    }

    #[test]
    fn an_account_added_again_with_the_same_signature_has_it_once() {
        let keeper = Keeper::new();
        let records = keeper.records();
        // All of it in one run: this device was away meanwhile.
        let signature = json!({
            "id": "theirs", "account": sync_id_hex(&Keeper::AGAIN), "name": "Work",
            "html": crate::signatures::sanitize_html("<p>Ada</p>"),
        });
        let mut account = records[0].1.clone();
        account.body["color"] = json!("#654321");
        account.body["signatureDefaults"] = json!({"newId": "theirs", "replyId": null});
        let mut incoming = BTreeMap::new();
        for (id, entry) in &records {
            mirror_deletion(&keeper.conn, id, &entry.collection);
            let previous = Some(entry.clone());
            incoming.insert(
                *id,
                Incoming {
                    previous,
                    next: None,
                },
            );
        }
        for (id, entry) in [
            (Keeper::AGAIN, account),
            (Keeper::THEIR_SIGNATURE, entry(SIGNATURE, signature)),
        ] {
            mirror_row(&keeper.conn, &id, &entry);
            let next = Some(entry);
            incoming.insert(
                id,
                Incoming {
                    previous: None,
                    next,
                },
            );
        }
        let before = keeper.local();
        keeper.run(&incoming, &before);

        assert_eq!(keeper.left(), [1, 1, 1, 1, 1]);
        let settings = repo::settings::get(&keeper.conn).unwrap();
        assert_eq!(settings.signature_list[0].id, "theirs");
        let account = keeper.account.to_string();
        assert_eq!(settings.account_colors[&account], "#654321");
        let defaults = &settings.signature_defaults[&account];
        assert_eq!(defaults.new_id.as_deref(), Some("theirs"));
    }

    #[test]
    fn what_was_shared_again_and_then_deleted_goes_from_a_device_that_was_away() {
        let keeper = Keeper::new();
        let records = keeper.records();
        keeper.deleted(&at(&records, 50_000), 9, true);
        let ids: Vec<RecordId> = records[1..].iter().map(|(id, _)| *id).collect();
        for (deleted_at, left) in [(50_001, ALL), (90_000, [0; 5])] {
            let before = keeper.local();
            keeper.added_again(json!({}));
            for id in &ids {
                keeper
                    .conn
                    .execute(
                        "UPDATE device_sync_mirror SET stamp_ms = ?2 WHERE record_id = ?1",
                        params![&id[..], deleted_at],
                    )
                    .unwrap();
            }
            drop_deleted_again(&keeper.conn, &ids, &before, &keeper.local()).unwrap();
            assert_eq!(keeper.left(), left);
            // As it was before the account came again.
            keeper
                .conn
                .execute("UPDATE accounts SET sync_id = NULL", [])
                .unwrap();
        }
    }

    #[test]
    fn a_profile_keeps_the_accounts_that_no_longer_sync() {
        let conn = testutil::conn();
        let synced = "aa".repeat(16);
        let here = account(&conn, "me@example.com", &synced);
        let unsynced = account(&conn, "old@example.com", &"bb".repeat(16));
        conn.execute(
            "UPDATE accounts SET sync_id = NULL WHERE id = ?1",
            params![unsynced],
        )
        .unwrap();
        let mut settings = repo::settings::get(&conn).unwrap();
        settings.mail_profiles.push(MailProfile {
            id: "work".into(),
            name: "Work".into(),
            color: "#8b5cf6".into(),
            account_ids: vec![here, unsynced],
        });
        repo::settings::set(&conn, &settings).unwrap();
        let renamed = json!({"id": "work", "name": "Office", "color": "#8b5cf6", "accounts": []});
        let change = Incoming {
            previous: None,
            next: Some(entry(PROFILE, renamed)),
        };
        apply_incoming(&conn, [8; 16], change);
        let settings = repo::settings::get(&conn).unwrap();
        assert_eq!(settings.mail_profiles[0].name, "Office");
        assert_eq!(settings.mail_profiles[0].account_ids, [unsynced]);
    }

    #[test]
    fn sync_ids_round_trip() {
        let id = [0xab; 16];
        assert_eq!(sync_id_bytes(&sync_id_hex(&id)), Some(id));
        assert_eq!(sync_id_bytes("not hex"), None);
    }

    #[test]
    fn only_settings_that_sync_wake_sync() {
        let previous = Settings::default();
        let mut next = previous.clone();
        next.theme = "dark".into();
        assert!(synced_settings_changed(&previous, &next));
        let mut next = previous.clone();
        next.account_colors.insert("1".into(), "#ef4444".into());
        assert!(synced_settings_changed(&previous, &next));
        let mut next = previous.clone();
        next.google_client_id = "own-client".into();
        assert!(!synced_settings_changed(&previous, &next));
    }

    #[test]
    fn every_synced_preference_is_a_settings_field() {
        let settings = serde_json::to_value(Settings::default()).unwrap();
        for key in SYNCED_PREFERENCES.iter().chain(SYNCED_SETTINGS) {
            assert!(
                settings.get(*key).is_some(),
                "{key} is not a settings field"
            );
        }
    }

    /// Keys changed on another device arrive with their operating system,
    /// and every system's keys stay in the settings.
    #[test]
    fn keyboard_shortcuts_arrive_from_other_devices() {
        let conn = testutil::conn();
        let value = json!({"linux": {"archive": [["e"]]}, "windows": {"spam": []}});
        let applied = apply_incoming(
            &conn,
            [7u8; 16],
            Incoming {
                previous: None,
                next: Some(entry(
                    PREF,
                    json!({"key": "keyboardShortcuts", "value": value}),
                )),
            },
        );
        assert!(applied.settings_changed);
        let shortcuts = repo::settings::get(&conn).unwrap().keyboard_shortcuts;
        assert_eq!(shortcuts["linux"]["archive"], vec![vec!["e".to_owned()]]);
        assert!(shortcuts["windows"]["spam"].is_empty());
    }

    /// Two devices that change keys at once, on different systems or for
    /// different actions, keep both changes: the value merges by system and
    /// then by action.
    #[test]
    fn keyboard_shortcuts_merge_by_system_and_action() {
        let body = |value: Value| json!({"key": "keyboardShortcuts", "value": value});
        let base = body(json!({"linux": {"archive": [["e"]]}}));
        let local = body(json!({"linux": {"archive": [["e"]], "spam": []}}));
        let remote = body(json!({
            "linux": {"archive": [["e"]], "reply": [["Control", "Shift", "y"]]},
            "macos": {"reply": [["Control", "y"]]},
        }));
        let merged = super::super::merge::merge(Some(&base), &local, &remote, true);
        assert_eq!(
            merged["value"],
            json!({
                "linux": {"archive": [["e"]], "reply": [["Control", "Shift", "y"]], "spam": []},
                "macos": {"reply": [["Control", "y"]]},
            })
        );
    }

    #[test]
    fn remote_image_revocation_survives_an_unrelated_grant() {
        use crate::remote_images::RemoteImageRule;
        let conn = testutil::conn();
        let id = [7; 16];
        let key = "remoteImageSenders";
        let mut names = Names::default();
        names.insert(pref_name(key), id);
        let save = |addresses: &[&str]| {
            let mut settings = Settings::default();
            for address in addresses {
                let rule = RemoteImageRule::parse(address).unwrap();
                assert!(settings.remote_image_senders.extend(&[rule]));
            }
            repo::settings::set(&conn, &settings).unwrap();
            snapshot(&conn, &names, &BTreeMap::new(), ([1; 16], json!({}))).unwrap()
        };
        let base = save(&["shop.example"]);
        let removed = save(&[]);
        let added = save(&["shop.example", "a@news.example"]);
        assert_eq!(removed[&id].body["value"], json!({}));
        for newer in [true, false] {
            let merged =
                super::super::merge::body(Some(&base[&id].body), &removed[&id], &added[&id], newer);
            assert_eq!(merged["value"], json!({"a@news.example": true}));
        }
        // The user removed the last entry while a sync was in flight.
        save(&[]);
        let incoming = Incoming {
            previous: Some(base[&id].clone()),
            next: Some(added[&id].clone()),
        };
        let applied = apply(
            &conn,
            &BTreeMap::from([(id, incoming)]),
            &BTreeMap::new(),
            &base,
            &removed,
        )
        .unwrap();
        assert!(applied.settings_changed);
        let rules = repo::settings::get(&conn).unwrap().remote_image_senders;
        assert_eq!(json!(rules), json!({"a@news.example": true}));
    }

    #[test]
    fn remote_image_sync_keeps_individual_addresses_at_shared_domains() {
        let conn = testutil::conn();
        let incoming = entry(
            PREF,
            json!({
                "key": "remoteImageSenders",
                "value": {"gmail.com": true, "news@gmail.com": true, "shop.example": true}
            }),
        );
        apply_incoming(
            &conn,
            [7; 16],
            Incoming {
                previous: None,
                next: Some(incoming),
            },
        );
        let rules = repo::settings::get(&conn).unwrap().remote_image_senders;
        assert_eq!(
            json!(rules),
            json!({"news@gmail.com": true, "shop.example": true})
        );
    }

    #[test]
    fn remote_image_merges_fit_a_single_record_even_at_capacity() {
        use crate::remote_images::MAX_RULES;
        let full = |prefix| {
            let mut keys = Map::new();
            for n in 0..MAX_RULES {
                keys.insert(
                    format!(
                        "{prefix}{n}@{}.{}.{}.example",
                        "a".repeat(62),
                        "b".repeat(62),
                        "c".repeat(62)
                    ),
                    json!(true),
                );
            }
            entry(PREF, json!({"key": "remoteImageSenders", "value": keys}))
        };
        let a = full("a");
        let b = full("b");
        let merged = super::super::merge::body(None, &a, &b, true);
        assert_eq!(merged, super::super::merge::body(None, &b, &a, false));
        assert_eq!(merged["value"].as_object().unwrap().len(), MAX_RULES);
        assert!(serde_json::to_vec(&merged).unwrap().len() < MAX_BODY_BYTES);
    }

    /// Apply `incoming` as a run would, with nothing edited here meanwhile.
    fn apply_incoming(conn: &Connection, id: RecordId, change: Incoming) -> Applied {
        let local = snapshot(
            conn,
            &Names::default(),
            &BTreeMap::new(),
            ([1; 16], json!({})),
        )
        .unwrap();
        apply(
            conn,
            &BTreeMap::from([(id, change)]),
            &BTreeMap::new(),
            &local,
            &local,
        )
        .unwrap()
    }

    fn blocked(conn: &Connection) -> Vec<(String, i64)> {
        repo::blocked::list(conn)
            .unwrap()
            .into_iter()
            .map(|sender| (sender.address, sender.blocked_at))
            .collect()
    }

    #[test]
    fn blocked_senders_are_records_named_by_their_address() {
        let conn = testutil::conn();
        repo::blocked::block(&conn, "news@example.com", 10).unwrap();
        repo::blocked::block(&conn, "ads@example.com", 20).unwrap();
        let news = [8u8; 16];
        let mut names = Names::default();
        names.insert(block_name("news@example.com"), news);
        assert_eq!(
            names_needed(&Settings::default(), &["news@example.com".into()])
                .last()
                .map(String::as_str),
            Some("block:news@example.com")
        );
        let records = snapshot(&conn, &names, &BTreeMap::new(), ([1; 16], json!({}))).unwrap();
        assert_eq!(
            records[&news],
            entry(
                BLOCK,
                json!({"address": "news@example.com", "blockedAt": 10})
            )
        );
        // One whose id isn't known yet waits for the next run.
        assert_eq!(
            records
                .values()
                .filter(|record| record.collection == BLOCK)
                .count(),
            1
        );
    }

    #[test]
    fn a_sender_blocked_on_another_device_is_blocked_here() {
        let conn = testutil::conn();
        let id = [8u8; 16];
        let applied = apply_incoming(
            &conn,
            id,
            Incoming {
                previous: None,
                next: Some(entry(
                    BLOCK,
                    json!({"address": "News@Example.COM", "blockedAt": 42}),
                )),
            },
        );
        assert!(applied.blocked_changed);
        assert_eq!(applied.settled, vec![id]);
        assert_eq!(blocked(&conn), vec![("news@example.com".to_owned(), 42)]);

        // Already blocked here, it takes the other device's time, so both
        // devices have the same record and neither uploads it again.
        repo::blocked::block(&conn, "ads@example.com", 5).unwrap();
        let ads = [9u8; 16];
        let applied = apply_incoming(
            &conn,
            ads,
            Incoming {
                previous: None,
                next: Some(entry(
                    BLOCK,
                    json!({"address": "ads@example.com", "blockedAt": 3}),
                )),
            },
        );
        assert!(!applied.blocked_changed, "nothing new to show");
        let mut names = Names::default();
        names.insert(block_name("ads@example.com"), ads);
        let records = snapshot(&conn, &names, &BTreeMap::new(), ([1; 16], json!({}))).unwrap();
        assert_eq!(records[&ads].body["blockedAt"], 3);

        // Something that isn't an address is left alone.
        let applied = apply_incoming(
            &conn,
            [10u8; 16],
            Incoming {
                previous: None,
                next: Some(entry(
                    BLOCK,
                    json!({"address": "not an address", "blockedAt": 1}),
                )),
            },
        );
        assert!(!applied.blocked_changed);
        assert_eq!(blocked(&conn).len(), 2);
    }

    #[test]
    fn a_sender_unblocked_on_another_device_is_unblocked_here() {
        let conn = testutil::conn();
        repo::blocked::block(&conn, "news@example.com", 10).unwrap();
        let record = entry(
            BLOCK,
            json!({"address": "news@example.com", "blockedAt": 10}),
        );
        let applied = apply_incoming(
            &conn,
            [8u8; 16],
            Incoming {
                previous: Some(record.clone()),
                next: None,
            },
        );
        assert!(applied.blocked_changed);
        assert!(blocked(&conn).is_empty());

        // Unblocked here already: nothing changes.
        let applied = apply_incoming(
            &conn,
            [8u8; 16],
            Incoming {
                previous: Some(record),
                next: None,
            },
        );
        assert!(!applied.blocked_changed);
    }
}
