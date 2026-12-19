//! Email, calendar, account, and persistence logic shared by the native hosts.
//! The application embeds [`Core`], calls its async methods, and forwards
//! [`CoreEvent`]s to the Slint UI.

pub mod accounts;
pub mod agents;
pub mod ai;
mod auto_replies;
pub mod autolabel;
pub mod caldav;
pub mod calendar;
pub mod carddav;
mod cleanup;
pub mod config;
pub mod db;
pub mod device_sync;
mod draft_files;
pub mod embed;
pub mod error;
mod event_categories;
mod event_edit;
mod event_editor;
mod event_reminders;
pub mod events;
pub mod exchange;
mod file_io;
pub mod files;
pub mod foreground;
pub mod googlecal;
pub mod graph;
pub mod graphcal;
mod html_bodies;
mod http_body;
pub mod imap;
mod invitation_card;
pub mod jmap;
pub mod jscalendar;
pub mod jscontact;
pub(crate) mod jsconvert;
pub mod link_safety;
pub mod links;
mod mail_files;
pub mod mail_import;
pub mod mail_security;
pub mod mailto;
mod mark_all_read;
mod mbox;
pub mod message_links;
pub mod mid_url;
pub mod migration;
pub mod mime;
pub mod models;
pub mod net;
mod network;
pub mod new_file;
pub mod oauth;
pub mod pop3;
mod prefetch;
pub mod queue;
mod read_receipts;
pub mod route;
pub mod rules;
pub mod scheduler;
pub mod search;
pub mod sender_identities;
mod server_rules;
pub mod shared_mailboxes;
mod sieve;
pub mod signatures;
pub mod smtp;
pub mod sync;
mod transfer;
pub mod translate;
pub mod unsubscribe;
pub mod verification_code;

use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::config::Paths;
use crate::db::Db;
use crate::db::repo;
#[cfg(feature = "local-embeddings")]
use crate::embed::Embedder;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::models::*;
use crate::oauth::redirect::{LoopbackRedirectBroker, OAuthRedirectBrokerHandle};
use crate::oauth::tokens::TokenProvider;
use crate::sync::engine::{AccountHandle, SyncCmd, SyncCtx, spawn_account};
use rusqlite::OptionalExtension;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;

const MAX_INLINE_CID_BYTES_PER_IMAGE: usize = 8 * 1024 * 1024;
const MAX_INLINE_CID_BYTES_PER_MESSAGE: usize = 16 * 1024 * 1024;
const MAX_INLINE_CID_BYTES_PER_THREAD: usize = 32 * 1024 * 1024;
const MAX_INLINE_CID_IMAGES_PER_MESSAGE: usize = 32;

/// How much of a message's inline images go into its HTML at most, and
/// whether each image names its attachment for the reader's menu.
#[derive(Clone, Copy)]
struct InlineImageLimits {
    image: usize,
    message: usize,
    images: usize,
    mark: bool,
}

impl InlineImageLimits {
    /// For reading mail.
    const READER: Self = Self {
        image: MAX_INLINE_CID_BYTES_PER_IMAGE,
        message: MAX_INLINE_CID_BYTES_PER_MESSAGE,
        images: MAX_INLINE_CID_IMAGES_PER_MESSAGE,
        mark: true,
    };
    /// For a reply or forward to carry, whose images name nothing of this
    /// device's, since what it carries goes out.
    const QUOTE: Self = Self {
        mark: false,
        ..Self::READER
    };
    /// For a draft to edit, which holds as much as it can send. What a draft
    /// holds goes out, so its images name nothing of this device's.
    const DRAFT: Self = Self {
        image: MAX_DRAFT_ATTACHMENT_BYTES,
        message: MAX_DRAFT_ATTACHMENT_BYTES,
        images: MAX_INLINE_CID_IMAGES_PER_MESSAGE,
        mark: false,
    };
}

/// An attachment's row, as fetching it reads it.
struct StoredAttachment {
    message_id: i64,
    part_id: Option<String>,
    imap_section: Option<String>,
    filename: Option<String>,
    mime_type: Option<String>,
    file_path: Option<String>,
    jmap_blob_id: Option<String>,
    /// The winmail.dat it's inside (#257).
    parent_id: Option<i64>,
    /// Whether the files inside it list in its place, once it's read.
    unpacked: Option<bool>,
}

/// A body with the images it shows drawn in, and the attachments it draws.
struct DrawnBody {
    html: String,
    shown: HashSet<i64>,
}

impl DrawnBody {
    fn unchanged(html: String) -> Self {
        Self {
            html,
            shown: HashSet::new(),
        }
    }
}

/// Says which of `detail`'s files its body shows, once the body is here:
/// those of `shown`, which its HTML draws. Until then, the guess from their
/// headers that the database read stands.
fn mark_shown_attachments(detail: &mut MessageDetail, shown: &HashSet<i64>) {
    if detail.html_body.is_none() && detail.body_state != "cached" {
        return;
    }
    for attachment in &mut detail.attachments {
        attachment.in_body = shown.contains(&attachment.id);
    }
}
/// The most files one draft carries.
pub const MAX_DRAFT_ATTACHMENTS: usize = 32;
/// The most a draft's files and images take in all.
pub const MAX_DRAFT_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
const MAX_DRAFT_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHED_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
/// The most bytes of winmail.dat and Outlook message files opening mail
/// fetches to list what they hold (#257), as much as a preview reads.
/// Larger ones wait for a click.
const MAX_HOLDING_BYTES_ON_OPEN: i64 = 16 * 1024 * 1024;
/// Notification rows one database write settles; a dispatch keeps going until
/// nothing more is due.
const NOTIFICATION_BATCH: usize = 32;
/// How long a notification the host couldn't raise waits for another try.
const NOTIFICATION_RETRY_MS: i64 = 60_000;
/// Originals written durably before the transaction that refers to them
/// commits. One nothing refers to was left by an interrupted write.
const DURABLE_ORIGINAL_SUFFIXES: [&str; 2] =
    [sync::pop3::ORIGINAL_SUFFIX, mail_import::ORIGINAL_SUFFIX];
/// Forgets the files staged for messages that are no longer drafts and
/// returns their paths. It goes through the staged rows and looks up each
/// one's message by its key. Written as a join, the planner starts from the
/// messages once the store has statistics, and launch waits while it reads
/// them all.
const STALE_DRAFT_ATTACHMENTS_SQL: &str = "
    DELETE FROM draft_attachments
    WHERE EXISTS (
        SELECT 1 FROM messages m
        WHERE m.id = draft_attachments.draft_id AND m.is_draft = 0
    )
    RETURNING file_path";
/// The accounts that own rows of the calendar store. Launch waits for it, and
/// each part is read from an index that holds the account.
const CALENDAR_ROW_ACCOUNTS_SQL: &str = "
    SELECT account_id FROM calendar_events WHERE account_id != 0
    UNION SELECT account_id FROM calendars WHERE account_id != 0
    UNION SELECT account_id FROM calendar_connections WHERE account_id != 0
    UNION SELECT account_id FROM pending_actions WHERE account_id != 0
    UNION SELECT account_id FROM message_calendars WHERE account_id != 0";
/// The messages that rows of the calendar store name, some of them twice.
/// Launch waits for it. SQLite merges a union from parts in the order of
/// their values, and the kept calendars come in the order of their messages
/// only from the rows that hold their text, so it would read them all.
const CALENDAR_ROW_MESSAGES_SQL: &str = "
    SELECT message_id FROM calendar_events WHERE message_id IS NOT NULL
    UNION ALL SELECT message_id FROM message_calendars";
const MAX_CACHED_HEADER_BYTES: usize = 256 * 1024;
const SEND_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const SEND_STATUS_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

#[cfg(test)]
mod inline_cid_rewrite_tests {
    use crate::mime::{CidImage, rewrite_cid_src_with_images};
    use base64::Engine;
    use std::collections::HashMap;

    #[test]
    fn direct_encoding_preserves_existing_data_uri_bytes() {
        for len in [0, 1, 2, 3, 4, 7, 256, 1024] {
            let bytes: Vec<u8> = (0..len).map(|index| index as u8).collect();
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let map = HashMap::from([(
                "image".to_owned(),
                CidImage {
                    attachment_id: 1,
                    mime_type: "image/png".to_owned(),
                    bytes,
                },
            )]);
            assert_eq!(
                rewrite_cid_src_with_images("<img src='cid:image'>", &map, false).0,
                format!("<img src=\"data:image/png;base64,{encoded}\">")
            );
        }
    }
}

/// A draft's stored reply Message-ID: one valid id, without angle brackets,
/// as the `message_id` column keeps them.
fn reply_header(value: &str) -> Option<String> {
    let id = mailto::message_id(value)?;
    Some(id.trim_matches(['<', '>']).to_owned())
}

fn send_start_expired(now: i64, observed_at: i64, not_before: Option<i64>) -> bool {
    let timeout_ms = i64::try_from(SEND_START_TIMEOUT.as_millis()).unwrap_or(i64::MAX);
    now >= not_before.unwrap_or(observed_at).saturating_add(timeout_ms)
}

fn normalize_mail_profile_name(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(CoreError::Other("profile name cannot be empty".into()));
    }
    if value.chars().count() > 48 {
        return Err(CoreError::Other(
            "profile name cannot be longer than 48 characters".into(),
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(CoreError::Other(
            "profile name cannot contain control characters".into(),
        ));
    }
    Ok(value.to_owned())
}

/// The mail view only shows a profile that exists and has accounts. Drop it
/// once a deletion or membership change leaves neither.
fn retire_active_mail_profile(settings: &mut Settings) {
    let showable = settings
        .active_mail_profile
        .as_deref()
        .is_some_and(|active| {
            settings
                .mail_profiles
                .iter()
                .any(|profile| profile.id == active && !profile.account_ids.is_empty())
        });
    if !showable {
        settings.active_mail_profile = None;
    }
}

fn normalize_mail_profile_color(value: &str) -> Result<String> {
    let value = value.trim();
    let valid = value.len() == 7
        && value.starts_with('#')
        && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid {
        return Err(CoreError::Other(
            "profile color must use #RRGGBB format".into(),
        ));
    }
    Ok(value.to_ascii_uppercase())
}

/// The subscribed folders among `path` and its subfolders. Subscriptions
/// only help other clients, so failing to read them leaves none.
async fn subscriptions_in_tree(
    session: &mut imap::Session,
    path: &str,
    delimiter: &str,
) -> Vec<String> {
    let prefix = format!("{path}{delimiter}");
    let mut subscribed = Vec::new();
    for pattern in [path.to_owned(), format!("{prefix}*")] {
        match imap::list_subscribed(session, &pattern).await {
            // Wildcards in the folder's own name match more than it.
            Ok(names) => subscribed.extend(
                names
                    .into_iter()
                    .filter(|name| name == path || name.starts_with(&prefix)),
            ),
            Err(error) => {
                tracing::warn!(%error, "could not read the subscriptions of a folder");
                return Vec::new();
            }
        }
    }
    subscribed.sort();
    subscribed.dedup();
    subscribed
}

/// Subscribe to the renamed folders that were subscribed under their old
/// names, and drop those. RFC 9051 leaves a RENAME's subscriptions to the
/// server, and many keep the old names, so the folders would drop out of
/// clients that show only subscribed folders. Failing never fails the rename.
async fn move_subscriptions(
    session: &mut imap::Session,
    subscribed: &[String],
    old_path: &str,
    new_path: &str,
) {
    for old in subscribed {
        let new = format!("{new_path}{}", &old[old_path.len()..]);
        if let Err(error) = imap::subscribe(session, &new).await {
            tracing::warn!(%error, "could not subscribe to a renamed folder");
        }
        // A server that moved the subscription itself has none left here.
        if let Err(error) = imap::unsubscribe(session, old).await {
            tracing::debug!(%error, "old folder name kept no subscription");
        }
    }
}

fn validate_folder_leaf(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(CoreError::Other("folder name cannot be empty".into()));
    }
    if value.chars().count() > 255 {
        return Err(CoreError::Other(
            "folder name cannot be longer than 255 characters".into(),
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(CoreError::Other(
            "folder name cannot contain control characters".into(),
        ));
    }
    Ok(value.to_owned())
}

/// A JMAP address book's name, which RFC 9610 section 2 has non-empty and
/// at most 255 bytes long in UTF-8.
fn address_book_name(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(CoreError::Other("address book name cannot be empty".into()));
    }
    if value.len() > 255 {
        return Err(CoreError::Other("address book name is too long".into()));
    }
    if value.chars().any(char::is_control) {
        return Err(CoreError::Other(
            "address book name cannot contain control characters".into(),
        ));
    }
    Ok(value.to_owned())
}

#[cfg(test)]
mod address_book_name_tests {
    use super::*;

    /// Names are trimmed and keep to RFC 9610's limits: not empty, and at
    /// most 255 bytes in UTF-8.
    #[test]
    fn address_book_names_keep_to_rfc_9610() {
        assert_eq!(address_book_name("  Team  ").unwrap(), "Team");
        assert!(address_book_name("   ").is_err());
        assert!(address_book_name("a\u{7}b").is_err());
        // 127 letters of two bytes fit, and one more doesn't.
        let fits = "é".repeat(127);
        assert_eq!(address_book_name(&fits).unwrap(), fits);
        assert!(address_book_name(&"é".repeat(128)).is_err());
    }
}

pub use crate::db::repo::notifications::{
    NewMailNotification, NotificationBatch, NotificationOutcome, ShownNotification, Withdrawal,
};
pub use crate::db::snapshot::DatabaseSnapshotManifest;
pub use crate::event_reminders::{
    EventReminder, MAX_DEFAULT_REMINDERS, ReminderAhead, ReminderChoice, ReminderOutcome,
    ShownReminder,
};
pub use crate::network::{AccountNetwork, NetworkCheck, NetworkSettings, ProxyPassword};

/// Read the presentation state needed to lay out the first application frame.
///
/// This is a best-effort presentation bootstrap. Normal core startup remains
/// authoritative for loading and validating the complete settings model.
pub fn startup_presentation(paths: &Paths) -> models::StartupPresentation {
    db::startup_presentation(&paths.db_file())
}

fn normalize_account_email(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 320 || value.chars().any(char::is_whitespace) {
        return None;
    }
    let (local, domain) = value.rsplit_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || local.contains('@')
        || domain.contains('@')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return None;
    }
    Some(format!("{local}@{}", domain.to_lowercase()))
}

/// Rules every account created from portable or migrated settings must
/// satisfy. Interactive setup checks the same fields as the user types them.
/// The cards of a contacts file, read off the async runtime: a large file
/// takes a while.
async fn read_contact_file(
    file: Vec<u8>,
) -> Result<std::result::Result<carddav::import::ImportedCards, ContactFileProblem>> {
    tokio::task::spawn_blocking(move || carddav::import::read(&file))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))
}

pub(crate) fn validate_portable_account(config: &PortableAccountConfig) -> Result<()> {
    net::tls::trusted_certificates(&config.settings.connection.trusted_certificate_pem)?;
    let email = config.email.trim();
    if email.len() > 320 || !email.contains('@') {
        return Err(CoreError::Other(format!(
            "invalid account email address: {}",
            config.email
        )));
    }
    if config.username.len() > 512
        || config
            .settings
            .connection
            .smtp_username
            .as_ref()
            .is_some_and(|username| username.len() > 512)
        || config
            .settings
            .connection
            .oauth_login_email
            .as_ref()
            .is_some_and(|login| login.len() > 320)
        || config.jmap_url.len() > 2048
        || config.ews_url.len() > 2048
        || config.incoming_host.len() > 253
        || config.smtp_host.len() > 253
    {
        return Err(CoreError::Other("an account field is too long".into()));
    }
    if let Some(login) = config
        .settings
        .connection
        .oauth_login_email
        .as_deref()
        .map(str::trim)
        .filter(|login| !login.is_empty())
    {
        if config.provider != Provider::Microsoft || config.auth_kind != AuthKind::Oauth2 {
            return Err(CoreError::Other(format!(
                "delegated OAuth sign-in is only supported for Microsoft 365 accounts ({email})"
            )));
        }
        if normalize_account_email(login).is_none() {
            return Err(CoreError::Other(format!(
                "invalid delegated sign-in address for {email}: {login}"
            )));
        }
    }
    // Only an SMTP server may take mail without a sign-in (#252).
    if config.settings.connection.incoming_login == LoginMethod::None {
        return Err(CoreError::Other(format!(
            "the incoming server of {email} needs a sign-in"
        )));
    }
    let account_kind = (config.provider, config.auth_kind);
    let supported = match config.mail_protocol {
        MailProtocol::Gmail => account_kind == (Provider::Gmail, AuthKind::Oauth2),
        MailProtocol::Imap => matches!(
            account_kind,
            (Provider::Generic, AuthKind::Password) | (Provider::Microsoft, AuthKind::Oauth2)
        ),
        MailProtocol::Jmap | MailProtocol::Pop3 | MailProtocol::Exchange => {
            account_kind == (Provider::Generic, AuthKind::Password)
        }
        // Mail kept on this device has no server to sign in to again.
        MailProtocol::Local => false,
    };
    if !supported {
        return Err(CoreError::Other(format!(
            "unsupported sign-in type for {email}"
        )));
    }
    if config.mail_protocol != MailProtocol::Exchange && !config.ews_url.trim().is_empty() {
        return Err(CoreError::Other(format!(
            "{email} isn't an Exchange account, yet has the address of Exchange Web Services"
        )));
    }
    if config.mail_protocol != MailProtocol::Pop3
        && config.settings.keep_on_server != KeepOnServer::Always
    {
        return Err(CoreError::Other(
            "only POP3 accounts remove downloaded mail from their server".into(),
        ));
    }
    let connection = &config.settings.connection;
    if config.auth_kind == AuthKind::Oauth2
        && !(connection.incoming_security.is_encrypted() && connection.smtp_security.is_encrypted())
    {
        return Err(CoreError::Other(format!(
            "{email} signs in with OAuth, which needs encrypted connections"
        )));
    }
    let complete = match config.mail_protocol {
        // Provider presets own the server settings of OAuth accounts.
        MailProtocol::Gmail => true,
        MailProtocol::Imap if config.provider == Provider::Microsoft => true,
        // An account without an SMTP server only receives mail (#252).
        MailProtocol::Imap | MailProtocol::Pop3 => {
            !config.username.trim().is_empty()
                && !config.incoming_host.trim().is_empty()
                && config.incoming_port != 0
                && (config.smtp_host.trim().is_empty() || config.smtp_port != 0)
        }
        MailProtocol::Jmap => !config.username.trim().is_empty(),
        MailProtocol::Exchange => {
            !config.username.trim().is_empty()
                && exchange::Endpoint::check_url(&config.ews_url).is_ok()
        }
        MailProtocol::Local => false,
    };
    if !complete {
        return Err(CoreError::Other(format!(
            "incomplete {} settings for {email}",
            config.mail_protocol.as_str().to_ascii_uppercase()
        )));
    }
    Ok(())
}

/// The account a backup entry adds. A backup is only a file anyone can
/// make, so it doesn't choose where a Google or Microsoft sign-in goes: such
/// an account gets its provider's servers, the only ones the app sets up for
/// it, and no certificate from the file. Nor does any account take a proxy
/// from it, as exports leave an account's own behind.
fn restored_account(mut config: PortableAccountConfig) -> PortableAccountConfig {
    let servers = match config.provider {
        Provider::Gmail => Some(&accounts::providers::GMAIL),
        Provider::Microsoft => Some(&accounts::providers::MICROSOFT),
        Provider::Generic => None,
    };
    if let Some(servers) = servers {
        config.jmap_url.clear();
        config.incoming_host = servers.incoming_host.into();
        config.incoming_port = servers.incoming_port;
        config.smtp_host = servers.smtp_host.into();
        config.smtp_port = servers.smtp_port;
        let connection = &mut config.settings.connection;
        connection.incoming_security = servers.incoming_security;
        connection.smtp_security = servers.smtp_security;
        connection.trusted_certificate_pem.clear();
    }
    config.settings.connection.proxy = net::proxy::AccountProxy::App;
    config
}

/// Separator between the levels of a stored folder path. JMAP and Exchange
/// paths are composed by Flectar from mailbox and folder names; IMAP servers
/// and Gmail labels report their own, and POP3 and local folders exist only
/// on this device.
fn folder_path_delimiter(protocol: MailProtocol, folder: &repo::folders::Folder) -> String {
    match protocol {
        MailProtocol::Jmap | MailProtocol::Exchange => " / ".to_owned(),
        MailProtocol::Gmail | MailProtocol::Imap => {
            folder.delimiter.clone().unwrap_or_else(|| "/".into())
        }
        MailProtocol::Pop3 | MailProtocol::Local => repo::folders::DEVICE_DELIMITER.to_owned(),
    }
}

/// Why account `config` chooses no folders for its roles: its provider
/// gives them (#252).
/// A folder's name after its parents' names, outermost first: IMAP names
/// are whole paths, as "Archive/2026".
fn folder_names(folder: &FolderInfo) -> Vec<String> {
    match folder.delimiter.as_deref().filter(|d| !d.is_empty()) {
        Some(delimiter) => folder
            .display_name
            .split(delimiter)
            .map(str::to_owned)
            .collect(),
        None => vec![folder.display_name.clone()],
    }
}

/// Folder names to sort by, so parents come before the folders in them.
fn lowercase_names(names: &[String]) -> Vec<String> {
    names.iter().map(|name| name.to_lowercase()).collect()
}

/// Whether an account's folders can be hidden (#253): Gmail's labels are
/// its own, and mail kept on this device has no settings to show them again.
fn hides_folders(protocol: MailProtocol) -> bool {
    matches!(
        protocol,
        MailProtocol::Imap | MailProtocol::Jmap | MailProtocol::Pop3 | MailProtocol::Exchange
    )
}

/// Whether an account's protocol syncs each folder on its own, so this
/// device can leave some out (#253).
fn syncs_per_folder(protocol: MailProtocol) -> bool {
    matches!(
        protocol,
        MailProtocol::Imap | MailProtocol::Jmap | MailProtocol::Exchange
    )
}

fn not_imap_folder_roles(config: &AccountConfig) -> CoreError {
    CoreError::Other(format!(
        "{} keeps the folders its provider gives each role",
        config.email
    ))
}

/// Why account `config` doesn't send mail (#252).
pub(crate) fn receive_only_error(config: &AccountConfig) -> CoreError {
    CoreError::Other(format!(
        "{} only receives mail. Add an SMTP server to its settings to send from it.",
        config.email
    ))
}

/// The account `args` describe, a new one or account `id` being edited,
/// whose connections go through its own proxy.
fn password_account_config(args: &AddPasswordAccountArgs, id: i64) -> AccountConfig {
    AccountConfig {
        id,
        email: args.email.clone(),
        display_name: None,
        name: None,
        avatar_url: None,
        provider: Provider::Generic,
        auth_kind: AuthKind::Password,
        mail_protocol: args.mail_protocol,
        username: args.username.clone(),
        jmap_url: String::new(),
        jmap_account_id: None,
        ews_url: args.ews_url.clone(),
        incoming_host: args.incoming_host.clone(),
        incoming_port: args.incoming_port,
        smtp_host: args.smtp_host.clone(),
        smtp_port: args.smtp_port,
        settings: AccountSettings::new(args.connection.clone()),
    }
}

async fn check_smtp(args: &AddPasswordAccountArgs, id: i64) -> Result<()> {
    // An account that only receives mail has no SMTP server to try.
    if args.smtp_host.is_empty() {
        return Ok(());
    }
    let auth = if args.connection.smtp_login == LoginMethod::None {
        smtp::SmtpAuth::None
    } else {
        smtp::SmtpAuth::Password(
            args.smtp_password
                .clone()
                .unwrap_or_else(|| args.password.clone()),
        )
    };
    smtp::test_connection(&password_account_config(args, id), &auth).await
}

/// Signs in to the web services of the Exchange account `args` describe, a
/// new one or account `id` being edited.
async fn check_exchange(args: &AddPasswordAccountArgs, id: i64) -> Result<()> {
    let endpoint = exchange::Endpoint {
        url: args.ews_url.clone(),
        trusted_certificate_pem: args.connection.trusted_certificate_pem.clone(),
        owner: password_account_config(args, id).proxy_owner(),
    };
    let user = match args.username.trim() {
        "" => args.email.trim(),
        username => username,
    };
    let credentials = exchange::Credentials {
        user: user.to_owned(),
        password: args.password.clone(),
    };
    exchange::Client::new(&endpoint, credentials)?
        .check_sign_in()
        .await
}

/// The setup check signed in, so the first sync respects the server's
/// minimum time between sign-ins.
fn record_pop3_probe(
    conn: &rusqlite::Connection,
    account_id: i64,
    probe: sync::pop3::Probe,
) -> Result<()> {
    repo::pop3::record_sign_in(
        conn,
        account_id,
        probe.signed_in_at,
        probe.login_delay,
        probe.expire,
    )
}

fn folder_exists() -> CoreError {
    CoreError::Other("a folder with this name already exists".into())
}

/// Files a new folder of mail kept only on this device, local mail's or a
/// POP3 account's, in `parent` (its id and path) or at the top. Returns its
/// id.
fn insert_device_folder(
    tx: &rusqlite::Transaction<'_>,
    account_id: i64,
    parent: Option<(i64, &str)>,
    name: &str,
) -> Result<i64> {
    let delimiter = repo::folders::DEVICE_DELIMITER;
    if name.contains(delimiter) {
        return Err(CoreError::Other(format!(
            "folder names cannot contain the hierarchy separator {delimiter:?}"
        )));
    }
    let path = match parent {
        Some((_, parent)) => format!("{parent}{delimiter}{name}"),
        None => name.to_owned(),
    };
    if repo::folders::path_exists(tx, account_id, &path)? {
        return Err(folder_exists());
    }
    let folder_id = repo::folders::upsert(tx, account_id, &path, Some(delimiter), None)?;
    repo::folders::set_parent(tx, folder_id, parent.map(|(id, _)| id))?;
    Ok(folder_id)
}

/// Gmail mail is only reachable through Google sign-in.
fn gmail_needs_google_sign_in() -> CoreError {
    CoreError::Auth("Gmail accounts sign in with Google, not with a password".into())
}

fn local_mail_has_no_server() -> CoreError {
    CoreError::Auth("mail kept on this device has no server to sign in to".into())
}

/// Apple answers a wrong password, a regular Apple Account password, or an
/// alias username with a bare AUTHENTICATIONFAILED, which reads as a broken
/// app. Lead with the app-specific password and full-address username iCloud
/// needs, keeping the server's response for reference.
fn explain_imap_sign_in(args: &AddPasswordAccountArgs, error: CoreError) -> CoreError {
    match error {
        CoreError::Auth(detail) if is_apple_mailbox(&args.email, &args.incoming_host) => {
            CoreError::Auth(format!(
                "iCloud needs an app-specific password from your Apple Account settings, not your Apple Account password, and your full iCloud email address as the username ({detail})"
            ))
        }
        error => error,
    }
}

/// The other common form of a mail username: the full address when the
/// username is something else, or the part before the @ when it is the
/// address. Thunderbird's account setup tries both before giving up
/// (ConfigVerifier.tryNextLogon, AccountConfig.guessConfigFromEmail).
fn alternative_username(email: &str, username: &str) -> Option<String> {
    if !username.eq_ignore_ascii_case(email) {
        return Some(email.to_owned());
    }
    let (local, _) = email.rsplit_once('@')?;
    (!local.is_empty()).then(|| local.to_owned())
}

/// Sign in with the username as given and, when the server rejects it, once
/// more with its other common form. `args` keeps the username that worked.
/// `sign_in` gets what else it needs as `context` and captures nothing, as
/// a borrow captured by an async closure keeps the account setup future from
/// being Send.
async fn with_username_fallback<C: Copy, T>(
    args: &mut AddPasswordAccountArgs,
    context: C,
    sign_in: impl AsyncFn(&AddPasswordAccountArgs, C) -> Result<T>,
) -> Result<T> {
    let rejected = match sign_in(args, context).await {
        Err(CoreError::Auth(rejected)) => rejected,
        result => return result,
    };
    let Some(alternative) = alternative_username(&args.email, &args.username) else {
        return Err(CoreError::Auth(rejected));
    };
    let given = std::mem::replace(&mut args.username, alternative);
    match sign_in(args, context).await {
        Ok(value) => Ok(value),
        Err(error) => {
            let alternative = std::mem::replace(&mut args.username, given);
            Err(CoreError::Auth(match error {
                CoreError::Auth(_) => {
                    format!("{rejected}. The username {alternative} didn't work either")
                }
                // The first answer is the one about the credentials.
                _ => rejected,
            }))
        }
    }
}

/// An iCloud address (@icloud.com, @me.com, @mac.com) or Apple's mail
/// server, which also hosts custom-domain iCloud addresses.
fn is_apple_mailbox(email: &str, host: &str) -> bool {
    let domain = email.rsplit_once('@').map_or("", |(_, domain)| domain);
    if ["icloud.com", "me.com", "mac.com"]
        .iter()
        .any(|apple| domain.eq_ignore_ascii_case(apple))
    {
        return true;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "mail.me.com" || host.ends_with(".mail.me.com")
}

/// Whether an account stored as `stored` takes the address `signed_in` that
/// its provider reported for a sign-in. Google ignores dots in Gmail
/// addresses and treats googlemail.com as gmail.com, so an imported login can
/// be another spelling of the address Google reports. Addresses that differ
/// only in case keep the stored spelling.
fn sign_in_respells(provider: Provider, stored: &str, signed_in: &str) -> Result<bool> {
    if signed_in.eq_ignore_ascii_case(stored) {
        Ok(false)
    } else if provider == Provider::Gmail && accounts::same_mailbox(signed_in, stored) {
        Ok(true)
    } else {
        // Refuse to graft another mailbox's tokens onto this account. Signing
        // in as a different address is "add account", not "reauth".
        Err(CoreError::Auth(format!(
            "signed in as {signed_in} but this account is {stored}"
        )))
    }
}

fn normalize_account_password(value: String) -> String {
    // Password controls are one-line inputs. Apply that invariant at the core
    // boundary too so clipboard line endings cannot reach protocol encoders.
    // Preserve spaces and every other character because they may be valid.
    value
        .chars()
        .filter(|character| !matches!(character, '\r' | '\n'))
        .collect()
}

#[cfg(test)]
mod username_fallback_tests {
    use super::*;
    use std::sync::Mutex;

    fn args(username: &str) -> AddPasswordAccountArgs {
        AddPasswordAccountArgs {
            email: "jane@example.com".into(),
            display_name: None,
            username: username.into(),
            password: "secret".into(),
            mail_protocol: MailProtocol::Imap,
            jmap_url: String::new(),
            ews_url: String::new(),
            incoming_host: "mail.example.com".into(),
            incoming_port: 993,
            smtp_host: "mail.example.com".into(),
            smtp_port: 465,
            smtp_password: None,
            connection: MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            ),
        }
    }

    #[test]
    fn the_other_form_of_the_username() {
        let other = |username| alternative_username("jane@example.com", username);
        assert_eq!(other("jane@example.com").as_deref(), Some("jane"));
        assert_eq!(other("Jane@Example.com").as_deref(), Some("jane"));
        assert_eq!(other("jdoe").as_deref(), Some("jane@example.com"));
    }

    /// A stand-in server that accepts only `accepted` and lists every
    /// username it was asked to check.
    async fn sign_in_as(
        username: &str,
        accepted: Option<&str>,
    ) -> (Result<()>, String, Vec<String>) {
        let tried = Mutex::new(Vec::new());
        let mut args = args(username);
        let result =
            with_username_fallback(&mut args, (), async |args: &AddPasswordAccountArgs, ()| {
                tried.lock().unwrap().push(args.username.clone());
                if Some(args.username.as_str()) == accepted {
                    Ok(())
                } else {
                    Err(CoreError::Auth(format!("rejected {}", args.username)))
                }
            })
            .await;
        (result, args.username, tried.into_inner().unwrap())
    }

    #[tokio::test]
    async fn the_other_username_is_kept_when_it_works() {
        let (result, kept, tried) = sign_in_as("jane@example.com", Some("jane")).await;
        result.unwrap();
        assert_eq!(kept, "jane");
        assert_eq!(tried, ["jane@example.com", "jane"]);

        let (result, kept, tried) = sign_in_as("jdoe", Some("jane@example.com")).await;
        result.unwrap();
        assert_eq!(kept, "jane@example.com");
        assert_eq!(tried, ["jdoe", "jane@example.com"]);
    }

    #[tokio::test]
    async fn both_rejections_are_reported_and_the_username_is_restored() {
        let (result, kept, tried) = sign_in_as("jane@example.com", None).await;
        let error = result.unwrap_err();
        assert!(matches!(error, CoreError::Auth(_)));
        assert_eq!(
            error.to_string(),
            "auth failed: rejected jane@example.com. The username jane didn't work either"
        );
        assert_eq!(kept, "jane@example.com");
        assert_eq!(tried, ["jane@example.com", "jane"]);
    }

    #[tokio::test]
    async fn only_a_rejection_tries_the_other_username() {
        let tried = Mutex::new(0);
        let mut args = args("jane@example.com");
        let error =
            with_username_fallback(&mut args, (), async |_: &AddPasswordAccountArgs, ()| {
                *tried.lock().unwrap() += 1;
                Err::<(), _>(CoreError::Imap("connection refused".into()))
            })
            .await
            .unwrap_err();
        assert!(matches!(error, CoreError::Imap(_)));
        assert_eq!(*tried.lock().unwrap(), 1);
    }
}

#[cfg(test)]
mod sign_in_address_tests {
    use super::*;

    #[test]
    fn gmail_sign_ins_take_googles_spelling_of_the_same_mailbox() {
        use Provider::{Gmail, Microsoft};
        for (provider, stored, signed_in, respells) in [
            (Gmail, "JohnDoe@gmail.com", "johndoe@gmail.com", Some(false)),
            (Gmail, "johndoe@gmail.com", "john.doe@gmail.com", Some(true)),
            (Gmail, "J.Doe@googlemail.com", "jdoe@gmail.com", Some(true)),
            (Gmail, "johndoe@gmail.com", "jane@gmail.com", None),
            // Workspace addresses and Microsoft sign-ins keep their dots.
            (Gmail, "jane.doe@example.com", "janedoe@example.com", None),
            (Microsoft, "johndoe@gmail.com", "john.doe@gmail.com", None),
            (Microsoft, "Jo@Contoso.test", "jo@contoso.test", Some(false)),
        ] {
            assert_eq!(
                sign_in_respells(provider, stored, signed_in).ok(),
                respells,
                "{stored} signed in as {signed_in}"
            );
        }
        assert_eq!(
            sign_in_respells(Gmail, "johndoe@gmail.com", "jane@gmail.com")
                .unwrap_err()
                .to_string(),
            "auth failed: signed in as jane@gmail.com but this account is johndoe@gmail.com"
        );
    }
}

#[cfg(test)]
mod account_input_tests {
    use super::{normalize_account_email, normalize_account_password};

    #[test]
    fn account_email_preserves_local_part_and_normalizes_domain() {
        assert_eq!(
            normalize_account_email(" User.Name@EXAMPLE.TEST ").as_deref(),
            Some("User.Name@example.test")
        );
        assert!(normalize_account_email("missing-domain@").is_none());
        assert!(normalize_account_email("two@@example.test").is_none());
        assert!(normalize_account_email("space @example.test").is_none());
    }

    #[test]
    fn pasted_password_line_breaks_are_removed_without_trimming_spaces() {
        assert_eq!(
            normalize_account_password("\r\n secret\nvalue \r\n".into()),
            " secretvalue "
        );
    }
}

#[cfg(test)]
mod apple_sign_in_guidance_tests {
    use super::{explain_imap_sign_in, is_apple_mailbox};
    use crate::error::CoreError;
    use crate::models::{
        AddPasswordAccountArgs, ConnectionSecurity, MailConnectionSettings, MailProtocol,
    };

    fn args(email: &str, host: &str) -> AddPasswordAccountArgs {
        AddPasswordAccountArgs {
            email: email.into(),
            display_name: None,
            username: email.into(),
            password: "secret".into(),
            mail_protocol: MailProtocol::Imap,
            jmap_url: String::new(),
            ews_url: String::new(),
            incoming_host: host.into(),
            incoming_port: 993,
            smtp_host: "smtp.mail.me.com".into(),
            smtp_port: 587,
            smtp_password: None,
            connection: MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Starttls,
            ),
        }
    }

    #[test]
    fn apple_mailboxes_are_recognized_by_address_or_host() {
        assert!(is_apple_mailbox("user@icloud.com", "imap.mail.me.com"));
        assert!(is_apple_mailbox("user@me.com", "imap.example.com"));
        assert!(is_apple_mailbox("user@mac.com", "imap.example.com"));
        assert!(is_apple_mailbox("User@ICLOUD.COM", "imap.mail.me.com"));
        assert!(is_apple_mailbox("user@example.com", "imap.mail.me.com"));
        assert!(is_apple_mailbox(
            "user@example.com",
            "P03-IMAP.MAIL.ME.COM."
        ));
        assert!(!is_apple_mailbox("user@example.com", "imap.example.com"));
        assert!(!is_apple_mailbox("user@noticloud.com", "imap.example.com"));
        assert!(!is_apple_mailbox(
            "user@icloud.com.example",
            "imap.example.com"
        ));
        assert!(!is_apple_mailbox(
            "user@example.com",
            "imap.pineapple.example"
        ));
        assert!(!is_apple_mailbox("user@example.com", "gmail.me.com"));
    }

    #[test]
    fn apple_auth_rejection_names_the_app_specific_password() {
        let message = explain_imap_sign_in(
            &args("user@mac.com", "imap.mail.me.com"),
            CoreError::Auth("imap login: no response".into()),
        )
        .to_string();
        assert_eq!(
            message,
            "auth failed: iCloud needs an app-specific password from your Apple Account settings, not your Apple Account password, and your full iCloud email address as the username (imap login: no response)"
        );
    }

    #[test]
    fn other_sign_in_failures_pass_through_untouched() {
        let network = CoreError::Imap("connect fail".into());
        assert_eq!(
            explain_imap_sign_in(&args("user@mac.com", "imap.mail.me.com"), network).to_string(),
            "imap error: connect fail"
        );
        let other = CoreError::Auth("imap login: no response".into());
        assert_eq!(
            explain_imap_sign_in(&args("user@example.com", "imap.example.com"), other).to_string(),
            "auth failed: imap login: no response"
        );
    }
}

/// An AI feature, each routed to a configurable model tier.
#[derive(Clone, Copy)]
enum Scenario {
    /// Ask-your-inbox agentic Q&A.
    Ask,
    /// Drafting / rewriting replies.
    Draft,
    /// Thread summaries.
    Summarize,
    /// Learning the user's writing voice.
    Voice,
    /// Palette natural-language commands (tiny prompt, latency-sensitive).
    Command,
    /// One-tap quick-reply chips (tiny output, latency-sensitive).
    QuickReply,
    /// Sorting incoming mail into categories at sync (short prompt, per-email).
    Categorize,
}

impl Scenario {
    fn as_str(self) -> &'static str {
        match self {
            Scenario::Ask => "ask",
            Scenario::Draft => "draft",
            Scenario::Summarize => "summarize",
            Scenario::Voice => "voice",
            Scenario::Command => "command",
            Scenario::QuickReply => "quick_reply",
            Scenario::Categorize => "automation",
        }
    }
}

/// How much of a thread a model gets, in characters. A server on this
/// device runs small models with short contexts: Ollama's default is 4,096
/// tokens, about 12,000 characters with the answer, and it cuts what
/// doesn't fit without telling. Hosted models take far more.
fn ai_budget(settings: &Settings) -> usize {
    let local = url::Url::parse(settings.ai.url.trim())
        .ok()
        .and_then(|url| {
            url.host().map(|host| match host {
                url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
                url::Host::Ipv4(address) => address.is_loopback() || address.is_private(),
                url::Host::Ipv6(address) => address.is_loopback(),
            })
        })
        .unwrap_or(false);
    if local { 9_000 } else { 40_000 }
}

/// Everything a summary says, to check against the messages.
fn summary_text(summary: &crate::models::AiThreadSummary) -> String {
    let mut said: Vec<&str> = Vec::new();
    said.extend(
        summary
            .timeline
            .iter()
            .flat_map(|entry| [entry.actor.as_str(), entry.event.as_str()]),
    );
    said.extend(summary.key_points.iter().map(String::as_str));
    said.extend(summary.next_action.as_deref());
    said.extend(summary.proposed_reply.as_deref());
    said.extend(summary.warning.as_deref());
    if let Some(event) = &summary.calendar_suggestion {
        said.push(&event.title);
        said.extend(event.location.as_deref());
        said.extend(event.description.as_deref());
    }
    said.join("\n")
}

fn oauth_calendar_scopes(provider: Provider, enabled: bool) -> &'static [&'static str] {
    if !enabled {
        return &[];
    }
    match provider {
        Provider::Gmail => &[oauth::providers::GOOGLE_CALENDAR_SCOPE],
        Provider::Microsoft => &[
            oauth::providers::MS_ONLINE_MEETINGS_SCOPE,
            oauth::providers::MS_CALENDARS_SCOPE,
        ],
        Provider::Generic => &[],
    }
}

#[cfg(test)]
mod calendar_oauth_scope_tests {
    use super::*;

    #[test]
    fn mail_only_sign_in_never_requests_calendar_permissions() {
        assert!(oauth_calendar_scopes(Provider::Gmail, false).is_empty());
        assert!(oauth_calendar_scopes(Provider::Microsoft, false).is_empty());
    }

    #[test]
    fn opt_in_requests_the_provider_specific_calendar_permissions() {
        assert_eq!(
            oauth_calendar_scopes(Provider::Gmail, true),
            &[oauth::providers::GOOGLE_CALENDAR_SCOPE]
        );
        let microsoft = oauth_calendar_scopes(Provider::Microsoft, true);
        assert!(microsoft.contains(&oauth::providers::MS_CALENDARS_SCOPE));
        assert!(microsoft.contains(&oauth::providers::MS_ONLINE_MEETINGS_SCOPE));
    }
}

#[derive(Clone)]
pub struct ThreadPageRequest {
    pub cursor: Option<ThreadCursor>,
    pub limit: i64,
    /// Which end of the timeline comes first. A cursor continues in the order
    /// of the page that gave it.
    pub order: ListOrder,
}

/// A page newest first.
impl From<(Option<ThreadCursor>, i64)> for ThreadPageRequest {
    fn from((cursor, limit): (Option<ThreadCursor>, i64)) -> Self {
        Self {
            cursor,
            limit,
            order: ListOrder::NewestFirst,
        }
    }
}

#[derive(Clone)]
pub struct MessagePageRequest {
    pub cursor: Option<MessageCursor>,
    pub limit: i64,
    /// Which end of the timeline comes first, as for threads.
    pub order: ListOrder,
}

#[derive(Clone)]
pub struct Core {
    /// Mail, contacts, folders, and mail-side durable actions.
    pub db: Db,
    /// Events and provider calendar sync state. Kept physically separate from
    /// the mail store so mailbox backfills cannot block the calendar UI.
    pub calendar_db: Db,
    /// Remote files, sync cursors and durable transfer operations.
    pub files_db: Db,
    pub(crate) file_work_lock: Arc<tokio::sync::Mutex<()>>,
    pub bus: EventBus,
    paths: Arc<Paths>,
    tokens: TokenProvider,
    credentials: CredentialStoreHandle,
    oauth_redirects: OAuthRedirectBrokerHandle,
    handles: Arc<RwLock<HashMap<i64, AccountHandle>>>,
    /// What each account's server asked of sync, kept while the app runs
    /// and across restarts of an account's worker.
    pace: Arc<sync::pacing::Pace>,
    cal_tasks: caldav::task::CalTasks,
    card_handles: Arc<RwLock<HashMap<i64, carddav::task::CardDavTaskHandle>>>,
    /// Per-attachment single-flight locks. Concurrent preview/open/save calls
    /// share one remote fetch and cannot race the same `.download.part` file.
    attachment_locks:
        Arc<tokio::sync::Mutex<HashMap<i64, std::sync::Weak<tokio::sync::Mutex<()>>>>>,
    #[cfg(feature = "local-embeddings")]
    embed: Arc<embed::EmbedState>,
    /// Fired by `cancel_oauth` to abort a pending browser sign-in (the
    /// loopback wait otherwise blocks the UI until its 15-minute timeout).
    oauth_cancel: Arc<tokio::sync::Notify>,
    /// Fired by `notify_ui_ready` once the Slint UI has finished its startup
    /// show (the first-run intro). Account actors wait for this before
    /// touching OAuth tokens, so the OS keyring prompt never lands on top of
    /// the intro. A timeout fallback keeps tray-only/headless syncing alive.
    ui_ready: Arc<tokio::sync::Notify>,
    /// Serializes AI routing passes so the background router and an inline
    /// re-sort never classify the same 'pending' threads twice.
    ai_router_lock: Arc<tokio::sync::Mutex<()>>,
    /// Held while an account's mail worker is stopped or started, so its
    /// body claims are released only while no worker of it runs.
    worker_swap_lock: Arc<tokio::sync::Mutex<()>>,
    /// Wakes the loop that copies and moves mail to other accounts.
    transfers: Arc<tokio::sync::Notify>,
    /// Wakes the loop that downloads attachments ahead of time (#253).
    prefetch: Arc<tokio::sync::Notify>,
    /// Whether downloading ahead of time waits on a metered connection
    /// (#253).
    metered: Arc<net::metered::Metered>,
    /// Flectar Mail Sync: this device's setup kept the same on the user's other
    /// devices.
    device_sync: Arc<device_sync::Service>,
    /// Set once the startup has started the account workers.
    accounts_started: Arc<tokio::sync::watch::Sender<bool>>,
    /// When each account's last complete sync before this start began: mail
    /// that came in after it was caught up on silently, so a check in the
    /// background tells of it instead (see [`Core::announce_missed`]).
    /// `None` once the user has seen the Inbox.
    missed_since: Arc<std::sync::Mutex<Option<std::collections::BTreeMap<i64, i64>>>>,
    /// What searches of the servers found, so that the same search here shows
    /// it with its own matches. Only the last few searches are kept, and none
    /// past a restart.
    server_found: Arc<std::sync::Mutex<ServerFound>>,
}

/// Searches of the servers and the messages each found, newest search first.
type ServerFound = std::collections::VecDeque<(String, Vec<i64>)>;

/// How many searches' server results [`Core`] keeps.
const SERVER_FOUND_SEARCHES: usize = 8;

/// Rebuild the mail store's file for a launch its damage stopped
/// ([`db::repair`]), before a core has it open. It blocks until the rebuild
/// ends, and `progress` says how far it has got meanwhile. When the text of
/// attachment files was lost, the core that starts next takes it again with
/// [`Core::take_attachment_text_again`].
pub fn repair_mail_store(
    paths: &Paths,
    progress: &db::repair::Progress,
) -> Result<db::repair::Rebuild> {
    db::repair::rebuild(&paths.db_file(), db::StoreKind::Mail, progress)
}

/// A launch goes on without a calendar or a files database that SQLite calls
/// damaged: mail needs neither, the store is told of like any other damaged
/// one, and what the step would have finished waits for a launch that can
/// read the database again (#948). Damage in the mail database stops the
/// launch, as every other failure does.
fn without_a_damaged_side_store(step: Result<()>) -> Result<()> {
    match step {
        Err(error)
            if matches!(
                error.damaged_store(),
                Some(db::StoreKind::Calendar | db::StoreKind::Files)
            ) =>
        {
            tracing::warn!(%error, "core startup: going on without a damaged database");
            Ok(())
        }
        step => step,
    }
}

impl Core {
    #[cfg(any(desktop, test))]
    pub async fn start(paths: Paths) -> Result<Core> {
        #[cfg(desktop)]
        let credentials = Arc::new(credentials::SystemCredentialStore::for_profile(&paths));
        #[cfg(not(desktop))]
        let credentials: CredentialStoreHandle = Arc::new(
            credentials::DevelopmentFileCredentialStore::for_profile(&paths),
        );
        Self::start_with_platform(
            paths,
            credentials,
            Arc::new(LoopbackRedirectBroker::default()),
            true,
        )
        .await
    }

    /// Start the core for a mail-only native shell. Mail synchronization,
    /// folder discovery, and keyword search stay fully enabled, while the
    /// optional local embedding model is left unloaded until a host that
    /// exposes semantic search asks for it.
    #[cfg(any(desktop, test))]
    pub async fn start_mail_ui(paths: Paths) -> Result<Core> {
        #[cfg(desktop)]
        let credentials = Arc::new(credentials::SystemCredentialStore::for_profile(&paths));
        #[cfg(not(desktop))]
        let credentials: CredentialStoreHandle = Arc::new(
            credentials::DevelopmentFileCredentialStore::for_profile(&paths),
        );
        Self::start_mail_ui_with_credentials(paths, credentials).await
    }

    /// Start a mail-only core with a host-provided credential backend. Mobile
    /// hosts use this entry point so no unsupported keyring fallback can run.
    pub async fn start_mail_ui_with_credentials(
        paths: Paths,
        credentials: CredentialStoreHandle,
    ) -> Result<Core> {
        Self::start_mail_ui_with_platform(
            paths,
            credentials,
            Arc::new(LoopbackRedirectBroker::default()),
        )
        .await
    }

    pub async fn start_mail_ui_with_platform(
        paths: Paths,
        credentials: CredentialStoreHandle,
        oauth_redirects: OAuthRedirectBrokerHandle,
    ) -> Result<Core> {
        Self::start_with_platform(paths, credentials, oauth_redirects, false).await
    }

    async fn start_with_platform(
        paths: Paths,
        credentials: CredentialStoreHandle,
        oauth_redirects: OAuthRedirectBrokerHandle,
        enable_embeddings: bool,
    ) -> Result<Core> {
        tracing::info!(
            data_dir = %paths.data_dir.display(),
            cache_dir = %paths.cache_dir.display(),
            "core startup: resolved application storage"
        );
        paths.ensure().map_err(|error| {
            CoreError::Other(format!(
                "creating application directories {} and {}: {error}",
                paths.data_dir.display(),
                paths.cache_dir.display()
            ))
        })?;
        let mail_db_path = paths.db_file();
        tracing::info!(database = %mail_db_path.display(), "core startup: opening mail database");
        let db = Db::open(&mail_db_path).map_err(|error| match error {
            // The window says which store it is.
            damaged @ CoreError::StoreDamaged { .. } => damaged,
            error => CoreError::Other(format!(
                "opening mail database {}: {error}",
                mail_db_path.display()
            )),
        })?;
        // Product databases are opened by their first operation, not by Core construction.
        let calendar_db = Db::deferred_calendar(paths.calendar_db_file());
        let files_db = Db::deferred_files(paths.files_db_file());
        let bus = EventBus::new();
        // A store whose file SQLite calls damaged is told of, whichever
        // statement ran into the damage (#869).
        for (store, kind) in [
            (&db, db::StoreKind::Mail),
            (&calendar_db, db::StoreKind::Calendar),
            (&files_db, db::StoreKind::Files),
        ] {
            let bus = bus.clone();
            store.on_damage(move || bus.emit(CoreEvent::StoreDamaged { store: kind }));
        }
        // Read before any account worker starts, as each records how far it
        // caught up.
        let missed_since = db.read(|conn| repo::accounts::caught_up(conn)).await?;
        let tokens = TokenProvider::new(credentials.clone(), oauth_redirects.clone());
        let cal_tasks = caldav::task::CalTasks::new(
            calendar_db.clone(),
            db.clone(),
            bus.clone(),
            tokens.clone(),
            credentials.clone(),
        );
        let core = Core {
            db,
            calendar_db,
            files_db,
            file_work_lock: Arc::new(tokio::sync::Mutex::new(())),
            bus,
            paths: Arc::new(paths),
            tokens,
            credentials,
            oauth_redirects,
            handles: Arc::new(RwLock::new(HashMap::new())),
            pace: Arc::default(),
            cal_tasks,
            card_handles: Arc::new(RwLock::new(HashMap::new())),
            attachment_locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            #[cfg(feature = "local-embeddings")]
            embed: Arc::new(embed::EmbedState::new()),
            oauth_cancel: Arc::new(tokio::sync::Notify::new()),
            ui_ready: Arc::new(tokio::sync::Notify::new()),
            ai_router_lock: Arc::new(tokio::sync::Mutex::new(())),
            worker_swap_lock: Arc::new(tokio::sync::Mutex::new(())),
            transfers: Arc::new(tokio::sync::Notify::new()),
            prefetch: Arc::new(tokio::sync::Notify::new()),
            metered: Arc::default(),
            device_sync: Arc::new(device_sync::Service::new()),
            accounts_started: Arc::new(tokio::sync::watch::Sender::new(false)),
            missed_since: Arc::new(std::sync::Mutex::new(Some(missed_since))),
            server_found: Arc::default(),
        };

        // Finish any destructive operation interrupted between the mail and
        // calendar stores, then remove calendar rows that predate the durable
        // operation journal and no longer have a mail account owner.
        without_a_damaged_side_store(core.recover_cross_store_state().await)?;
        if core.paths.files_db_file().exists()
            || core
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM app_settings WHERE key LIKE 'files:%')",
                        [],
                        |r| r.get::<_, bool>(0),
                    )?)
                })
                .await?
        {
            without_a_damaged_side_store(core.recover_files().await)?;
            core.files_db.release_idle_connections().await?;
        }
        let removed_staged_files = core.cleanup_orphaned_draft_files().await?;
        if removed_staged_files > 0 {
            tracing::info!(removed_staged_files, "removed orphaned draft staging files");
        }
        let removed_mail_files = core.remove_interrupted_mail_files().await?;
        if removed_mail_files > 0 {
            tracing::info!(
                removed_mail_files,
                "removed files of interrupted mail writes"
            );
        }

        // Make saved OAuth app registrations available before any actor
        // needs a token refresh.
        let settings = core.db.read(|conn| repo::settings::get(conn)).await?;
        apply_oauth_settings(&settings);
        core.metered
            .set_pause(settings.pause_downloads_when_metered);
        // And the proxy settings before any connection opens.
        core.load_proxy_settings().await?;

        // Recover any actions orphaned mid-flight by a previous crash/kill, so a
        // send that was executing when the app died retries instead of sticking
        // on "Sending…" forever.
        match core
            .db
            .write(|conn| repo::actions::recover_inflight(conn))
            .await
        {
            Ok(n) if n > 0 => tracing::info!("recovered {n} orphaned in-flight action(s)"),
            _ => {}
        }
        if core.calendar_db.is_open() {
            match core
                .calendar_db
                .write(|conn| repo::actions::recover_inflight(conn))
                .await
            {
                Ok(n) if n > 0 => tracing::info!("recovered {n} calendar action(s)"),
                _ => {}
            }
            core.calendar_db.release_idle_connections().await?;
        }
        match core
            .db
            .write(|conn| {
                Ok(conn.execute(
                    "UPDATE messages SET body_state = 'none' WHERE body_state = 'fetching'",
                    [],
                )?)
            })
            .await
        {
            Ok(n) if n > 0 => tracing::info!("recovered {n} orphaned content fetch(es)"),
            _ => {}
        }
        // A fresh profile has no snoozes, queued actions, mail actors or
        // calendar store to poll. Preserve startup work for existing profiles,
        // and let the scheduler activate after account setup or the first
        // calendar operation on a new profile.
        let scheduler_has_existing_work = core.paths.calendar_db_file().exists()
            || core
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM accounts)
                             OR EXISTS(SELECT 1 FROM snoozes)
                             OR EXISTS(SELECT 1 FROM pending_actions)",
                        [],
                        |row| row.get::<_, bool>(0),
                    )?)
                })
                .await?;

        // Recovery and migration can leave both SQLite page caches warm after
        // scanning a large mailbox. Foreground startup needs only a small page
        // and badges; close these idle connections before spawning workers so
        // their recovery working set is not retained throughout the session.
        // The next read/write reopens its connection with the normal profile.
        core.db.release_idle_connections().await?;
        // Spawn actors for existing accounts - but only after the Slint UI
        // reports ready (notify_ui_ready). Actors immediately load OAuth
        // tokens from the OS keyring, and on a launch that plays the intro
        // that prompt must land after the show, not on top of it. The timeout
        // fallback keeps sync alive if no window ever reports in (tray-only
        // or a stalled startup).
        {
            let core = core.clone();
            tokio::spawn(async move {
                events::sync_diagnostic("startup_wait", None, "waiting_for_ui");
                tokio::select! {
                    _ = core.ui_ready.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                }
                events::sync_diagnostic("startup_accounts", None, "loading");
                let configs = match core
                    .db
                    .read(|conn| repo::accounts::list_configs(conn))
                    .await
                {
                    Ok(c) => c,
                    Err(e) => {
                        events::sync_diagnostic("startup_accounts", None, e.code());
                        tracing::error!("listing accounts for startup sync: {e}");
                        core.accounts_started.send_replace(true);
                        return;
                    }
                };
                for cfg in configs {
                    core.spawn_actor(cfg).await;
                }
                match core.db.read(|conn| repo::local::id(conn)).await {
                    Ok(Some(account_id)) => core.spawn_local_actor(account_id).await,
                    Ok(None) => {}
                    Err(error) => tracing::error!("finding local mail for startup: {error}"),
                }
                events::sync_diagnostic("startup_workers", None, "ready");
                // Calendar sync tasks for accounts with a syncing calendar
                // connection, once older CalDAV passwords have moved to theirs.
                if core.paths.calendar_db_file().exists() {
                    core.move_calendar_secrets().await;
                    if let Ok(cal_accounts) = core
                        .calendar_db
                        .read(|conn| repo::caldav::accounts_with_enabled_connections(conn))
                        .await
                    {
                        for account_id in cal_accounts {
                            core.spawn_cal_task(account_id).await;
                        }
                    }
                }
                // Only now: a check in the background syncs the calendars too.
                core.accounts_started.send_replace(true);
                if let Ok(card_accounts) = core
                    .db
                    .read(|conn| repo::carddav::enabled_configs(conn))
                    .await
                {
                    for cfg in card_accounts {
                        core.spawn_card_task(cfg.account_id).await;
                    }
                    core.nudge_card(None).await;
                }
            });
        }

        scheduler::spawn(
            core.db.clone(),
            core.calendar_db.clone(),
            core.bus.clone(),
            core.handles.clone(),
            core.cal_tasks.clone(),
            scheduler_has_existing_work,
        );

        #[cfg(feature = "local-embeddings")]
        if enable_embeddings {
            // Make the bundled default model available for offline first run,
            // then start the background embedding worker. Hosts that only
            // expose mailbox sync should not pay the memory cost of a local
            // BERT model they cannot use.
            core.provision_bundled_model().await;
            embed::worker::spawn(core.db.clone(), core.embed.clone(), core.paths.clone());
        }
        #[cfg(not(feature = "local-embeddings"))]
        let _ = enable_embeddings;

        // One-shot routing backfill: on a fresh 007 install or an upgrade to the
        // 014 routing column, resolve every existing thread's tab once. Guarded
        // by a marker row so it never repeats (preserved across reroute_all).
        {
            let c = core.clone();
            tokio::spawn(async move {
                let (marker, has_threads, auto) =
                    c.db.read(|conn| {
                        let s = repo::settings::get(conn)?;
                        let marker: i64 = conn.query_row(
                            "SELECT COUNT(*) FROM route_cache
                             WHERE sender_domain = '__routing_backfill__'",
                            [],
                            |r| r.get(0),
                        )?;
                        let has_threads = if marker == 0 && s.auto_labels_enabled {
                            conn.query_row("SELECT EXISTS(SELECT 1 FROM threads)", [], |r| {
                                r.get::<_, bool>(0)
                            })?
                        } else {
                            false
                        };
                        Ok((marker, has_threads, s.auto_labels_enabled))
                    })
                    .await
                    .unwrap_or((1, false, false));
                if marker == 0 {
                    if auto && has_threads {
                        match c.reroute_all().await {
                            Ok(n) => tracing::info!("routing backfill resolved {n} threads"),
                            Err(e) => tracing::warn!("routing backfill failed: {e}"),
                        }
                    }
                    let _ =
                        c.db.write(|conn| {
                            conn.execute(
                                "INSERT OR REPLACE INTO route_cache (sender_domain, route_key)
                                 VALUES ('__routing_backfill__', '1')",
                                [],
                            )?;
                            Ok(())
                        })
                        .await;
                }
            });
        }

        // Background AI router: drains threads marked 'pending' into a category
        // whenever mail changes. Decoupled from sync so LLM latency never blocks
        // the sync loop.
        {
            let c = core.clone();
            tokio::spawn(async move { c.ai_router_loop().await });
        }

        // Verification codes past a message's preview reach the list without
        // the message being opened.
        {
            let c = core.clone();
            tokio::spawn(async move { c.code_body_loop().await });
        }

        // Copies and moves of mail to other accounts, including those a
        // restart interrupted.
        {
            let c = core.clone();
            tokio::spawn(async move { c.transfer_loop().await });
        }

        // Attachments of accounts set to download everything (#253).
        {
            let c = core.clone();
            tokio::spawn(async move { c.prefetch_loop().await });
        }

        // Flectar Mail Sync, when this device has it on.
        {
            let c = core.clone();
            tokio::spawn(async move { c.device_sync_loop().await });
        }

        // Trash and Junk emptied of what sat there too long, as the user set.
        {
            let c = core.clone();
            tokio::spawn(async move { c.cleanup_loop().await });
        }

        // Kept bodies of HTML mail read again after the upgrade to step 086.
        {
            let c = core.clone();
            tokio::spawn(async move { c.html_bodies_loop().await });
        }

        Ok(core)
    }

    /// Long-lived loop: on every mail change, drain the AI routing queue in
    /// bounded batches. Serial (one broadcast receiver), so batches never
    /// overlap; the self-emitted refresh settles after one empty pass.
    async fn ai_router_loop(&self) {
        use tokio::sync::broadcast::error::RecvError;
        let mut rx = self.bus.subscribe();
        loop {
            match rx.recv().await {
                Ok(CoreEvent::MailUpdated { .. }) => loop {
                    match self.classify_pending(50).await {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(e) => {
                            tracing::warn!("ai routing pass failed: {e}");
                            break;
                        }
                    }
                },
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    }

    /// Long-lived loop: on every mail change, reads the bodies of recent
    /// received messages that mention a code their subject and preview do
    /// not show. Gmail and JMAP read bodies only when a message is opened,
    /// and IMAP's background reading can be far behind, while a code is
    /// wanted now.
    async fn code_body_loop(&self) {
        use tokio::sync::broadcast::error::RecvError;
        // Older codes have expired.
        const RECENT_MS: i64 = 24 * 60 * 60 * 1000;
        // Bodies read for one change at most, newest first.
        const LIMIT: usize = 32;
        let mut rx = self.bus.subscribe();
        loop {
            match rx.recv().await {
                Ok(CoreEvent::MailUpdated { thread_ids }) => {
                    let since = now_ms() - RECENT_MS;
                    let pending = self
                        .db
                        .read(move |conn| {
                            repo::messages::pending_code_bodies(conn, &thread_ids, since)
                        })
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!("finding bodies for verification codes failed: {error}");
                            Vec::new()
                        });
                    for (message_id, account_id, _, _) in pending
                        .into_iter()
                        .filter(|(_, _, subject, snippet)| {
                            verification_code::mentioned(subject, snippet)
                        })
                        .take(LIMIT)
                    {
                        self.request_body(account_id, message_id).await;
                    }
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    }

    /// Copy the installer-bundled default model into the data dir if it isn't
    /// there yet, so semantic search works with no network on first launch.
    /// Best-effort: if the resource is missing (e.g. dev builds), the worker
    /// falls back to downloading on demand.
    #[cfg(feature = "local-embeddings")]
    async fn provision_bundled_model(&self) {
        let models_dir = self.paths.models_dir();
        let spec = embed::spec_or_default(embed::DEFAULT_MODEL);
        if embed::model_present(&models_dir, spec.key) {
            return;
        }
        if let Some(src) = bundled_model_dir(spec.key) {
            let dst = embed::model_dir(&models_dir, spec.key);
            if let Err(e) = copy_model_files(&src, &dst, spec).await {
                tracing::warn!("bundled model copy failed: {e}");
            }
        }
    }

    fn sync_ctx(&self) -> SyncCtx {
        SyncCtx {
            db: self.db.clone(),
            calendar_db: self.calendar_db.clone(),
            bus: self.bus.clone(),
            paths: self.paths.clone(),
            tokens: self.tokens.clone(),
            credentials: self.credentials.clone(),
            pace: self.pace.clone(),
            metered: self.metered.clone(),
            calendars: self.cal_tasks.clone(),
        }
    }

    /// Start the account's mail worker, in place of the one running, if any.
    async fn spawn_actor(&self, cfg: AccountConfig) {
        // One replacement at a time. Two at once could both find no worker
        // to stop, and the second would then put its worker over the first
        // after a body was claimed for it, a claim nothing would release.
        let _swap = self.worker_swap_lock.lock().await;
        let released = self.stop_actor_locked(cfg.id).await;
        events::sync_diagnostic("spawn_worker", Some(cfg.id), "starting");
        let handle = spawn_account(self.sync_ctx(), cfg);
        if let Some(previous) = self.handles.write().await.insert(handle.account_id, handle) {
            // Not reached while every start holds the lock.
            previous.abort();
        }
        self.announce_released(released);
    }

    /// Tell an open reader to ask the account's new worker for the bodies
    /// it waits for, released from the one stopped.
    fn announce_released(&self, thread_ids: Vec<i64>) {
        if !thread_ids.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
    }

    /// Stop the account's mail worker, if one runs, and release the bodies
    /// it was to fetch, which its requests, dropped with it, would never
    /// store. Returns the threads of the released messages.
    async fn stop_actor(&self, account_id: i64) -> Vec<i64> {
        let _swap = self.worker_swap_lock.lock().await;
        self.stop_actor_locked(account_id).await
    }

    /// `stop_actor` for a caller that holds `worker_swap_lock`. The release
    /// covers the whole account, so no worker of it may start meanwhile.
    async fn stop_actor_locked(&self, account_id: i64) -> Vec<i64> {
        let Some(handle) = self.handles.write().await.remove(&account_id) else {
            return Vec::new();
        };
        // Wait for the old worker to end before releasing: an aborted task
        // runs until its next await, and could still claim a body or store
        // one after the release. Only claims are released, so a body it
        // stored stays.
        handle.stop().await;
        match self
            .db
            .write(move |conn| repo::messages::release_account_body_fetches(conn, account_id))
            .await
        {
            Ok(thread_ids) => thread_ids,
            Err(error) => {
                tracing::warn!(account_id, %error, "could not release a stopped worker's body fetches");
                Vec::new()
            }
        }
    }

    /// Starts local mail's worker unless it runs already.
    async fn spawn_local_actor(&self, account_id: i64) {
        let _swap = self.worker_swap_lock.lock().await;
        let mut handles = self.handles.write().await;
        if let std::collections::hash_map::Entry::Vacant(entry) = handles.entry(account_id) {
            entry.insert(sync::engine::spawn_local(self.sync_ctx(), account_id));
        }
    }

    /// Replace the account's mail worker with one that uses its stored
    /// configuration, after a change the running worker would not see.
    async fn restart_actor(&self, account_id: i64) {
        match self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await
        {
            Ok(Some(cfg)) => self.spawn_actor(cfg).await,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(account_id, %error, "could not restart the mail worker");
            }
        }
    }

    async fn spawn_cal_task(&self, account_id: i64) {
        self.cal_tasks.start(account_id).await;
    }

    /// Keep the account's calendar task running exactly while one of its
    /// connections syncs.
    async fn refresh_cal_task(&self, account_id: i64) {
        self.cal_tasks.refresh(account_id).await;
    }

    /// Move CalDAV passwords saved before an account could sync several
    /// servers to their connections. A locked keyring leaves the rest for the
    /// connection's first sync.
    async fn move_calendar_secrets(&self) {
        let pending = match self
            .calendar_db
            .read(|conn| repo::caldav::pending_secret_moves(conn))
            .await
        {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!("listing calendar passwords to move: {error}");
                return;
            }
        };
        for (connection_id, account_id) in pending {
            if let Err(error) = caldav::task::move_secret(
                &self.calendar_db,
                self.credentials.clone(),
                connection_id,
                account_id,
            )
            .await
            {
                tracing::warn!(connection_id, "moving calendar password: {error}");
            }
        }
    }

    /// Delete a CalDAV connection's password, including one still waiting
    /// under its account from before connections had their own.
    async fn delete_connection_password(
        &self,
        connection: &repo::caldav::ConnectionConfig,
    ) -> Result<()> {
        if connection.kind != CalendarConnectionKind::Generic {
            return Ok(());
        }
        let connection_id = connection.id;
        let account_id = connection.account_id;
        credentials::delete_async(
            self.credentials.clone(),
            account_id,
            Slot::CaldavPassword(connection_id),
        )
        .await?;
        let pending = self
            .calendar_db
            .read(move |conn| repo::caldav::secret_move_pending(conn, connection_id))
            .await?;
        if pending {
            credentials::delete_async(
                self.credentials.clone(),
                account_id,
                Slot::AccountCaldavPassword,
            )
            .await?;
        }
        Ok(())
    }

    /// Delete the passwords of every CalDAV connection of an account. The
    /// keyring cannot list entries, so they are found through their
    /// connections, before those go.
    async fn delete_calendar_passwords(&self, account_id: i64) -> Result<()> {
        let connections = self
            .calendar_db
            .read(move |conn| repo::caldav::account_connections(conn, account_id))
            .await?;
        for connection in &connections {
            self.delete_connection_password(connection).await?;
        }
        Ok(())
    }

    async fn spawn_card_task(&self, account_id: i64) {
        let handle = carddav::task::spawn(
            self.db.clone(),
            self.bus.clone(),
            self.credentials.clone(),
            self.tokens.clone(),
            account_id,
        );
        if let Some(previous) = self.card_handles.write().await.insert(account_id, handle) {
            previous.abort();
        }
    }

    /// Starts a sync of the contacts of the account, or of every account,
    /// so that changes made on this device upload.
    async fn nudge_card(&self, account_id: Option<i64>) {
        let handles = self.card_handles.read().await;
        for handle in handles
            .values()
            .filter(|handle| account_id.is_none_or(|id| id == handle.account_id))
        {
            handle.nudge();
        }
        // JMAP accounts sync their contacts in their mail worker.
        for handle in self
            .handles
            .read()
            .await
            .values()
            .filter(|handle| account_id.is_none_or(|id| id == handle.account_id))
        {
            let _ = handle.sync_contacts();
        }
    }

    async fn nudge_cal(&self, account_id: Option<i64>) {
        self.cal_tasks.nudge(account_id).await;
    }

    async fn nudge(&self, account_id: Option<i64>, cmd_for: impl Fn() -> SyncCmd) {
        let handles = self.handles.read().await;
        match account_id {
            Some(id) => {
                if let Some(h) = handles.get(&id) {
                    h.send(cmd_for());
                }
            }
            None => {
                for h in handles.values() {
                    h.send(cmd_for());
                }
            }
        }
    }

    pub async fn list_accounts(&self) -> Result<Vec<Account>> {
        self.db.read(|conn| repo::accounts::list(conn)).await
    }

    /// The account of local mail, once an import or its first folder has
    /// created it. Cheaper than [`Self::local_mail`], which also measures it.
    pub async fn local_mail_account(&self) -> Result<Option<i64>> {
        self.db.read(|conn| repo::local::id(conn)).await
    }

    /// Mail kept on this device, once an import or its first folder has
    /// created it.
    pub async fn local_mail(&self) -> Result<Option<LocalMail>> {
        self.db
            .read(|conn| {
                let Some(account_id) = repo::local::id(conn)? else {
                    return Ok(None);
                };
                let contents = repo::local::contents(conn, account_id)?;
                Ok(Some(LocalMail {
                    account_id,
                    messages: contents.messages,
                    bytes: contents.bytes,
                }))
            })
            .await
    }

    /// Native settings surfaces need the editable server fields alongside the
    /// public account summary. Credentials remain in the OS keyring and are
    /// deliberately not included.
    pub async fn list_account_configs(&self) -> Result<Vec<AccountConfig>> {
        self.db
            .read(|conn| repo::accounts::list_configs(conn))
            .await
    }

    /// Import non-secret account metadata from a portable backup. Existing
    /// addresses are preserved, and imported accounts remain paused until the
    /// user authenticates on this device.
    pub async fn import_account_configs(
        &self,
        configs: Vec<PortableAccountConfig>,
    ) -> Result<usize> {
        for config in &configs {
            validate_portable_account(config)?;
        }
        let configs = configs
            .into_iter()
            .map(restored_account)
            .collect::<Vec<_>>();

        self.db
            .write(move |conn| {
                let transaction = conn.transaction()?;
                let mut imported = 0usize;
                for config in &configs {
                    if repo::accounts::find_by_mailbox(&transaction, config.email.trim())?.is_some()
                    {
                        continue;
                    }
                    let id = repo::accounts::insert_with_sync_state(
                        &transaction,
                        &repo::accounts::NewAccount {
                            email: config.email.trim(),
                            display_name: config.display_name.as_deref(),
                            avatar_url: None,
                            provider: config.provider,
                            auth_kind: config.auth_kind,
                            mail_protocol: config.mail_protocol,
                            username: config.username.trim(),
                            jmap_url: config.jmap_url.trim(),
                            jmap_account_id: None,
                            ews_url: config.ews_url.trim(),
                            incoming_host: config.incoming_host.trim(),
                            incoming_port: config.incoming_port,
                            smtp_host: config.smtp_host.trim(),
                            smtp_port: config.smtp_port,
                        },
                        &config.settings,
                        "needs_reauth",
                    )?;
                    let name = config.name.as_deref().and_then(clean_account_name);
                    repo::accounts::set_name(&transaction, id, name.as_deref())?;
                    imported += 1;
                }
                transaction.commit()?;
                Ok(imported)
            })
            .await
    }

    /// Give an account the name lists of accounts show instead of its
    /// address, such as "Work", or take it away with a blank name. People the
    /// account writes to never see it.
    pub async fn set_account_name(&self, account_id: i64, name: &str) -> Result<()> {
        let name = clean_account_name(name);
        self.db
            .write(move |conn| repo::accounts::set_name(conn, account_id, name.as_deref()))
            .await?;
        // Lists of accounts, such as the sidebar's, show the new name, and
        // the user's other devices get it.
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        self.device_sync_now();
        Ok(())
    }

    pub async fn reorder_account(&self, source_id: i64, target_id: i64, after: bool) -> Result<()> {
        self.db
            .write(move |conn| repo::accounts::reorder(conn, source_id, target_id, after))
            .await?;
        // Account order also determines the account/folder sidebar order.
        // An empty MailUpdated is the core's existing global-view invalidation
        // signal and lets every host refresh that structure immediately.
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(())
    }

    /// Change one account's background history download boundary. Provider
    /// checkpoints are reopened, but existing local messages are retained.
    pub async fn set_account_mail_history(
        &self,
        account_id: i64,
        mail_history: MailHistory,
    ) -> Result<()> {
        let updated = self
            .db
            .write(move |conn| {
                let transaction = conn.transaction()?;
                let mut config = repo::accounts::get_config(&transaction, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if config.settings.mail_history == mail_history {
                    transaction.commit()?;
                    return Ok(None);
                }

                config.settings.mail_history = mail_history;
                repo::accounts::set_settings(&transaction, account_id, &config.settings)?;
                // What is only on the server is counted again once the new
                // history is here.
                repo::folders::forget_server_only_unseen(&transaction, account_id)?;
                match config.mail_protocol {
                    MailProtocol::Gmail => repo::gmail::expire_history(&transaction, account_id)?,
                    MailProtocol::Jmap => {
                        transaction.execute(
                            "UPDATE jmap_sync_state SET email_state = NULL, count_state = NULL
                             WHERE account_id = ?1",
                            rusqlite::params![account_id],
                        )?;
                    }
                    MailProtocol::Imap => {
                        repo::folders::reopen_backfill_for_account(&transaction, account_id)?;
                    }
                    // The next sync weighs skipped server messages against
                    // the new boundary.
                    MailProtocol::Pop3 => {}
                    // Its next sync lists the folders again when the history
                    // reaches further back than their listings did.
                    MailProtocol::Exchange => {}
                    MailProtocol::Local => {
                        return Err(CoreError::Other(
                            "mail kept on this device has no server history".into(),
                        ));
                    }
                }
                transaction.commit()?;
                Ok(Some(config.settings))
            })
            .await?;

        if let Some(settings) = updated {
            if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
                handle.update_settings(settings);
            }
            self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        }
        Ok(())
    }

    /// Choose what an account downloads ahead of time within its mail history
    /// (#253). An IMAP or JMAP account's worker downloads messages unless only
    /// their headers are wanted, and attachments as well when everything is.
    /// Gmail and Exchange accounts download whole messages, attachments
    /// included, unless only their headers are wanted.
    pub async fn set_account_download(
        &self,
        account_id: i64,
        download: DownloadPolicy,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if !matches!(
                    config.mail_protocol,
                    MailProtocol::Imap
                        | MailProtocol::Jmap
                        | MailProtocol::Gmail
                        | MailProtocol::Exchange
                ) {
                    return Err(CoreError::Other(format!(
                        "{} downloads mail as its provider allows",
                        config.email
                    )));
                }
                config.settings.download = download;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        self.prefetch.notify_one();
        Ok(())
    }

    /// Override SMTP Sent filing for providers with configurable auto-save.
    pub async fn set_account_sent_copy_policy(
        &self,
        account_id: i64,
        policy: SentCopyPolicy,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                match config.mail_protocol {
                    MailProtocol::Gmail
                    | MailProtocol::Imap
                    | MailProtocol::Jmap
                    | MailProtocol::Exchange => {}
                    MailProtocol::Pop3 => {
                        return Err(CoreError::Other(
                            "POP3 accounts keep sent mail on this device".into(),
                        ));
                    }
                    MailProtocol::Local => {
                        return Err(CoreError::Other(
                            "mail kept on this device is never sent".into(),
                        ));
                    }
                }
                config.settings.sent_copy_policy = policy;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(())
    }

    /// Choose whether an IMAP account lists and syncs only the folders the
    /// user subscribed to. Its sync reads the folder list again at once.
    pub async fn set_account_subscribed_folders_only(
        &self,
        account_id: i64,
        enabled: bool,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                match config.mail_protocol {
                    MailProtocol::Imap => {}
                    MailProtocol::Gmail
                    | MailProtocol::Jmap
                    | MailProtocol::Pop3
                    | MailProtocol::Local
                    | MailProtocol::Exchange => {
                        return Err(CoreError::Other(
                            "only IMAP accounts have folder subscriptions".into(),
                        ));
                    }
                }
                config.settings.subscribed_folders_only = enabled;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        Ok(())
    }

    /// Choose how often an account checks for new mail (#251). The account
    /// checks once at once, then as chosen.
    pub async fn set_account_check_interval(
        &self,
        account_id: i64,
        interval: CheckInterval,
    ) -> Result<()> {
        if !interval.is_offered() {
            return Err(CoreError::Other(format!(
                "accounts check every {} minutes",
                CheckInterval::MINUTES
                    .map(|minutes| minutes.to_string())
                    .join(", ")
            )));
        }
        self.update_sync_settings(account_id, move |settings| {
            settings.check_interval = interval;
        })
        .await
    }

    /// Choose whether an IMAP, JMAP or Gmail account's server tells of new
    /// mail as it arrives (IMAP IDLE, JMAP's event source; #677 for Gmail),
    /// or the account checks at its interval instead (#251).
    pub async fn set_account_push(&self, account_id: i64, push: bool) -> Result<()> {
        self.update_sync_settings(account_id, move |settings| settings.push = push)
            .await
    }

    /// Set how long an IMAP, POP3 or JMAP account waits for its servers
    /// before it gives up, in seconds, one of [`net::timeouts::CHOICES`]
    /// (#252). The account's work starts over, so every connection and wait
    /// takes the new timeout.
    pub async fn set_account_server_timeout(&self, account_id: i64, seconds: u32) -> Result<()> {
        if !net::timeouts::CHOICES.contains(&seconds) {
            return Err(CoreError::Other(format!(
                "a server timeout is {} seconds",
                net::timeouts::CHOICES
                    .map(|seconds| seconds.to_string())
                    .join(", ")
            )));
        }
        let wanted = (std::time::Duration::from_secs(u64::from(seconds))
            != net::timeouts::STANDARD)
            .then_some(seconds);
        let changed = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if !matches!(
                    config.mail_protocol,
                    MailProtocol::Imap | MailProtocol::Pop3 | MailProtocol::Jmap
                ) {
                    return Err(CoreError::Other(format!(
                        "{} keeps the standard server timeout",
                        config.email
                    )));
                }
                if config.settings.connection.server_timeout_secs == wanted {
                    return Ok(None);
                }
                config.settings.connection.server_timeout_secs = wanted;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(Some(config))
            })
            .await?;
        if let Some(config) = changed {
            self.spawn_actor(config).await;
        }
        Ok(())
    }

    /// The folders an IMAP account's roles such as Sent go to, with the one
    /// each goes to unless one is chosen, the one chosen by hand, and the
    /// folders a role can go to (#252).
    pub async fn account_folder_roles(&self, account_id: i64) -> Result<AccountFolderRoles> {
        self.db
            .read(move |conn| {
                let config = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if config.mail_protocol != MailProtocol::Imap {
                    return Err(not_imap_folder_roles(&config));
                }
                // The folders on the server that mail can be in. The Inbox
                // keeps its own role.
                let infos = repo::folders::list_info(conn, Some(account_id))?
                    .into_iter()
                    .filter(|folder| {
                        folder.selectable && !folder.path.eq_ignore_ascii_case("INBOX")
                    })
                    .collect::<Vec<_>>();
                let mut folders = infos
                    .iter()
                    .map(|folder| FolderChoice {
                        id: folder.id,
                        names: folder_names(folder),
                    })
                    .collect::<Vec<_>>();
                folders.sort_by_cached_key(|folder| (lowercase_names(&folder.names), folder.id));
                let chosen = &config.settings.folder_roles;
                let detected = repo::folders::detected_roles(conn, account_id)?;
                let roles = repo::folders::CHOOSABLE_ROLES
                    .iter()
                    .map(|role| {
                        // A folder chosen for another role keeps that one.
                        let free = |folder: &FolderInfo| {
                            !chosen
                                .iter()
                                .any(|(other, path)| other != role && *path == folder.path)
                        };
                        FolderRoleChoice {
                            role: (*role).to_owned(),
                            // As `repo::folders::by_role` finds it.
                            suggested: infos
                                .iter()
                                .filter(|folder| {
                                    detected.get(&folder.id).map(String::as_str) == Some(*role)
                                        && free(folder)
                                })
                                .map(|folder| folder.id)
                                .min(),
                            chosen: chosen.get(*role).and_then(|path| {
                                infos
                                    .iter()
                                    .find(|folder| &folder.path == path)
                                    .map(|folder| folder.id)
                            }),
                        }
                    })
                    .collect();
                Ok(AccountFolderRoles { roles, folders })
            })
            .await
    }

    /// Choose the folder an IMAP account's `role`, such as Sent, goes to,
    /// or with none leave it to the folder its server suggests (#252). A
    /// folder holds one role, so choosing it for another frees the first.
    pub async fn set_account_folder_role(
        &self,
        account_id: i64,
        role: String,
        folder_id: Option<i64>,
    ) -> Result<()> {
        if !repo::folders::CHOOSABLE_ROLES.contains(&role.as_str()) {
            return Err(CoreError::Other(format!(
                "{role} isn't a folder role that can be chosen"
            )));
        }
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if config.mail_protocol != MailProtocol::Imap {
                    return Err(not_imap_folder_roles(&config));
                }
                match folder_id {
                    Some(folder_id) => {
                        let folder = repo::folders::get(&tx, folder_id)?
                            .filter(|folder| folder.account_id == account_id && folder.selectable)
                            .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
                        if folder.path.eq_ignore_ascii_case("INBOX") {
                            return Err(CoreError::Other("the Inbox keeps its own role".into()));
                        }
                        let chosen = &mut config.settings.folder_roles;
                        chosen.retain(|_, path| *path != folder.path);
                        chosen.insert(role, folder.path);
                    }
                    None => {
                        config.settings.folder_roles.remove(&role);
                    }
                }
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                repo::folders::apply_chosen_roles(&tx, account_id, &config.settings.folder_roles)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        // The worker files sent mail and drafts in the folders the roles now
        // name, and the views and folder list show them there.
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(())
    }

    /// An account's folders as Settings lists them to choose which show, the
    /// Inbox first and parents before the folders in them (#253).
    pub async fn account_folders(&self, account_id: i64) -> Result<Vec<AccountFolder>> {
        self.db
            .read(move |conn| {
                let config = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if !hides_folders(config.mail_protocol) {
                    return Err(CoreError::Other(format!(
                        "{} shows the folders its provider gives",
                        config.email
                    )));
                }
                let hidden_ids = repo::folders::hidden_ids(conn, Some(account_id))?;
                // IMAP, JMAP and Exchange accounts choose which folders sync.
                let per_folder = syncs_per_folder(config.mail_protocol);
                let mut folders = repo::folders::list_info(conn, Some(account_id))?
                    .into_iter()
                    .map(|folder| {
                        let role = folder.role.as_deref();
                        let always_shown = repo::folders::always_shown(&folder.path, role);
                        let hidden =
                            !always_shown && config.settings.hidden_folders.contains(&folder.path);
                        let always_synced = repo::folders::always_synced(&folder.path, role);
                        AccountFolder {
                            id: folder.id,
                            names: folder_names(&folder),
                            always_shown,
                            hidden,
                            inside_hidden: !hidden && hidden_ids.contains(&folder.id),
                            synced: always_synced
                                || !config.settings.unsynced_folders.contains(&folder.path),
                            always_synced,
                            syncable: per_folder && folder.selectable && role != Some(roles::ALL),
                        }
                    })
                    .collect::<Vec<_>>();
                folders.sort_by_cached_key(|folder| {
                    let inbox =
                        folder.names.len() == 1 && folder.names[0].eq_ignore_ascii_case("INBOX");
                    (!inbox, lowercase_names(&folder.names), folder.id)
                });
                Ok(folders)
            })
            .await
    }

    /// Hide a folder, with the folders in it, from the sidebar and the Move
    /// to list, or show it again (#253). Its mail still syncs, and the other
    /// devices of Flectar Mail Sync hide it too.
    pub async fn set_folder_hidden(&self, folder_id: i64, hidden: bool) -> Result<()> {
        let (account_id, settings) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let folder = repo::folders::get(&tx, folder_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
                if repo::folders::always_shown(&folder.path, folder.role.as_deref()) {
                    return Err(CoreError::Other(
                        "the Inbox and the folders for Sent, Drafts and the like always show"
                            .into(),
                    ));
                }
                let mut config = repo::accounts::get_config(&tx, folder.account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {}", folder.account_id)))?;
                if !hides_folders(config.mail_protocol) {
                    return Err(CoreError::Other(format!(
                        "{} shows the folders its provider gives",
                        config.email
                    )));
                }
                if hidden {
                    config.settings.hidden_folders.insert(folder.path);
                } else {
                    config.settings.hidden_folders.remove(&folder.path);
                }
                repo::accounts::set_settings(&tx, folder.account_id, &config.settings)?;
                tx.commit()?;
                Ok((folder.account_id, config.settings))
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(())
    }

    /// Choose whether this device syncs a folder of an IMAP, JMAP or Exchange
    /// account in the background (#253). One left out is checked when it's opened, and
    /// keeps the mail it has. The Inbox, Sent, Drafts and Scheduled always
    /// sync.
    pub async fn set_folder_synced(&self, folder_id: i64, synced: bool) -> Result<()> {
        let (account_id, settings, unmarked) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let folder = repo::folders::get(&tx, folder_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
                let mut config = repo::accounts::get_config(&tx, folder.account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {}", folder.account_id)))?;
                if !syncs_per_folder(config.mail_protocol) {
                    return Err(CoreError::Other(format!(
                        "{} syncs all its folders together",
                        config.email
                    )));
                }
                if repo::folders::always_synced(&folder.path, folder.role.as_deref()) {
                    return Err(CoreError::Other(
                        "the Inbox, Sent, Drafts and Scheduled always sync".into(),
                    ));
                }
                // Leaving a folder out drops what the server said of it, as
                // the app stops checking it on its own (#979).
                let unmarked = if synced {
                    config.settings.unsynced_folders.remove(&folder.path);
                    false
                } else {
                    config.settings.unsynced_folders.insert(folder.path);
                    repo::folders::set_sync_refused(&tx, folder_id, None)?
                };
                repo::accounts::set_settings(&tx, folder.account_id, &config.settings)?;
                tx.commit()?;
                Ok((folder.account_id, config.settings, unmarked))
            })
            .await?;
        if unmarked {
            self.bus
                .emit(CoreEvent::FolderRefusalsChanged { account_id });
        }
        // The worker syncs as the settings now say, catching a folder synced
        // again up at once.
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        self.prefetch.notify_one();
        Ok(())
    }

    /// Check a folder this device leaves out of its sync, as it's opened
    /// (#253), or one whose sync the server turned down, at once (#979).
    /// Other folders sync anyway, so this does nothing for them.
    pub async fn check_folder(&self, folder_id: i64) -> Result<()> {
        let folder = self
            .db
            .read(move |conn| {
                let Some(folder) = repo::folders::get(conn, folder_id)? else {
                    return Ok(None);
                };
                let unsynced = repo::accounts::get_config(conn, folder.account_id)?
                    .filter(|config| syncs_per_folder(config.mail_protocol))
                    .is_some_and(|config| {
                        !repo::folders::syncs(&folder, &config.settings.unsynced_folders)
                    });
                let refused = repo::folders::sync_refusals(conn, Some(folder.account_id))?
                    .contains_key(&folder.id);
                Ok((unsynced || refused).then_some(folder))
            })
            .await?;
        if let Some(folder) = folder
            && let Some(handle) = self.handles.read().await.get(&folder.account_id).cloned()
        {
            handle.check_folder(folder.id);
        }
        Ok(())
    }

    /// Stores a change to how an account syncs and wakes its worker, which
    /// checks for mail and then waits as the settings now say.
    async fn update_sync_settings(
        &self,
        account_id: i64,
        change: impl FnOnce(&mut models::AccountSettings) + Send + 'static,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if config.mail_protocol == MailProtocol::Local {
                    return Err(CoreError::Other(
                        "mail kept on this device has no server to check".into(),
                    ));
                }
                change(&mut config.settings);
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
            handle.send(SyncCmd::RunActions);
        }
        Ok(())
    }

    /// Choose how an account's messages start: formatted or as plain text, and whether
    /// replies and forwards to plain-text messages start in plain text.
    pub async fn set_account_message_format(
        &self,
        account_id: i64,
        format: MessageFormat,
        plain_text_replies: bool,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if config.mail_protocol == MailProtocol::Local {
                    return Err(CoreError::Other(
                        "mail kept on this device is never sent".into(),
                    ));
                }
                config.settings.message_format = format;
                config.settings.plain_text_replies = plain_text_replies;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        Ok(())
    }

    /// Whether replies from account `account_id` start below the original
    /// they quote.
    pub async fn set_account_reply_below_quote(&self, account_id: i64, below: bool) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                config.settings.reply_below_quote = below;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        Ok(())
    }

    /// Whether signatures go into messages from account `account_id` under a
    /// `-- ` line.
    pub async fn set_account_signature_separator(
        &self,
        account_id: i64,
        separator: bool,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                config.settings.signature_separator = separator;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        Ok(())
    }

    /// Whether new messages from account `account_id` ask for a read
    /// receipt (RFC 8098), which each message can still change.
    pub async fn set_account_read_receipt_requests(
        &self,
        account_id: i64,
        request: bool,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if config.mail_protocol == MailProtocol::Local {
                    return Err(CoreError::Other(
                        "mail kept on this device is never sent".into(),
                    ));
                }
                config.settings.request_read_receipts = request;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        Ok(())
    }

    /// Choose how long a POP3 account leaves downloaded mail on its server.
    /// The account's next sync applies the choice.
    pub async fn set_account_keep_on_server(
        &self,
        account_id: i64,
        keep: KeepOnServer,
    ) -> Result<()> {
        let settings = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                match config.mail_protocol {
                    MailProtocol::Pop3 => {}
                    MailProtocol::Gmail
                    | MailProtocol::Imap
                    | MailProtocol::Jmap
                    | MailProtocol::Local
                    | MailProtocol::Exchange => {
                        return Err(CoreError::Other(
                            "only POP3 accounts remove downloaded mail from their server".into(),
                        ));
                    }
                }
                config.settings.keep_on_server = keep;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(config.settings)
            })
            .await?;
        if let Some(handle) = self.handles.read().await.get(&account_id).cloned() {
            handle.update_settings(settings);
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(())
    }

    pub async fn test_connection(&self, args: &AddPasswordAccountArgs) -> ConnectionTestResult {
        let mut args = args.clone();
        args.password = normalize_account_password(args.password);
        let result = match args.mail_protocol {
            MailProtocol::Jmap => crate::jmap::client::connect_with(
                &args.email,
                &args.username,
                &args.password,
                &args.jmap_url,
                None,
            )
            .await
            .map(|_| ())
            .map_err(|error| error.to_client_json()),
            MailProtocol::Imap => self
                .check_imap_smtp(&mut args, 0)
                .await
                .map_err(|error| error.to_string()),
            MailProtocol::Pop3 => self
                .check_pop3_smtp(&mut args, 0)
                .await
                .map(drop)
                .map_err(|error| error.to_string()),
            MailProtocol::Exchange => check_exchange(&args, 0)
                .await
                .map_err(|error| error.to_string()),
            MailProtocol::Gmail => Err(gmail_needs_google_sign_in().to_string()),
            MailProtocol::Local => Err(local_mail_has_no_server().to_string()),
        };
        match result {
            Ok(()) => ConnectionTestResult {
                ok: true,
                error: None,
            },
            Err(error) => ConnectionTestResult {
                ok: false,
                error: Some(error),
            },
        }
    }

    /// Checks the servers of a new account, or of account `id` being edited.
    async fn check_imap_smtp(&self, args: &mut AddPasswordAccountArgs, id: i64) -> Result<()> {
        let owner = password_account_config(args, id).proxy_owner();
        let mut session = with_username_fallback(
            args,
            owner,
            async |args: &AddPasswordAccountArgs, owner: net::proxy::Owner| {
                let creds = imap::ImapCredentials::Password {
                    user: args.username.clone(),
                    password: args.password.clone(),
                };
                imap::connect_as(
                    owner,
                    &args.incoming_host,
                    args.incoming_port,
                    creds,
                    &args.connection,
                )
                .await
            },
        )
        .await
        .map_err(|error| explain_imap_sign_in(args, error))?;
        let mailbox_result = imap::select(&mut session, "INBOX").await.map(|_| ());
        imap::logout(session).await;
        mailbox_result?;
        check_smtp(args, id).await
    }

    /// Returns what the POP3 server announced, which the first sync has to
    /// respect.
    async fn check_pop3_smtp(
        &self,
        args: &mut AddPasswordAccountArgs,
        id: i64,
    ) -> Result<sync::pop3::Probe> {
        let probe =
            with_username_fallback(args, id, async |args: &AddPasswordAccountArgs, id: i64| {
                sync::pop3::probe(&password_account_config(args, id), &args.password).await
            })
            .await?;
        check_smtp(args, id).await?;
        Ok(probe)
    }

    pub async fn add_account_password(&self, args: AddPasswordAccountArgs) -> Result<Account> {
        net::tls::trusted_certificates(&args.connection.trusted_certificate_pem)?;
        let email = normalize_account_email(&args.email)
            .ok_or_else(|| CoreError::Auth("enter a valid email address".into()))?;
        let mut args = AddPasswordAccountArgs {
            email,
            display_name: args
                .display_name
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            username: args.username.trim().to_owned(),
            password: normalize_account_password(args.password),
            mail_protocol: args.mail_protocol,
            jmap_url: args.jmap_url.trim().to_owned(),
            ews_url: args.ews_url.trim().to_owned(),
            incoming_host: args.incoming_host.trim().to_owned(),
            incoming_port: args.incoming_port,
            smtp_host: args.smtp_host.trim().to_owned(),
            smtp_port: args.smtp_port,
            smtp_password: args
                .smtp_password
                .map(normalize_account_password)
                .filter(|password| !password.is_empty()),
            connection: args.connection,
        };
        if args.username.is_empty() {
            args.username = args.email.clone();
        }
        args.connection.smtp_username = args
            .connection
            .smtp_username
            .take()
            .map(|username| username.trim().to_owned())
            .filter(|username| !username.is_empty());
        // Without an SMTP server the account only receives mail (#252), and
        // has nothing to sign in to for sending.
        if args.smtp_host.is_empty() {
            args.smtp_port = 0;
            args.connection.smtp_username = None;
            args.connection.smtp_login = LoginMethod::Automatic;
        }
        // An SMTP server without a sign-in keeps no login of its own.
        if args.connection.smtp_login == LoginMethod::None {
            args.connection.smtp_username = None;
        }
        if args.connection.smtp_username.is_none() {
            args.smtp_password = None;
        }
        // Only an SMTP server may take mail without a sign-in.
        if args.connection.incoming_login == LoginMethod::None {
            args.connection.incoming_login = LoginMethod::Automatic;
        }
        if args.username.len() > 512
            || args
                .connection
                .smtp_username
                .as_ref()
                .is_some_and(|username| username.len() > 512)
            || args.jmap_url.len() > 2048
            || args.ews_url.len() > 2048
            || args.incoming_host.len() > 253
            || args.smtp_host.len() > 253
        {
            return Err(CoreError::Auth("an account field is too long".into()));
        }
        match args.mail_protocol {
            MailProtocol::Imap | MailProtocol::Pop3 => {
                if args.incoming_host.is_empty() || args.incoming_port == 0 {
                    return Err(CoreError::Auth(format!(
                        "the {} server's host and port are required",
                        args.mail_protocol.as_str().to_ascii_uppercase()
                    )));
                }
                if !args.smtp_host.is_empty() && args.smtp_port == 0 {
                    return Err(CoreError::Auth("the SMTP server's port is required".into()));
                }
            }
            MailProtocol::Jmap => {
                args.jmap_url =
                    crate::jmap::client::normalize_base_url(&args.jmap_url, &args.email)?;
            }
            MailProtocol::Exchange => {
                args.ews_url = exchange::web_services_url(&args.ews_url)?;
                // Its mail comes and goes through its web services alone,
                // which take HTTPS alone.
                if !args.incoming_host.is_empty()
                    || args.incoming_port != 0
                    || !args.smtp_host.is_empty()
                {
                    return Err(CoreError::Auth(
                        "an Exchange account has no IMAP, POP3 or SMTP server".into(),
                    ));
                }
                args.connection.incoming_security = ConnectionSecurity::Tls;
                args.connection.smtp_security = ConnectionSecurity::Tls;
            }
            MailProtocol::Gmail => return Err(gmail_needs_google_sign_in()),
            MailProtocol::Local => return Err(local_mail_has_no_server()),
        }
        if args.mail_protocol != MailProtocol::Exchange && !args.ews_url.is_empty() {
            return Err(CoreError::Auth(
                "only Exchange accounts have the address of Exchange Web Services".into(),
            ));
        }

        credentials::check_available_async(self.credentials.clone()).await?;
        self.recover_incomplete_account_credentials().await?;

        let existing = self
            .db
            .read({
                let email = args.email.clone();
                move |conn| repo::accounts::find_by_mailbox(conn, &email)
            })
            .await?;
        // A Gmail account is edited under the spelling it was added with:
        // the update below would take another spelling for another user.
        if let Some(existing) = &existing
            && !existing.email.eq_ignore_ascii_case(&args.email)
        {
            return Err(CoreError::Auth(format!(
                "{} is already added",
                existing.email
            )));
        }
        // An edit that leaves the password blank keeps the one saved (#584).
        if args.password.is_empty()
            && let Some(existing) = &existing
        {
            args.password = match credentials::load_async(
                self.credentials.clone(),
                existing.id,
                Slot::Password,
            )
            .await
            {
                Ok(saved) => saved,
                // None saved, as on a restored device: it's typed again.
                Err(error) if credentials::is_missing(&error) => String::new(),
                Err(error) => return Err(error),
            };
        }
        if args.password.is_empty() {
            return Err(CoreError::Auth("email and password are required".into()));
        }
        // POP3 mail exists only on this device, so it can't move to or from
        // a protocol that keeps mail on the server.
        if let Some(existing) = &existing
            && (existing.mail_protocol == MailProtocol::Pop3)
                != (args.mail_protocol == MailProtocol::Pop3)
        {
            return Err(CoreError::Auth(
                "an account can't switch between POP3 and IMAP or JMAP".into(),
            ));
        }
        if let Some(existing) = &existing
            && (existing.mail_protocol == MailProtocol::Exchange)
                != (args.mail_protocol == MailProtocol::Exchange)
        {
            return Err(CoreError::Auth(format!(
                "{} is already added, and can't switch between Exchange and other protocols yet",
                existing.email
            )));
        }

        // An edit keeps the account's own proxy, which the Network page of
        // Settings sets and the form doesn't show, and checks the servers
        // through it.
        let checked_as = match &existing {
            Some(existing) => {
                let id = existing.id;
                if let Some(config) = self
                    .db
                    .read(move |conn| repo::accounts::get_config(conn, id))
                    .await?
                {
                    args.connection.proxy = config.settings.connection.proxy;
                    // So does its server timeout, set on its card (#252).
                    args.connection.server_timeout_secs =
                        config.settings.connection.server_timeout_secs;
                }
                // The SMTP server's own password, as saved, unless a new one
                // came with the edit.
                if args.connection.smtp_username.is_some() && args.smtp_password.is_none() {
                    args.smtp_password = match credentials::load_async(
                        self.credentials.clone(),
                        id,
                        Slot::SmtpPassword,
                    )
                    .await
                    {
                        Ok(saved) if !saved.is_empty() => Some(saved),
                        Ok(_) => None,
                        Err(error) if credentials::is_missing(&error) => None,
                        // One that can't be read must not turn into the
                        // account's password, sent to the SMTP server instead.
                        Err(error) => return Err(error),
                    };
                }
                id
            }
            None => 0,
        };

        // Verify credentials before storing anything. For JMAP, also pin the
        // exact Mail account selected from the authenticated Session so a
        // later reconnect can never drift to a different shared account.
        let mut pop3_probe = None;
        // The checks wait as long as the account's server timeout says (#252).
        let server_timeout = args.connection.server_timeout();
        let jmap_account_id = match args.mail_protocol {
            MailProtocol::Jmap => Some(
                net::timeouts::scope(
                    server_timeout,
                    crate::jmap::client::connect_as(
                        password_account_config(&args, checked_as).proxy_owner(),
                        &args.email,
                        &args.username,
                        &args.password,
                        &args.jmap_url,
                        None,
                    ),
                )
                .await?
                .account_id,
            ),
            MailProtocol::Imap => {
                net::timeouts::scope(server_timeout, self.check_imap_smtp(&mut args, checked_as))
                    .await?;
                None
            }
            MailProtocol::Pop3 => {
                pop3_probe = Some(
                    net::timeouts::scope(
                        server_timeout,
                        self.check_pop3_smtp(&mut args, checked_as),
                    )
                    .await?,
                );
                None
            }
            MailProtocol::Exchange => {
                net::timeouts::scope(server_timeout, check_exchange(&args, checked_as)).await?;
                None
            }
            MailProtocol::Gmail => return Err(gmail_needs_google_sign_in()),
            MailProtocol::Local => return Err(local_mail_has_no_server()),
        };
        let is_new_account = existing.is_none();

        let mut released = Vec::new();
        let id = if let Some(existing) = existing {
            if existing.provider != Provider::Generic || existing.auth_kind != AuthKind::Password {
                return Err(CoreError::Auth(format!(
                    "{} is already connected through {}; reconnect it through that provider",
                    existing.email,
                    existing.provider.as_str()
                )));
            }

            // Stop every worker before changing the persisted remote identity.
            // Otherwise a request already in flight against the old server
            // could commit its result after the reset transaction below.
            // Bodies it was to fetch are asked for again once the new one
            // runs.
            released = self.stop_actor(existing.id).await;
            // What the old server asked of sync doesn't hold for the new one.
            self.pace.forget(existing.id);

            let a = args.clone();
            let remote_account = jmap_account_id.clone();
            let id = existing.id;
            let update_result = self
                .db
                .write(move |conn| {
                    let transaction = conn.transaction()?;
                    repo::accounts::update_password(
                        &transaction,
                        id,
                        &repo::accounts::NewAccount {
                            email: &a.email,
                            display_name: a.display_name.as_deref(),
                            avatar_url: None,
                            provider: Provider::Generic,
                            auth_kind: AuthKind::Password,
                            mail_protocol: a.mail_protocol,
                            username: &a.username,
                            jmap_url: &a.jmap_url,
                            jmap_account_id: remote_account.as_deref(),
                            ews_url: &a.ews_url,
                            incoming_host: &a.incoming_host,
                            incoming_port: a.incoming_port,
                            smtp_host: &a.smtp_host,
                            smtp_port: a.smtp_port,
                        },
                    )?;
                    let mut settings = repo::accounts::get_config(&transaction, id)?
                        .ok_or_else(|| CoreError::NotFound("account".into()))?
                        .settings;
                    settings.connection = a.connection.clone();
                    repo::accounts::set_settings(&transaction, id, &settings)?;
                    if let Some(probe) = pop3_probe {
                        record_pop3_probe(&transaction, id, probe)?;
                    }
                    transaction.commit()?;
                    Ok(())
                })
                .await;
            if let Err(error) = update_result {
                if let Ok(Some(cfg)) = self
                    .db
                    .read(move |conn| repo::accounts::get_config(conn, id))
                    .await
                {
                    self.spawn_actor(cfg).await;
                }
                return Err(error);
            }
            // A JMAP server's calendars go with it when the account reads its
            // mail another way. Those of a new JMAP server or account take
            // their place once its mail finds them offered.
            if args.mail_protocol != MailProtocol::Jmap {
                match self
                    .calendar_db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let withdrawn = repo::jmap_calendars::withdraw(&tx, id)?;
                        tx.commit()?;
                        Ok(withdrawn)
                    })
                    .await
                {
                    Ok(true) => {
                        self.refresh_cal_task(id).await;
                        self.bus.emit(CoreEvent::CalendarUpdated { account_id: id });
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(account_id = id, %error, "JMAP calendars stayed after the account left JMAP")
                    }
                }
            }

            id
        } else {
            let a = args.clone();
            let remote_account = jmap_account_id.clone();
            self.db
                .write(move |conn| {
                    let transaction = conn.transaction()?;
                    let id = repo::accounts::insert_with_sync_state(
                        &transaction,
                        &repo::accounts::NewAccount {
                            email: &a.email,
                            display_name: a.display_name.as_deref(),
                            avatar_url: None,
                            provider: Provider::Generic,
                            auth_kind: AuthKind::Password,
                            mail_protocol: a.mail_protocol,
                            username: &a.username,
                            jmap_url: &a.jmap_url,
                            jmap_account_id: remote_account.as_deref(),
                            ews_url: &a.ews_url,
                            incoming_host: &a.incoming_host,
                            incoming_port: a.incoming_port,
                            smtp_host: &a.smtp_host,
                            smtp_port: a.smtp_port,
                        },
                        &AccountSettings::new(a.connection.clone()),
                        repo::accounts::CREDENTIAL_SETUP_STATE,
                    )?;
                    if let Some(probe) = pop3_probe {
                        record_pop3_probe(&transaction, id, probe)?;
                    }
                    transaction.commit()?;
                    Ok(id)
                })
                .await?
        };

        let stored = async {
            credentials::store_async(
                self.credentials.clone(),
                id,
                Slot::Password,
                args.password.clone(),
            )
            .await?;
            // The SMTP server's own password is kept only while it signs in
            // with its own username (#252).
            match (&args.connection.smtp_username, &args.smtp_password) {
                (Some(_), Some(password)) => {
                    credentials::store_async(
                        self.credentials.clone(),
                        id,
                        Slot::SmtpPassword,
                        password.clone(),
                    )
                    .await
                }
                (Some(_), None) => Ok(()),
                (None, _) => {
                    if let Err(error) =
                        credentials::delete_async(self.credentials.clone(), id, Slot::SmtpPassword)
                            .await
                    {
                        tracing::warn!(account_id = id, %error, "could not forget an SMTP password");
                    }
                    Ok(())
                }
            }
        }
        .await;
        if let Err(error) = stored {
            // A newly inserted account without its password can never sync.
            // Roll it back atomically from the user's point of view.
            if is_new_account {
                self.rollback_incomplete_account_credentials(id).await;
            } else if let Ok(Some(cfg)) = self
                .db
                .read(move |conn| repo::accounts::get_config(conn, id))
                .await
            {
                // Reconnect editing stops the previous workers before the
                // identity transaction. If keyring persistence then fails,
                // restore an actor so the account visibly enters its normal
                // authentication error state instead of remaining inert until
                // the next app restart.
                self.spawn_actor(cfg).await;
            }
            return Err(error);
        }
        // A new or changed password goes to the user's other devices.
        self.share_fresh_sign_in(id).await;

        if is_new_account
            && let Err(error) = self
                .db
                .write(move |conn| repo::accounts::set_sync_state(conn, id, "idle"))
                .await
        {
            self.rollback_incomplete_account_credentials(id).await;
            return Err(error);
        }

        let cfg = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        self.spawn_actor(cfg).await;
        self.announce_released(released);

        self.db
            .read(move |conn| repo::accounts::get(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))
    }

    /// Abort any sign-in currently waiting on the browser redirect.
    pub fn cancel_oauth(&self) {
        tracing::info!("oauth: sign-in cancelled by user");
        self.oauth_cancel.notify_waiters();
    }

    /// The Slint host calls this once its startup show (the first-run intro) is
    /// out of the way - or immediately when there is no show. Releases the
    /// deferred account-actor spawn in [`Core::start`], which is what first
    /// touches the OS keyring. `notify_one` stores a permit, so the order of
    /// caller vs. waiter never matters.
    pub fn notify_ui_ready(&self) {
        events::sync_diagnostic("ui_ready", None, "notified");
        self.ui_ready.notify_one();
        self.device_sync.notify_ui_ready();
    }

    /// Start the account workers now, without waiting for a window to report
    /// ready, and return once they run, the calendars' included: for a check
    /// in the background, where no window shows.
    pub async fn start_accounts_now(&self) {
        self.notify_ui_ready();
        let _ = self
            .accounts_started
            .subscribe()
            .wait_for(|started| *started)
            .await;
    }

    /// Free the SQLite page caches of every open store once a burst of work
    /// (a sync, an import) is over. Stores that were never opened stay closed.
    pub async fn release_cache_memory(&self) -> Result<()> {
        self.db.release_cache_memory().await?;
        self.calendar_db.release_cache_memory().await?;
        self.files_db.release_cache_memory().await
    }

    /// Finish the rollback for an account whose process stopped after
    /// reserving its database id but before committing credentials. These rows
    /// are excluded from account lists and actor startup.
    async fn recover_incomplete_account_credentials(&self) -> Result<()> {
        let account_ids = self
            .db
            .read(|conn| repo::accounts::credential_setup_ids(conn))
            .await?;
        for account_id in account_ids {
            self.tokens.forget_account(account_id).await;
            credentials::delete_all_async(self.credentials.clone(), account_id).await?;
            self.db
                .write(move |conn| repo::accounts::delete(conn, account_id))
                .await?;
            tracing::info!(
                account_id,
                "rolled back incomplete account credential setup"
            );
        }
        Ok(())
    }

    /// Compensate for a failed cross-store credential commit. Credentials are
    /// deleted before the database id is released so a later account cannot
    /// inherit an orphaned token. A cleanup failure keeps the row in its hidden
    /// setup state for the next recovery attempt.
    async fn rollback_incomplete_account_credentials(&self, account_id: i64) {
        self.tokens.forget_account(account_id).await;
        if let Err(error) =
            credentials::delete_all_async(self.credentials.clone(), account_id).await
        {
            tracing::error!(
                account_id,
                %error,
                "could not remove credentials after account setup failed"
            );
            return;
        }
        if let Err(error) = self
            .db
            .write(move |conn| repo::accounts::delete(conn, account_id))
            .await
        {
            tracing::error!(
                account_id,
                %error,
                "could not remove incomplete account row"
            );
        }
    }

    pub async fn start_oauth(
        &self,
        provider: Provider,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Account> {
        self.start_oauth_with_scopes(provider, &[], open_url).await
    }

    /// Connect mail and, when explicitly requested in account settings,
    /// include calendar consent in the same browser flow. Mail-only setup does
    /// not ask for Google Calendar or Microsoft Graph calendar permissions.
    pub async fn start_oauth_with_calendar<F>(
        &self,
        provider: Provider,
        connect_calendar: bool,
        open_url: F,
    ) -> Result<Account>
    where
        F: Fn(String) -> std::result::Result<(), String> + Clone + Send + 'static,
    {
        let consent_extra = oauth_calendar_scopes(provider, connect_calendar);
        let account = self
            .start_oauth_with_scopes(provider, consent_extra, open_url.clone())
            .await?;
        if connect_calendar {
            match provider {
                Provider::Gmail => {
                    self.attach_google_calendar(account.id).await?;
                }
                Provider::Microsoft => {
                    // The initial consent already included Calendars.ReadWrite;
                    // this retrieves its Graph-audience token without showing a
                    // second prompt, then discovers Outlook calendars.
                    self.connect_microsoft_calendar(account.id, open_url)
                        .await?;
                }
                Provider::Generic => {}
            }
        }
        Ok(account)
    }

    async fn start_oauth_with_scopes(
        &self,
        provider: Provider,
        consent_extra: &[&str],
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Account> {
        let servers = match provider {
            Provider::Gmail => &accounts::providers::GMAIL,
            Provider::Microsoft => &accounts::providers::MICROSOFT,
            Provider::Generic => return Err(CoreError::Auth("not an oauth provider".into())),
        };
        credentials::check_available_async(self.credentials.clone()).await?;
        self.recover_incomplete_account_credentials().await?;

        let outcome = tokio::select! {
            r = oauth::flow::authorize_with_broker(
                provider,
                consent_extra,
                None,
                self.oauth_redirects.clone(),
                open_url,
            ) => r?,
            _ = self.oauth_cancel.notified() => {
                return Err(CoreError::Auth("sign-in cancelled".into()));
            }
        };
        let email = outcome.email.clone();
        let existing = self
            .db
            .read({
                let email = email.clone();
                move |conn| repo::accounts::find_by_mailbox(conn, &email)
            })
            .await?;
        if let Some(existing) = existing {
            if existing.provider != provider {
                return Err(CoreError::Auth(format!(
                    "{} is already connected through {}; use that provider to reconnect it",
                    existing.email,
                    existing.provider.as_str()
                )));
            }
            return self.reconnect(existing, outcome).await;
        }

        let display_name = outcome.display_name.clone();
        let avatar_url = outcome.avatar_url.clone();
        let mut settings = AccountSettings::new(servers.connection());
        settings.microsoft_tenant = outcome.microsoft_tenant.clone();
        let id = self
            .db
            .write(move |conn| {
                repo::accounts::insert_with_sync_state(
                    conn,
                    &repo::accounts::NewAccount {
                        email: &email,
                        display_name: display_name.as_deref(),
                        avatar_url: avatar_url.as_deref(),
                        provider,
                        auth_kind: AuthKind::Oauth2,
                        mail_protocol: servers.mail_protocol,
                        username: &email,
                        jmap_url: "",
                        jmap_account_id: None,
                        ews_url: "",
                        incoming_host: servers.incoming_host,
                        incoming_port: servers.incoming_port,
                        smtp_host: servers.smtp_host,
                        smtp_port: servers.smtp_port,
                    },
                    &settings,
                    repo::accounts::CREDENTIAL_SETUP_STATE,
                )
            })
            .await?;

        if let Err(error) = self
            .tokens
            .store_initial(
                id,
                outcome.access_token,
                outcome.expires_in,
                outcome.refresh_token,
                outcome.client_id,
                outcome.client_secret,
            )
            .await
        {
            self.rollback_incomplete_account_credentials(id).await;
            return Err(error);
        }

        if let Err(error) = self
            .db
            .write(move |conn| repo::accounts::set_sync_state(conn, id, "idle"))
            .await
        {
            self.rollback_incomplete_account_credentials(id).await;
            return Err(error);
        }

        let cfg = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        self.spawn_actor(cfg).await;

        self.db
            .read(move |conn| repo::accounts::get(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))
    }

    /// Re-run the OAuth consent for an existing account whose refresh token was
    /// revoked/expired (state `needs_reauth`) and swap in fresh tokens in place.
    /// Unlike `start_oauth` this never inserts a row: it updates the existing
    /// account's credentials and nudges its (paused) actor to reconnect.
    pub async fn reauth_account(
        &self,
        account_id: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Account> {
        // A shared mailbox opens with its Outlook account's sign-in, so that
        // account signs in again, and the shared mailbox resumes with it.
        let account = self
            .db
            .read(move |conn| {
                let account_id = match repo::accounts::get_config(conn, account_id)? {
                    Some(config) => repo::accounts::token_owner(conn, &config)?,
                    None => account_id,
                };
                repo::accounts::get(conn, account_id)
            })
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        // An Exchange account signs in at its organization's own page.
        if account.mail_protocol == MailProtocol::Exchange && account.auth_kind == AuthKind::Oauth2
        {
            credentials::check_available_async(self.credentials.clone()).await?;
            return self
                .reauth_exchange(account, &exchange::oauth::REDIRECT_PORTS, open_url)
                .await;
        }
        // Only OAuth mailboxes reauth through the browser; password/IMAP
        // accounts recover by re-entering credentials in the account editor.
        let google_scopes;
        let consent_extra: &[&str] = match account.provider {
            Provider::Microsoft => &[
                oauth::providers::MS_ONLINE_MEETINGS_SCOPE,
                oauth::providers::MS_CALENDARS_SCOPE,
            ],
            // Asking again for what else the account uses keeps it: Android asks Google
            // for what the sign-in lists.
            Provider::Gmail => {
                google_scopes = self.google_scopes_in_use(account_id).await?;
                &google_scopes
            }
            Provider::Generic => return Err(CoreError::Auth("not an oauth provider".into())),
        };
        credentials::check_available_async(self.credentials.clone()).await?;
        let outcome = tokio::select! {
            // Hint the provider at the account being repaired so the browser
            // preselects it instead of silently reusing whatever session is
            // active (which then fails the mailbox check).
            r = oauth::flow::authorize_with_broker(
                account.provider,
                consent_extra,
                Some(&account.email),
                self.oauth_redirects.clone(),
                open_url,
            ) => r?,
            _ = self.oauth_cancel.notified() => {
                return Err(CoreError::Auth("sign-in cancelled".into()));
            }
        };
        self.reconnect(account, outcome).await
    }

    /// Add an Exchange account that signs in through its organization's
    /// sign-in page, which `open_url` opens in the browser (#809). An
    /// Exchange account at the address that signs in this way already signs
    /// in again.
    pub async fn add_exchange_account_oauth(
        &self,
        args: AddExchangeOAuthArgs,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Account> {
        self.add_exchange_account_oauth_at(args, &exchange::oauth::REDIRECT_PORTS, open_url)
            .await
    }

    /// [`Core::add_exchange_account_oauth`], with the browser coming back
    /// at the first of `ports` that's free.
    pub(crate) async fn add_exchange_account_oauth_at(
        &self,
        args: AddExchangeOAuthArgs,
        ports: &[u16],
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Account> {
        net::tls::trusted_certificates(&args.connection.trusted_certificate_pem)?;
        let email = normalize_account_email(&args.email)
            .ok_or_else(|| CoreError::Auth("enter a valid email address".into()))?;
        if args.ews_url.len() > 2048 {
            return Err(CoreError::Auth("an account field is too long".into()));
        }
        let ews_url = exchange::web_services_url(&args.ews_url)?;
        let display_name = args
            .display_name
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let mut connection = args.connection;
        // Its mail comes and goes through its web services, over HTTPS.
        connection.incoming_security = ConnectionSecurity::Tls;
        connection.smtp_security = ConnectionSecurity::Tls;
        credentials::check_available_async(self.credentials.clone()).await?;
        self.recover_incomplete_account_credentials().await?;

        let existing = self
            .db
            .read({
                let email = email.clone();
                move |conn| repo::accounts::find_by_mailbox(conn, &email)
            })
            .await?;
        if let Some(existing) = existing {
            if existing.mail_protocol != MailProtocol::Exchange
                || existing.auth_kind != AuthKind::Oauth2
            {
                return Err(CoreError::Auth(format!(
                    "{} is already added",
                    existing.email
                )));
            }
            return self.reauth_exchange(existing, ports, open_url).await;
        }

        // A new account connects as the app does.
        let endpoint = exchange::Endpoint {
            url: ews_url.clone(),
            trusted_certificate_pem: connection.trusted_certificate_pem.clone(),
            owner: net::proxy::Owner::App,
        };
        let (granted, issuer) = self
            .exchange_sign_in(
                &endpoint,
                &email,
                connection.server_timeout(),
                ports,
                open_url,
            )
            .await?;
        let id = self
            .db
            .write(move |conn| {
                repo::accounts::insert_with_sync_state(
                    conn,
                    &repo::accounts::NewAccount {
                        email: &email,
                        display_name: display_name.as_deref(),
                        avatar_url: None,
                        provider: Provider::Generic,
                        auth_kind: AuthKind::Oauth2,
                        mail_protocol: MailProtocol::Exchange,
                        username: &email,
                        jmap_url: "",
                        jmap_account_id: None,
                        ews_url: &ews_url,
                        incoming_host: "",
                        incoming_port: 0,
                        smtp_host: "",
                        smtp_port: 0,
                    },
                    &AccountSettings::new(connection),
                    repo::accounts::CREDENTIAL_SETUP_STATE,
                )
            })
            .await?;
        if let Err(error) = self
            .tokens
            .store_issued(
                id,
                granted.access_token,
                granted.expires_in,
                granted.refresh_token,
                exchange::oauth::CLIENT_ID.to_owned(),
                issuer.renewal(),
            )
            .await
        {
            self.rollback_incomplete_account_credentials(id).await;
            return Err(error);
        }
        if let Err(error) = self
            .db
            .write(move |conn| repo::accounts::set_sync_state(conn, id, "idle"))
            .await
        {
            self.rollback_incomplete_account_credentials(id).await;
            return Err(error);
        }
        let cfg = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        self.spawn_actor(cfg).await;
        self.db
            .read(move |conn| repo::accounts::get(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))
    }

    /// Sign the Exchange account `account` in again through its
    /// organization's sign-in page, as it signed in before.
    pub(crate) async fn reauth_exchange(
        &self,
        account: Account,
        ports: &[u16],
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Account> {
        let account_id = account.id;
        let config = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        let endpoint = exchange::Endpoint {
            url: config.ews_url.clone(),
            trusted_certificate_pem: config.settings.connection.trusted_certificate_pem.clone(),
            owner: config.proxy_owner(),
        };
        let (granted, issuer) = self
            .exchange_sign_in(
                &endpoint,
                &config.email,
                config.settings.connection.server_timeout(),
                ports,
                open_url,
            )
            .await?;
        self.tokens
            .store_issued(
                account_id,
                granted.access_token,
                granted.expires_in,
                granted.refresh_token,
                exchange::oauth::CLIENT_ID.to_owned(),
                issuer.renewal(),
            )
            .await?;
        self.share_fresh_sign_in(account_id).await;
        self.resume_account(account_id).await?;
        self.db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))
    }

    /// Sign in to the Exchange server at `endpoint` through its
    /// organization's sign-in page, and check that the sign-in opens the
    /// mailbox of `email`. The requests to the servers wait as long as
    /// `server_timeout` says, and the browser as long as sign-ins do.
    async fn exchange_sign_in(
        &self,
        endpoint: &exchange::Endpoint,
        email: &str,
        server_timeout: std::time::Duration,
        ports: &[u16],
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<(exchange::oauth::Granted, exchange::oauth::Issuer)> {
        let token = Arc::new(exchange::oauth::SignInToken::default());
        let client = exchange::Client::with_tokens(endpoint, token.clone())?;
        let issuer = net::timeouts::scope(
            server_timeout,
            exchange::oauth::find_issuer(&client, endpoint.owner),
        )
        .await?;
        let granted = tokio::select! {
            granted = exchange::oauth::sign_in(
                &issuer,
                ports,
                &self.oauth_redirects,
                endpoint.owner,
                open_url,
            ) => granted?,
            _ = self.oauth_cancel.notified() => {
                return Err(CoreError::Auth("sign-in cancelled".into()));
            }
        };
        token.set(granted.access_token.clone());
        net::timeouts::scope(server_timeout, client.check_mailbox(email)).await?;
        Ok((granted, issuer))
    }

    /// Store a completed sign-in for an existing account and resume its sync,
    /// which waits paused while the account needs a sign-in.
    async fn reconnect(
        &self,
        account: Account,
        outcome: oauth::flow::OAuthOutcome,
    ) -> Result<Account> {
        let account_id = account.id;
        self.store_sign_in(&account, outcome).await?;
        self.resume_account(account_id).await?;
        self.db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))
    }

    /// The account has its credentials again: clear `needs_reauth` and wake
    /// its sync. The reauth pause loop retries its connect on the next
    /// SyncNow; if no actor is live (e.g. right after launch), one starts so
    /// the credentials take effect.
    pub(crate) async fn resume_account(&self, account_id: i64) -> Result<()> {
        self.resume_signed_in(account_id).await?;
        // The shared mailboxes it opens resume with it.
        self.wake_shared_mailboxes().await
    }

    /// [`Core::resume_account`] for the one account.
    pub(crate) async fn resume_signed_in(&self, account_id: i64) -> Result<()> {
        self.db
            .write(move |conn| repo::accounts::set_sync_state(conn, account_id, "idle"))
            .await?;
        // New credentials: work in the background may sign in at once.
        self.pace.account(account_id).signed_in();
        let has_handle = self.handles.read().await.contains_key(&account_id);
        if has_handle {
            if let Some(handle) = self.handles.read().await.get(&account_id) {
                handle.send(SyncCmd::SyncNow { complete: None });
            }
        } else {
            let cfg = self
                .db
                .read(move |conn| repo::accounts::get_config(conn, account_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("account".into()))?;
            self.spawn_actor(cfg).await;
        }
        Ok(())
    }

    /// A password or sign-in was entered here: Flectar Mail Sync shares it
    /// with the user's other devices.
    async fn share_fresh_sign_in(&self, account_id: i64) {
        let _ = self
            .db
            .write(move |conn| repo::sign_ins::mark_fresh(conn, account_id))
            .await;
        self.device_sync_now();
    }

    /// Store the tokens and profile of a sign-in for an existing account.
    /// When the provider spells the account's address differently, such as
    /// Gmail's dotted form of an imported login, the account takes that
    /// spelling and its mail worker restarts with it.
    async fn store_sign_in(
        &self,
        account: &Account,
        outcome: oauth::flow::OAuthOutcome,
    ) -> Result<()> {
        let account_id = account.id;
        let respelled = sign_in_respells(account.provider, &account.email, &outcome.email)?;
        if respelled {
            let email = outcome.email.clone();
            self.db
                .write(move |conn| {
                    let transaction = conn.transaction()?;
                    repo::accounts::set_signed_in_address(&transaction, account_id, &email)?;
                    transaction.commit()?;
                    Ok(())
                })
                .await?;
        }

        let display_name = outcome.display_name.clone();
        let avatar_url = outcome.avatar_url.clone();
        let tenant = outcome.microsoft_tenant.clone();
        let stored = async {
            self.tokens
                .store_initial(
                    account_id,
                    outcome.access_token,
                    outcome.expires_in,
                    outcome.refresh_token,
                    outcome.client_id,
                    outcome.client_secret,
                )
                .await?;
            self.db
                .write(move |conn| {
                    repo::accounts::update_oauth_identity(
                        conn,
                        account_id,
                        display_name.as_deref(),
                        avatar_url.as_deref(),
                    )?;
                    repo::accounts::set_microsoft_tenant(conn, account_id, tenant.as_deref())
                })
                .await
        }
        .await;
        // Only an account that never signed in can have another spelling of
        // its Gmail address, so its worker waits paused with no work in
        // flight. It restarts with the new spelling even when the tokens
        // could not be stored.
        if respelled {
            self.restart_actor(account_id).await;
        }
        if stored.is_ok() {
            self.share_fresh_sign_in(account_id).await;
        }
        stored
    }

    async fn purge_calendar_account(&self, account_id: i64) -> Result<()> {
        self.calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "DELETE FROM pending_actions WHERE account_id = ?1",
                    rusqlite::params![account_id],
                )?;
                tx.execute(
                    "DELETE FROM calendar_events WHERE account_id = ?1",
                    rusqlite::params![account_id],
                )?;
                tx.execute(
                    "DELETE FROM message_calendars WHERE account_id = ?1",
                    rusqlite::params![account_id],
                )?;
                tx.execute(
                    "DELETE FROM calendars WHERE account_id = ?1",
                    rusqlite::params![account_id],
                )?;
                tx.execute(
                    "DELETE FROM calendar_connections WHERE account_id = ?1",
                    rusqlite::params![account_id],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Recreate the old same-database `ON DELETE SET NULL` behavior for mail
    /// invite links now that calendar data has its own SQLite file. Calendar
    /// rows remain useful after their source message is deleted, so detach the
    /// optional reference rather than deleting the event. The calendar a
    /// deleted message carried goes with it.
    async fn detach_orphaned_calendar_message_links(&self) -> Result<usize> {
        let referenced_message_ids = self
            .calendar_db
            .read(|conn| {
                let mut statement = conn.prepare(CALENDAR_ROW_MESSAGES_SQL)?;
                let named = statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
                Ok(named.into_iter().collect::<Vec<_>>())
            })
            .await?;
        if referenced_message_ids.is_empty() {
            return Ok(0);
        }

        // SQLite builds in the supported package set accept at least 999 bind
        // parameters. Stay well below that limit and reuse one mail-actor
        // roundtrip so even a large calendar does not block startup on N
        // cross-thread queries.
        let ids_for_lookup = referenced_message_ids.clone();
        let existing_message_ids = self
            .db
            .read(move |conn| {
                let mut existing = HashSet::new();
                for chunk in ids_for_lookup.chunks(500) {
                    let placeholders = std::iter::repeat_n("?", chunk.len())
                        .collect::<Vec<_>>()
                        .join(",");
                    let sql = format!("SELECT id FROM messages WHERE id IN ({placeholders})");
                    let mut statement = conn.prepare(&sql)?;
                    existing.extend(
                        statement
                            .query_map(rusqlite::params_from_iter(chunk), |row| {
                                row.get::<_, i64>(0)
                            })?
                            .collect::<rusqlite::Result<Vec<_>>>()?,
                    );
                }
                Ok(existing)
            })
            .await?;
        let orphaned = referenced_message_ids
            .into_iter()
            .filter(|message_id| !existing_message_ids.contains(message_id))
            .collect::<Vec<_>>();
        if orphaned.is_empty() {
            return Ok(0);
        }
        let detached = orphaned.len();
        self.calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                for message_id in orphaned {
                    tx.execute(
                        "UPDATE calendar_events SET message_id = NULL WHERE message_id = ?1",
                        rusqlite::params![message_id],
                    )?;
                    tx.execute(
                        "DELETE FROM message_calendars WHERE message_id = ?1",
                        rusqlite::params![message_id],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        Ok(detached)
    }

    async fn complete_account_removal(&self, account_id: i64) -> Result<()> {
        let _files_guard = self.file_work_lock.lock().await;
        if let Some(h) = self.handles.write().await.remove(&account_id) {
            h.abort();
        }
        self.pace.forget(account_id);
        self.cal_tasks.stop(account_id).await;
        if let Some(handle) = self.card_handles.write().await.remove(&account_id) {
            handle.abort();
        }
        self.tokens.forget_account(account_id).await;
        Self::forget_account_proxy(account_id);
        self.delete_calendar_passwords(account_id).await?;
        self.purge_calendar_account(account_id).await?;
        self.files_db
            .write(move |conn| {
                conn.execute("DELETE FROM connections WHERE account_id=?1", [account_id])?;
                Ok(())
            })
            .await?;
        // Local mail never signs in. A removal resumed after its row is gone
        // clears the credentials again.
        let protocol = self
            .db
            .read(move |conn| repo::accounts::protocol(conn, account_id))
            .await?;
        if protocol != Some(MailProtocol::Local) {
            credentials::delete_all_async(self.credentials.clone(), account_id).await?;
        }
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM app_settings WHERE key = ?1",
                    [format!("files:{account_id}")],
                )?;
                let mut settings = repo::settings::get(conn)?;
                for profile in &mut settings.mail_profiles {
                    profile.account_ids.retain(|id| *id != account_id);
                }
                retire_active_mail_profile(&mut settings);
                let account_key = account_id.to_string();
                settings.account_colors.remove(&account_key);
                settings.account_themes.remove(&account_key);
                settings.signature_defaults.remove(&account_key);
                settings
                    .signature_list
                    .retain(|signature| signature.account_id != account_id);
                repo::settings::set(conn, &settings)?;
                // Notifications keep their sender and subject, so they go
                // too, all but those on screen, which go as they come down.
                repo::notifications::forget_account(conn, account_id)?;
                repo::accounts::delete(conn, account_id)
            })
            .await?;
        for directory in [
            self.paths.mail_dir(account_id),
            self.paths.attachments_dir(account_id),
            self.paths.files_cache_dir(account_id),
            self.paths.files_staging_dir(account_id),
        ] {
            match tokio::fs::remove_dir_all(directory).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(CoreError::Io(error)),
            }
        }
        self.forget_damaged_stores().await?;
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM cross_store_operations
                     WHERE kind = 'remove_account' AND account_id = ?1",
                    rusqlite::params![account_id],
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn recover_cross_store_state(&self) -> Result<()> {
        let pending = self
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT account_id FROM cross_store_operations
                     WHERE kind = 'remove_account' ORDER BY created_at, account_id",
                )?;
                Ok(statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        for account_id in pending {
            tracing::warn!(account_id, "finishing interrupted account removal");
            self.complete_account_removal(account_id).await?;
        }

        if !self.paths.calendar_db_file().exists() {
            return Ok(());
        }

        let valid_accounts = self
            .db
            .read(|conn| {
                let mut statement = conn.prepare("SELECT id FROM accounts")?;
                Ok(statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()?)
            })
            .await?;
        let calendar_accounts = self
            .calendar_db
            .read(|conn| {
                let mut statement = conn.prepare(CALENDAR_ROW_ACCOUNTS_SQL)?;
                Ok(statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        for account_id in calendar_accounts {
            if !valid_accounts.contains(&account_id) {
                tracing::warn!(account_id, "removing orphaned calendar account data");
                if let Err(error) = self.delete_calendar_passwords(account_id).await {
                    tracing::warn!(account_id, "orphaned calendar passwords stay: {error}");
                }
                self.purge_calendar_account(account_id).await?;
                self.files_db
                    .write(move |conn| {
                        conn.execute("DELETE FROM connections WHERE account_id=?1", [account_id])?;
                        Ok(())
                    })
                    .await?;
            }
        }
        let detached = self.detach_orphaned_calendar_message_links().await?;
        if detached > 0 {
            tracing::info!(detached, "detached orphaned calendar message links");
        }
        Ok(())
    }

    /// Remove what interrupted mail writes left behind: temporary files, and
    /// POP3 and imported originals nothing refers to because their
    /// transaction never committed. A POP3 session that stopped then never
    /// sent QUIT, so the server still has those messages, and an import can
    /// be run again. Runs before any account worker writes, so every file it
    /// finds is from an earlier run.
    ///
    /// Launch waits for the temporary files, returning how many went, and
    /// for the list of originals, which it has only where a writer was
    /// interrupted ([`mail_files`]). Finding the ones nothing refers to
    /// takes a read of every message, so that runs behind launch, on a
    /// connection of its own that sees the store as it is now.
    async fn remove_interrupted_mail_files(&self) -> Result<usize> {
        let (removed, unreferenced) = self.interrupted_mail_files().await?;
        if let Some(unreferenced) = unreferenced {
            tokio::spawn(unreferenced);
        }
        Ok(removed)
    }

    /// The first part of [`Self::remove_interrupted_mail_files`], which
    /// launch waits for, and the part to run behind it, if any.
    async fn interrupted_mail_files(
        &self,
    ) -> Result<(usize, Option<futures::future::BoxFuture<'static, ()>>)> {
        let mut interrupted = mail_files::interrupted(&self.paths, |name| {
            DURABLE_ORIGINAL_SUFFIXES
                .iter()
                .any(|suffix| name.ends_with(suffix))
        })
        .await?;
        let removed = interrupted.removed;
        let originals = std::mem::take(&mut interrupted.originals);
        if originals.is_empty() {
            interrupted.settled().await;
            return Ok((removed, None));
        }
        let store = db::pinned_reader(&self.paths.db_file());
        let unreferenced = async move {
            let removed = match store {
                Ok(store) => remove_unreferenced_originals(store, originals).await,
                Err(error) => Err(error),
            };
            match removed {
                Ok(removed) => {
                    if removed > 0 {
                        tracing::info!(removed, "removed originals of interrupted mail writes");
                    }
                    interrupted.settled().await;
                }
                // The folders are read again at the next launch.
                Err(error) => {
                    tracing::warn!("removing originals of interrupted mail writes: {error}");
                }
            }
        };
        Ok((removed, Some(Box::pin(unreferenced))))
    }

    async fn cleanup_orphaned_draft_files(&self) -> Result<usize> {
        let (stale_paths, referenced_paths) = self
            .db
            .write(|conn| {
                let stale_paths = {
                    let mut statement = conn.prepare(STALE_DRAFT_ATTACHMENTS_SQL)?;
                    statement
                        .query_map([], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                let referenced_paths = {
                    let mut statement = conn.prepare("SELECT file_path FROM draft_attachments")?;
                    statement
                        .query_map([], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                Ok((stale_paths, referenced_paths))
            })
            .await?;

        let root = self.paths.draft_attachments_dir();
        let mut removed = 0usize;
        for path in stale_paths {
            if std::path::Path::new(&path).exists() {
                remove_staged_attachment(&root, &path).await;
                removed += 1;
            }
        }
        let Ok(canonical_root) = tokio::fs::canonicalize(&root).await else {
            return Ok(removed);
        };
        let mut referenced = HashSet::new();
        for path in referenced_paths {
            if let Ok(path) = tokio::fs::canonicalize(path).await
                && path.starts_with(&canonical_root)
            {
                referenced.insert(path);
            }
        }

        let mut directories = tokio::fs::read_dir(&canonical_root).await?;
        while let Some(directory) = directories.next_entry().await? {
            let file_type = directory.file_type().await?;
            if !file_type.is_dir() || file_type.is_symlink() {
                continue;
            }
            let mut entries = tokio::fs::read_dir(directory.path()).await?;
            while let Some(entry) = entries.next_entry().await? {
                let file_type = entry.file_type().await?;
                if !file_type.is_file() && !file_type.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let is_referenced = tokio::fs::canonicalize(&path)
                    .await
                    .is_ok_and(|path| referenced.contains(&path));
                if !is_referenced && tokio::fs::remove_file(path).await.is_ok() {
                    removed += 1;
                }
            }
            let _ = tokio::fs::remove_dir(directory.path()).await;
        }
        Ok(removed)
    }

    pub async fn remove_account(&self, account_id: i64) -> Result<()> {
        // Shared mailboxes open with the account's sign-in, so they go with
        // it, first, so that none is left without one.
        let shared = self
            .db
            .read(
                move |conn| match repo::accounts::get_config(conn, account_id)? {
                    Some(config) => repo::accounts::shared_mailboxes_of(conn, &config),
                    None => Ok(Vec::new()),
                },
            )
            .await?;
        for mailbox in shared {
            self.remove_one_account(mailbox.id).await?;
        }
        self.remove_one_account(account_id).await
    }

    /// [`Core::remove_account`] for the one account.
    async fn remove_one_account(&self, account_id: i64) -> Result<()> {
        let created_at = chrono::Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO cross_store_operations (kind, account_id, created_at)
                     VALUES ('remove_account', ?1, ?2)
                     ON CONFLICT(kind, account_id) DO NOTHING",
                    rusqlite::params![account_id, created_at],
                )?;
                Ok(())
            })
            .await?;
        self.complete_account_removal(account_id).await
    }

    /// The stores whose files SQLite has called damaged since the app
    /// started, each with SQLite's words for it.
    /// [`CoreEvent::StoreDamaged`] tells of each as it is found.
    pub fn damaged_stores(&self) -> Vec<(db::StoreKind, String)> {
        [
            (&self.db, db::StoreKind::Mail),
            (&self.calendar_db, db::StoreKind::Calendar),
            (&self.files_db, db::StoreKind::Files),
        ]
        .into_iter()
        .filter_map(|(store, kind)| Some((kind, store.damage()?)))
        .collect()
    }

    /// Remove the damaged files that rebuilds keep beside the stores
    /// ([`db::repair`]): what the user removes from the app does not stay on
    /// the device in them.
    async fn forget_damaged_stores(&self) -> Result<()> {
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || {
            for store in [
                paths.db_file(),
                paths.calendar_db_file(),
                paths.files_db_file(),
            ] {
                db::repair::forget_damaged(&store)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?
    }

    fn store(&self, store: db::StoreKind) -> &Db {
        match store {
            db::StoreKind::Mail => &self.db,
            db::StoreKind::Calendar => &self.calendar_db,
            db::StoreKind::Files => &self.files_db,
        }
    }

    /// Rebuild the file of a store SQLite called damaged from what can be
    /// read of it ([`db::repair`]): whole, with every row of every table, or
    /// not at all. The store's work waits meanwhile and then goes on with
    /// the store as the rebuild left it. A store that was rebuilt whole
    /// tells of new damage as it told of the first
    /// ([`CoreEvent::StoreDamaged`]).
    pub async fn repair_store(&self, store: db::StoreKind) -> Result<db::repair::Rebuild> {
        let outcome = self.store(store).rebuild().await?;
        if let db::repair::Rebuild::Whole(rebuilt) = &outcome {
            if rebuilt.attachment_text_lost {
                let core = self.clone();
                tokio::spawn(async move { core.take_attachment_text_again().await });
            }
            // What the screens could not read of the store, they read again.
            match store {
                db::StoreKind::Mail => {
                    self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
                    self.bus.emit(CoreEvent::ContactsUpdated { account_id: 0 });
                }
                db::StoreKind::Calendar => {
                    self.bus.emit(CoreEvent::CalendarUpdated { account_id: 0 });
                }
                // The files screens read their store as they open.
                db::StoreKind::Files => {}
            }
        }
        Ok(outcome)
    }

    /// How far [`Core::repair_store`] has got with `store`, from 0 to 1.
    /// `None` while none runs.
    pub fn repair_progress(&self, store: db::StoreKind) -> Option<f32> {
        self.store(store).rebuild_progress()
    }

    /// Take the text of the attachment files on this device for the search
    /// again, after a rebuild of the mail store that could not read it
    /// ([`db::repair::Rebuilt::attachment_text_lost`]).
    pub async fn take_attachment_text_again(&self) {
        match self.index_cached_attachment_text(None).await {
            Ok(files) => tracing::info!(files, "took the text of attachment files again"),
            Err(error) => tracing::warn!(%error, "taking the text of attachment files again"),
        }
    }

    /// Remove every user-owned record and secret while keeping the live
    /// database connections usable. This is the in-app equivalent of a fresh
    /// profile; it deliberately does not touch anything on provider servers.
    pub async fn delete_all_local_data(&self) -> Result<()> {
        // Leave Flectar Mail Sync first: deleting accounts, templates and
        // settings while it runs would delete them on every device.
        if let Err(error) = self.device_sync_leave_for_reset().await {
            tracing::warn!(%error, "could not turn Flectar Mail Sync off");
        }
        let account_ids = self
            .db
            .read(|conn| {
                let mut statement = conn.prepare("SELECT id FROM accounts ORDER BY id")?;
                Ok(statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;

        for account_id in account_ids {
            self.remove_account(account_id).await?;
        }

        // Account cascades remove mail/folders/actions. These tables also hold
        // profile-level data, so clear them explicitly for a genuine reset,
        // blocked senders, large-file servers not tied to an account (their
        // passwords go with account 0's below) and what agents did among them.
        self.db
            .write(|conn| {
                conn.execute_batch(
                    "DELETE FROM contact_entries;
                     DELETE FROM contacts;
                     DELETE FROM snippets;
                     DELETE FROM route_cache;
                     DELETE FROM ai_usage_events;
                     DELETE FROM blocked_senders;
                     DELETE FROM link_services;
                     DELETE FROM agent_activity;
                     DELETE FROM app_settings;",
                )?;
                Ok(())
            })
            .await?;
        self.calendar_db
            .write(|conn| {
                conn.execute_batch(
                    "DELETE FROM pending_actions;
                     DELETE FROM calendar_reminders;
                     DELETE FROM calendar_events;
                     DELETE FROM message_calendars;
                     DELETE FROM calendars;
                     DELETE FROM calendar_connections;",
                )?;
                Ok(())
            })
            .await?;

        self.files_db
            .write(|c| {
                c.execute("DELETE FROM connections", [])?;
                Ok(())
            })
            .await?;
        self.forget_damaged_stores().await?;
        // Account id 0 owns app-level secrets such as the optional AI key.
        credentials::delete_all_async(self.credentials.clone(), 0).await?;
        // Connections go back to the default proxy setting.
        self.load_proxy_settings().await?;
        let _ = tokio::fs::remove_dir_all(self.paths.draft_attachments_dir()).await;
        let _ = tokio::fs::remove_dir_all(self.paths.models_dir()).await;
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        self.bus.emit(CoreEvent::CalendarUpdated { account_id: 0 });
        Ok(())
    }

    /// Export coherent, integrity-checked copies of all three SQLite stores plus a
    /// versioned manifest. Credentials remain in the platform keyring and are
    /// intentionally outside this database snapshot.
    pub async fn create_database_snapshot(
        &self,
        destination: std::path::PathBuf,
    ) -> Result<DatabaseSnapshotManifest> {
        self.check_export_destination(&destination).await?;
        let _files_guard = self.file_work_lock.lock().await;
        db::snapshot::create(
            &self.db,
            &self.calendar_db,
            &self.files_db,
            Some(self.paths.data_dir.join("file_transfers")),
            &destination,
        )
        .await
    }

    /// Exports go outside the app's own directories, where nothing the app
    /// cleans up can take them away, and never replace an earlier export.
    async fn check_export_destination(&self, destination: &std::path::Path) -> Result<()> {
        let parent = destination
            .parent()
            .ok_or_else(|| CoreError::Other("the destination has no parent directory".into()))?;
        let canonical_parent = tokio::fs::canonicalize(parent).await.map_err(|error| {
            CoreError::Other(format!(
                "resolving the destination {}: {error}",
                parent.display()
            ))
        })?;
        let data_dir = tokio::fs::canonicalize(&self.paths.data_dir).await?;
        let cache_dir = tokio::fs::canonicalize(&self.paths.cache_dir).await?;
        if canonical_parent.starts_with(&data_dir) || canonical_parent.starts_with(&cache_dir) {
            return Err(CoreError::Other(
                "exports must go outside the application data and cache directories".into(),
            ));
        }
        if tokio::fs::try_exists(destination).await? {
            return Err(CoreError::Other(format!(
                "{} already exists",
                destination.display()
            )));
        }
        Ok(())
    }

    /// Write the mail of a POP3 account, or the mail kept on this device, to
    /// a new directory as one mbox file per folder, so mail that exists only
    /// here can be kept before it is removed. The directory must not exist
    /// yet.
    pub async fn export_account_mail(
        &self,
        account_id: i64,
        destination: std::path::PathBuf,
    ) -> Result<MailExport> {
        match self.account_protocol(account_id).await? {
            MailProtocol::Pop3 | MailProtocol::Local => {}
            MailProtocol::Gmail
            | MailProtocol::Imap
            | MailProtocol::Jmap
            | MailProtocol::Exchange => {
                return Err(CoreError::Other(
                    "only POP3 accounts and mail kept on this device are here alone".into(),
                ));
            }
        }
        self.check_export_destination(&destination).await?;
        let staging = crate::file_io::staging_directory(&destination)?;
        tokio::fs::create_dir(&staging).await?;
        let result = async {
            crate::file_io::restrict_permissions(&staging, &[])?;
            let export = self.write_mail_export(account_id, &staging).await?;
            crate::file_io::publish_directory(&staging, &destination)?;
            Ok(export)
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&staging).await;
        }
        result
    }

    async fn write_mail_export(
        &self,
        account_id: i64,
        directory: &std::path::Path,
    ) -> Result<MailExport> {
        use tokio::io::AsyncWriteExt;
        let folders = self
            .db
            .read(move |conn| repo::folders::list(conn, Some(account_id)))
            .await?;
        let layout = mbox::layout(
            folders
                .iter()
                .map(|folder| (folder.id, folder.path.as_str())),
        );
        let mut export = MailExport::default();
        for (folder_id, file) in layout {
            let messages = self
                .db
                .read(move |conn| repo::messages::in_folder_for_export(conn, folder_id))
                .await?;
            if messages.is_empty() {
                continue;
            }
            // A subfolder's file goes into a folder named like its folder's.
            let mut parent = directory.to_owned();
            for level in file
                .parent()
                .into_iter()
                .flat_map(std::path::Path::components)
            {
                parent.push(level);
                if !tokio::fs::try_exists(&parent).await? {
                    tokio::fs::create_dir(&parent).await?;
                    crate::file_io::restrict_permissions(&parent, &[])?;
                }
            }
            let path = directory.join(&file);
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await?;
            for message in messages {
                let original = match &message.raw_path {
                    Some(raw_path) => self
                        .read_original(
                            account_id,
                            message.id,
                            raw_path,
                            MAX_CACHED_MESSAGE_BYTES,
                            "exported message",
                        )
                        .await
                        .inspect_err(|error| {
                            tracing::warn!(message_id = message.id, %error, "message left out of a mail export");
                        })
                        .ok(),
                    None if message.is_draft => Some(self.draft_message(message.id).await?),
                    None => None,
                };
                let Some(original) = original else {
                    export.missing += 1;
                    continue;
                };
                file.write_all(mbox::separator(&message.from, message.date).as_bytes())
                    .await?;
                file.write_all(&mbox::entry(&original, message.is_read, message.is_starred))
                    .await?;
                export.messages += 1;
            }
            // The account may be removed right after its export.
            file.sync_all().await?;
            crate::file_io::restrict_permissions(&parent, &[&path])?;
            export.folders += 1;
        }
        Ok(export)
    }

    /// A draft as a message file. Drafts have no original until they are
    /// sent.
    async fn draft_message(&self, draft_id: i64) -> Result<Vec<u8>> {
        let (detail, bcc, staged) = self
            .db
            .read(move |conn| {
                let detail = repo::messages::detail(conn, draft_id)?;
                let bcc: String = conn.query_row(
                    "SELECT bcc_json FROM messages WHERE id = ?1",
                    [draft_id],
                    |row| row.get(0),
                )?;
                let mut statement = conn.prepare(
                    "SELECT file_path, filename, mime_type
                     FROM draft_attachments WHERE draft_id = ?1",
                )?;
                let staged = statement
                    .query_map([draft_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((detail, serde_json::from_str::<Vec<Address>>(&bcc)?, staged))
            })
            .await?;
        // Like sending, only ever read files from the app's own staging area.
        let staging_root = tokio::fs::canonicalize(self.paths.draft_attachments_dir())
            .await
            .ok();
        let mut attachments = Vec::new();
        let mut budget = MAX_DRAFT_ATTACHMENT_BYTES;
        for (path, filename, mime_type) in staged {
            let path = tokio::fs::canonicalize(&path).await?;
            if !staging_root
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
            {
                return Err(CoreError::Other(format!(
                    "attachment {filename}: refusing to read a file outside the staging area"
                )));
            }
            let bytes = crate::file_io::read(&path, budget, "draft attachment").await?;
            budget -= bytes.len();
            attachments.push(crate::mime::OutgoingAttachment {
                mime_type: mime_type
                    .unwrap_or_else(|| crate::queue::mime_guess_from_name(&filename)),
                filename,
                bytes,
            });
        }
        let domain = detail
            .from
            .email
            .split('@')
            .nth(1)
            .unwrap_or("localhost")
            .to_owned();
        let (receipt_to, importance) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::messages::receipt_to(conn, draft_id)?,
                    repo::messages::importance(conn, draft_id)?,
                ))
            })
            .await?;
        let (_, raw) = crate::mime::build_message_owned(crate::mime::OutgoingMessage {
            from: detail.from.clone(),
            reply_to: None,
            to: &detail.to,
            cc: &detail.cc,
            bcc: &bcc,
            subject: &detail.subject,
            body_text: detail.text_body.as_deref().unwrap_or(""),
            body_html: detail.html_body.as_deref(),
            in_reply_to: None,
            references: &[],
            message_id: None,
            message_id_domain: &domain,
            attachments,
            receipt_to: &receipt_to,
            importance,
        })?;
        Ok(raw)
    }

    /// Checks these accounts for new mail now, or every account with `None`,
    /// and waits until each has finished its Inbox pass. The accounts sync in
    /// parallel. Accounts without a running worker, such as one still waiting
    /// for its sign-in, are skipped; it is an error only when none of the
    /// requested accounts has one.
    pub async fn sync_accounts(&self, account_ids: Option<&[i64]>) -> Result<()> {
        // Diagnostics name the account when there is exactly one.
        let account_id = match account_ids {
            Some([id]) => Some(*id),
            _ => None,
        };
        events::sync_diagnostic("refresh", account_id, "requested");
        let receivers = {
            let handles = self.handles.read().await;
            match account_ids {
                Some(ids) => {
                    let receivers = ids
                        .iter()
                        .filter_map(|id| handles.get(id))
                        .map(AccountHandle::sync_now)
                        .collect::<Vec<_>>();
                    if let (true, Some(id)) = (receivers.is_empty(), ids.first()) {
                        return Err(CoreError::NotFound(format!("account {id}")));
                    }
                    receivers
                }
                None => handles.values().map(AccountHandle::sync_now).collect(),
            }
        };
        if receivers.is_empty() {
            events::sync_diagnostic("refresh", account_id, "no_workers");
        }
        for receiver in receivers {
            let result =
                match tokio::time::timeout(std::time::Duration::from_secs(45), receiver).await {
                    Err(_) => {
                        events::sync_diagnostic("refresh", account_id, "timeout");
                        return Err(CoreError::Other("Inbox sync timed out".into()));
                    }
                    Ok(Err(_)) => {
                        events::sync_diagnostic("refresh", account_id, "worker_stopped");
                        return Err(CoreError::Other("sync actor stopped".into()));
                    }
                    Ok(Ok(result)) => result,
                };
            if let Err(error) = result {
                events::sync_diagnostic("refresh", account_id, "worker_error");
                return Err(CoreError::Other(error));
            }
        }
        events::sync_diagnostic("refresh", account_id, "complete");
        Ok(())
    }

    pub async fn get_sync_status(&self) -> Result<Vec<SyncStatus>> {
        let accounts = self.db.read(|conn| repo::accounts::list(conn)).await?;
        let mut statuses = Vec::with_capacity(accounts.len());
        for account in accounts {
            statuses.push(sync::engine::status_for_account(&self.db, account.id).await?);
        }
        Ok(statuses)
    }

    pub async fn list_threads(
        &self,
        view: View,
        split_id: Option<i64>,
        account_id: Option<i64>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
        page: impl Into<ThreadPageRequest>,
    ) -> Result<ThreadPage> {
        self.list_threads_where(
            view,
            split_id,
            account_id,
            None,
            label_id,
            folder_id,
            page.into(),
        )
        .await
    }

    /// `list_threads` across a set of accounts, such as a mail profile's,
    /// instead of one account or all of them. An empty set lists nothing.
    pub async fn list_threads_for_accounts(
        &self,
        view: View,
        split_id: Option<i64>,
        account_ids: Vec<i64>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
        page: impl Into<ThreadPageRequest>,
    ) -> Result<ThreadPage> {
        self.list_threads_where(
            view,
            split_id,
            None,
            Some(account_ids),
            label_id,
            folder_id,
            page.into(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn list_threads_where(
        &self,
        view: View,
        split_id: Option<i64>,
        account_id: Option<i64>,
        account_ids: Option<Vec<i64>>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
        page: ThreadPageRequest,
    ) -> Result<ThreadPage> {
        let ThreadPageRequest {
            cursor,
            limit,
            order,
        } = page;
        let tab = self.tab_filter(split_id, label_id).await?;
        self.db
            .read(move |conn| {
                repo::threads::list(
                    conn,
                    &repo::threads::ListArgs {
                        view,
                        tab,
                        account_id,
                        account_ids,
                        folder_id,
                        cursor,
                        limit: limit.clamp(1, 200),
                        order,
                    },
                )
            })
            .await
    }

    /// One page of the message timeline: `list_threads` for mail lists that
    /// show each message on its own instead of grouping conversations.
    pub async fn list_messages(
        &self,
        view: View,
        split_id: Option<i64>,
        account_id: Option<i64>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
        page: MessagePageRequest,
    ) -> Result<MessagePage> {
        self.list_messages_where(view, split_id, account_id, None, label_id, folder_id, page)
            .await
    }

    /// `list_messages` across a set of accounts, such as a mail profile's. An
    /// empty set lists nothing.
    pub async fn list_messages_for_accounts(
        &self,
        view: View,
        split_id: Option<i64>,
        account_ids: Vec<i64>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
        page: MessagePageRequest,
    ) -> Result<MessagePage> {
        self.list_messages_where(
            view,
            split_id,
            None,
            Some(account_ids),
            label_id,
            folder_id,
            page,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn list_messages_where(
        &self,
        view: View,
        split_id: Option<i64>,
        account_id: Option<i64>,
        account_ids: Option<Vec<i64>>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
        page: MessagePageRequest,
    ) -> Result<MessagePage> {
        let MessagePageRequest {
            cursor,
            limit,
            order,
        } = page;
        let tab = self.tab_filter(split_id, label_id).await?;
        self.db
            .read(move |conn| {
                repo::threads::list_messages(
                    conn,
                    &repo::threads::ListArgs {
                        view,
                        tab,
                        account_id,
                        account_ids,
                        folder_id,
                        cursor: None,
                        limit: limit.clamp(1, 200),
                        order,
                    },
                    cursor,
                )
            })
            .await
    }

    /// The inbox tab or label a list is narrowed to. A category label filters
    /// to its single resolved tab; a manual label is a cross-cutting filter.
    /// Split conventions: -1 = Important, -2 = Other, positive ids = custom
    /// split tabs.
    async fn tab_filter(
        &self,
        split_id: Option<i64>,
        label_id: Option<i64>,
    ) -> Result<Option<repo::threads::TabFilter>> {
        use repo::threads::TabFilter;
        Ok(if let Some(lid) = label_id {
            let is_auto = self
                .db
                .read(move |conn| Ok(repo::labels::get(conn, lid)?.map(|l| l.is_auto)))
                .await?
                .unwrap_or(false);
            Some(if is_auto {
                TabFilter::AutoLabel(lid)
            } else {
                TabFilter::ManualLabel(lid)
            })
        } else {
            match split_id {
                Some(-1) => Some(TabFilter::Important),
                Some(-2) => Some(TabFilter::Other),
                _ => None,
            }
        })
    }

    /// Exact count for the standard mailbox/folder scopes used by native
    /// shells. This shares the list query's predicates but executes one scalar
    /// SQL query instead of fetching every summary through cursor pagination.
    pub async fn count_threads(
        &self,
        view: View,
        account_id: Option<i64>,
        folder_id: Option<i64>,
    ) -> Result<usize> {
        self.count_threads_filtered(view, None, account_id, None, folder_id)
            .await
    }

    /// Exact count for any native sidebar scope, including Important/Other
    /// and manual or automatic labels.
    pub async fn count_threads_filtered(
        &self,
        view: View,
        split_id: Option<i64>,
        account_id: Option<i64>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
    ) -> Result<usize> {
        use repo::threads::TabFilter;
        let tab = if let Some(label_id) = label_id {
            let is_auto = self
                .db
                .read(move |conn| Ok(repo::labels::get(conn, label_id)?.map(|l| l.is_auto)))
                .await?
                .unwrap_or(false);
            Some(if is_auto {
                TabFilter::AutoLabel(label_id)
            } else {
                TabFilter::ManualLabel(label_id)
            })
        } else {
            match split_id {
                Some(-1) => Some(TabFilter::Important),
                Some(-2) => Some(TabFilter::Other),
                _ => None,
            }
        };
        self.db
            .read(move |conn| {
                repo::threads::count(
                    conn,
                    &repo::threads::ListArgs {
                        view,
                        tab,
                        account_id,
                        account_ids: None,
                        folder_id,
                        cursor: None,
                        limit: 1,
                        order: ListOrder::NewestFirst,
                    },
                )
            })
            .await
    }

    /// Load only the message displayed by a single-message thread preview.
    /// Conversation consumers can still request the complete thread separately.
    pub async fn get_latest_thread_body(&self, thread_id: i64) -> Result<MessageDetail> {
        let id = self
            .db
            .read(move |conn| repo::messages::latest_in_thread(conn, thread_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("thread {thread_id}")))?;
        self.load_body(id, Some(thread_id), InlineImageLimits::READER, true)
            .await
    }

    pub async fn get_thread(&self, thread_id: i64) -> Result<ThreadDetail> {
        let t0 = std::time::Instant::now();
        let mut detail = self
            .db
            .read(move |conn| {
                let thread = repo::threads::get_summary(conn, thread_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("thread {thread_id}")))?;
                let mut messages = repo::messages::list_for_thread(conn, thread_id)?;
                repo::messages::show_messages_inside(conn, &mut messages)?;
                Ok(ThreadDetail { thread, messages })
            })
            .await?;
        let t_db = t0.elapsed();
        // Resolve embedded cid: images to data: URIs for the native HTML
        // renderer, which cannot fetch cid: URLs. Batched: one DB read and one
        // encode pass for the whole thread.
        let pairs: Vec<(i64, String)> = detail
            .messages
            .iter_mut()
            .filter_map(|m| m.html_body.take().map(|h| (m.id, h)))
            .collect();
        let mut resolved = self.inline_cid_images_batch(thread_id, pairs).await;
        for m in &mut detail.messages {
            let shown = match resolved.remove(&m.id) {
                Some(drawn) => {
                    m.html_body = Some(drawn.html);
                    drawn.shown
                }
                None => HashSet::new(),
            };
            mark_shown_attachments(m, &shown);
        }
        self.show_draft_files(&mut detail.messages).await?;
        // A winmail.dat lists the files inside it, and an Outlook message
        // file the message it holds, the newest mail's first.
        self.unpack_on_open(
            detail
                .messages
                .iter()
                .rev()
                .flat_map(|message| &message.attachments),
        );
        let t_cid = t0.elapsed() - t_db;
        // Kick off priority fetches for unfetched bodies, newest first. The
        // conditional database claim in `request_body` deduplicates repeated
        // thread opens while the request is queued or in flight.
        for m in detail.messages.iter().rev() {
            if m.body_state == "none" {
                self.request_body(m.account_id, m.id).await;
            }
        }
        let html_bytes: usize = detail
            .messages
            .iter()
            .filter_map(|m| m.html_body.as_ref().map(String::len))
            .sum();
        tracing::debug!(
            "get_thread {thread_id}: {} msgs, {html_bytes}B html, db {t_db:?}, cid {t_cid:?}, total {:?}",
            detail.messages.len(),
            t0.elapsed()
        );
        Ok(detail)
    }

    /// One conversation's list row without loading its messages.
    pub async fn get_thread_summary(&self, thread_id: i64) -> Result<Option<ThreadSummary>> {
        self.db
            .read(move |conn| repo::threads::get_summary(conn, thread_id))
            .await
    }

    /// One message's list row, even when it is outside the current mailbox.
    pub async fn get_message_summary(&self, message_id: i64) -> Result<Option<MessageSummary>> {
        self.db
            .read(move |conn| Ok(repo::threads::get_message_summaries(conn, &[message_id])?.pop()))
            .await
    }

    /// Load the lightweight message sequence for a conversation. Bodies,
    /// inline images, and attachment rows are deliberately omitted so a long
    /// thread can be opened without materializing every rich message.
    pub async fn get_thread_outline(&self, thread_id: i64) -> Result<ThreadDetail> {
        self.db
            .read(move |conn| {
                let thread = repo::threads::get_summary(conn, thread_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("thread {thread_id}")))?;
                let messages = repo::messages::list_outline_for_thread(conn, thread_id)?;
                Ok(ThreadDetail { thread, messages })
            })
            .await
    }

    async fn request_body(&self, account_id: i64, message_id: i64) {
        // Claim and send while the worker can't be replaced, so that a claim
        // either reaches the worker that runs or is released with the one
        // that stops (#1117). This holds the replacement lock, not the
        // workers' map, across the write: a replacement waiting for the map
        // would hold up every reader of it until the write ran. Claims queue
        // on the one database writer anyway, so this costs them nothing.
        let _swap = self.worker_swap_lock.lock().await;
        if !self.handles.read().await.contains_key(&account_id) {
            return;
        }
        let claimed = self
            .db
            .write(move |conn| repo::messages::begin_body_fetch(conn, message_id))
            .await
            .unwrap_or(false);
        if !claimed {
            return;
        }
        let sent = self
            .handles
            .read()
            .await
            .get(&account_id)
            .is_some_and(|handle| handle.send(SyncCmd::FetchBody { message_id }));
        if !sent {
            let _ = self
                .db
                .write(move |conn| repo::messages::cancel_body_fetch(conn, message_id))
                .await;
        }
    }

    /// A message to read, with the images its body shows drawn in, each
    /// naming its attachment for the reader's menu.
    pub async fn get_body(&self, message_id: i64) -> Result<MessageDetail> {
        self.load_body(message_id, None, InlineImageLimits::READER, true)
            .await
    }

    /// A message to reply to, forward or edit as new: as [`Self::get_body`],
    /// but its images name no attachment, since what it carries goes out,
    /// and its body as it was written. A message it carries, or one an
    /// Outlook message file holds, goes along as that file, not in the text,
    /// as Thunderbird leaves attached messages out of what it quotes
    /// (`mail.reply_quote_inline`) (#257).
    pub async fn get_body_for_compose(&self, message_id: i64) -> Result<MessageDetail> {
        let mut detail = self
            .load_body(message_id, None, InlineImageLimits::QUOTE, false)
            .await?;
        if detail.reply_to.is_empty() {
            detail.reply_to = self.kept_reply_to(message_id).await?;
        }
        Ok(detail)
    }

    /// The Reply-To of the original kept on this device, stored for the
    /// message: mail stored before Reply-To was kept has none in its row.
    /// Empty when there is no original, or it names none.
    async fn kept_reply_to(&self, message_id: i64) -> Result<Vec<Address>> {
        let Some(raw_path) = self
            .db
            .read(move |conn| {
                Ok(repo::messages::get_row(conn, message_id)?.and_then(|row| row.raw_path))
            })
            .await?
        else {
            return Ok(Vec::new());
        };
        let Ok(raw) =
            crate::file_io::read_headers(&raw_path, MAX_CACHED_HEADER_BYTES, "cached headers")
                .await
        else {
            return Ok(Vec::new());
        };
        let Ok(headers) = crate::mime::parse_header_block(&raw) else {
            return Ok(Vec::new());
        };
        let reply_to = headers.reply_to;
        if !reply_to.is_empty() {
            let stored = reply_to.clone();
            // Keeping it saves reading the original next time. The reply
            // answers it either way.
            if let Err(error) = self
                .db
                .write(move |conn| repo::messages::fill_reply_to(conn, message_id, &stored))
                .await
            {
                tracing::warn!(message_id, %error, "could not keep the Reply-To read from the original");
            }
        }
        Ok(reply_to)
    }

    /// Read a kept body again when it was read before the body showed the
    /// messages a message carries (#455): from the original kept on this
    /// device, or else from the server, while the kept body still shows.
    /// Mail with neither keeps the body it has.
    async fn read_body_again(&self, message_id: i64) {
        let Ok(Some((account_id, raw_path))) = self
            .db
            .read(move |conn| repo::messages::body_to_read_again(conn, message_id))
            .await
        else {
            return;
        };
        if let Some(raw_path) = raw_path {
            match self
                .read_original(
                    account_id,
                    message_id,
                    &raw_path,
                    MAX_CACHED_MESSAGE_BYTES,
                    "cached message",
                )
                .await
            {
                Ok(raw) => {
                    let parsed = crate::sync::ingest::parse_or_text(&raw);
                    let stored = self
                        .db
                        .write(move |conn| {
                            let tx = conn.transaction()?;
                            let mut thread_ids = crate::sync::ingest::store_body(
                                &tx, message_id, &raw_path, &parsed,
                            )?;
                            repo::messages::body_read_again(&tx, message_id)?;
                            if let Some(thread_id) = repo::messages::get_row(&tx, message_id)?
                                .and_then(|row| row.thread_id)
                            {
                                repo::threads::recompute(&tx, thread_id)?;
                                if !thread_ids.contains(&thread_id) {
                                    thread_ids.push(thread_id);
                                }
                            }
                            tx.commit()?;
                            Ok(thread_ids)
                        })
                        .await;
                    match stored {
                        Ok(thread_ids) => self.bus.emit(CoreEvent::MailUpdated { thread_ids }),
                        Err(error) => {
                            tracing::warn!(message_id, %error, "could not read a kept body again");
                        }
                    }
                    return;
                }
                Err(error) => {
                    tracing::debug!(message_id, %error, "the original of a kept body is unavailable");
                }
            }
        }
        let protocol = self.account_protocol(account_id).await;
        let result = self
            .db
            .write(move |conn| match protocol {
                Ok(MailProtocol::Imap | MailProtocol::Gmail | MailProtocol::Jmap) => {
                    repo::messages::fetch_body_again(conn, message_id)
                }
                _ => repo::messages::body_read_again(conn, message_id),
            })
            .await;
        if let Err(error) = result {
            tracing::warn!(message_id, %error, "could not ask for a kept body again");
        }
    }

    /// `as_shown` is whether its body is as the reader shows it, with the
    /// messages it carries and those inside its Outlook message files below
    /// its text, or as it was written (#257).
    async fn load_body(
        &self,
        message_id: i64,
        preview_thread: Option<i64>,
        limits: InlineImageLimits,
        as_shown: bool,
    ) -> Result<MessageDetail> {
        self.read_body_again(message_id).await;
        let (mut detail, cached_raw_path) = self
            .db
            .read(move |conn| {
                let mut detail = repo::messages::detail(conn, message_id)?;
                if as_shown {
                    repo::messages::show_messages_inside(conn, std::slice::from_mut(&mut detail))?;
                } else if let Some(written) = repo::messages::written_body(conn, message_id)? {
                    detail.text_body = written.text;
                    detail.html_body = written.html;
                }
                let cached_raw_path = if detail.sender_verification.is_verified() {
                    None
                } else {
                    repo::messages::get_row(conn, message_id)?.and_then(|row| row.raw_path)
                };
                Ok((detail, cached_raw_path))
            })
            .await?;
        // Previously downloaded messages may already have raw headers on disk.
        // Recover receiver-stamped sender authentication lazily when opened
        // instead of forcing a mailbox-wide header re-download.
        if let Some(raw_path) = cached_raw_path
            && let Ok(raw) =
                crate::file_io::read_headers(raw_path, MAX_CACHED_HEADER_BYTES, "cached headers")
                    .await
            && let Ok(headers) = crate::mime::parse_header_block(&raw)
            && headers.sender_verification.is_verified()
        {
            let verification = self
                .db
                .write(move |conn| {
                    let verification = repo::messages::vouched_for_message(
                        conn,
                        message_id,
                        headers.sender_verification,
                    )?;
                    repo::messages::set_sender_verification(conn, message_id, verification)?;
                    Ok(verification)
                })
                .await?;
            detail.sender_verification = verification;
        }
        if detail.body_state == "none" {
            self.request_body(detail.account_id, message_id).await;
        }
        let mut shown = HashSet::new();
        if let Some(html) = detail.html_body.take() {
            let drawn = if let Some(thread_id) = preview_thread {
                // Render cached content immediately; missing inline attachments
                // arrive through MailUpdated instead of delaying text on network I/O.
                self.inline_cid_images_batch(thread_id, vec![(message_id, html)])
                    .await
                    .remove(&message_id)
            } else {
                Some(self.inline_cid_images(message_id, html, limits).await)
            };
            if let Some(drawn) = drawn {
                detail.html_body = Some(drawn.html);
                shown = drawn.shown;
            }
        }
        mark_shown_attachments(&mut detail, &shown);
        self.show_draft_files(std::slice::from_mut(&mut detail))
            .await?;
        // A winmail.dat lists the files inside it, and an Outlook message
        // file the message it holds.
        self.unpack_on_open(detail.attachments.iter());
        Ok(detail)
    }

    /// The stored message of `account_id` with this RFC Message-ID (with or
    /// without angle brackets), so a mailto link's In-Reply-To can thread the
    /// reply it starts.
    pub async fn message_by_header_id(
        &self,
        account_id: i64,
        message_id: &str,
    ) -> Result<Option<i64>> {
        let message_id = message_id.trim().trim_matches(['<', '>']).to_owned();
        if message_id.is_empty() {
            return Ok(None);
        }
        self.db
            .read(move |conn| {
                Ok(repo::messages::by_message_id(conn, account_id, &message_id)?.map(|row| row.id))
            })
            .await
    }

    /// What an event made from this message starts with: its title, people,
    /// notes and a link back to it (#260).
    pub async fn event_from_message(&self, message_id: i64) -> Result<EventFromMessage> {
        self.db
            .read(move |conn| {
                let detail = repo::messages::detail(conn, message_id)?;
                let (header_id, automated): (Option<String>, bool) = conn.query_row(
                    "SELECT message_id, is_automated FROM messages WHERE id = ?1",
                    [message_id],
                    |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
                )?;
                let own = repo::sender_identities::own_addresses_of_all(conn)?;
                Ok(event_from(&detail, header_id.as_deref(), automated, &own))
            })
            .await
    }

    /// The stored message a `mid:` link names: in `account_id`, the event's
    /// account, first, then in the other accounts.
    pub async fn message_for_link(
        &self,
        link: &str,
        account_id: i64,
    ) -> Result<Option<LinkedMessage>> {
        let Some(header_id) = mid_url::message_id(link) else {
            return Ok(None);
        };
        self.db
            .read(move |conn| {
                let mut accounts = repo::accounts::list(conn)?
                    .into_iter()
                    .map(|account| account.id)
                    .collect::<Vec<_>>();
                accounts.sort_by_key(|id| *id != account_id);
                for id in accounts {
                    if let Some(row) = repo::messages::by_message_id(conn, id, &header_id)?
                        && let Some(thread_id) = row.thread_id
                    {
                        return Ok(Some(LinkedMessage {
                            account_id: row.account_id,
                            thread_id,
                            message_id: row.id,
                        }));
                    }
                }
                Ok(None)
            })
            .await
    }

    /// Newest message of `thread_id` that can be unsubscribed from, or None
    /// when the thread genuinely offers no list unsubscribe.
    ///
    /// The stored column alone is not enough to answer this: mail synced before
    /// List-Unsubscribe joined the IMAP header fetch has NULL there even when
    /// the cached raw message carries the header. So on a miss, re-read the
    /// raws we already have on disk (newest first) and persist the first header
    /// found, rather than telling the user there is no unsubscribe link.
    pub async fn thread_unsubscribe_message(&self, thread_id: i64) -> Result<Option<i64>> {
        if let Some(id) = self
            .db
            .read(move |conn| repo::messages::thread_unsubscribe_message(conn, thread_id))
            .await?
        {
            return Ok(Some(id));
        }
        let candidates = self
            .db
            .read(move |conn| repo::messages::thread_unsubscribe_candidates(conn, thread_id))
            .await?;
        for (id, raw_path) in candidates {
            let Ok(raw) =
                crate::file_io::read_headers(&raw_path, MAX_CACHED_HEADER_BYTES, "cached headers")
                    .await
            else {
                continue;
            };
            let Ok(headers) = crate::mime::parse_header_block(&raw) else {
                continue;
            };
            if headers.list_unsubscribe.is_none() {
                continue;
            }
            self.db
                .write(move |conn| {
                    repo::messages::fill_list_headers(
                        conn,
                        id,
                        headers.list_unsubscribe.as_deref(),
                        headers.list_unsubscribe_post.as_deref(),
                        headers.list_id.as_deref(),
                    )
                })
                .await?;
            tracing::info!(
                message_id = id,
                thread_id,
                "recovered List-Unsubscribe from raw"
            );
            return Ok(Some(id));
        }
        Ok(None)
    }

    /// Answer the read receipt `message_id` asks for (RFC 8098): send it, or
    /// decline it. Either answer is final, and is recorded on the server
    /// where it keeps one ($MDNSent), so no other device asks again. Does
    /// nothing when the message asks for no receipt that may be answered, or
    /// was answered meanwhile. A receipt that needs the user's agreement
    /// isn't sent without it.
    pub async fn answer_read_receipt(&self, message_id: i64, answer: ReceiptAnswer) -> Result<()> {
        let answered = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let detail = repo::messages::detail(&tx, message_id)?;
                let Some(request) = detail.receipt_request else {
                    return Ok(None);
                };
                let (send, user_agreed) = match answer {
                    ReceiptAnswer::Send { user_agreed } => (true, user_agreed),
                    ReceiptAnswer::Decline => (false, false),
                };
                if send && !user_agreed && request.needs_confirmation {
                    return Err(CoreError::Other(
                        "this read receipt can only go with the user's agreement".into(),
                    ));
                }
                repo::messages::mark_receipt_handled(&tx, message_id)?;
                repo::actions::enqueue(
                    &tx,
                    detail.account_id,
                    "read_receipt",
                    Some(message_id),
                    Some(detail.thread_id),
                    &serde_json::json!({ "send": send, "userAgreed": user_agreed }),
                    None,
                )?;
                tx.commit()?;
                Ok(Some((detail.account_id, detail.thread_id)))
            })
            .await?;
        if let Some((account_id, thread_id)) = answered {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread_id],
            });
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(())
    }

    /// How the user can leave the list `message_id` came from, worked out
    /// before anything is sent so the app can ask first: RFC 2369 wants a
    /// chance to confirm, and RFC 8058 no POST without consent. None when
    /// the message names no usable way.
    pub async fn unsubscribe_offer(&self, message_id: i64) -> Result<Option<UnsubscribeOffer>> {
        let Some((detail, plan)) = self.unsubscribe_plan(message_id).await? else {
            return Ok(None);
        };
        Ok(Some(match plan {
            unsubscribe::UnsubscribePlan::OneClick { url } => UnsubscribeOffer::OneClick {
                host: url::Url::parse(&url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_default(),
            },
            unsubscribe::UnsubscribePlan::Mailto { to, subject, body } => {
                UnsubscribeOffer::Mailto {
                    from: self.unsubscribe_sender(&detail).await?,
                    to,
                    subject,
                    body,
                }
            }
            unsubscribe::UnsubscribePlan::Browser { url } => UnsubscribeOffer::Website { url },
        }))
    }

    /// Unsubscribe from the list a message came from, the way
    /// [`Self::unsubscribe_offer`] described: a signed RFC 8058 one-click
    /// POST, else the RFC 2369 mailto: request, sent like any other message,
    /// else the web page for the browser. The outcome states what actually
    /// happened so the UI can tell it honestly.
    pub async fn unsubscribe_message(&self, message_id: i64) -> Result<UnsubscribeOutcome> {
        let (detail, plan) = self
            .unsubscribe_plan(message_id)
            .await?
            .ok_or_else(|| CoreError::NotFound("message names no way to unsubscribe".into()))?;
        match plan {
            unsubscribe::UnsubscribePlan::OneClick { url } => {
                match unsubscribe::post_one_click(&url).await {
                    Ok(()) => {
                        tracing::info!(message_id, %url, "one-click unsubscribe accepted");
                        Ok(UnsubscribeOutcome::OneClick)
                    }
                    // The endpoint exists but didn't take the POST (blocked
                    // bots, expired token, outage): let the user finish there.
                    Err(e) => {
                        tracing::warn!(message_id, %url, error = %e, "one-click unsubscribe failed; deferring to browser");
                        Ok(UnsubscribeOutcome::NeedsBrowser { url })
                    }
                }
            }
            unsubscribe::UnsubscribePlan::Mailto { to, subject, body } => {
                let from = self.unsubscribe_sender(&detail).await?;
                // The normal send path: the account's own transport, a copy
                // in Sent, and on failure a draft the user can see.
                let draft_id = self
                    .save_draft(SaveDraftArgs {
                        draft_id: None,
                        account_id: detail.account_id,
                        from: Some(Address {
                            name: None,
                            email: from,
                        }),
                        to: vec![Address {
                            name: None,
                            email: to.clone(),
                        }],
                        cc: Vec::new(),
                        bcc: Vec::new(),
                        subject,
                        body_text: body,
                        body_html: None,
                        mode: "new".into(),
                        in_reply_to_message_id: None,
                        in_reply_to_header: None,
                        attachments: Vec::new(),
                        request_read_receipt: false,
                        importance: Default::default(),
                    })
                    .await?;
                let queued = self
                    .queue_send(QueueSendArgs {
                        draft_id,
                        send_at: None,
                        remind_at: None,
                    })
                    .await?;
                self.send_now(queued.action_id).await?;
                self.wait_for_send(queued.action_id).await?;
                tracing::info!(message_id, %to, "mailto unsubscribe sent");
                Ok(UnsubscribeOutcome::MailtoSent)
            }
            unsubscribe::UnsubscribePlan::Browser { url } => {
                Ok(UnsubscribeOutcome::NeedsBrowser { url })
            }
        }
    }

    /// The way to leave the list `message_id` came from. One-click needs
    /// the DKIM-Signature fields of the original, which the reader has
    /// downloaded; without them it falls back to the other ways.
    async fn unsubscribe_plan(
        &self,
        message_id: i64,
    ) -> Result<Option<(MessageDetail, unsubscribe::UnsubscribePlan)>> {
        let (detail, raw_path, local, receive_only, stamped) = self
            .db
            .read(move |conn| {
                let detail = repo::messages::detail(conn, message_id)?;
                // The signature check below reads the topmost
                // Authentication-Results, which only a server that stamps
                // the mail it receives makes its own.
                let stamped =
                    repo::messages::trusts_authentication_results(conn, detail.account_id)?;
                let raw_path =
                    repo::messages::get_row(conn, message_id)?.and_then(|row| row.raw_path);
                let config = repo::accounts::get_config(conn, detail.account_id)?;
                let local = config
                    .as_ref()
                    .is_some_and(|account| account.mail_protocol == MailProtocol::Local);
                // An account that only receives can't send a request by mail.
                let receive_only = config.filter(|config| !local && !config.sends_mail());
                Ok((detail, raw_path, local, receive_only, stamped))
            })
            .await?;
        // Answering spam only tells its sender the address is read, and
        // local mail has no account to answer from.
        if detail.is_draft || detail.is_outgoing || detail.in_spam || local {
            return Ok(None);
        }
        let Some(list_unsubscribe) = detail.list_unsubscribe.clone() else {
            return Ok(None);
        };
        let one_click = match &raw_path {
            Some(raw_path) if stamped => {
                crate::file_io::read_headers(raw_path, MAX_CACHED_HEADER_BYTES, "cached headers")
                    .await
                    .is_ok_and(|raw| crate::mime::one_click_signed(&raw))
            }
            _ => false,
        };
        match unsubscribe::plan(&list_unsubscribe, one_click, receive_only.is_none()) {
            Some(plan) => Ok(Some((detail, plan))),
            // Only a request by mail would do, and the account can't send it.
            None if let Some(config) = &receive_only
                && unsubscribe::plan(&list_unsubscribe, one_click, true).is_some() =>
            {
                Err(receive_only_error(config))
            }
            None => Ok(None),
        }
    }

    /// The address an emailed unsubscribe request goes from: the one the
    /// list writes to, as for a reply (RFC 2369 appendix B.1), else the
    /// account's default sender.
    async fn unsubscribe_sender(&self, detail: &MessageDetail) -> Result<String> {
        let identities = self.list_sender_identities(detail.account_id).await?;
        let subscribed = crate::sender_identities::reply_sender(
            &identities,
            detail.to.iter().chain(detail.cc.iter()),
        );
        match subscribed {
            Some(email) => Ok(email),
            None => Ok(self.default_sender_identity(detail.account_id).await?.email),
        }
    }

    /// The messages in the inbox from the list `message_id` came from,
    /// itself included, newest first, so the app can offer to archive or
    /// delete them after an unsubscribe. A list is its List-Id (RFC 2919),
    /// else its sender's address; mail stored before List-Id was kept, or
    /// sent without one, is matched by sender among list mail.
    pub async fn list_inbox_messages(&self, message_id: i64) -> Result<Vec<i64>> {
        self.db
            .read(move |conn| repo::messages::list_inbox_messages(conn, message_id))
            .await
    }

    /// `address` as the block list keeps it, with how many of its messages
    /// are in an inbox now, for the confirmation shown before blocking it.
    /// None for something that isn't an address.
    pub async fn block_offer(&self, address: &str) -> Result<Option<BlockOffer>> {
        let Some(address) = repo::blocked::normalized(address) else {
            return Ok(None);
        };
        self.db
            .read(move |conn| {
                let inbox_count = repo::blocked::inbox_messages(conn, &address)?.len();
                Ok(Some(BlockOffer {
                    address,
                    inbox_count,
                }))
            })
            .await
    }

    /// Block `address`: from now on its mail that sync stores in an inbox
    /// goes to Spam, and what is in an inbox now moves there, which
    /// [`Self::undo_actions`] can take back.
    pub async fn block_sender(&self, address: &str) -> Result<BlockResult> {
        let address = repo::blocked::normalized(address)
            .ok_or_else(|| CoreError::Other(format!("not an address: {address}")))?;
        let (address, newly_blocked, inbox) = self
            .db
            .write(move |conn| {
                let newly_blocked = repo::blocked::block(conn, &address, now_ms())?;
                let inbox = repo::blocked::inbox_messages(conn, &address)?;
                Ok((address, newly_blocked, inbox))
            })
            .await?;
        let moved = inbox.len();
        let action_ids = if inbox.is_empty() {
            Vec::new()
        } else {
            let result = self
                .perform_action(PerformActionArgs {
                    kind: ActionKind::Spam,
                    target: ActionTarget::Messages(inbox),
                    params: None,
                })
                .await;
            match result {
                Ok(result) => result.action_ids,
                Err(error) => {
                    // Failing to block leaves the sender unblocked.
                    if newly_blocked {
                        let address = address.clone();
                        let unblocked = self
                            .db
                            .write(move |conn| repo::blocked::unblock(conn, &address))
                            .await;
                        if let Err(unblock_error) = unblocked {
                            tracing::warn!(
                                error = %unblock_error,
                                "could not take back a failed block"
                            );
                        }
                    }
                    return Err(error);
                }
            }
        };
        tracing::info!(moved, "blocked a sender");
        // The block follows the user to their other devices.
        if newly_blocked {
            self.device_sync_now();
        }
        Ok(BlockResult {
            address,
            action_ids,
            moved,
        })
    }

    /// Stop sending `address`'s mail to Spam. What is there stays.
    pub async fn unblock_sender(&self, address: &str) -> Result<()> {
        let Some(address) = repo::blocked::normalized(address) else {
            return Ok(());
        };
        let unblocked = self
            .db
            .write(move |conn| repo::blocked::unblock(conn, &address))
            .await?;
        if unblocked {
            self.device_sync_now();
        }
        Ok(())
    }

    /// Every blocked sender, alphabetically.
    pub async fn blocked_senders(&self) -> Result<Vec<BlockedSender>> {
        self.db.read(|conn| repo::blocked::list(conn)).await
    }

    /// Every rule that sorts new mail, in the order they are tried (#238).
    pub async fn mail_rules(&self) -> Result<Vec<MailRule>> {
        self.db.read(|conn| repo::rules::list(conn)).await
    }

    /// Save `rule`, a new one (id 0) or a changed one, once it checks out. A
    /// new rule goes last. Rules sort mail that arrives from then on.
    pub async fn save_mail_rule(&self, rule: MailRule) -> Result<MailRule> {
        let (saved, before) = self
            .db
            .write(move |conn| {
                rules::check(conn, &rule)?;
                let before = repo::rules::get(conn, rule.id)?.map(|before| before.account_id);
                Ok((repo::rules::save(conn, &rule, now_ms())?, before))
            })
            .await?;
        // A rule moved to another account leaves the first one's server.
        match before {
            Some(before) if before != saved.account_id => self.rules_changed(None),
            _ => self.rules_changed(saved.account_id),
        }
        Ok(saved)
    }

    pub async fn delete_mail_rule(&self, id: i64) -> Result<()> {
        let account_id = self
            .db
            .write(move |conn| {
                let account_id = repo::rules::get(conn, id)?.and_then(|rule| rule.account_id);
                repo::rules::delete(conn, id)?;
                Ok(account_id)
            })
            .await?;
        self.rules_changed(account_id);
        Ok(())
    }

    pub async fn set_mail_rule_enabled(&self, id: i64, enabled: bool) -> Result<()> {
        let account_id = self
            .db
            .write(move |conn| {
                repo::rules::set_enabled(conn, id, enabled, now_ms())?;
                Ok(repo::rules::get(conn, id)?.and_then(|rule| rule.account_id))
            })
            .await?;
        self.rules_changed(account_id);
        Ok(())
    }

    /// Try the rules in the order of `ids` from now on.
    pub async fn reorder_mail_rules(&self, ids: Vec<i64>) -> Result<()> {
        self.db
            .write(move |conn| repo::rules::reorder(conn, &ids))
            .await?;
        self.rules_changed(None);
        Ok(())
    }

    /// The Inbox mail `rule` matches now, saved or not, to tell the user
    /// before running it on that mail.
    pub async fn mail_rule_matches(&self, rule: MailRule) -> Result<rules::InboxMatches> {
        self.db
            .read(move |conn| {
                rules::check(conn, &rule)?;
                rules::inbox_matches(conn, &rule)
            })
            .await
    }

    /// Run `rule` on the Inbox mail it matches now, as the user would act on
    /// each message: the actions it queued, for Undo.
    pub async fn run_mail_rule(&self, rule: MailRule) -> Result<Vec<i64>> {
        let (action_ids, thread_ids, accounts) = self
            .db
            .write(move |conn| {
                rules::check(conn, &rule)?;
                let found = rules::inbox_matches(conn, &rule)?;
                let tx = conn.transaction()?;
                let action_ids = rules::run_on(&tx, &rule, &found.message_ids)?;
                let mut thread_ids = Vec::new();
                let mut accounts = Vec::new();
                for &message_id in &found.message_ids {
                    let (thread_id, account_id): (Option<i64>, i64) = tx.query_row(
                        "SELECT thread_id, account_id FROM messages WHERE id = ?1",
                        [message_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    thread_ids.extend(thread_id.filter(|id| !thread_ids.contains(id)));
                    if !accounts.contains(&account_id) {
                        accounts.push(account_id);
                    }
                }
                tx.commit()?;
                Ok((action_ids, thread_ids, accounts))
            })
            .await?;
        if !thread_ids.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        for account_id in accounts {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(action_ids)
    }

    /// A new rule for mail like `message_id`, not saved yet: for the list
    /// it came from, when it came from one, otherwise for its sender.
    pub async fn rule_from_message(&self, message_id: i64) -> Result<MailRule> {
        self.db
            .read(move |conn| rules::draft_for(conn, message_id))
            .await
    }

    /// [`Self::rule_from_message`] for the newest message of conversation
    /// `thread_id` that someone else sent.
    pub async fn rule_from_thread(&self, thread_id: i64) -> Result<MailRule> {
        self.db
            .read(move |conn| {
                let message_id: i64 = conn
                    .query_row(
                        "SELECT id FROM messages
                         WHERE thread_id = ?1 AND is_outgoing = 0 AND is_draft = 0
                         ORDER BY date DESC, id DESC LIMIT 1",
                        [thread_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .ok_or_else(|| CoreError::NotFound(format!("mail in thread {thread_id}")))?;
                rules::draft_for(conn, message_id)
            })
            .await
    }

    /// When a mail-list row's timeline puts it, which a page that starts at
    /// the row pages from: a conversation's latest message, or a message's
    /// own date. None for a row that is gone.
    pub async fn row_time(&self, grouping: MailGrouping, id: i64) -> Result<Option<i64>> {
        self.db
            .read(move |conn| repo::threads::row_time(conn, grouping, id))
            .await
    }

    /// The app's keys for the mail lists shown oldest first. Every other list
    /// is newest first.
    pub async fn oldest_first_lists(&self) -> Result<Vec<String>> {
        self.db
            .read(|conn| repo::list_orders::oldest_first(conn))
            .await
    }

    /// Show the mail list with the app's `key` in `order` from now on.
    /// `owner` is what the list belongs to; the saved order goes with it.
    pub async fn set_list_order(
        &self,
        key: String,
        owner: ListOwner,
        order: ListOrder,
    ) -> Result<()> {
        self.db
            .write(move |conn| repo::list_orders::set(conn, &key, owner, order))
            .await
    }

    /// Rewrite `src="cid:…"` references in a message body to `data:` URIs built
    /// from its inline attachments so embedded images render in the native
    /// HTML renderer. No-op when the body has no cid: references. On any
    /// failure the original HTML is returned unchanged, showing nothing.
    async fn inline_cid_images(
        &self,
        message_id: i64,
        html: String,
        limits: InlineImageLimits,
    ) -> DrawnBody {
        if !html.contains("cid:") {
            return DrawnBody::unchanged(html);
        }
        let referenced = crate::mime::referenced_cids(&html);
        if referenced.is_empty() {
            return DrawnBody::unchanged(html);
        }
        let atts = self
            .db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, content_id, mime_type, size, file_path FROM attachments
                     WHERE message_id = ?1 AND content_id IS NOT NULL
                       AND (part_id IS NOT NULL OR imap_section IS NOT NULL)",
                )?;
                let rows = stmt
                    .query_map(rusqlite::params![message_id], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await;
        let atts = match atts {
            Ok(a) if !a.is_empty() => a,
            _ => return DrawnBody::unchanged(html),
        };
        let mut fetched = Vec::new();
        let mut remaining = limits.message;
        for (attachment_id, content_id, mime, declared_size, file_path) in atts {
            if fetched.len() == limits.images || remaining == 0 {
                break;
            }
            let normalized = crate::mime::normalize_cid(&content_id);
            // Only an image whose type can go into the markup as written.
            if !referenced.contains(&normalized)
                || !mime
                    .as_deref()
                    .is_some_and(|value| crate::mime::image_media_type(value).is_some())
            {
                continue;
            }
            let max_bytes = limits.image.min(remaining);
            let declared_size = declared_size.and_then(|size| usize::try_from(size).ok());
            if declared_size.is_some_and(|size| size > max_bytes)
                || (file_path.is_none() && declared_size.is_none())
            {
                continue;
            }
            let Ok(path) = self.get_attachment(attachment_id).await else {
                continue;
            };
            let Ok(bytes) = crate::file_io::read(path, max_bytes, "inline image").await else {
                continue;
            };
            remaining -= bytes.len();
            fetched.push((
                normalized,
                crate::mime::CidImage {
                    attachment_id,
                    mime_type: mime.unwrap_or_else(|| "application/octet-stream".to_string()),
                    bytes,
                },
            ));
        }
        if fetched.is_empty() {
            return DrawnBody::unchanged(html);
        }
        // Extraction + base64 of (possibly large) image parts is CPU-bound.
        let fallback = Arc::new(html);
        let worker_html = Arc::clone(&fallback);
        let rewritten = tokio::task::spawn_blocking(move || {
            let map = fetched.into_iter().collect();
            crate::mime::rewrite_cid_src_with_images(&worker_html, &map, limits.mark)
        })
        .await;
        match rewritten {
            Ok((html, shown)) => DrawnBody { html, shown },
            Err(_) => DrawnBody::unchanged(
                Arc::try_unwrap(fallback).unwrap_or_else(|html| (*html).clone()),
            ),
        }
    }

    /// Batch variant of `inline_cid_images` for the thread-open path: one DB
    /// read and one encode pass for the whole thread. Only attachments already
    /// on disk are inlined; missing ones are downloaded in the background (a
    /// `MailUpdated` event refreshes the thread when they land) so opening a
    /// thread never waits on the network. Returns every input id mapped to its
    /// (possibly rewritten) HTML and the attachments it draws, which leave
    /// out those still downloading.
    async fn inline_cid_images_batch(
        &self,
        thread_id: i64,
        pairs: Vec<(i64, String)>,
    ) -> std::collections::HashMap<i64, DrawnBody> {
        use std::collections::HashMap;
        let unchanged = |(id, html): (i64, String)| (id, DrawnBody::unchanged(html));
        let mut out: HashMap<i64, DrawnBody> = HashMap::new();
        let mut need: Vec<(i64, String)> = Vec::new();
        let mut referenced: HashMap<i64, HashSet<String>> = HashMap::new();
        for (id, html) in pairs {
            if html.contains("cid:") {
                let cids = crate::mime::referenced_cids(&html);
                if cids.is_empty() {
                    out.insert(id, DrawnBody::unchanged(html));
                } else {
                    referenced.insert(id, cids);
                    need.push((id, html));
                }
            } else {
                out.insert(id, DrawnBody::unchanged(html));
            }
        }
        if need.is_empty() {
            return out;
        }

        let ids: Vec<i64> = need.iter().map(|(id, _)| *id).collect();
        let atts = self
            .db
            .read(move |conn| {
                let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                let sql = format!(
                    "SELECT message_id, id, content_id, mime_type, file_path, size FROM attachments
                     WHERE message_id IN ({placeholders}) AND content_id IS NOT NULL
                       AND (part_id IS NOT NULL OR imap_section IS NOT NULL)"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(ids.iter()), |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<i64>>(5)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap_or_default();
        if atts.is_empty() {
            out.extend(need.into_iter().map(unchanged));
            return out;
        }

        let mut fetched: Vec<(i64, String, crate::mime::CidImage)> = Vec::new();
        let mut missing: Vec<i64> = Vec::new();
        let mut thread_remaining = MAX_INLINE_CID_BYTES_PER_THREAD;
        let mut message_remaining: HashMap<i64, usize> = HashMap::new();
        let mut message_counts: HashMap<i64, usize> = HashMap::new();
        for (message_id, attachment_id, content_id, mime, file_path, declared_size) in atts {
            let normalized = crate::mime::normalize_cid(&content_id);
            // Only an image whose type can go into the markup as written.
            if !referenced
                .get(&message_id)
                .is_some_and(|cids| cids.contains(&normalized))
                || !mime
                    .as_deref()
                    .is_some_and(|value| crate::mime::image_media_type(value).is_some())
            {
                continue;
            }
            let count = message_counts.entry(message_id).or_default();
            if *count == MAX_INLINE_CID_IMAGES_PER_MESSAGE || thread_remaining == 0 {
                continue;
            }
            let message_remaining = message_remaining
                .entry(message_id)
                .or_insert(MAX_INLINE_CID_BYTES_PER_MESSAGE);
            let max_bytes = MAX_INLINE_CID_BYTES_PER_IMAGE
                .min(*message_remaining)
                .min(thread_remaining);
            let declared_size = declared_size.and_then(|size| usize::try_from(size).ok());
            if max_bytes == 0 || declared_size.is_some_and(|size| size > max_bytes) {
                continue;
            }
            let bytes = match file_path {
                Some(path) => crate::file_io::read(path, max_bytes, "inline image")
                    .await
                    .ok(),
                None => None,
            };
            match bytes {
                Some(bytes) => {
                    *count += 1;
                    *message_remaining -= bytes.len();
                    thread_remaining -= bytes.len();
                    fetched.push((
                        message_id,
                        normalized,
                        crate::mime::CidImage {
                            attachment_id,
                            mime_type: mime
                                .unwrap_or_else(|| "application/octet-stream".to_string()),
                            bytes,
                        },
                    ));
                }
                None => {
                    let Some(size) = declared_size else { continue };
                    *count += 1;
                    *message_remaining -= size;
                    thread_remaining -= size;
                    missing.push(attachment_id);
                }
            }
        }
        if !missing.is_empty() {
            let core = self.clone();
            tokio::spawn(async move {
                let mut any = false;
                for id in missing {
                    any |= core.get_attachment(id).await.is_ok();
                }
                if any {
                    core.bus.emit(CoreEvent::MailUpdated {
                        thread_ids: vec![thread_id],
                    });
                }
            });
        }
        if fetched.is_empty() {
            out.extend(need.into_iter().map(unchanged));
            return out;
        }

        // Only messages with fetched images need rewriting. Move the others
        // straight to the result so their HTML is never copied for this worker.
        let fetched_ids: HashSet<i64> = fetched.iter().map(|(id, ..)| *id).collect();
        let mut to_rewrite = Vec::new();
        for (id, html) in need {
            if fetched_ids.contains(&id) {
                to_rewrite.push((id, html));
            } else {
                out.insert(id, DrawnBody::unchanged(html));
            }
        }

        // Extraction + base64 of (possibly large) image parts is CPU-bound.
        let fallback = Arc::new(to_rewrite);
        let worker_need = Arc::clone(&fallback);
        let rewritten = tokio::task::spawn_blocking(move || {
            let mut maps: HashMap<i64, HashMap<String, crate::mime::CidImage>> = HashMap::new();
            for (message_id, content_id, image) in fetched {
                maps.entry(message_id)
                    .or_default()
                    .insert(content_id, image);
            }
            worker_need
                .iter()
                .map(|(id, html)| match maps.get(id) {
                    Some(map) => {
                        let (html, shown) =
                            crate::mime::rewrite_cid_src_with_images(html, map, false);
                        (*id, DrawnBody { html, shown })
                    }
                    None => (*id, DrawnBody::unchanged(html.clone())),
                })
                .collect::<Vec<_>>()
        })
        .await;
        match rewritten {
            Ok(rewritten) => out.extend(rewritten),
            Err(_) => out.extend(
                Arc::try_unwrap(fallback)
                    .unwrap_or_else(|need| (*need).clone())
                    .into_iter()
                    .map(unchanged),
            ),
        }
        out
    }

    pub async fn list_folders(&self, account_id: Option<i64>) -> Result<Vec<FolderInfo>> {
        self.db
            .read(move |conn| repo::folders::list_info(conn, account_id))
            .await
    }

    /// The folders the sidebar and the Move to list show: all but the hidden
    /// ones and the folders in them (#253).
    pub async fn list_shown_folders(&self, account_id: Option<i64>) -> Result<Vec<FolderInfo>> {
        self.db
            .read(move |conn| {
                let hidden = repo::folders::hidden_ids(conn, account_id)?;
                Ok(repo::folders::list_info(conn, account_id)?
                    .into_iter()
                    .filter(|folder| !hidden.contains(&folder.id))
                    .collect())
            })
            .await
    }

    /// The folders the user moved or copied mail into most recently, of
    /// every account, newest first, for the Move to picker.
    pub async fn recent_move_targets(&self, limit: usize) -> Result<Vec<i64>> {
        self.db
            .read(move |conn| repo::folders::recently_moved_to(conn, limit))
            .await
    }

    /// What the server said of each folder whose sync it turned down, by
    /// folder id, until a sync of the folder goes through (#979).
    pub async fn folder_refusals(&self) -> Result<HashMap<i64, String>> {
        self.db
            .read(|conn| repo::folders::sync_refusals(conn, None))
            .await
    }

    /// How many unread messages of these folders are only on the server,
    /// older than the mail history this device keeps; `None` while no sync
    /// could tell for any of them.
    pub async fn server_only_unread(&self, folder_ids: Vec<i64>) -> Result<Option<i64>> {
        self.db
            .read(move |conn| repo::folders::server_only_unseen(conn, &folder_ids))
            .await
    }

    pub async fn create_folder(
        &self,
        account_id: i64,
        parent_folder_id: Option<i64>,
        name: String,
    ) -> Result<()> {
        self.create_folder_in(account_id, parent_folder_id, name)
            .await
            .map(|_| ())
    }

    /// Create a folder, here and on the account's server, and return its id.
    pub(crate) async fn create_folder_in(
        &self,
        account_id: i64,
        parent_folder_id: Option<i64>,
        name: String,
    ) -> Result<i64> {
        let name = validate_folder_leaf(&name)?;
        let protocol = self.account_protocol(account_id).await?;
        let parent = match parent_folder_id {
            Some(folder_id) => Some(self.folder_for_child(account_id, folder_id).await?),
            None => None,
        };
        let folder_id = match protocol {
            MailProtocol::Gmail => {
                let config = self.folder_account_config(account_id).await?;
                if name.contains('/') {
                    return Err(CoreError::Other(
                        "folder names cannot contain the hierarchy separator \"/\"".into(),
                    ));
                }
                let full_name = parent
                    .as_ref()
                    .map(|parent| format!("{}/{}", parent.path, name))
                    .unwrap_or(name);
                sync::gmail::create_user_folder(&self.sync_ctx(), &config, &full_name).await?;
                self.db
                    .read(move |conn| {
                        repo::folders::list(conn, Some(account_id))?
                            .into_iter()
                            .find(|folder| folder.path == full_name)
                            .map(|folder| folder.id)
                            .ok_or_else(|| CoreError::NotFound(format!("Gmail folder {full_name}")))
                    })
                    .await?
            }
            MailProtocol::Jmap => {
                let config = self.folder_account_config(account_id).await?;
                let secret =
                    credentials::load_async(self.credentials.clone(), config.id, Slot::Password)
                        .await?;
                let connected = jmap::client::connect(&config, &secret).await?;
                if parent.is_none() && !connected.may_create_top_level_mailbox {
                    return Err(CoreError::Other(
                        "the server does not allow creating top-level mailboxes".into(),
                    ));
                }
                let parent_remote = parent.as_ref().and_then(|folder| folder.jmap_id.clone());
                let parent_local_id = parent.as_ref().map(|folder| folder.id);
                let mailbox = connected
                    .mailbox_create(&name, parent_remote, jmap_client::mailbox::Role::None)
                    .await
                    .map_err(jmap::client::map_error)?;
                let rights = mailbox.my_rights();
                let permissions = repo::folders::FolderPermissions {
                    can_create_children: rights.is_some_and(|rights| rights.may_create_child()),
                    can_rename: rights.is_some_and(|rights| rights.may_rename()),
                    can_delete: rights.is_some_and(|rights| rights.may_delete()),
                };
                let remote_id = mailbox
                    .id()
                    .ok_or_else(|| CoreError::Jmap("Mailbox/set returned no id".into()))?
                    .to_owned();
                let display_path = parent
                    .as_ref()
                    .map(|parent| format!("{} / {name}", parent.path))
                    .unwrap_or(name);
                self.db
                    .write(move |conn| {
                        let folder_id = repo::folders::upsert_jmap(
                            conn,
                            account_id,
                            &remote_id,
                            &display_path,
                            None,
                        )?;
                        repo::folders::set_parent(conn, folder_id, parent_local_id)?;
                        repo::folders::set_permissions(conn, folder_id, permissions)?;
                        Ok(folder_id)
                    })
                    .await?
            }
            MailProtocol::Imap => {
                let config = self.folder_account_config(account_id).await?;
                let delimiter = match parent.as_ref().and_then(|folder| folder.delimiter.clone()) {
                    Some(delimiter) if !delimiter.is_empty() => delimiter,
                    _ => {
                        self.db
                            .read(move |conn| {
                                Ok(repo::folders::list(conn, Some(account_id))?
                                    .into_iter()
                                    .find_map(|folder| {
                                        folder.delimiter.filter(|value| !value.is_empty())
                                    })
                                    .unwrap_or_else(|| "/".into()))
                            })
                            .await?
                    }
                };
                if name.contains(&delimiter) {
                    return Err(CoreError::Other(format!(
                        "folder names cannot contain the hierarchy separator {delimiter:?}"
                    )));
                }
                let encoded_leaf = imap::encode_mailbox_name(&name);
                let parent_local_id = parent.as_ref().map(|folder| folder.id);
                let remote_name = parent
                    .as_ref()
                    .map(|parent| format!("{}{delimiter}{encoded_leaf}", parent.path))
                    .unwrap_or(encoded_leaf);
                // As long as the account's server timeout says (#252).
                net::timeouts::scope(config.settings.connection.server_timeout(), async {
                    let mut session = self.connect_folder_imap(&config).await?;
                    imap::create_folder(&mut session, &remote_name).await?;
                    // Clients that show only subscribed folders, this one
                    // among them, list it then.
                    if let Err(error) = imap::subscribe(&mut session, &remote_name).await {
                        tracing::warn!(account_id, %error, "could not subscribe to a new folder");
                    }
                    imap::logout(session).await;
                    Ok::<_, CoreError>(())
                })
                .await?;
                self.db
                    .write(move |conn| {
                        let folder_id = repo::folders::upsert(
                            conn,
                            account_id,
                            &remote_name,
                            Some(&delimiter),
                            None,
                        )?;
                        repo::folders::set_parent(conn, folder_id, parent_local_id)?;
                        Ok(folder_id)
                    })
                    .await?
            }
            MailProtocol::Exchange => {
                let config = self.folder_account_config(account_id).await?;
                if name.contains(repo::ews::DELIMITER) {
                    return Err(CoreError::Other(format!(
                        "folder names cannot contain the hierarchy separator {:?}",
                        repo::ews::DELIMITER
                    )));
                }
                let parent_local_id = parent.as_ref().map(|folder| folder.id);
                let parent_remote = match parent_local_id {
                    Some(folder_id) => Some(
                        self.db
                            .read(move |conn| repo::ews::folder_ews_id(conn, account_id, folder_id))
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("remote folder {folder_id}"))
                            })?,
                    ),
                    None => None,
                };
                let created = sync::exchange_actions::create_folder(
                    &self.sync_ctx(),
                    &config,
                    parent_remote.as_deref(),
                    &name,
                )
                .await?;
                let path = parent
                    .as_ref()
                    .map(|parent| format!("{}{}{name}", parent.path, repo::ews::DELIMITER))
                    .unwrap_or(name);
                self.db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let folder_id = repo::ews::add_folder(
                            &tx,
                            account_id,
                            &created,
                            parent_local_id,
                            &path,
                        )?;
                        tx.commit()?;
                        Ok(folder_id)
                    })
                    .await?
            }
            MailProtocol::Pop3 | MailProtocol::Local => {
                self.db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let parent = parent
                            .as_ref()
                            .map(|folder| (folder.id, folder.path.as_str()));
                        let folder_id = insert_device_folder(&tx, account_id, parent, &name)?;
                        tx.commit()?;
                        Ok(folder_id)
                    })
                    .await?
            }
        };
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(folder_id)
    }

    /// Create a folder at the top of the mail kept on this device, which
    /// starts with it when there's none yet, as people keep mail there
    /// without importing any (#590). Both happen in one transaction, so a
    /// folder that can't be made leaves no empty local mail behind. Returns
    /// the folder's id.
    pub async fn create_device_folder(&self, name: String) -> Result<i64> {
        let name = validate_folder_leaf(&name)?;
        let (account_id, folder_id) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let account_id = repo::local::ensure(&tx)?;
                let folder_id = insert_device_folder(&tx, account_id, None, &name)?;
                tx.commit()?;
                Ok((account_id, folder_id))
            })
            .await?;
        self.spawn_local_actor(account_id).await;
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(folder_id)
    }

    /// The folder named `name` in `parent`, or at the top of the account,
    /// found the way [`Self::create_folder_in`] names the folders it creates.
    pub(crate) async fn child_folder(
        &self,
        account_id: i64,
        parent_folder_id: Option<i64>,
        name: &str,
    ) -> Result<Option<i64>> {
        let protocol = self.account_protocol(account_id).await?;
        let name = name.trim().to_owned();
        self.db
            .read(move |conn| {
                let folders = repo::folders::list(conn, Some(account_id))?;
                let leaf = match protocol {
                    MailProtocol::Imap => imap::encode_mailbox_name(&name),
                    _ => name,
                };
                let path = match parent_folder_id {
                    Some(id) => {
                        let parent = folders
                            .iter()
                            .find(|folder| folder.id == id)
                            .ok_or_else(|| CoreError::NotFound(format!("folder {id}")))?;
                        let delimiter = match protocol {
                            MailProtocol::Gmail => "/".to_owned(),
                            // As for a new IMAP folder: its parent's, or
                            // the account's.
                            MailProtocol::Imap => std::iter::once(parent)
                                .chain(&folders)
                                .find_map(|folder| {
                                    folder.delimiter.clone().filter(|value| !value.is_empty())
                                })
                                .unwrap_or_else(|| "/".into()),
                            _ => folder_path_delimiter(protocol, parent),
                        };
                        format!("{}{delimiter}{leaf}", parent.path)
                    }
                    None => leaf,
                };
                Ok(folders
                    .iter()
                    .find(|folder| folder.path == path)
                    .map(|folder| folder.id))
            })
            .await
    }

    pub async fn rename_folder(&self, folder_id: i64, name: String) -> Result<()> {
        let name = validate_folder_leaf(&name)?;
        let folder = self
            .db
            .read(move |conn| repo::folders::get(conn, folder_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
        if folder.role.is_some() {
            return Err(CoreError::Other("system folders cannot be renamed".into()));
        }
        if !folder.can_rename {
            return Err(CoreError::Other(
                "the server does not allow renaming this folder".into(),
            ));
        }
        let account_id = folder.account_id;
        let protocol = self.account_protocol(account_id).await?;
        let delimiter = folder_path_delimiter(protocol, &folder);
        if name.contains(&delimiter) {
            return Err(CoreError::Other(format!(
                "folder names cannot contain the hierarchy separator {delimiter:?}"
            )));
        }
        let old_name = folder.path.clone();
        let parent_prefix = old_name.rsplit_once(&delimiter).map(|(parent, _)| parent);
        match protocol {
            MailProtocol::Gmail => {
                let config = self.folder_account_config(account_id).await?;
                let full_name = parent_prefix
                    .map(|parent| format!("{parent}{delimiter}{name}"))
                    .unwrap_or(name);
                sync::gmail::rename_user_folder(&self.sync_ctx(), &config, folder_id, &full_name)
                    .await?;
            }
            MailProtocol::Jmap => {
                let config = self.folder_account_config(account_id).await?;
                let secret =
                    credentials::load_async(self.credentials.clone(), config.id, Slot::Password)
                        .await?;
                let connected = jmap::client::connect(&config, &secret).await?;
                let remote_id = folder
                    .jmap_id
                    .as_deref()
                    .ok_or_else(|| CoreError::NotFound(format!("remote folder {folder_id}")))?;
                connected
                    .mailbox_rename(remote_id, &name)
                    .await
                    .map_err(jmap::client::map_error)?;
                let new_name = parent_prefix
                    .map(|parent| format!("{parent}{delimiter}{name}"))
                    .unwrap_or(name);
                self.db
                    .write(move |conn| {
                        repo::folders::rename_tree(
                            conn, account_id, &old_name, &new_name, &delimiter,
                        )
                    })
                    .await?;
            }
            MailProtocol::Imap => {
                let config = self.folder_account_config(account_id).await?;
                let encoded = imap::encode_mailbox_name(&name);
                let new_name = parent_prefix
                    .map(|parent| format!("{parent}{delimiter}{encoded}"))
                    .unwrap_or(encoded);
                // As long as the account's server timeout says (#252).
                net::timeouts::scope(config.settings.connection.server_timeout(), async {
                    let mut session = self.connect_folder_imap(&config).await?;
                    let subscribed =
                        subscriptions_in_tree(&mut session, &old_name, &delimiter).await;
                    imap::rename_folder(&mut session, &old_name, &new_name).await?;
                    move_subscriptions(&mut session, &subscribed, &old_name, &new_name).await;
                    imap::logout(session).await;
                    Ok::<_, CoreError>(())
                })
                .await?;
                self.db
                    .write(move |conn| {
                        repo::folders::rename_tree(
                            conn, account_id, &old_name, &new_name, &delimiter,
                        )
                    })
                    .await?;
            }
            MailProtocol::Exchange => {
                let config = self.folder_account_config(account_id).await?;
                let remote_id = self
                    .db
                    .read(move |conn| repo::ews::folder_ews_id(conn, account_id, folder_id))
                    .await?
                    .ok_or_else(|| CoreError::NotFound(format!("remote folder {folder_id}")))?;
                sync::exchange_actions::rename_folder(&self.sync_ctx(), &config, &remote_id, &name)
                    .await?;
                let new_name = parent_prefix
                    .map(|parent| format!("{parent}{delimiter}{name}"))
                    .unwrap_or_else(|| name.clone());
                self.db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        repo::ews::rename_in_tree(&tx, account_id, &remote_id, &name)?;
                        repo::folders::rename_tree(
                            &tx, account_id, &old_name, &new_name, &delimiter,
                        )?;
                        tx.commit()?;
                        Ok(())
                    })
                    .await?;
            }
            MailProtocol::Pop3 | MailProtocol::Local => {
                let new_name = parent_prefix
                    .map(|parent| format!("{parent}{delimiter}{name}"))
                    .unwrap_or(name);
                self.db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        if new_name != old_name
                            && repo::folders::path_exists(&tx, account_id, &new_name)?
                        {
                            return Err(folder_exists());
                        }
                        repo::folders::rename_tree(
                            &tx, account_id, &old_name, &new_name, &delimiter,
                        )?;
                        tx.commit()?;
                        Ok(())
                    })
                    .await?;
            }
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        // Rules that file into it name it anew on the server.
        self.rules_changed(Some(account_id));
        Ok(())
    }

    pub async fn delete_folder(&self, folder_id: i64) -> Result<()> {
        let folder = self
            .db
            .read(move |conn| repo::folders::get(conn, folder_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
        if folder.role.is_some() {
            return Err(CoreError::Other("system folders cannot be deleted".into()));
        }
        if !folder.can_delete {
            return Err(CoreError::Other(
                "the server does not allow deleting this folder".into(),
            ));
        }
        let account_id = folder.account_id;
        let protocol = self.account_protocol(account_id).await?;
        let delimiter = folder_path_delimiter(protocol, &folder);
        let prefix = format!("{}{delimiter}", folder.path);
        let mut tree = self
            .db
            .read(move |conn| {
                Ok(repo::folders::list(conn, Some(account_id))?
                    .into_iter()
                    .filter(|candidate| {
                        candidate.id == folder_id || candidate.path.starts_with(&prefix)
                    })
                    .collect::<Vec<_>>())
            })
            .await?;
        tree.sort_by_key(|candidate| std::cmp::Reverse(candidate.path.len()));
        match protocol {
            MailProtocol::Gmail => {
                let config = self.folder_account_config(account_id).await?;
                for candidate in &tree {
                    sync::gmail::delete_user_folder(&self.sync_ctx(), &config, candidate.id)
                        .await?;
                }
            }
            MailProtocol::Jmap => {
                let config = self.folder_account_config(account_id).await?;
                let secret =
                    credentials::load_async(self.credentials.clone(), config.id, Slot::Password)
                        .await?;
                let connected = jmap::client::connect(&config, &secret).await?;
                for candidate in &tree {
                    let remote_id = candidate.jmap_id.as_deref().ok_or_else(|| {
                        CoreError::NotFound(format!("remote folder {}", candidate.id))
                    })?;
                    connected
                        .mailbox_destroy(remote_id, true)
                        .await
                        .map_err(jmap::client::map_error)?;
                }
                sync::delete_folder_tree(&self.sync_ctx(), account_id, folder.path, delimiter)
                    .await?;
            }
            MailProtocol::Imap => {
                let config = self.folder_account_config(account_id).await?;
                // As long as the account's server timeout says (#252).
                net::timeouts::scope(config.settings.connection.server_timeout(), async {
                    let mut session = self.connect_folder_imap(&config).await?;
                    for candidate in &tree {
                        imap::delete_folder(&mut session, &candidate.path).await?;
                        // A server keeps the subscription of a deleted
                        // folder, which would list a folder made later under
                        // its name.
                        if let Err(error) = imap::unsubscribe(&mut session, &candidate.path).await {
                            tracing::debug!(%error, "deleted folder kept its subscription");
                        }
                    }
                    imap::logout(session).await;
                    Ok::<_, CoreError>(())
                })
                .await?;
                sync::delete_folder_tree(&self.sync_ctx(), account_id, folder.path, delimiter)
                    .await?;
            }
            MailProtocol::Exchange => {
                let config = self.folder_account_config(account_id).await?;
                let remote_ids = self
                    .db
                    .read({
                        let ids = tree
                            .iter()
                            .map(|candidate| candidate.id)
                            .collect::<Vec<_>>();
                        move |conn| {
                            let mut remote_ids = Vec::new();
                            for id in ids {
                                remote_ids.extend(repo::ews::folder_ews_id(conn, account_id, id)?);
                            }
                            Ok(remote_ids)
                        }
                    })
                    .await?;
                // The folder goes with those in it, so it alone is named.
                let remote_id = self
                    .db
                    .read(move |conn| repo::ews::folder_ews_id(conn, account_id, folder_id))
                    .await?
                    .ok_or_else(|| CoreError::NotFound(format!("remote folder {folder_id}")))?;
                sync::exchange_actions::delete_folder(&self.sync_ctx(), &config, &remote_id)
                    .await?;
                self.db
                    .write(move |conn| {
                        repo::ews::change_tree(conn, account_id, &[], &remote_ids, false)
                    })
                    .await?;
                sync::delete_folder_tree(&self.sync_ctx(), account_id, folder.path, delimiter)
                    .await?;
            }
            // The folders and their mail exist only here.
            MailProtocol::Pop3 | MailProtocol::Local => {
                sync::delete_folder_tree(&self.sync_ctx(), account_id, folder.path, delimiter)
                    .await?;
            }
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        // Rules that filed into it stay on this device.
        self.rules_changed(Some(account_id));
        Ok(())
    }

    /// The protocol of any account, including the one holding mail kept on
    /// this device, which has no [`AccountConfig`].
    async fn account_protocol(&self, account_id: i64) -> Result<MailProtocol> {
        self.db
            .read(move |conn| repo::accounts::protocol(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))
    }

    async fn folder_account_config(&self, account_id: i64) -> Result<AccountConfig> {
        self.db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))
    }

    async fn folder_for_child(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<repo::folders::Folder> {
        let folder = self
            .db
            .read(move |conn| repo::folders::get(conn, folder_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("folder {folder_id}")))?;
        if folder.account_id != account_id {
            return Err(CoreError::Other(
                "parent folder belongs to another account".into(),
            ));
        }
        if !folder.can_create_children {
            return Err(CoreError::Other(
                "the server does not allow subfolders inside this folder".into(),
            ));
        }
        Ok(folder)
    }

    async fn connect_folder_imap(&self, config: &AccountConfig) -> Result<imap::Session> {
        let credentials = match config.auth_kind {
            AuthKind::Password => imap::ImapCredentials::Password {
                user: config.username.clone(),
                password: credentials::load_async(
                    self.credentials.clone(),
                    config.id,
                    Slot::Password,
                )
                .await?,
            },
            AuthKind::Oauth2 => imap::ImapCredentials::XOAuth2 {
                user: config.username.clone(),
                access_token: self
                    .tokens
                    .access_token(
                        sync::engine::token_owner(&self.db, config).await?,
                        config.provider,
                    )
                    .await?,
            },
        };
        imap::connect_as(
            config.proxy_owner(),
            &config.incoming_host,
            config.incoming_port,
            credentials,
            &config.settings.connection,
        )
        .await
    }

    /// Mark everything a mail list shows as read. A list that is whole
    /// mailboxes, such as an Inbox, a folder or a Gmail label, is marked on
    /// the server too, mail older than this device keeps included, through
    /// what the last check knew of: mail that arrived since stays unread. A
    /// list that shows part of a mailbox, such as a split inbox half or
    /// Starred, marks the messages this device keeps that it shows.
    ///
    /// The list is the one [`Core::list_threads`] shows for the same
    /// arguments; `account_ids` limits it to a set of accounts, such as a
    /// mail profile's.
    pub async fn mark_all_read(
        &self,
        view: View,
        split_id: Option<i64>,
        account_id: Option<i64>,
        account_ids: Option<Vec<i64>>,
        label_id: Option<i64>,
        folder_id: Option<i64>,
    ) -> Result<ActionResult> {
        let args = repo::threads::ListArgs {
            view,
            tab: self.tab_filter(split_id, label_id).await?,
            account_id,
            account_ids,
            folder_id,
            cursor: None,
            limit: 1,
            order: ListOrder::NewestFirst,
        };
        let now = now_ms();
        let outcome = self
            .db
            .write(move |conn| mark_all_read::apply(conn, &args, now))
            .await?;
        match outcome {
            mark_all_read::Outcome::Whole {
                threads,
                accounts,
                action_ids,
            } => {
                if !threads.is_empty() {
                    self.bus.emit(CoreEvent::MailUpdated {
                        thread_ids: threads,
                    });
                }
                for account_id in accounts {
                    self.nudge(Some(account_id), || SyncCmd::RunActions).await;
                }
                Ok(ActionResult { action_ids })
            }
            mark_all_read::Outcome::Part(message_ids) if message_ids.is_empty() => {
                Ok(ActionResult {
                    action_ids: Vec::new(),
                })
            }
            mark_all_read::Outcome::Part(message_ids) => {
                self.perform_action(PerformActionArgs {
                    kind: ActionKind::MarkRead,
                    target: ActionTarget::Messages(message_ids),
                    params: None,
                })
                .await
            }
        }
    }

    pub async fn perform_action(&self, args: PerformActionArgs) -> Result<ActionResult> {
        let mut action_ids: Vec<i64> = Vec::new();
        let mut touched_accounts: Vec<i64> = Vec::new();

        // Each conversation changes in its own transaction. Single messages
        // are grouped by their conversation, which keeps its aggregates.
        let scopes: Vec<(i64, Option<Vec<i64>>)> = match &args.target {
            ActionTarget::Threads(thread_ids) => thread_ids.iter().map(|id| (*id, None)).collect(),
            ActionTarget::Messages(message_ids) => {
                let message_ids = message_ids.clone();
                self.db
                    .read(move |conn| messages_by_thread(conn, &message_ids))
                    .await?
                    .into_iter()
                    .map(|(thread_id, messages)| (thread_id, Some(messages)))
                    .collect()
            }
        };
        let thread_ids = scopes.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        // Mail that waits to be sent stays where it is as the rest moves, and
        // its send files it. Nor is it deleted for good, as its send needs
        // it. A move or deletion of nothing else is refused before anything
        // changes, with what to do. A send on its way out cannot be
        // cancelled, so it is not told to.
        let waiting = if args.kind.keeps_waiting_mail_out() {
            self.db
                .read(|conn| repo::actions::threads_with_waiting_sends(conn))
                .await?
        } else {
            Default::default()
        };
        if scopes
            .iter()
            .any(|(thread_id, _)| waiting.contains(thread_id))
        {
            let kind = args.kind;
            let params = args.params.clone();
            let scopes = scopes.clone();
            let kept = self
                .db
                .write(move |conn| kept_in(conn, &waiting, kind, &scopes, params.as_ref()))
                .await?;
            if let Some(kept) = kept.filter(|kept| !kept.moves_other_mail) {
                let deletes = kind == ActionKind::DeletePermanently;
                return Err(CoreError::Other(
                    match (kept.scheduled.is_empty(), deletes) {
                        (true, false) => "a message cannot move while it is being sent",
                        (false, false) => "a scheduled message cannot move. Cancel send first",
                        (true, true) => "a message cannot be deleted while it is being sent",
                        (false, true) => "a scheduled message cannot be deleted. Cancel send first",
                    }
                    .into(),
                ));
            }
        }
        for (thread_id, messages) in scopes {
            let kind = args.kind;
            let params = args.params.clone();
            let ids = self
                .db
                .write(move |conn| {
                    apply_thread_action(conn, thread_id, messages.as_deref(), kind, params.as_ref())
                })
                .await?;
            for (aid, account_id) in ids {
                action_ids.push(aid);
                if !touched_accounts.contains(&account_id) {
                    touched_accounts.push(account_id);
                }
            }
        }

        self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        for acc in touched_accounts {
            self.nudge(Some(acc), || SyncCmd::RunActions).await;
        }
        // Snoozes follow the user to their other devices.
        if matches!(args.kind, ActionKind::Snooze | ActionKind::Unsnooze) {
            self.device_sync_now();
        }
        if matches!(args.kind, ActionKind::Spam | ActionKind::NotSpam) {
            let ids = action_ids.clone();
            let moved = self
                .db
                .read(move |conn| repo::actions::message_ids(conn, &ids))
                .await?;
            self.invitations_follow(moved, args.kind == ActionKind::Spam)
                .await;
        }
        Ok(ActionResult { action_ids })
    }

    /// What each move or permanent deletion would keep back, before
    /// anything changes: the drafts of its mail that wait to be sent, which
    /// stay where they are (see [`ActionKind::keeps_waiting_mail_out`]).
    /// `None` where it keeps nothing back.
    pub async fn kept_for_sending(
        &self,
        moves: Vec<(ActionKind, ActionTarget, Option<ActionParams>)>,
    ) -> Result<Vec<Option<KeptForSending>>> {
        let waiting = self
            .db
            .read(|conn| repo::actions::threads_with_waiting_sends(conn))
            .await?;
        if waiting.is_empty() {
            return Ok(vec![None; moves.len()]);
        }
        self.db
            .write(move |conn| {
                let mut kept = vec![None; moves.len()];
                for ((kind, target, params), kept) in moves.iter().zip(&mut kept) {
                    let scopes: Vec<(i64, Option<Vec<i64>>)> = match target {
                        ActionTarget::Threads(ids) => ids.iter().map(|id| (*id, None)).collect(),
                        ActionTarget::Messages(ids) => messages_by_thread(conn, ids)?
                            .into_iter()
                            .map(|(thread_id, messages)| (thread_id, Some(messages)))
                            .collect(),
                    };
                    *kept = kept_in(conn, &waiting, *kind, &scopes, params.as_ref())?;
                }
                Ok(kept)
            })
            .await
    }

    /// Invitations follow their mail in and out of Spam. Mail moved there
    /// takes the invitations it brought, still unanswered, out of the calendar
    /// (CalConnect's guidance against calendar abuse), and mail moved back
    /// brings them again. Failing here leaves the move itself done.
    async fn invitations_follow(&self, message_ids: Vec<i64>, into_spam: bool) {
        if message_ids.is_empty() {
            return;
        }
        let result = if into_spam {
            self.forget_invitations(message_ids).await
        } else {
            self.reapply_invitations(message_ids).await
        };
        if let Err(error) = result {
            tracing::warn!(%error, into_spam, "calendar: invitations could not follow their mail");
        }
    }

    async fn forget_invitations(&self, message_ids: Vec<i64>) -> Result<()> {
        let owners = self
            .db
            .read(move |conn| {
                let mut owners = Vec::new();
                for id in message_ids {
                    if let Some(row) = repo::messages::get_row(conn, id)? {
                        owners.push((id, row.account_id));
                    }
                }
                Ok(owners)
            })
            .await?;
        let changed = self
            .calendar_db
            .write(move |conn| {
                let mut changed = Vec::new();
                for (message_id, account_id) in owners {
                    if repo::calendar::forget_unanswered_invitation(conn, message_id)? > 0
                        && !changed.contains(&account_id)
                    {
                        changed.push(account_id);
                    }
                }
                Ok(changed)
            })
            .await?;
        for account_id in changed {
            self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        }
        Ok(())
    }

    async fn reapply_invitations(&self, message_ids: Vec<i64>) -> Result<()> {
        let stored = self
            .db
            .read(move |conn| {
                let mut stored = Vec::new();
                for id in message_ids {
                    if let Some(row) = repo::messages::get_row(conn, id)?
                        && let Some(path) = row.raw_path
                    {
                        stored.push((id, row.account_id, path));
                    }
                }
                Ok(stored)
            })
            .await?;
        let ctx = self.sync_ctx();
        for (message_id, account_id, path) in stored {
            // Mail whose body isn't here yet brings its invitations when
            // it is fetched, like any other.
            let Ok(raw) = file_io::read(&path, MAX_CACHED_MESSAGE_BYTES, "stored message").await
            else {
                continue;
            };
            let Ok(parsed) = crate::mime::parse_message(&raw) else {
                continue;
            };
            let calendars = sync::ingest::calendar_parts(&parsed);
            sync::ingest::store_calendar_events(
                &ctx,
                account_id,
                vec![(message_id, calendars)],
                sync::ingest::Arrival::Received,
            )
            .await?;
        }
        Ok(())
    }

    /// Queue a provider-side purge of Trash for one account or all accounts.
    /// The provider enumerates the whole mailbox, including mail outside the
    /// local history window and messages not loaded in the UI. So it can't
    /// leave a draft that waits to be sent, whose send needs it, and is
    /// refused while Trash holds one (see [`Core::waiting_in_trash`]).
    pub async fn empty_trash(&self, account_id: Option<i64>) -> Result<ActionResult> {
        let queued = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut stmt = tx.prepare(
                    "SELECT account_id, id FROM folders WHERE role = 'trash'
                 AND (?1 IS NULL OR account_id = ?1)",
                )?;
                let folders = stmt
                    .query_map(rusqlite::params![account_id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                if folders.is_empty() {
                    return Err(CoreError::NotFound(
                        "Trash folder is not available yet".into(),
                    ));
                }
                let waiting = repo::actions::waiting_sends_in_trash(&tx, account_id)?;
                if !waiting.is_empty() {
                    let (_, sending) = repo::actions::split_waiting_sends(&tx, &waiting)?;
                    return Err(CoreError::Other(
                        if sending.is_empty() {
                            "a scheduled message cannot be deleted. Cancel send first"
                        } else {
                            "a message cannot be deleted while it is being sent"
                        }
                        .into(),
                    ));
                }
                let mut queued = Vec::new();
                for (account_id, folder_id) in folders {
                    let active: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pending_actions
                     WHERE account_id = ?1 AND kind = 'empty_trash'
                       AND state IN ('pending','inflight'))",
                        rusqlite::params![account_id],
                        |row| row.get(0),
                    )?;
                    if !active {
                        let action_id = repo::actions::enqueue(
                            &tx,
                            account_id,
                            "empty_trash",
                            None,
                            None,
                            &serde_json::json!({"folderId": folder_id}),
                            None,
                        )?;
                        queued.push((action_id, account_id));
                    }
                }
                tx.commit()?;
                Ok(queued)
            })
            .await?;
        for &(_, account_id) in &queued {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(ActionResult {
            action_ids: queued.into_iter().map(|(id, _)| id).collect(),
        })
    }

    /// The drafts in Trash, of one account or of every account, that wait to
    /// be sent, which keep [`Core::empty_trash`] from going: it deletes all
    /// Trash holds, so it keeps nothing back, and `moves_other_mail` is
    /// false. `None` where none wait.
    pub async fn waiting_in_trash(
        &self,
        account_id: Option<i64>,
    ) -> Result<Option<KeptForSending>> {
        self.db
            .read(move |conn| {
                let waiting = repo::actions::waiting_sends_in_trash(conn, account_id)?;
                if waiting.is_empty() {
                    return Ok(None);
                }
                let (scheduled, sending) = repo::actions::split_waiting_sends(conn, &waiting)?;
                Ok(Some(KeptForSending {
                    scheduled,
                    sending,
                    moves_other_mail: false,
                }))
            })
            .await
    }

    pub async fn undo_last(&self) -> Result<bool> {
        let cutoff = now_ms() - 30_000;
        let last = self
            .db
            .read(move |conn| repo::actions::last_undoable(conn, cutoff))
            .await?;
        let Some(last) = last else { return Ok(false) };

        // Undo the whole gesture: same kind, created within 150ms of it.
        let (kind, created) = (last.kind.clone(), last.created_at);
        let undone_threads = self
            .db
            .write(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id FROM pending_actions
                     WHERE kind = ?1 AND ABS(created_at - ?2) <= 150
                       AND state IN ('pending','inflight','done')",
                )?;
                let ids = stmt
                    .query_map(rusqlite::params![kind, created], |r| r.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                let mut threads = Vec::new();
                for id in ids {
                    if let Some(action) = repo::actions::get(conn, id)?
                        && let Some(tid) = revert_action(conn, &action)?
                        && !threads.contains(&tid)
                    {
                        threads.push(tid);
                    }
                }
                Ok(threads)
            })
            .await?;

        if !undone_threads.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: undone_threads,
            });
        }
        self.nudge(None, || SyncCmd::RunActions).await;
        Ok(true)
    }

    /// Take back exactly these actions, such as those of the archive a notice
    /// tells of: one still waiting never leaves, one the server already has
    /// is reversed. Unlike [`Core::undo_last`], later actions and sends stay.
    /// False when none of them could be taken back.
    pub async fn undo_actions(&self, action_ids: Vec<i64>) -> Result<bool> {
        let (undone, threads, out_of_spam, into_spam) = self
            .db
            .write(move |conn| {
                let mut undone = false;
                let mut threads = Vec::new();
                let (mut out_of_spam, mut into_spam) = (Vec::new(), Vec::new());
                for id in action_ids {
                    let Some(action) = repo::actions::get(conn, id)? else {
                        continue;
                    };
                    if action.kind == "send"
                        || !matches!(action.state.as_str(), "pending" | "inflight" | "done")
                    {
                        continue;
                    }
                    undone = true;
                    if let Some(thread_id) = revert_action(conn, &action)?
                        && !threads.contains(&thread_id)
                    {
                        threads.push(thread_id);
                    }
                    match (action.kind.as_str(), action.message_id) {
                        ("spam", Some(message_id)) => out_of_spam.push(message_id),
                        ("not_spam", Some(message_id)) => into_spam.push(message_id),
                        _ => {}
                    }
                }
                Ok((undone, threads, out_of_spam, into_spam))
            })
            .await?;
        self.invitations_follow(out_of_spam, false).await;
        self.invitations_follow(into_spam, true).await;
        if !threads.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: threads,
            });
        }
        if undone {
            self.nudge(None, || SyncCmd::RunActions).await;
        }
        Ok(undone)
    }

    pub async fn cancel_send(&self, action_id: i64) -> Result<bool> {
        let draft_id: Option<i64> = self
            .db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT message_id FROM pending_actions WHERE id = ?1",
                        [action_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten())
            })
            .await?;
        let cancelled = if self
            .db
            .read(move |conn| repo::actions::is_held_on_server(conn, action_id))
            .await?
        {
            self.unhold_send(action_id).await?;
            true
        } else {
            self.db
                .write(move |conn| repo::actions::try_cancel(conn, action_id))
                .await?
        };
        if cancelled && let Some(draft_id) = draft_id {
            self.forget_reply_reminder(draft_id).await;
        }
        Ok(cancelled)
    }

    /// A send that won't go out takes its reply reminder with it, on every
    /// device.
    async fn forget_reply_reminder(&self, draft_id: i64) {
        match self
            .db
            .write(move |conn| repo::reply_reminders::forget_draft(conn, draft_id))
            .await
        {
            Ok(true) => self.device_sync_now(),
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "could not forget a reply reminder"),
        }
    }

    /// Cancel a send its account's JMAP server holds: the server confirms it
    /// before this returns. Errs when the server cannot be reached, so the
    /// message stays scheduled, or when it went out already.
    async fn unhold_send(&self, action_id: i64) -> Result<()> {
        let account_id = self
            .db
            .write(move |conn| {
                let account_id: Option<i64> = conn
                    .query_row(
                        "SELECT account_id FROM pending_actions WHERE id = ?1",
                        [action_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(account_id.filter(|_| {
                    repo::actions::request_unsend(conn, action_id, now_ms()).unwrap_or(false)
                }))
            })
            .await?;
        let started = std::time::Instant::now();
        loop {
            let status: Option<(String, Option<String>, i64)> = self
                .db
                .read(move |conn| {
                    Ok(conn
                        .query_row(
                            "SELECT state, last_error, attempts FROM pending_actions
                             WHERE id = ?1",
                            [action_id],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .optional()?)
                })
                .await?;
            let Some((state, last_error, attempts)) = status else {
                return Ok(());
            };
            match state.as_str() {
                "cancelled" => return Ok(()),
                "done" => {
                    return Err(CoreError::Other(
                        "the scheduled message was already sent".into(),
                    ));
                }
                "failed" => {
                    return Err(CoreError::Other(last_error.unwrap_or_else(|| {
                        "the scheduled message could not be cancelled".into()
                    })));
                }
                _ => {}
            }
            let left = UNHOLD_WAIT.saturating_sub(started.elapsed());
            // A try that failed, or no more time: it stays held, unless the
            // server is answering for it right now.
            let failure = if attempts > 0 {
                Some(last_error.unwrap_or_default())
            } else if left.is_zero() {
                Some("the mail server did not answer in time".to_owned())
            } else if state == "inflight" {
                None
            } else {
                match account_id {
                    // A sync of the account runs the cancel, and says whether
                    // it reached the server.
                    Some(account_id) => self.sync_account_once(account_id, left).await.err(),
                    None => Some("the account is not syncing".to_owned()),
                }
            };
            if let Some(failure) = failure {
                let withdrawn = self
                    .db
                    .write(move |conn| repo::actions::withdraw_unsend(conn, action_id))
                    .await?;
                if withdrawn || started.elapsed() >= UNHOLD_WAIT * 2 {
                    return Err(CoreError::Network(format!(
                        "could not reach the mail server to cancel the scheduled message, so it is still scheduled: {failure}"
                    )));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    /// Run one sync of the account now, and say whether it reached the
    /// server.
    async fn sync_account_once(
        &self,
        account_id: i64,
        wait: std::time::Duration,
    ) -> std::result::Result<(), String> {
        let (complete, done) = tokio::sync::oneshot::channel();
        {
            let handles = self.handles.read().await;
            let Some(handle) = handles.get(&account_id) else {
                return Err("the account is not syncing".into());
            };
            handle.send(SyncCmd::SyncNow {
                complete: Some(complete),
            });
        }
        match tokio::time::timeout(wait, done).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the account stopped syncing".into()),
            Err(_) => Err("the mail server did not answer in time".into()),
        }
    }

    /// Remind the user at `remind_at` unless someone replies by then to the
    /// mail they sent in a conversation: `message_id`, or else the newest
    /// message they sent there. This follows them to every device with
    /// Flectar Mail Sync. The conversation then comes back to the top of the
    /// inbox until a reply arrives or the user dismisses it.
    pub async fn set_reply_reminder(
        &self,
        thread_id: i64,
        message_id: Option<i64>,
        remind_at: i64,
    ) -> Result<()> {
        self.db
            .write(move |conn| {
                let sent: Option<(i64, Option<String>)> = conn
                    .query_row(
                        "SELECT account_id, message_id FROM messages
                         WHERE thread_id = ?1 AND (?2 IS NULL OR id = ?2)
                           AND is_outgoing = 1 AND is_draft = 0
                         ORDER BY date DESC, id DESC LIMIT 1",
                        rusqlite::params![thread_id, message_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((account_id, header)) = sent else {
                    return Err(CoreError::Other(
                        "nothing you sent in this conversation waits for a reply".into(),
                    ));
                };
                let header = header
                    .as_deref()
                    .map(|id| id.trim_matches(['<', '>', ' ']))
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| CoreError::Other("this message has no Message-ID".into()))?
                    .to_owned();
                let tx = conn.transaction()?;
                repo::reply_reminders::set(&tx, account_id, &header, remind_at)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread_id],
        });
        self.device_sync_now();
        Ok(())
    }

    /// The user is done waiting for a reply in a conversation, or no longer
    /// wants a reminder: its reminders end on every device, and it leaves
    /// the inbox unless its mail is there.
    pub async fn dismiss_reply_reminder(&self, thread_id: i64) -> Result<()> {
        let cleared = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let cleared = repo::reply_reminders::clear_thread(&tx, thread_id, false)?;
                tx.commit()?;
                Ok(cleared)
            })
            .await?;
        if cleared > 0 {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread_id],
            });
            self.device_sync_now();
        }
        Ok(())
    }

    /// Drafts waiting to be sent at a time the user chose, soonest first.
    pub async fn scheduled_sends(&self) -> Result<Vec<ScheduledSend>> {
        self.db
            .read(|conn| repo::actions::scheduled_sends(conn))
            .await
    }

    /// Stop a draft's scheduled send. The message stays a draft, to edit or
    /// schedule again. Says whether a send was waiting, and whether another
    /// of the user's devices may still send it.
    pub async fn cancel_scheduled_send(&self, draft_id: i64) -> Result<CancelledSend> {
        // One the mail server holds is cancelled there.
        if let Some(action) = self
            .db
            .read(move |conn| repo::actions::held_send_of(conn, draft_id))
            .await?
        {
            self.unhold_send(action).await?;
            self.forget_reply_reminder(draft_id).await;
            return Ok(CancelledSend::Cancelled);
        }
        let group = self.group_view().await;
        let (cancelled, thread, shared) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let cancelled = repo::actions::cancel_draft_send(&tx, draft_id, now_ms())?;
                // Cancelled on every device that hears of it.
                let shared = match cancelled {
                    Some(action) => device_sync::stop_shared_send(&tx, action, &group, now_ms())?,
                    None => None,
                };
                let thread = repo::messages::get_row(&tx, draft_id)?.and_then(|row| row.thread_id);
                tx.commit()?;
                Ok((cancelled.is_some(), thread, shared))
            })
            .await?;
        if let Some(thread) = thread {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread],
            });
        }
        if shared.is_some() {
            self.device_sync_now();
        }
        if !cancelled {
            return Ok(CancelledSend::NotScheduled);
        }
        self.forget_reply_reminder(draft_id).await;
        Ok(if shared == Some(true) {
            CancelledSend::MayStillGoOut
        } else {
            CancelledSend::Cancelled
        })
    }

    /// Move a scheduled send to `send_at`. Another device's message changes
    /// only its time, through its record: this device's copy of it may lack
    /// what only that device has, such as attachments.
    pub async fn reschedule_send(&self, action_id: i64, draft_id: i64, send_at: i64) -> Result<()> {
        if self.retime_others_send(action_id, send_at).await? {
            return Ok(());
        }
        self.queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(send_at),
            remind_at: None,
        })
        .await
        .map(|_| ())
    }

    /// Change when another device's shared send goes out, through its
    /// record. Returns whether `action_id` was one.
    async fn retime_others_send(&self, action_id: i64, send_at: i64) -> Result<bool> {
        let Some(me) = self.sync_device() else {
            return Ok(false);
        };
        let changed = self
            .db
            .write(move |conn| {
                let Some(send) = repo::synced_sends::by_action(conn, action_id)?.filter(|send| {
                    send.state == repo::synced_sends::SCHEDULED && send.origin != me
                }) else {
                    return Ok(false);
                };
                repo::synced_sends::reschedule(conn, &send.sync_id, send_at, now_ms())?;
                conn.execute(
                    "UPDATE pending_actions SET payload = json_set(payload, '$.sendAt', ?2)
                     WHERE id = ?1 AND state = 'pending'",
                    rusqlite::params![action_id, send_at],
                )?;
                Ok(true)
            })
            .await?;
        if changed {
            self.device_sync_now();
        }
        Ok(changed)
    }

    /// "Send now": make a queued send due immediately (skip the remaining undo
    /// window) and nudge its actor; one that failed is queued again. Returns
    /// false if it was already sent or cancelled.
    pub async fn send_now(&self, action_id: i64) -> Result<bool> {
        // Another device's message goes out from there, as it is.
        if self.retime_others_send(action_id, now_ms()).await? {
            return Ok(true);
        }
        // One the mail server holds is taken back, then sent now.
        let held = self
            .db
            .read(move |conn| {
                Ok(repo::actions::is_held_on_server(conn, action_id)?
                    .then(|| {
                        conn.query_row(
                            "SELECT message_id FROM pending_actions WHERE id = ?1",
                            [action_id],
                            |row| row.get::<_, Option<i64>>(0),
                        )
                    })
                    .transpose()?
                    .flatten())
            })
            .await?;
        if let Some(draft_id) = held {
            self.unhold_send(action_id).await?;
            self.queue_send(QueueSendArgs {
                draft_id,
                send_at: None,
                remind_at: None,
            })
            .await?;
            return Ok(true);
        }
        // One that failed is tried again, as a send of its own.
        let failed = self
            .db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT message_id FROM pending_actions
                         WHERE id = ?1 AND kind = 'send' AND state = 'failed'",
                        [action_id],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .optional()?
                    .flatten())
            })
            .await?;
        if let Some(draft_id) = failed {
            self.queue_send(QueueSendArgs {
                draft_id,
                send_at: None,
                remind_at: None,
            })
            .await?;
            return Ok(true);
        }
        // A send shared with the user's other devices goes out once this
        // device's claim on it reaches the server.
        let shared = self
            .db
            .write(move |conn| {
                let Some(send) = repo::synced_sends::by_action(conn, action_id)?
                    .filter(|send| send.state == repo::synced_sends::SCHEDULED)
                else {
                    return Ok(false);
                };
                let now = now_ms();
                repo::synced_sends::reschedule(conn, &send.sync_id, now, now)?;
                conn.execute(
                    "UPDATE pending_actions SET payload = json_set(payload, '$.sendAt', ?2)
                     WHERE id = ?1 AND state = 'pending'",
                    rusqlite::params![action_id, now],
                )?;
                Ok(true)
            })
            .await?;
        if shared {
            self.device_sync_now();
            return Ok(true);
        }
        let account_id = self
            .db
            .write(move |conn| repo::actions::expedite(conn, action_id))
            .await?;
        match account_id {
            Some(account_id) => {
                self.nudge(Some(account_id), || SyncCmd::RunActions).await;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Wait for one explicitly requested send to finish.
    ///
    /// The pending-action queue remains the durable owner of delivery, but an
    /// interactive composer needs a stronger answer than "the action was
    /// queued". If the first delivery attempt fails, cancel its scheduled
    /// retry before returning the error so an editable preserved draft cannot
    /// also be delivered later behind the user's back.
    pub async fn wait_for_send(&self, action_id: i64) -> Result<()> {
        let observed_at = now_ms();
        loop {
            let status = self
                .db
                .read(move |conn| {
                    Ok(conn
                        .query_row(
                            &format!(
                                "SELECT kind, state, last_error, not_before,
                                        {}
                                 FROM pending_actions WHERE id = ?1",
                                repo::actions::SEND_TAKEN
                            ),
                            rusqlite::params![action_id],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, Option<String>>(2)?,
                                    row.get::<_, Option<i64>>(3)?,
                                    row.get::<_, bool>(4)?,
                                ))
                            },
                        )
                        .optional()?)
                })
                .await?;
            let Some((kind, state, last_error, not_before, taken)) = status else {
                return Err(CoreError::NotFound("send action".into()));
            };
            if kind != "send" {
                return Err(CoreError::Other(format!(
                    "action {action_id} is not a send action"
                )));
            }

            match state.as_str() {
                "done" => return Ok(()),
                // The mail server took it, so it went out: what is left
                // only files it, and a failure there is no failure to send.
                _ if taken => return Ok(()),
                "failed" => {
                    return Err(CoreError::Other(
                        last_error.unwrap_or_else(|| "message delivery failed".into()),
                    ));
                }
                "cancelled" => {
                    return Err(CoreError::Other("message delivery was cancelled".into()));
                }
                // A retryable failure has already been written back to the
                // pending row. There is a backoff before another claim, so the
                // cancellation normally wins immediately; if another worker
                // did claim it, keep observing that definitive attempt.
                "pending" if last_error.is_some() => {
                    if self.cancel_send(action_id).await? {
                        return Err(CoreError::Other(last_error.unwrap()));
                    }
                }
                "pending" if send_start_expired(now_ms(), observed_at, not_before) => {
                    if self.cancel_send(action_id).await? {
                        return Err(CoreError::Smtp(format!(
                            "message delivery did not start within {} seconds of its scheduled time",
                            SEND_START_TIMEOUT.as_secs()
                        )));
                    }
                }
                "pending" | "inflight" => {}
                other => {
                    return Err(CoreError::Other(format!(
                        "send action entered an unknown state: {other}"
                    )));
                }
            }

            tokio::time::sleep(SEND_STATUS_POLL_INTERVAL).await;
        }
    }

    pub async fn save_draft(&self, args: SaveDraftArgs) -> Result<i64> {
        self.save_draft_as(args, None).await
    }

    /// Saves a draft the user wrote, or with `agent`, one an AI agent wrote
    /// (#237). An agent's draft stays the agent's until anyone else saves it,
    /// and an agent changes a draft only while it is its own, checked in the
    /// same transaction as the save.
    pub(crate) async fn save_draft_as(
        &self,
        args: SaveDraftArgs,
        agent: Option<String>,
    ) -> Result<i64> {
        // Resolve the visible From address independently of the authenticated
        // account identity. Only provider-discovered, verified identities can
        // cross this boundary; the canonical provider display name is stored.
        let sender = self
            .resolve_sender_identity(
                args.account_id,
                args.from.as_ref().map(|address| address.email.as_str()),
            )
            .await?
            .address();
        // Stage every attachment into an app-managed dir up front, so the paths
        // persisted to `draft_attachments` (and later read at dispatch) are
        // always files the app itself copied - never an arbitrary path handed
        // in by the composer. Snapshotting here also fixes the sent bytes at
        // compose time rather than whatever the source file becomes later.
        if args.attachments.len() > MAX_DRAFT_ATTACHMENTS {
            return Err(CoreError::Other(format!(
                "a draft can contain at most {MAX_DRAFT_ATTACHMENTS} attachments"
            )));
        }
        // Images in the HTML go out as parts of their own, so they count with
        // the attachments rather than the text.
        let embedded = args
            .body_html
            .as_deref()
            .map(crate::mime::embedded_images)
            .unwrap_or_default();
        let body_bytes = args
            .body_text
            .len()
            .saturating_add(args.body_html.as_ref().map_or(0, String::len))
            .saturating_sub(embedded.source_bytes);
        if body_bytes > MAX_DRAFT_BODY_BYTES {
            return Err(CoreError::Other(format!(
                "draft body exceeds the {} MiB safety limit",
                MAX_DRAFT_BODY_BYTES / (1024 * 1024)
            )));
        }
        if embedded.image_bytes > MAX_DRAFT_ATTACHMENT_BYTES {
            return Err(CoreError::Other(format!(
                "a draft's images and attachments can take at most {} MiB",
                MAX_DRAFT_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }
        // A save replaces the open draft, in place while it is still this
        // account's draft. Otherwise, as in Thunderbird, it becomes a new
        // draft: one sent or deleted elsewhere is kept, and one whose From
        // moved to another account goes there, its old copy removed once the
        // new one is saved. Only an in-place save may reuse staged files,
        // since removing the old copy removes its files.
        let previous = match args.draft_id {
            Some(id) => {
                self.db
                    .read(move |conn| {
                        Ok(conn
                            .query_row(
                                "SELECT account_id, is_draft FROM messages WHERE id = ?1",
                                rusqlite::params![id],
                                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
                            )
                            .optional()?)
                    })
                    .await?
            }
            None => None,
        };
        let (in_place, replaced) = match (args.draft_id, previous) {
            (Some(id), Some((account_id, true))) if account_id == args.account_id => {
                (Some(id), None)
            }
            (Some(id), Some((_, true))) => (None, Some(id)),
            _ => (None, None),
        };
        // An agent changes a draft only in place, never moving or recreating it.
        if agent.is_some() && args.draft_id.is_some() && in_place.is_none() {
            return Err(CoreError::NotFound("draft".into()));
        }
        let staging_root = self.paths.draft_attachments_dir();
        let reusable_paths = if let Some(draft_id) = in_place {
            self.db
                .read(move |conn| {
                    let mut statement = conn
                        .prepare("SELECT file_path FROM draft_attachments WHERE draft_id = ?1")?;
                    Ok(statement
                        .query_map(rusqlite::params![draft_id], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await?
        } else {
            Vec::new()
        };
        let mut reusable_canonical_paths = HashSet::new();
        for path in reusable_paths {
            if let Ok(path) = tokio::fs::canonicalize(path).await {
                reusable_canonical_paths.insert(path);
            }
        }
        let mut staged: Vec<crate::models::DraftAttachmentIn> =
            Vec::with_capacity(args.attachments.len());
        let mut created_paths: Vec<String> = Vec::new();
        let mut staged_bytes = embedded.image_bytes;
        for att in &args.attachments {
            let remaining = MAX_DRAFT_ATTACHMENT_BYTES.saturating_sub(staged_bytes);
            let staged_attachment = stage_draft_attachment(
                &staging_root,
                &att.file_path,
                &att.filename,
                remaining,
                &reusable_canonical_paths,
            )
            .await;
            let (file_path, file_size, created) = match staged_attachment {
                Ok(value) => value,
                Err(error) => {
                    for path in &created_paths {
                        remove_staged_attachment(&staging_root, path).await;
                    }
                    return Err(error);
                }
            };
            if created {
                created_paths.push(file_path.clone());
            }
            staged_bytes += file_size;
            staged.push(crate::models::DraftAttachmentIn {
                file_path,
                filename: att.filename.clone(),
                mime_type: att.mime_type.clone(),
            });
        }
        let retained_paths: HashSet<String> = staged
            .iter()
            .map(|attachment| attachment.file_path.clone())
            .collect();
        let by_agent = agent.is_some();
        let save_result = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                // An agent changes only its own draft, unchanged and not in
                // Trash or Spam. The check is part of the save transaction.
                if agent.is_some()
                    && let Some(id) = in_place
                    && !repo::agent_drafts::unchanged(&tx, id)?
                {
                    return Err(CoreError::NotFound("draft".into()));
                }

                let mail_protocol: MailProtocol = tx.query_row(
                    "SELECT mail_protocol FROM accounts WHERE id = ?1",
                    rusqlite::params![args.account_id],
                    |row| row.get(0),
                )?;
                let gmail = mail_protocol == MailProtocol::Gmail;
                // A user can compose immediately after OAuth, before the first
                // provider page has created folders. Give drafts a valid local
                // home up front; Gmail's names match the native label/synthetic
                // folders that label reconciliation will reuse.
                let drafts_folder = match repo::folders::by_role(
                    &tx,
                    args.account_id,
                    roles::DRAFTS,
                )? {
                    Some(folder) => folder.id,
                    None => repo::folders::upsert(
                        &tx,
                        args.account_id,
                        if gmail { "DRAFT" } else { "Drafts" },
                        Some("/"),
                        Some(roles::DRAFTS),
                    )?,
                };
                let gmail_all_folder = if gmail {
                    Some(match repo::folders::by_role(&tx, args.account_id, roles::ALL)? {
                        Some(folder) => folder.id,
                        None => repo::folders::upsert(
                            &tx,
                            args.account_id,
                            "[Gmail]/All Mail",
                            Some("/"),
                            Some(roles::ALL),
                        )?,
                    })
                } else {
                    None
                };

                // A requested read receipt goes to the From address.
                let receipt_to = if args.request_read_receipt {
                    vec![sender.clone()]
                } else {
                    Vec::new()
                };
                let mut left_thread = None;
                let draft_id = match in_place {
                    Some(id) => {
                        let updated = tx.execute(
                            "UPDATE messages SET subject = ?2, to_json = ?3, cc_json = ?4,
                                    bcc_json = ?5, date = ?6, from_name = ?7, from_addr = ?8,
                                    receipt_to = ?10, importance = ?11
                              WHERE id = ?1 AND account_id = ?9 AND is_draft = 1",
                            rusqlite::params![
                                id,
                                args.subject,
                                serde_json::to_string(&args.to)?,
                                serde_json::to_string(&args.cc)?,
                                serde_json::to_string(&args.bcc)?,
                                now_ms(),
                                sender.name,
                                sender.email,
                                args.account_id,
                                (!receipt_to.is_empty())
                                    .then(|| serde_json::to_string(&receipt_to))
                                    .transpose()?,
                                args.importance.as_i64(),
                            ],
                        )?;
                        if updated != 1 {
                            return Err(CoreError::NotFound("draft".into()));
                        }
                        left_thread = crate::sync::threading::place_reply_draft(&tx, id)?;
                        id
                    }
                    None => {
                        // A reply joins the conversation of the message it
                        // answers while it keeps to its topic, as it would on
                        // arrival, and its thread follows its subject on each
                        // save. One sent from another account, such as a reply
                        // to local mail, starts a thread of its own there.
                        let parent = match args.in_reply_to_message_id {
                            Some(parent_id) => repo::messages::get_row(&tx, parent_id)?
                                .filter(|parent| parent.account_id == args.account_id),
                            None => None,
                        };
                        let thread_id = match &parent {
                            Some(parent) => crate::sync::threading::reply_thread(
                                &tx,
                                parent,
                                &args.subject,
                                None,
                            )?,
                            None => None,
                        };
                        let tid = match thread_id {
                            Some(t) => t,
                            None => repo::threads::create(
                                &tx,
                                args.account_id,
                                None,
                                &crate::mime::base_subject(&args.subject),
                            )?,
                        };
                        let nm = repo::messages::NewMessage {
                            account_id: args.account_id,
                            folder_id: drafts_folder,
                            uid: None,
                            message_id: None,
                            gm_msgid: None,
                            gm_thrid: None,
                            subject: args.subject.clone(),
                            from: Some(sender.clone()),
                            to: args.to.clone(),
                            cc: args.cc.clone(),
                            bcc: args.bcc.clone(),
                            reply_to: Vec::new(),
                            date: now_ms(),
                            internal_date: None,
                            is_read: true,
                            is_starred: false,
                            is_draft: true,
                            is_outgoing: true,
                            is_automated: false,
                            has_attachments: false,
                            size: None,
                            snippet: crate::mime::make_snippet(&args.body_text),
                            references: Vec::new(),
                            list_unsubscribe: None,
                            list_unsubscribe_post: None,
                            list_id: None,
                            sender_addr: None,
                            sender_verification: Default::default(),
                            receipt_to,
                            receipt_confirm: false,
                            receipt_handled: false,
                            importance: args.importance,
                        };
                        let id = repo::messages::insert(&tx, &nm, tid)?;
                        let in_reply_to_header = args
                            .in_reply_to_message_id
                            .is_none()
                            .then(|| args.in_reply_to_header.as_deref().and_then(reply_header))
                            .flatten();
                        tx.execute(
                            "INSERT INTO drafts_meta
                                    (message_id, mode, in_reply_to_message_id, in_reply_to_header)
                             VALUES (?1, ?2, ?3, ?4)",
                            rusqlite::params![
                                id,
                                args.mode,
                                args.in_reply_to_message_id,
                                in_reply_to_header
                            ],
                        )?;
                        id
                    }
                };

                tx.execute(
                    "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)
                     ON CONFLICT(message_id) DO UPDATE SET text_body = excluded.text_body,
                                                           html_body = excluded.html_body",
                    rusqlite::params![draft_id, args.body_text, args.body_html],
                )?;
                // What was written is all its body now (#257).
                tx.execute(
                    "DELETE FROM written_bodies WHERE message_id = ?1",
                    rusqlite::params![draft_id],
                )?;
                tx.execute(
                    "UPDATE messages SET body_state = 'cached', snippet = ?2 WHERE id = ?1",
                    rusqlite::params![draft_id, crate::mime::make_snippet(&args.body_text)],
                )?;
                // Staged outgoing attachments: replace on every save.
                let old_paths = {
                    let mut statement = tx.prepare(
                        "SELECT file_path FROM draft_attachments WHERE draft_id = ?1",
                    )?;
                    statement
                        .query_map(rusqlite::params![draft_id], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                tx.execute(
                    "DELETE FROM draft_attachments WHERE draft_id = ?1",
                    rusqlite::params![draft_id],
                )?;
                for att in &staged {
                    tx.execute(
                        "INSERT INTO draft_attachments (draft_id, file_path, filename, mime_type)
                         VALUES (?1, ?2, ?3, ?4)",
                        rusqlite::params![draft_id, att.file_path, att.filename, att.mime_type],
                    )?;
                }
                // `get_draft` gave the parts that sync stored for the draft to
                // the composer: the images that the HTML shows go in it as
                // embedded data, and each other part is a file. Thus the saved
                // HTML and files replace all of them. A part that stays is
                // shown by no `cid:` link after the save, so it comes back as
                // a file, also in a draft that has no files.
                tx.execute(
                    "DELETE FROM attachments WHERE message_id = ?1",
                    rusqlite::params![draft_id],
                )?;
                tx.execute(
                    "UPDATE messages SET has_attachments = ?2 WHERE id = ?1",
                    rusqlite::params![draft_id, (!staged.is_empty()) as i64],
                )?;
                if let Some(all_folder) = gmail_all_folder {
                    // A draft edited in Trash goes back to Drafts.
                    repo::messages::set_uid_and_folder(&tx, draft_id, drafts_folder, None)?;
                    repo::gmail::set_message_folders(
                        &tx,
                        draft_id,
                        &[drafts_folder, all_folder],
                    )?;
                }
                let thread_id =
                    repo::messages::get_row(&tx, draft_id)?.and_then(|r| r.thread_id);
                if let Some(tid) = thread_id {
                    repo::threads::recompute(&tx, tid)?;
                }
                repo::search::index_message(&tx, draft_id)?;
                let security = repo::accounts::get_config(&tx, args.account_id)?.ok_or_else(|| CoreError::NotFound("account".into()))?.settings.security;
                // Protected drafts stay local until explicit Send. Even incomplete
                // recipient lists must never cause a plaintext server upload.
                let uploads_drafts = match mail_protocol {
                    MailProtocol::Gmail | MailProtocol::Jmap => true,
                    MailProtocol::Imap
                    | MailProtocol::Pop3
                    | MailProtocol::Local
                    | MailProtocol::Exchange => false,
                };
                let sync_remote_account = if !security.enabled() && uploads_drafts {
                    tx.execute(
                        "UPDATE pending_actions SET state='cancelled',finished_at=?2
                         WHERE message_id=?1 AND kind='save_draft' AND state='pending'",
                        rusqlite::params![draft_id, now_ms()],
                    )?;
                    repo::actions::enqueue(
                        &tx,
                        args.account_id,
                        "save_draft",
                        Some(draft_id),
                        thread_id,
                        &serde_json::json!({ "draftId": draft_id }),
                        None,
                    )?;
                    Some(args.account_id)
                } else {
                    None
                };
                match &agent {
                    Some(agent) => repo::agent_drafts::record(&tx, draft_id, agent)?,
                    None => repo::agent_drafts::forget(&tx, draft_id)?,
                }
                tx.commit()?;
                Ok((draft_id, thread_id, left_thread, sync_remote_account, old_paths))
            })
            .await;
        let (draft_id, thread_id, left_thread, sync_remote_account, old_paths) = match save_result {
            Ok(value) => value,
            Err(error) => {
                for path in &created_paths {
                    remove_staged_attachment(&staging_root, path).await;
                }
                return Err(error);
            }
        };
        // An agent saves while the draft can be open in a composer, or in
        // another call of the agent, that still uses the old files. Thus an
        // agent's save keeps them, and the cleanup at the next start removes
        // the files that no draft uses.
        if !by_agent {
            for path in old_paths {
                if !retained_paths.contains(&path) {
                    remove_staged_attachment(&staging_root, &path).await;
                }
            }
        }
        let thread_ids: Vec<i64> = thread_id.into_iter().chain(left_thread).collect();
        if !thread_ids.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        if let Some(account_id) = sync_remote_account {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        // The composer still uses the files that it opened for the earlier
        // draft, thus the new draft owns them now, and they stay.
        if let Some(earlier) = args.draft_id.filter(|&earlier| earlier != draft_id)
            && let Err(error) = pass_on_draft_files(&self.paths, earlier, draft_id).await
        {
            tracing::warn!(%error, draft_id, earlier, "could not pass on the files of a draft");
        }
        if let Some(previous) = replaced {
            // The new copy is saved, so a failure here leaves a duplicate in
            // the previous account rather than losing the message.
            if let Err(error) = self.delete_draft(previous).await {
                tracing::warn!(%error, draft = previous, "kept a moved draft's previous copy");
            }
        }
        Ok(draft_id)
    }

    /// Load the complete editable state for a saved draft. Message detail omits
    /// Bcc and app-managed attachment paths, so reopening from the rendered
    /// message alone would silently lose both on the next save.
    pub async fn get_draft(&self, draft_id: i64) -> Result<SaveDraftArgs> {
        let (mut draft, remote_attachments) = self
            .db
            .read(move |conn| {
                let mut draft = conn
                    .query_row(
                        // Its body as it was written, without a message it
                        // carries, which goes along as a file (#257).
                        "SELECT m.account_id, m.from_name, m.from_addr,
                                m.to_json, m.cc_json, m.bcc_json, m.subject,
                                COALESCE(CASE WHEN w.message_id IS NULL THEN b.text_body
                                              ELSE w.text_body END, ''),
                                CASE WHEN w.message_id IS NULL THEN b.html_body
                                     ELSE w.html_body END,
                                COALESCE(dm.mode, 'new'), dm.in_reply_to_message_id,
                                m.is_draft, dm.in_reply_to_header, m.receipt_to IS NOT NULL,
                                m.importance
                         FROM messages m
                         LEFT JOIN message_bodies b ON b.message_id = m.id
                         LEFT JOIN written_bodies w ON w.message_id = m.id
                         LEFT JOIN drafts_meta dm ON dm.message_id = m.id
                         WHERE m.id = ?1",
                        rusqlite::params![draft_id],
                        |row| {
                            let is_draft = row.get::<_, i64>(11)? != 0;
                            let from_name = row.get::<_, Option<String>>(1)?;
                            let from_email = row.get::<_, Option<String>>(2)?;
                            Ok((
                                SaveDraftArgs {
                                    draft_id: Some(draft_id),
                                    account_id: row.get(0)?,
                                    from: from_email.map(|email| Address {
                                        name: from_name,
                                        email,
                                    }),
                                    to: repo::parse_json_column(&row.get::<_, String>(3)?, 3)?,
                                    cc: repo::parse_json_column(&row.get::<_, String>(4)?, 4)?,
                                    bcc: repo::parse_json_column(&row.get::<_, String>(5)?, 5)?,
                                    subject: row.get(6)?,
                                    body_text: row.get(7)?,
                                    body_html: row.get(8)?,
                                    mode: row.get(9)?,
                                    in_reply_to_message_id: row.get(10)?,
                                    in_reply_to_header: row.get(12)?,
                                    attachments: Vec::new(),
                                    request_read_receipt: row.get(13)?,
                                    importance: Importance::from_i64(row.get(14)?),
                                },
                                is_draft,
                            ))
                        },
                    )
                    .optional()?
                    .ok_or_else(|| CoreError::NotFound("draft".into()))?;
                if !draft.1 {
                    return Err(CoreError::NotFound("draft".into()));
                }

                let mut stmt = conn.prepare(
                    "SELECT file_path, filename, mime_type
                     FROM draft_attachments WHERE draft_id = ?1 ORDER BY id",
                )?;
                draft.0.attachments = stmt
                    .query_map(rusqlite::params![draft_id], |row| {
                        Ok(crate::models::DraftAttachmentIn {
                            file_path: row.get(0)?,
                            filename: row.get(1)?,
                            mime_type: row.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let remote_attachments = if draft.0.attachments.is_empty() {
                    // A winmail.dat that lists the files inside it in its
                    // place doesn't count (#257).
                    let mut stmt = conn.prepare(
                        "SELECT id, COALESCE(filename, '')
                         FROM attachments
                         WHERE message_id = ?1 AND COALESCE(unpacked, 0) = 0
                         ORDER BY id",
                    )?;
                    stmt.query_map(rusqlite::params![draft_id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                } else {
                    Vec::new()
                };
                Ok((draft.0, remote_attachments))
            })
            .await?;

        // A draft saved on another device arrives with its images as inline
        // parts, which its HTML names by Content-ID. They go back into the
        // HTML as embedded data, as the composer keeps them, and a save
        // stores them that way.
        let mut shown = HashSet::new();
        if let Some(html) = draft.body_html.take() {
            let drawn = self
                .inline_cid_images(draft_id, html, InlineImageLimits::DRAFT)
                .await;
            draft.body_html = Some(drawn.html);
            shown = drawn.shown;
        }
        // Synced provider drafts have attachment descriptors, not composer
        // staging rows. Materialize those parts through the account's priority
        // reader so the composer shows them and the next save snapshots the
        // exact bytes into its managed staging directory. Every part the HTML
        // doesn't show stays a file of the draft, whatever its disposition.
        for (attachment_id, filename) in remote_attachments {
            if shown.contains(&attachment_id) {
                continue;
            }
            let file_path = self.get_attachment(attachment_id).await?;
            draft.attachments.push(crate::models::DraftAttachmentIn {
                file_path,
                // `stored_message` gives agents the same names.
                filename: if crate::mime::shown_attachment_name(&filename).is_empty() {
                    crate::mime::unnamed_attachment_name(attachment_id)
                } else {
                    crate::mime::decode_encoded_words(&filename)
                },
                mime_type: None,
            });
        }
        Ok(draft)
    }

    /// Delete a draft, and stop its scheduled send. Says whether a send was
    /// waiting, and whether another of the user's devices may still send it.
    pub async fn delete_draft(&self, draft_id: i64) -> Result<CancelledSend> {
        // Deleting the Email would not stop the mail server's hold on it
        // (RFC 8621 §7): the hold is cancelled first.
        let held = self
            .db
            .read(move |conn| repo::actions::held_send_of(conn, draft_id))
            .await?;
        if let Some(action) = held {
            self.unhold_send(action).await?;
        }
        self.forget_reply_reminder(draft_id).await;
        let group = self.group_view().await;
        let (thread_id, nudge_account, staged_paths, original, stopped, shared) = self
            .db
            .write(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT m.account_id, m.thread_id, m.folder_id, m.uid, m.is_draft,
                                COALESCE(f.role, ''), m.gm_msgid, m.gmail_draft_id,
                                a.mail_protocol, m.jmap_id, m.ews_id IS NOT NULL
                         FROM messages m LEFT JOIN folders f ON f.id = m.folder_id
                         JOIN accounts a ON a.id = m.account_id
                         WHERE m.id = ?1",
                        rusqlite::params![draft_id],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, Option<i64>>(1)?,
                                row.get::<_, Option<i64>>(2)?,
                                row.get::<_, Option<i64>>(3)?,
                                row.get::<_, i64>(4)? != 0,
                                row.get::<_, String>(5)?,
                                row.get::<_, Option<String>>(6)?,
                                row.get::<_, Option<String>>(7)?,
                                row.get::<_, MailProtocol>(8)?,
                                row.get::<_, Option<String>>(9)?,
                                row.get::<_, bool>(10)?,
                            ))
                        },
                    )
                    .optional()?
                    .ok_or_else(|| CoreError::NotFound("draft".into()))?;
                if !row.4 {
                    return Err(CoreError::NotFound("draft".into()));
                }

                // Or its mail server took it, and only filing it is left.
                let send_inflight = conn.query_row(
                    &format!(
                        "SELECT EXISTS(
                           SELECT 1 FROM pending_actions
                           WHERE message_id=?1 AND kind='send'
                             AND (state='inflight' OR (state='pending' AND {}))
                         )",
                        repo::actions::SEND_TAKEN
                    ),
                    rusqlite::params![draft_id],
                    |query_row| query_row.get::<_, bool>(0),
                )?;
                if send_inflight {
                    return Err(CoreError::Other(
                        "the draft is currently being submitted and cannot be deleted".into(),
                    ));
                }
                let sends = {
                    let mut statement = conn.prepare(
                        "SELECT id FROM pending_actions
                         WHERE message_id=?1 AND kind='send' AND state='pending'",
                    )?;
                    statement
                        .query_map([draft_id], |row| row.get::<_, i64>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                conn.execute(
                    "UPDATE pending_actions SET state='cancelled',finished_at=?2
                     WHERE message_id=?1 AND kind='send' AND state='pending'",
                    rusqlite::params![draft_id, now_ms()],
                )?;
                // Cancelled on every device that hears of it.
                let mut stopped = (!sends.is_empty()).then_some(CancelledSend::Cancelled);
                let mut shared = false;
                for action in sends {
                    let may_go_out = device_sync::stop_shared_send(conn, action, &group, now_ms())?;
                    shared |= may_go_out.is_some();
                    if may_go_out == Some(true) {
                        stopped = Some(CancelledSend::MayStillGoOut);
                    }
                }

                let mut original =
                    repo::messages::get_row(conn, draft_id)?.and_then(|row| row.raw_path);
                let mut nudge_account = None;
                let mut staged_paths = Vec::new();
                match row.8 {
                    MailProtocol::Jmap => {
                        conn.execute(
                            "UPDATE pending_actions SET state='cancelled',finished_at=?2
                             WHERE message_id=?1 AND kind='save_draft'
                               AND state IN ('pending','inflight')",
                            rusqlite::params![draft_id, now_ms()],
                        )?;
                        if let Some(remote_id) = row.9.as_deref() {
                            repo::actions::enqueue(
                                conn,
                                row.0,
                                "delete_draft",
                                None,
                                row.1,
                                &serde_json::json!({ "jmapEmailId": remote_id }),
                                None,
                            )?;
                            nudge_account = Some(row.0);
                        }
                        staged_paths = repo::messages::take_draft_attachment_paths(conn, draft_id)?;
                        repo::messages::delete(conn, draft_id)?;
                    }
                    MailProtocol::Gmail => {
                        // Cancel any queued autosaves before deleting the local
                        // row. If a remote resource already exists, retain its
                        // opaque ids in a message-independent delete action.
                        conn.execute(
                            "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
                             WHERE message_id = ?1 AND kind = 'save_draft'
                               AND state = 'pending'",
                            rusqlite::params![draft_id, now_ms()],
                        )?;
                        if row.6.is_some() || row.7.is_some() {
                            repo::actions::enqueue(
                                conn,
                                row.0,
                                "delete_draft",
                                None,
                                row.1,
                                &serde_json::json!({
                                    "gmailMessageId": row.6,
                                    "gmailDraftId": row.7,
                                }),
                                None,
                            )?;
                            nudge_account = Some(row.0);
                        }
                        staged_paths = repo::messages::take_draft_attachment_paths(conn, draft_id)?;
                        repo::messages::delete(conn, draft_id)?;
                    }
                    MailProtocol::Imap | MailProtocol::Exchange
                        if (row.3.is_some() || row.10) && row.5 != roles::TRASH =>
                    {
                        // This draft exists on the IMAP or Exchange server.
                        // Move it optimistically and queue the matching remote
                        // move so the next sync cannot resurrect the local row
                        // in Drafts.
                        let trash = repo::folders::by_role(conn, row.0, roles::TRASH)?
                            .ok_or_else(|| CoreError::NotFound("no trash folder".into()))?;
                        let payload = serde_json::json!({
                            "srcFolderId": row.2,
                            "srcUid": row.3,
                            "targetFolderId": trash.id,
                        });
                        repo::messages::set_uid_and_folder(conn, draft_id, trash.id, None)?;
                        // The draft stays, in Trash, and so does its original.
                        original = None;
                        repo::actions::enqueue(
                            conn,
                            row.0,
                            "trash",
                            Some(draft_id),
                            row.1,
                            &payload,
                            None,
                        )?;
                        nudge_account = Some(row.0);
                    }
                    MailProtocol::Imap
                    | MailProtocol::Pop3
                    | MailProtocol::Local
                    | MailProtocol::Exchange => {
                        // Purely local drafts have no remote copy to preserve.
                        staged_paths = repo::messages::take_draft_attachment_paths(conn, draft_id)?;
                        repo::messages::delete(conn, draft_id)?;
                    }
                }
                if let Some(tid) = row.1 {
                    repo::threads::recompute(conn, tid)?;
                }
                Ok((
                    row.1,
                    nudge_account,
                    staged_paths,
                    original,
                    stopped,
                    shared,
                ))
            })
            .await?;
        for path in staged_paths {
            remove_staged_attachment(&self.paths.draft_attachments_dir(), &path).await;
        }
        if let Some(original) = original
            && let Err(error) = tokio::fs::remove_file(&original).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, draft_id, "could not remove the original of a draft");
        }
        if let Some(thread_id) = thread_id {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread_id],
            });
        }
        if let Some(account_id) = nudge_account {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        if shared {
            self.device_sync_now();
        }
        Ok(match (held, stopped) {
            (_, Some(stopped)) => stopped,
            (Some(_), None) => CancelledSend::Cancelled,
            (None, None) => CancelledSend::NotScheduled,
        })
    }

    pub async fn queue_send(&self, args: QueueSendArgs) -> Result<QueueSendResult> {
        // A reminder at or before the time the message goes out would come
        // as it leaves.
        if let (Some(send_at), Some(remind_at)) = (args.send_at, args.remind_at)
            && remind_at <= send_at
        {
            return Err(CoreError::Other(
                "the reminder comes before the message goes out".into(),
            ));
        }
        let draft_id = args.draft_id;
        // Moved, or sent now: the mail server's hold on it ends first. The
        // message it held goes out as it is, never rebuilt from this
        // device's copy: held by another device, that copy lacks the
        // attachments. Editing a draft ends its schedule first, so the held
        // message is the draft as it stands.
        let mut held_email = None;
        if let Some(action) = self
            .db
            .read(move |conn| repo::actions::held_send_of(conn, draft_id))
            .await?
        {
            held_email = self
                .db
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT json_extract(payload, '$.jmapHeld.emailId')
                         FROM pending_actions WHERE id = ?1",
                        [action],
                        |row| row.get::<_, Option<String>>(0),
                    )?)
                })
                .await?;
            self.unhold_send(action).await?;
        }
        let (policy, sender, recipients, protocol) = self
            .db
            .read(move |conn| {
                let detail = repo::messages::detail(conn, draft_id)?;
                let config = repo::accounts::get_config(conn, detail.account_id)?
                    .ok_or_else(|| CoreError::NotFound("account".into()))?;
                if !config.sends_mail() {
                    return Err(receive_only_error(&config));
                }
                let bcc: String = conn.query_row(
                    "SELECT bcc_json FROM messages WHERE id=?1 AND is_draft=1",
                    [draft_id],
                    |r| r.get(0),
                )?;
                let mut recipients = detail.to;
                recipients.extend(detail.cc);
                recipients.extend(serde_json::from_str::<Vec<Address>>(&bcc)?);
                let sender = detail.from.email;
                if repo::sender_identities::get_verified(conn, detail.account_id, &sender)?
                    .is_none()
                {
                    return Err(CoreError::Other(format!(
                        "{sender} is not an authorized sender identity for this account"
                    )));
                }
                Ok((
                    config.settings.security,
                    sender,
                    recipients,
                    config.mail_protocol,
                ))
            })
            .await?;
        crate::mail_security::Gpg::default()
            .preflight(&policy, &sender, &recipients)
            .await?;
        // With Flectar Mail Sync, a scheduled send can go out from any of
        // the user's devices: a Gmail or JMAP draft waits on the mail
        // server, and an IMAP or POP3 message travels in its record. A
        // protected draft never reaches the mail server, so a Gmail or JMAP
        // one stays with this device; an IMAP or POP3 one travels already
        // signed and encrypted, and other devices send it without the keys.
        // A JMAP server that holds scheduled mail sends it even with every
        // device off, from the account's Scheduled mailbox.
        let server_hold = match (protocol, args.send_at) {
            (MailProtocol::Jmap, Some(send_at)) if !policy.enabled() => {
                self.db
                    .read(move |conn| server_holds(conn, draft_id, send_at))
                    .await?
            }
            _ => false,
        };
        let share_as = match protocol {
            // A held message stays this device's send: shared, it would be
            // uploaded again from this device's copy.
            MailProtocol::Gmail | MailProtocol::Jmap
                if args.send_at.is_some()
                    && !policy.enabled()
                    && !server_hold
                    && held_email.is_none() =>
            {
                self.shared_send_device()
            }
            MailProtocol::Imap | MailProtocol::Pop3 if args.send_at.is_some() => {
                self.shared_send_device()
            }
            _ => None,
        };
        let uploads_drafts = matches!(protocol, MailProtocol::Gmail | MailProtocol::Jmap);
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let dispatch_at = args
            .send_at
            .unwrap_or_else(|| now_ms() + settings.undo_send_seconds * 1000);

        let draft_id = args.draft_id;
        let scheduled = args.send_at.is_some();
        let shared = share_as.is_some();
        let remind_at = args.remind_at;
        let (action_id, account_id, thread_id, unshared) = self
            .db
            .write(move |conn| {
                let mut unshared = false;
                let row = repo::messages::get_row(conn, draft_id)?
                    .ok_or_else(|| CoreError::NotFound("draft".into()))?;
                // "Remind me if no reply" names the message by the
                // Message-ID it goes out with.
                let remind = |conn: &rusqlite::Connection| -> Result<()> {
                    if let Some(remind_at) = remind_at {
                        let (message_id, _) = name_draft(conn, draft_id)?;
                        repo::reply_reminders::set(conn, row.account_id, &message_id, remind_at)?;
                    }
                    Ok(())
                };
                if let Some(me) = &share_as {
                    let tx = conn.transaction()?;
                    let action =
                        schedule_shared_send(&tx, &row, &policy, dispatch_at, me, uploads_drafts)?;
                    remind(&tx)?;
                    tx.commit()?;
                    return Ok((action, row.account_id, row.thread_id, false));
                }
                let tx = conn.transaction()?;
                remind(&tx)?;
                let conn = &tx;
                conn.execute(
                    "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
                     WHERE message_id = ?1 AND kind = 'save_draft' AND state = 'pending'",
                    rusqlite::params![draft_id, now_ms()],
                )?;
                let mut payload = serde_json::json!({
                    "draftId": draft_id,
                    "mailSecurity": policy,
                    "scheduled": scheduled,
                });
                if let Some(email) = &held_email {
                    payload["jmapPreparedEmailId"] = serde_json::json!(email);
                }
                // Handed to the JMAP server at once, it waits there.
                let not_before = if server_hold {
                    payload["serverHold"] = serde_json::Value::Bool(true);
                    payload["sendAt"] = serde_json::json!(dispatch_at);
                    now_ms()
                } else {
                    dispatch_at
                };
                // One send per draft: queueing it again moves the waiting
                // send to the new time instead of sending it twice. One the
                // mail server took is still on its way.
                let queued: Option<(i64, String, bool)> = conn
                    .query_row(
                        &format!(
                            "SELECT id, state, {} FROM pending_actions
                             WHERE message_id = ?1 AND kind = 'send'
                               AND state IN ('pending', 'inflight', 'failed')
                             ORDER BY id DESC LIMIT 1",
                            repo::actions::SEND_TAKEN
                        ),
                        rusqlite::params![draft_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                if let Some((action_id, state, taken)) = queued {
                    if state == "inflight" || taken {
                        return Err(CoreError::Other("this message is being sent".into()));
                    }
                    // Shared with the other devices before, it is this
                    // device's own send now: they forget it, or it would
                    // still go out at the old time.
                    if let Some(send) = repo::synced_sends::by_action(conn, action_id)?
                        .filter(|send| send.state == repo::synced_sends::SCHEDULED)
                    {
                        repo::synced_sends::set_state(
                            conn,
                            &send.sync_id,
                            repo::synced_sends::CANCELLED,
                            None,
                            now_ms(),
                        )?;
                        repo::synced_sends::set_action(conn, &send.sync_id, None)?;
                        unshared = true;
                    }
                    conn.execute(
                        "UPDATE pending_actions SET state = 'pending', not_before = ?2,
                                payload = ?3, attempts = 0, last_error = NULL
                         WHERE id = ?1",
                        rusqlite::params![action_id, not_before, payload.to_string()],
                    )?;
                    tx.commit()?;
                    return Ok((action_id, row.account_id, row.thread_id, unshared));
                }
                let aid = repo::actions::enqueue(
                    conn,
                    row.account_id,
                    "send",
                    Some(draft_id),
                    row.thread_id,
                    &payload,
                    Some(not_before),
                )?;
                tx.commit()?;
                Ok((aid, row.account_id, row.thread_id, unshared))
            })
            .await?;
        if remind_at.is_some() || unshared {
            self.device_sync_now();
        }
        // A scheduled draft joins the Scheduled view.
        if let (true, Some(thread)) = (scheduled, thread_id) {
            self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread],
            });
        }
        if shared {
            // Upload the draft, and share the schedule. The send goes out
            // once one device claims it.
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
            self.device_sync_now();
            return Ok(QueueSendResult {
                action_id,
                draft_id,
                dispatch_at,
            });
        }

        // Fire exactly when the send comes due instead of waiting for the
        // scheduler's next tick (up to TICK_SECS of extra slop, which made even
        // an immediate send feel sluggish). The scheduler still covers restarts
        // and any timer this task misses. Only armed for near-term sends; far
        // future "send later" relies on the scheduler so we don't hold a task
        // sleeping for hours.
        if server_hold {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        let delay_ms = (dispatch_at - now_ms()).max(0);
        if delay_ms <= 15 * 60 * 1000 {
            let core = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms as u64)).await;
                core.nudge(Some(account_id), || SyncCmd::RunActions).await;
            });
        }
        Ok(QueueSendResult {
            action_id,
            draft_id,
            dispatch_at,
        })
    }

    /// Read a downloaded message's original file. A POP3 account keeps the
    /// only copy of its mail here, so when the file has gone missing it is
    /// downloaded again while the server still has the message.
    pub(crate) async fn read_original(
        &self,
        account_id: i64,
        message_id: i64,
        path: &str,
        max_bytes: usize,
        context: &'static str,
    ) -> Result<Vec<u8>> {
        let error = match crate::file_io::read(path, max_bytes, context).await {
            Ok(raw) => return Ok(raw),
            Err(error) => error,
        };
        let protocol = self.account_protocol(account_id).await?;
        let missing = !tokio::fs::try_exists(path).await.unwrap_or(true);
        match protocol {
            MailProtocol::Pop3 if missing => {}
            // Imported mail has no other copy here to restore from.
            MailProtocol::Pop3
            | MailProtocol::Gmail
            | MailProtocol::Imap
            | MailProtocol::Jmap
            | MailProtocol::Local
            | MailProtocol::Exchange => {
                return Err(error);
            }
        }
        let handle = self
            .handles
            .read()
            .await
            .get(&account_id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
        let restored = handle.restore_message(message_id).await?;
        crate::file_io::read(restored, max_bytes, context).await
    }

    /// The single-flight lock of attachment `attachment_id`: a second caller
    /// waits for the first one's download and finds its file.
    async fn attachment_lock(&self, attachment_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.attachment_locks.lock().await;
        match locks.get(&attachment_id).and_then(std::sync::Weak::upgrade) {
            Some(lock) => lock,
            None => {
                if locks.len() >= 64 {
                    locks.retain(|_, lock| lock.strong_count() > 0);
                }
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(attachment_id, Arc::downgrade(&lock));
                lock
            }
        }
    }

    /// Return a stable cached attachment path. Legacy messages extract from
    /// their raw MIME; selectively-cached messages download only the requested
    /// IMAP section through the priority reader. A file inside a winmail.dat
    /// comes out of the winmail.dat's copy, and a winmail.dat lists the files
    /// inside it in its place once it's here (#257). A file of a draft gives
    /// the file that the composer attached.
    pub async fn get_attachment(&self, attachment_id: i64) -> Result<String> {
        // A file of a draft is already here, as the composer attached it.
        if let Some(row_id) = draft_files::staged_row_id(attachment_id) {
            return self.staged_file_path(row_id).await;
        }
        let fetch_lock = self.attachment_lock(attachment_id).await;
        let _fetch_guard = fetch_lock.lock().await;

        // This read deliberately happens after acquiring the single-flight
        // lock: a concurrent caller may just have populated `file_path`.
        let stored = self.stored_attachment(attachment_id).await?;
        if let Some(container_id) = stored.parent_id {
            return self.file_inside(container_id, attachment_id, stored).await;
        }
        let unread = stored.unpacked.is_none()
            && crate::mime::holds_files(stored.mime_type.as_deref(), stored.filename.as_deref());
        let name = stored.filename.clone();
        let path = self.cached_attachment(attachment_id, stored).await?;
        if unread {
            self.unpack(attachment_id, &path, name).await;
        }
        Ok(path)
    }

    /// What attachment `attachment_id` stands for (#257): the files inside a
    /// winmail.dat, or the message an Outlook message file holds, fetched and
    /// read first if need be, or else itself. The reader lists these in its
    /// place, with the files of that message, and a forward sends them.
    pub async fn files_inside(&self, attachment_id: i64) -> Result<Vec<AttachmentMeta>> {
        self.get_attachment(attachment_id).await?;
        self.db
            .read(move |conn| repo::messages::listed_as(conn, attachment_id))
            .await
    }

    async fn stored_attachment(&self, attachment_id: i64) -> Result<StoredAttachment> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT message_id, part_id, imap_section, filename, mime_type, file_path,
                            jmap_blob_id, parent_id, unpacked
                     FROM attachments WHERE id = ?1",
                    rusqlite::params![attachment_id],
                    |r| {
                        Ok(StoredAttachment {
                            message_id: r.get(0)?,
                            part_id: r.get(1)?,
                            imap_section: r.get(2)?,
                            filename: r.get(3)?,
                            mime_type: r.get(4)?,
                            file_path: r.get(5)?,
                            jmap_blob_id: r.get(6)?,
                            parent_id: r.get(7)?,
                            unpacked: r.get(8)?,
                        })
                    },
                )
                .map_err(Into::into)
            })
            .await
    }

    /// `file_path`, the copy of attachment `attachment_id`, while it's still
    /// on disk.
    async fn still_cached(&self, attachment_id: i64, file_path: Option<String>) -> Option<String> {
        let path = file_path?;
        tokio::fs::metadata(&path).await.ok()?;
        if let Err(error) = self
            .index_attachment_text(attachment_id, std::path::Path::new(&path))
            .await
        {
            tracing::debug!(%error,"attachment text indexing deferred");
        }
        Some(path)
    }

    /// The cached copy of attachment `attachment_id`, whose row is `stored`,
    /// downloaded or extracted first if need be.
    async fn cached_attachment(
        &self,
        attachment_id: i64,
        stored: StoredAttachment,
    ) -> Result<String> {
        let StoredAttachment {
            message_id,
            part_id,
            imap_section,
            filename,
            mime_type,
            file_path,
            jmap_blob_id,
            ..
        } = stored;
        if let Some(path) = self.still_cached(attachment_id, file_path).await {
            return Ok(path);
        }

        let row = self
            .db
            .read(move |conn| repo::messages::get_row(conn, message_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("message".into()))?;

        // Prefer the legacy raw cache when it is healthy. If its file was
        // removed/corrupted but this row also has an IMAP section, safely fall
        // through to the remote section instead of making the attachment
        // permanently inaccessible because of a stale `raw_path`.
        let legacy = match (
            row.raw_path.as_ref().filter(|_| jmap_blob_id.is_none()),
            part_id.as_deref(),
        ) {
            (Some(raw_path), Some(part_id)) => {
                match self
                    .read_original(
                        row.account_id,
                        message_id,
                        raw_path,
                        MAX_CACHED_MESSAGE_BYTES,
                        "cached message",
                    )
                    .await
                {
                    Ok(raw) => match crate::mime::extract_attachment(&raw, part_id) {
                        Ok(value) => Some(value),
                        Err(error) if imap_section.is_none() => return Err(error),
                        Err(_) => None,
                    },
                    Err(error) if imap_section.is_none() => return Err(error),
                    Err(_) => None,
                }
            }
            (Some(_), None) if imap_section.is_none() => {
                return Err(CoreError::NotFound("attachment part".into()));
            }
            _ => None,
        };
        let (bytes, parsed_name) = if let Some(value) = legacy {
            value
        } else {
            let handle = self
                .handles
                .read()
                .await
                .get(&row.account_id)
                .cloned()
                .ok_or_else(|| CoreError::NotFound(format!("account {}", row.account_id)))?;
            (handle.fetch_attachment(attachment_id).await?, None)
        };
        self.store_attachment_file(
            attachment_id,
            message_id,
            row.account_id,
            filename.or(parsed_name),
            mime_type.as_deref(),
            &bytes,
        )
        .await
    }

    /// The copy of file `attachment_id`, whose row is `stored`, which
    /// attachment `container_id` holds (#257): cut out of the container's
    /// own copy, fetched first if need be.
    async fn file_inside(
        &self,
        container_id: i64,
        attachment_id: i64,
        stored: StoredAttachment,
    ) -> Result<String> {
        let StoredAttachment {
            message_id,
            part_id,
            filename,
            mime_type,
            file_path,
            ..
        } = stored;
        if let Some(path) = self.still_cached(attachment_id, file_path).await {
            return Ok(path);
        }
        let part_id = part_id.ok_or_else(|| CoreError::NotFound("attachment part".into()))?;
        let account_id = self
            .db
            .read(move |conn| repo::messages::get_row(conn, message_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("message".into()))?
            .account_id;
        let container = {
            let fetch_lock = self.attachment_lock(container_id).await;
            let _fetch_guard = fetch_lock.lock().await;
            let stored = self.stored_attachment(container_id).await?;
            self.cached_attachment(container_id, stored).await?
        };
        let stream =
            crate::file_io::read(&container, MAX_CACHED_MESSAGE_BYTES, "attachment cache").await?;
        let name = filename.clone();
        let bytes =
            tokio::task::spawn_blocking(move || cut_file_inside(stream, &part_id, name.as_deref()))
                .await
                .map_err(|error| CoreError::Other(error.to_string()))?
                .ok_or_else(|| CoreError::NotFound("attachment part".into()))?;
        self.store_attachment_file(
            attachment_id,
            message_id,
            account_id,
            filename,
            mime_type.as_deref(),
            &bytes,
        )
        .await
    }

    /// Writes `bytes`, attachment `attachment_id` of message `message_id` in
    /// account `account_id`, named `name`, to its stable place in the cache,
    /// and records it there.
    async fn store_attachment_file(
        &self,
        attachment_id: i64,
        message_id: i64,
        account_id: i64,
        name: Option<String>,
        mime_type: Option<&str>,
        bytes: &[u8],
    ) -> Result<String> {
        let mut safe_name = safe_filename(
            &name
                .map(|name| crate::mime::shown_attachment_name(&name))
                .unwrap_or_else(|| crate::mime::unnamed_attachment_name(attachment_id)),
        );
        // Invites and other body parts often carry no filename; give the temp
        // file an extension from its MIME type so opening it hands off to the
        // right app (a `text/calendar` part becomes `*.ics`, not a bare name
        // the OS opens in a text editor or refuses to open at all).
        if std::path::Path::new(&safe_name).extension().is_none()
            && let Some(ext) = mime_type.and_then(ext_for_mime)
        {
            safe_name.push('.');
            safe_name.push_str(ext);
        }
        let dir =
            attachment_cache_dir(&self.db, &self.paths, account_id, message_id, attachment_id)
                .await?;
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(&safe_name);
        // Defense in depth: `safe_filename` guarantees a single path component,
        // so the write lands directly inside the per-attachment directory.
        // Refuse rather than write if that invariant ever regresses.
        if path.parent() != Some(dir.as_path()) {
            return Err(CoreError::Other(
                "attachment name did not reduce to a safe file name".into(),
            ));
        }
        crate::file_io::write_atomic(&path, bytes, "attachment cache").await?;

        let path_str = path.to_string_lossy().to_string();
        let p = path_str.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE attachments SET file_path = ?2 WHERE id = ?1",
                    rusqlite::params![attachment_id, p],
                )?;
                Ok(())
            })
            .await?;
        if let Err(error) = self.index_attachment_text(attachment_id, &path).await {
            tracing::debug!(%error,"attachment text indexing deferred");
        }
        Ok(path_str)
    }

    /// Lists in place of attachment `attachment_id`, named `name`, what it
    /// holds, read from its copy at `path` (#257): the files inside a
    /// winmail.dat, or the message an Outlook message file holds, as a .eml
    /// file, and that message's files. That message also shows below the
    /// text of its mail. One that can't be read, or holds nothing, lists as
    /// itself as any other file does, as eM Client and Roundcube list them.
    /// Its download stands either way.
    async fn unpack(&self, attachment_id: i64, path: &str, name: Option<String>) {
        let inside = match read_inside(path, name).await {
            Ok(inside) => inside,
            Err(error) => {
                tracing::debug!(attachment_id, %error, "attachment holding files not read");
                return;
            }
        };
        let (files, message) = match inside {
            Some(Inside { files, message }) => (Some(files), message),
            None => (None, None),
        };
        match self
            .db
            .write(move |conn| {
                repo::messages::set_files_inside(
                    conn,
                    attachment_id,
                    files.as_deref(),
                    message.as_ref(),
                )
            })
            .await
        {
            Ok(Some(thread_id)) => self.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread_id],
            }),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(attachment_id, %error, "could not list the files an attachment holds");
            }
        }
    }

    /// Reads in the background the attachments holding files among
    /// `attachments`, newest first, that [`to_unpack_on_open`] picks, so
    /// opening their mail shows what they hold (#257). A MailUpdated event
    /// brings it.
    fn unpack_on_open<'a>(&self, attachments: impl Iterator<Item = &'a AttachmentMeta>) {
        let ids = to_unpack_on_open(attachments);
        if ids.is_empty() {
            return;
        }
        let core = self.clone();
        tokio::spawn(async move {
            for id in ids {
                if let Err(error) = core.get_attachment(id).await {
                    tracing::debug!(attachment_id = id, %error, "attachment holding files not fetched");
                }
            }
        });
    }

    /// Compose "To" autocomplete. `account_id` Some scopes suggestions to the
    /// sending account's own contacts; None returns contacts across all accounts
    /// (the "show contacts from all accounts" setting).
    pub async fn list_contacts(
        &self,
        prefix: String,
        account_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Address>> {
        self.db
            .read(move |conn| {
                let settings = repo::settings::get(conn)?;
                let account_id = if settings.contact_suggest_all_accounts {
                    None
                } else {
                    account_id
                };
                repo::contacts::autocomplete(
                    conn,
                    &prefix,
                    account_id,
                    settings.suggest_learned_contacts,
                    limit.clamp(1, 50),
                )
            })
            .await
    }

    /// Contact suggestions for the search screen: every query token must match
    /// (accent-insensitive), ranked by how much the user emails that contact.
    /// Search operators are stripped first so "from:x be" still suggests on "be".
    pub async fn suggest_contacts(
        &self,
        query: String,
        limit: i64,
    ) -> Result<Vec<ContactSuggestion>> {
        let text = search::parse(&query).text;
        self.db
            .read(move |conn| {
                let settings = repo::settings::get(conn)?;
                repo::contacts::suggest(
                    conn,
                    &text,
                    None,
                    settings.suggest_learned_contacts,
                    limit.clamp(1, 20),
                )
            })
            .await
    }

    /// Full records for the contacts workspace (including an empty-query list).
    pub async fn list_contact_records(
        &self,
        query: String,
        limit: i64,
    ) -> Result<Vec<ContactRecord>> {
        self.db
            .read(move |conn| repo::contacts::list_records(conn, &query, limit))
            .await
    }

    /// One strict page for the dedicated contacts workspace. Filtering lives
    /// in SQLite so infinite scrolling never needs to preload the directory.
    pub async fn list_contact_record_page(
        &self,
        query: String,
        account_id: Option<i64>,
        favorites_only: bool,
        suggestions_only: bool,
        cursor: Option<ContactRecordCursor>,
        limit: i64,
    ) -> Result<ContactRecordPage> {
        self.db
            .read(move |conn| {
                repo::contacts::list_record_page(
                    conn,
                    &query,
                    account_id,
                    favorites_only,
                    suggestions_only,
                    cursor.as_ref(),
                    limit.clamp(1, 100),
                )
            })
            .await
    }

    /// Clear local mail-derived people data without touching manual or
    /// CardDAV-backed contacts.
    pub async fn clear_contact_suggestions(&self) -> Result<usize> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let removed = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let removed = repo::contacts::clear_suggestions(&tx, now_ms)?;
                tx.commit()?;
                Ok(removed)
            })
            .await?;
        self.bus.emit(CoreEvent::ContactsUpdated { account_id: 0 });
        Ok(removed)
    }

    pub async fn contact_photo(&self, hash: String) -> Result<Option<Vec<u8>>> {
        self.db
            .read(move |conn| repo::contact_entries::photo_bytes(conn, &hash))
            .await
    }

    pub async fn resolve_contact_conflict(
        &self,
        id: i64,
        revision: i64,
        keep_local: bool,
    ) -> Result<()> {
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                if !repo::jmap_contacts::resolve_conflict(&tx, id, revision, keep_local)? {
                    repo::carddav::resolve_conflict(&tx, id, revision, keep_local)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.bus.emit(CoreEvent::ContactsUpdated { account_id: 0 });
        self.nudge_card(None).await;
        Ok(())
    }

    /// Save a contact. A new contact, or a promoted suggestion, created for a
    /// single account is also uploaded to that account's address book.
    pub async fn save_contact(&self, record: ContactRecord) -> Result<ContactRecord> {
        let saved = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let id = repo::contact_entries::save(&tx, &record)?;
                if let [account_id] = record.account_ids[..]
                    && record.id <= 0
                    && !repo::carddav::attach_new_contact(&tx, account_id, id)?
                {
                    repo::jmap_contacts::attach_new_contact(&tx, account_id, id)?;
                }
                let saved = repo::contacts::get_record(&tx, id)?
                    .ok_or_else(|| CoreError::Other("Contact no longer exists".into()))?;
                tx.commit()?;
                Ok(saved)
            })
            .await?;
        self.nudge_card(None).await;
        Ok(saved)
    }

    /// What importing a vCard file would do: how many of its contacts are
    /// new, already saved, or unreadable, or why it can't be imported.
    pub async fn preview_contact_import(&self, file: Vec<u8>) -> Result<ContactImportPreview> {
        let imported = match read_contact_file(file).await? {
            Ok(imported) => imported,
            Err(problem) => {
                return Ok(ContactImportPreview {
                    problem: Some(problem),
                    ..Default::default()
                });
            }
        };
        self.db
            .read(move |conn| {
                let mut preview = ContactImportPreview {
                    unreadable: imported.unreadable,
                    ..Default::default()
                };
                let mut earlier = carddav::import::EarlierCards::default();
                for card in &imported.cards {
                    // A card repeating an earlier one of the file finds it
                    // saved by the time the import reaches it.
                    let repeated = earlier.repeats(card);
                    if repeated || repo::contact_entries::duplicate_of(conn, card)?.is_some() {
                        preview.duplicates += 1;
                    } else {
                        preview.new += 1;
                    }
                }
                Ok(preview)
            })
            .await
    }

    /// Save the contacts of a vCard file. New contacts go to the address
    /// book of `account_id` where it has one that takes them, and are saved
    /// on this device otherwise. `duplicates` says what happens to contacts
    /// already saved.
    pub async fn import_contacts(
        &self,
        file: Vec<u8>,
        account_id: Option<i64>,
        duplicates: ImportedDuplicates,
    ) -> Result<ContactImportOutcome> {
        let imported = read_contact_file(file)
            .await?
            .map_err(|problem| CoreError::Other(format!("{problem:?}")))?;
        let outcome = self
            .db
            .write(move |conn| {
                let mut tx = conn.transaction()?;
                let mut outcome = ContactImportOutcome {
                    unreadable: imported.unreadable,
                    ..Default::default()
                };
                let add = |tx: &rusqlite::Connection, card: &carddav::vcard::Card| -> Result<()> {
                    let id = repo::contact_entries::store(tx, None, card)?;
                    if let Some(account_id) = account_id
                        && !repo::carddav::attach_new_contact(tx, account_id, id)?
                    {
                        repo::jmap_contacts::attach_new_contact(tx, account_id, id)?;
                    }
                    Ok(())
                };
                for card in &imported.cards {
                    let Some(saved_id) = repo::contact_entries::duplicate_of(&tx, card)? else {
                        add(&tx, card)?;
                        outcome.added += 1;
                        continue;
                    };
                    match duplicates {
                        ImportedDuplicates::Skip => outcome.skipped += 1,
                        ImportedDuplicates::Add => {
                            // An address book names each card by its UID.
                            let copy = carddav::import::with_new_uid(card).ok_or_else(|| {
                                CoreError::Other("contact could not be copied".into())
                            })?;
                            add(&tx, &copy)?;
                            outcome.added += 1;
                        }
                        ImportedDuplicates::Merge => {
                            let merged =
                                repo::contacts::get_record(&tx, saved_id)?.and_then(|saved| {
                                    repo::contact_entries::merged(&saved, card.record())
                                });
                            let Some(merged) = merged else {
                                outcome.skipped += 1;
                                continue;
                            };
                            // A read-only or conflicting contact stays as it is.
                            let savepoint = tx.savepoint()?;
                            if repo::contact_entries::save(&savepoint, &merged).is_ok() {
                                savepoint.commit()?;
                                outcome.merged += 1;
                            } else {
                                outcome.skipped += 1;
                            }
                        }
                    }
                }
                tx.commit()?;
                Ok(outcome)
            })
            .await?;
        self.bus.emit(CoreEvent::ContactsUpdated { account_id: 0 });
        self.nudge_card(None).await;
        Ok(outcome)
    }

    /// Every saved contact as one vCard file, and how many it holds.
    pub async fn export_contacts(&self) -> Result<(String, usize)> {
        self.db
            .read(|conn| repo::contact_entries::export(conn))
            .await
    }

    /// Delete a saved contact as of `revision`, or forget a suggestion.
    pub async fn delete_contact(&self, id: i64, revision: i64) -> Result<()> {
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::contact_entries::delete(&tx, id, revision)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.nudge_card(None).await;
        Ok(())
    }

    /// Connect an RFC 6352 CardDAV service. Discovery is also the connection
    /// test, so neither configuration nor credentials survive a failed probe.
    pub async fn connect_carddav(&self, args: ConnectCardDavArgs) -> Result<Vec<AddressBook>> {
        let account_id = args.account_id;
        if self
            .db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .is_none()
        {
            return Err(CoreError::NotFound(format!("account {account_id}")));
        }
        let mut base_url = args.url.trim().to_owned();
        if base_url.is_empty() {
            return Err(CoreError::CardDav("server URL is required".into()));
        }
        if !base_url.contains("://") {
            base_url = format!("https://{base_url}");
        }
        if args.password.is_empty() {
            return Err(CoreError::CardDav("app password is required".into()));
        }
        credentials::check_available_async(self.credentials.clone()).await?;
        let transport = carddav::http::HttpTransport::new(
            net::proxy::Owner::Account(args.account_id),
            carddav::http::DavAuth::Basic(args.username.clone(), args.password.clone()),
            &base_url,
        )?;
        let discovered = carddav::discovery::discover(&transport, &base_url).await?;

        let previous_password =
            credentials::load_async(self.credentials.clone(), account_id, Slot::CarddavPassword)
                .await
                .ok();
        credentials::store_async(
            self.credentials.clone(),
            account_id,
            Slot::CarddavPassword,
            args.password,
        )
        .await?;
        let config = repo::carddav::CardDavConfig {
            account_id,
            kind: CardDavKind::Generic,
            base_url,
            username: args.username,
            principal_url: discovered.principal_url,
            home_set_url: discovered.home_set_url,
            enabled: true,
            last_error: None,
        };
        let books = discovered.addressbooks;
        let persisted = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::carddav::save_discovery(&tx, &config, &books)?;
                let result = repo::carddav::list_addressbooks(&tx, Some(account_id))?;
                tx.commit()?;
                Ok(result)
            })
            .await;
        let books = match persisted {
            Ok(books) => books,
            Err(error) => {
                if let Some(password) = previous_password {
                    let _ = credentials::store_async(
                        self.credentials.clone(),
                        account_id,
                        Slot::CarddavPassword,
                        password,
                    )
                    .await;
                } else {
                    let _ = credentials::delete_async(
                        self.credentials.clone(),
                        account_id,
                        Slot::CarddavPassword,
                    )
                    .await;
                }
                return Err(error);
            }
        };
        self.spawn_card_task(account_id).await;
        self.nudge_card(Some(account_id)).await;
        Ok(books)
    }

    pub async fn list_carddav_connections(&self) -> Result<Vec<CardDavConnection>> {
        self.db
            .read(|conn| repo::carddav::list_connections(conn))
            .await
    }

    pub async fn list_addressbooks(&self, account_id: Option<i64>) -> Result<Vec<AddressBook>> {
        self.db
            .read(move |conn| repo::carddav::list_addressbooks(conn, account_id))
            .await
    }

    pub async fn set_account_carddav_enabled(&self, account_id: i64, enabled: bool) -> Result<()> {
        let found = self
            .db
            .write(move |conn| repo::carddav::set_enabled(conn, account_id, enabled))
            .await?;
        if !found {
            return Err(CoreError::NotFound("CardDAV connection".into()));
        }
        if enabled {
            if !self.card_handles.read().await.contains_key(&account_id) {
                self.spawn_card_task(account_id).await;
            }
            self.nudge_card(Some(account_id)).await;
        } else {
            if let Some(handle) = self.card_handles.write().await.remove(&account_id) {
                handle.abort();
            }
        }
        Ok(())
    }

    pub async fn disconnect_carddav(&self, account_id: i64) -> Result<()> {
        if let Some(handle) = self.card_handles.write().await.remove(&account_id) {
            handle.abort();
        }
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::carddav::disconnect(&tx, account_id)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        let _ =
            credentials::delete_async(self.credentials.clone(), account_id, Slot::CarddavPassword)
                .await;
        self.bus.emit(CoreEvent::ContactsUpdated { account_id });
        Ok(())
    }

    /// The JMAP accounts whose servers offer contacts (RFC 9610), and
    /// whether they sync on this device.
    pub async fn list_jmap_contacts(&self) -> Result<Vec<JmapContacts>> {
        self.db
            .read(|conn| repo::jmap_contacts::offered(conn))
            .await
    }

    /// Turns the contacts of a JMAP account's server on or off on this
    /// device. Off, they stay as they are and changes made here wait, as
    /// with a CardDAV connection that is off.
    pub async fn set_jmap_contacts_enabled(&self, account_id: i64, enabled: bool) -> Result<()> {
        let found = self
            .db
            .write(move |conn| repo::jmap_contacts::set_enabled(conn, account_id, enabled))
            .await?;
        if !found {
            return Err(CoreError::NotFound("JMAP contacts".into()));
        }
        if enabled {
            self.nudge_card(Some(account_id)).await;
        }
        Ok(())
    }

    /// Syncs a JMAP account's contacts over JMAP rather than CardDAV. A last
    /// CardDAV sync uploads the changes waiting, and disconnecting keeps the
    /// contacts on this device, where the server's cards link them again by
    /// UID instead of showing them twice. A change that still didn't upload
    /// waits beside the server's card for the user to choose.
    pub async fn use_jmap_contacts(&self, account_id: i64) -> Result<()> {
        /// How long the last CardDAV sync may take before the switch goes on
        /// without it.
        const LAST_CARDDAV_SYNC: std::time::Duration = std::time::Duration::from_secs(30);
        let offered = self
            .db
            .read(move |conn| {
                Ok(repo::jmap_contacts::offered(conn)?
                    .iter()
                    .any(|contacts| contacts.account_id == account_id))
            })
            .await?;
        if !offered {
            return Err(CoreError::NotFound("JMAP contacts".into()));
        }
        let card = self.card_handles.read().await.get(&account_id).cloned();
        if let Some(card) = card {
            let _ = tokio::time::timeout(LAST_CARDDAV_SYNC, card.sync_now()).await;
        }
        self.disconnect_carddav(account_id).await?;
        self.set_jmap_contacts_enabled(account_id, true).await
    }

    /// The address books of a JMAP account's contacts, as its server has
    /// them now, for the user to manage.
    pub async fn jmap_address_books(&self, account_id: i64) -> Result<JmapAddressBooks> {
        let connected = self.jmap_contacts_client(account_id).await?;
        jmap::contacts::address_books(&connected).await
    }

    /// Makes `change` to a JMAP account's address books on its server, and
    /// returns them as they are then. The contacts on this device follow in
    /// a sync of the account's contacts, which this starts.
    pub async fn change_jmap_address_books(
        &self,
        account_id: i64,
        change: AddressBookChange,
    ) -> Result<JmapAddressBooks> {
        let change = match change {
            AddressBookChange::Create { name } => AddressBookChange::Create {
                name: address_book_name(&name)?,
            },
            AddressBookChange::Rename { id, name } => AddressBookChange::Rename {
                id,
                name: address_book_name(&name)?,
            },
            change => change,
        };
        let connected = self.jmap_contacts_client(account_id).await?;
        let books = jmap::contacts::change_address_books(&connected, &change).await?;
        self.nudge_card(Some(account_id)).await;
        Ok(books)
    }

    /// A connection to the server of a JMAP account whose contacts sync
    /// over JMAP on this device.
    async fn jmap_contacts_client(&self, account_id: i64) -> Result<jmap::client::ConnectedClient> {
        let syncs = self
            .db
            .read(move |conn| {
                Ok(repo::carddav::get_config(conn, account_id)?.is_none()
                    && repo::jmap_contacts::offered(conn)?
                        .iter()
                        .any(|contacts| contacts.account_id == account_id && contacts.enabled))
            })
            .await?;
        if !syncs {
            return Err(CoreError::NotFound("JMAP contacts".into()));
        }
        let config = self.folder_account_config(account_id).await?;
        let secret =
            credentials::load_async(self.credentials.clone(), account_id, Slot::Password).await?;
        jmap::client::connect(&config, &secret).await
    }

    /// Google Contacts over CardDAV (#423): re-run the account's Google
    /// consent with the contacts scope added, since scopes are fixed at
    /// consent time, swap in the widened tokens, then find its address books
    /// with them. An account syncs one contacts server, so a CardDAV server
    /// it already syncs stays until it's disconnected.
    pub async fn connect_google_contacts(
        &self,
        account_id: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Vec<AddressBook>> {
        let account = self
            .db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
        if account.provider != Provider::Gmail {
            return Err(CoreError::CardDav(
                "Google Contacts need a Gmail account".into(),
            ));
        }
        let existing = self
            .db
            .read(move |conn| repo::carddav::get_config(conn, account_id))
            .await?;
        if existing.is_some_and(|config| config.kind != CardDavKind::Google) {
            return Err(CoreError::CardDav(
                "this account already syncs contacts with a CardDAV server".into(),
            ));
        }
        credentials::check_available_async(self.credentials.clone()).await?;

        // Asking for what else the account uses as well keeps it on Android.
        let mut scopes = self.google_scopes_in_use(account_id).await?;
        if !scopes.contains(&oauth::providers::GOOGLE_CONTACTS_SCOPE) {
            scopes.push(oauth::providers::GOOGLE_CONTACTS_SCOPE);
        }
        let outcome = tokio::select! {
            r = oauth::flow::authorize_with_broker(
                Provider::Gmail,
                &scopes,
                Some(&account.email),
                self.oauth_redirects.clone(),
                open_url,
            ) => r?,
            _ = self.oauth_cancel.notified() => {
                return Err(CoreError::Auth("sign-in cancelled".into()));
            }
        };
        self.store_sign_in(&account, outcome).await?;

        self.attach_google_contacts(account_id).await
    }

    /// Find the Gmail account's address books with its own tokens, which
    /// must carry the contacts scope, and sync them from now on.
    async fn attach_google_contacts(&self, account_id: i64) -> Result<Vec<AddressBook>> {
        let email = self
            .db
            .read(move |conn| Ok(repo::accounts::get(conn, account_id)?.map(|a| a.email)))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
        let token = self
            .tokens
            .access_token(account_id, Provider::Gmail)
            .await?;
        let base_url = carddav::google::start_url(&email)?;
        let transport = carddav::google::transport(
            net::proxy::Owner::Account(account_id),
            carddav::http::DavAuth::Bearer(token),
            &base_url,
        )?;
        let discovered =
            carddav::discovery::discover_for(CardDavKind::Google, &transport, &base_url)
                .await
                .map_err(|error| match error {
                    // Right after consent, a refused token means contacts
                    // access was left unticked there.
                    CoreError::NeedsReauth => CoreError::CardDav(
                        "Google didn't let this app reach your contacts. Choose Connect Google Contacts again, and allow it.".into(),
                    ),
                    other => other,
                })?;
        let config = repo::carddav::CardDavConfig {
            account_id,
            kind: CardDavKind::Google,
            base_url,
            username: email,
            principal_url: discovered.principal_url,
            home_set_url: discovered.home_set_url,
            enabled: true,
            last_error: None,
        };
        let found = discovered.addressbooks;
        let books = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::carddav::save_discovery(&tx, &config, &found)?;
                let books = repo::carddav::list_addressbooks(&tx, Some(account_id))?;
                tx.commit()?;
                Ok(books)
            })
            .await?;
        self.spawn_card_task(account_id).await;
        self.nudge_card(Some(account_id)).await;
        Ok(books)
    }

    pub async fn list_events(&self, start_ms: i64, end_ms: i64) -> Result<Vec<CalendarEvent>> {
        let (mut events, masters, calendars, schedulings, expanded_graph_series) = self
            .calendar_db
            .read(move |conn| {
                let calendars = repo::caldav::list_calendars(conn, None)?;
                let mut schedulings = HashMap::new();
                for calendar in &calendars {
                    if let Some((scheduling, _)) =
                        repo::caldav::scheduling(conn, calendar.connection_id)?
                    {
                        schedulings.insert(calendar.connection_id, scheduling);
                    }
                }
                Ok((
                    repo::calendar::list_range(conn, start_ms, end_ms)?,
                    repo::calendar::recurring_masters(conn, end_ms)?,
                    calendars,
                    schedulings,
                    repo::calendar::series_with_listed_occurrences(conn)?,
                ))
            })
            .await?;
        let own = own_addresses_of(
            &self.db,
            events
                .iter()
                .chain(masters.iter().map(|master| &master.event)),
        )
        .await?;

        // Expand recurring series into concrete occurrences. Occurrences keep
        // the master's row id (edits/deletes address the whole series in v1);
        // unsupported rules fall back to the master row alone.
        for m in masters {
            if m.caldav_href.is_some()
                && expanded_graph_series.contains(&m.event.id)
                && calendars.iter().any(|c| {
                    Some(c.id) == m.event.calendar_id && c.kind == CalendarConnectionKind::Microsoft
                })
            {
                // Graph's calendarView returns the concrete occurrences. Keep
                // the local master for edits/sync, not a second expanded copy.
                events.retain(|e| e.id != m.event.id);
                continue;
            }
            let Some(rrule) = m.event.rrule.clone() else {
                continue;
            };
            let duration = m
                .event
                .ends_at
                .map(|e| e - m.event.starts_at)
                .unwrap_or(1_800_000);
            let Some(occs) = caldav::rrule::expand(
                &rrule,
                m.event.starts_at,
                duration,
                m.event.all_day,
                m.ical_raw.as_deref(),
                start_ms,
                end_ms,
            ) else {
                continue; // unsupported rule: the master entry stands alone
            };
            events.retain(|e| e.id != m.event.id);
            let vevents = m
                .ical_raw
                .as_deref()
                .map(calendar::parse_ics)
                .unwrap_or_default();
            for occ in occs {
                events.push(occurrence_event(&m.event, occ, &vevents, &own));
            }
        }
        events = self
            .calendar_db
            .read(move |conn| {
                repo::calendar::graph_occurrence_proxies(conn, &mut events, start_ms, end_ms)?;
                Ok(events)
            })
            .await?;
        events.sort_by_key(|e| e.starts_at);
        mark_invitations(&mut events, &own);
        for event in &mut events {
            let calendar = event
                .calendar_id
                .and_then(|id| calendars.iter().find(|calendar| calendar.id == id));
            event.editable = event_edit::allowed(
                event,
                calendar,
                own.get(&event.account_id),
                calendar.and_then(|calendar| schedulings.get(&calendar.connection_id)),
            );
        }
        Ok(events)
    }

    /// Create a meeting. The event lands on the local calendar immediately,
    /// in the calendar chosen for it or else the account's default, and goes
    /// up to that calendar's server. Its guests hear of it once: from that
    /// server when it invites them, else by an invitation mail with an ICS
    /// (METHOD:REQUEST), drafted and queued through the normal send pipeline
    /// (undo window, offline queueing, sent-folder append all apply). See
    /// [`guests_of`].
    pub async fn create_event(&self, args: CreateEventArgs) -> Result<CalendarEvent> {
        self.create_event_with_details(args, calendar::editor::EventEditorPatch::default())
            .await
    }

    pub async fn create_event_with_details(
        &self,
        mut args: CreateEventArgs,
        details: calendar::editor::EventEditorPatch,
    ) -> Result<CalendarEvent> {
        let details = details.validated()?;
        if let Some(html) = details.html.as_deref().filter(|html| !html.is_empty()) {
            args.description = Some(calendar::editor::html_plain_text(html).trim().to_owned())
                .filter(|text| !text.is_empty());
        }
        if args.summary.trim().is_empty() {
            return Err(CoreError::Other("event needs a title".into()));
        }
        if args.ends_at <= args.starts_at {
            return Err(CoreError::Other("event must end after it starts".into()));
        }
        args.url = args
            .url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
        if args.url.as_deref().is_some_and(|url| {
            calendar::web_address(url).is_none() && mid_url::message_id(url).is_none()
        }) {
            return Err(CoreError::Other(
                "an event's link must be a web address or a message's".into(),
            ));
        }
        let account_id = args.account_id;
        let account = if account_id == 0 {
            None
        } else {
            Some(
                self.db
                    .read(move |conn| repo::accounts::get(conn, account_id))
                    .await?
                    .ok_or_else(|| CoreError::NotFound("account".into()))?,
            )
        };
        if account.is_none() && !args.attendees.is_empty() {
            return Err(CoreError::Other(
                "connect a mail account before inviting attendees".into(),
            ));
        }
        if let Some(calendar_id) = args.calendar_id {
            let cal = self
                .calendar_db
                .read(move |conn| repo::caldav::get_calendar(conn, calendar_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("calendar".into()))?;
            if cal.account_id != account_id {
                return Err(CoreError::Other(
                    "calendar belongs to another account".into(),
                ));
            }
            if cal.read_only {
                return Err(CoreError::Other("calendar is read-only".into()));
            }
            if !cal.enabled {
                return Err(CoreError::Other("calendar is disabled".into()));
            }
        }

        let uid = format!("{}-{}@flectar-mail", now_ms(), crate::mime::rand_token());
        let attendees: Vec<EventAttendee> = args
            .attendees
            .iter()
            .map(|a| EventAttendee {
                email: a.email.clone(),
                name: a.name.clone(),
                partstat: Some("NEEDS-ACTION".into()),
                answered_at: None,
                role: None,
                cutype: None,
            })
            .collect();

        let (config, own) = if args.attendees.is_empty() {
            (None, repo::sender_identities::OwnAddresses::default())
        } else {
            self.db
                .read(move |conn| {
                    Ok((
                        repo::accounts::get_config(conn, account_id)?,
                        repo::sender_identities::own_addresses(conn, account_id)?,
                    ))
                })
                .await?
        };
        let ev = args.clone();
        let organizer_email = account
            .as_ref()
            .map(|a| a.email.clone())
            .unwrap_or_default();
        let uid_for_db = uid.clone();
        let (event_id, guests) =
            self.calendar_db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    // None chosen: the account's default calendar, which the
                    // event goes up to anyway (see caldav::route::destination),
                    // so that its invitations and later edits go by that calendar.
                    let calendar_id = match ev.calendar_id {
                        Some(calendar_id) => Some(calendar_id),
                        None => repo::caldav::default_calendar(&tx, account_id)?
                            .map(|calendar| calendar.id),
                    };
                    let event_id = repo::calendar::insert_local(
                        &tx,
                        account_id,
                        calendar_id,
                        &uid_for_db,
                        ev.summary.trim(),
                        ev.location.as_deref(),
                        ev.description.as_deref(),
                        ev.join_url.as_deref(),
                        ev.url.as_deref(),
                        &organizer_email,
                        &attendees,
                        ev.starts_at,
                        ev.ends_at,
                        ev.all_day,
                    )?;
                    event_editor::apply_in(&tx, event_id, None, &details)?;
                    let guests = if attendees.is_empty() {
                        Vec::new()
                    } else {
                        let (row, calendar, scheduling) = edit_context_in(&tx, event_id)?;
                        guests_of(
                            &row,
                            calendar.as_ref(),
                            scheduling.as_ref(),
                            &own,
                            &organizer_email,
                        )
                    };
                    // Invitations by mail need an account that sends it, and
                    // nothing is saved without them (#252).
                    if !guests.is_empty()
                        && let Some(config) = &config
                        && !config.sends_mail()
                    {
                        return Err(receive_only_error(config));
                    }
                    tx.commit()?;
                    Ok((event_id, guests))
                })
                .await?;

        self.enqueue_cal_push(event_id, account_id, "cal_put")
            .await?;

        // Microsoft accounts have no CalDAV endpoint, so also write the event
        // into their Outlook / Microsoft 365 calendar via Graph - that is what
        // Teams and Outlook show, and Exchange then invites its guests. Best-
        // effort: a Graph failure (e.g. the account predates the calendar
        // consent) must not fail event creation, which already succeeded
        // locally, and its guests are invited by mail then. Skipped when the
        // account has a calendar connection: the sync task pushes the event
        // to its calendar (and a second direct POST would duplicate the event
        // in Outlook).
        let mut exchange_invites = false;
        if account
            .as_ref()
            .is_some_and(|account| account.provider == Provider::Microsoft)
        {
            let has_connection = self
                .calendar_db
                .read(move |conn| repo::caldav::account_has_connections(conn, account_id))
                .await?;
            if !has_connection {
                match self.push_event_to_graph(account_id, event_id).await {
                    Ok(()) => exchange_invites = true,
                    Err(e) => {
                        tracing::warn!(error = %e, "graph: could not sync event to Outlook calendar");
                    }
                }
            }
        }

        if !guests.is_empty() && !exchange_invites {
            let Some(account) = account.as_ref() else {
                return Err(CoreError::Other(
                    "connect a mail account before inviting attendees".into(),
                ));
            };
            let email = account.email.clone();
            let copy = self
                .calendar_db
                .read(move |conn| {
                    let row = repo::calendar::sync_row_for(conn, event_id)?
                        .ok_or_else(|| CoreError::NotFound("event".into()))?;
                    Ok(caldav::push::build_put_body(&row, Some(&email)))
                })
                .await?;
            let ics = calendar::invitation_for(&copy, "REQUEST", &guests[0].email)
                .ok_or_else(|| CoreError::Other("could not build event invitation".into()))?;
            let body_text = invite_body_text("You are invited", &args);
            self.send_calendar_mail(CalendarMail {
                account_id,
                from: None,
                to: guests,
                subject: format!("Invitation: {}", args.summary.trim()),
                body_text,
                ics: &ics,
                method: "REQUEST",
                in_reply_to: None,
            })
            .await?;
        }

        self.bus.emit(CoreEvent::RemindersChanged);
        self.calendar_db
            .read(move |conn| repo::calendar::get(conn, event_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("event".into()))
    }

    /// Write a just-created event into the Microsoft 365 calendar via Graph.
    async fn push_event_to_graph(&self, account_id: i64, event_id: i64) -> Result<()> {
        if self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .is_some_and(|config| config.is_shared_mailbox())
        {
            return Ok(());
        }
        let token = self
            .tokens
            .access_token_for_scope(
                account_id,
                Provider::Microsoft,
                oauth::providers::MS_CALENDARS_SCOPE,
            )
            .await?;
        let row = self
            .calendar_db
            .read(move |conn| repo::calendar::sync_row_for(conn, event_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("event".into()))?;
        let mut event = graphcal::graph_event(&row.event, repo::calendar::EditedFields::ALL);
        graphcal::editor_fields(&mut event, &row, repo::calendar::EditedFields::ALL)?;
        // It takes the default reminder along, as the event here has it.
        let reminder = if let Some(chosen) = &row.chosen_reminders {
            chosen.first().copied()
        } else if row.event.all_day {
            None
        } else {
            event_reminders::default_minutes(&self.get_settings().await?)
                .first()
                .copied()
        };
        event.reminder = Some(reminder);
        graph::create_calendar_event(net::proxy::Owner::Account(account_id), &token, None, &event)
            .await
            .map(|_| ())
    }

    /// Answer an invitation. The organizer hears of it once ([`AnswerRoute`]):
    /// from the calendar server holding the event, or by a METHOD:REPLY email
    /// for an event this app only knows from mail, or that its server keeps
    /// without telling anyone.
    pub async fn rsvp_event(&self, args: RsvpEventArgs) -> Result<CalendarEvent> {
        let partstat = match args.response.as_str() {
            "accepted" => "ACCEPTED",
            "tentative" => "TENTATIVE",
            "declined" => "DECLINED",
            _ => return Err(CoreError::Other("invalid RSVP response".into())),
        };
        let event_id = args.event_id;
        let (row, held_by, held_series, scheduling, default) = self
            .calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, event_id)?
                    .ok_or_else(|| CoreError::NotFound("event".into()))?;
                // The calendar holding the server's copy, when there is one,
                // or the series Exchange holds for an invitation from mail.
                let held_series = repo::calendar::held_series(conn, event_id)?;
                let held_in = row
                    .event
                    .calendar_id
                    .filter(|_| row.caldav_href.is_some())
                    .or(held_series.as_ref().map(|(_, calendar_id)| *calendar_id));
                let held_by = match held_in {
                    Some(id) => repo::caldav::get_calendar(conn, id)?,
                    None => None,
                };
                let scheduling = match &held_by {
                    Some(calendar) => repo::caldav::scheduling(conn, calendar.connection_id)?
                        .map(|(scheduling, _)| scheduling),
                    None => None,
                };
                let default = repo::caldav::default_calendar(conn, row.event.account_id)?;
                Ok((row, held_by, held_series, scheduling, default))
            })
            .await?;
        let (uid, sequence, invitation) = (row.ical_uid, row.sequence, row.ical_raw);
        let ev = row.event;
        // One occurrence answered on its own: the one asked for in a series,
        // or the one an invitation to that occurrence alone stands for.
        let occurrence = match (&ev.rrule, args.occurrence) {
            (Some(_), occurrence) => occurrence,
            (None, _) => invitation.as_deref().and_then(calendar::stands_for),
        };
        // A series keeps its own answer when one occurrence is answered.
        let one_of_series = ev.rrule.is_some() && occurrence.is_some();

        let account_id = ev.account_id;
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

        let answering = Answering::of(&account, &identities, &ev.attendees);
        let route = AnswerRoute::of(
            held_by.as_ref(),
            scheduling.as_ref(),
            invitation
                .as_deref()
                .is_some_and(calendar::client_schedules),
            &answering.attendee.email,
            default.as_ref(),
            partstat,
        );
        // Reply goes to the organizer; without one there is nobody to notify,
        // but we still record the response locally.
        if let Some(organizer) = ev.organizer.clone().filter(|o| !o.is_empty())
            && args.notify
            && route.mails()
        {
            let ics = calendar::build_reply_ics(&calendar::ReplySpec {
                invitation: invitation.as_deref(),
                uid: &uid,
                recurrence_id_ms: occurrence,
                all_day: ev.all_day,
                sequence,
                summary: ev.summary.as_deref(),
                organizer: &organizer,
                attendee: &answering.attendee,
                sent_by: answering.sent_by.as_deref(),
                partstat,
                comment: args.comment.as_deref(),
                dtstamp_ms: now_ms(),
            });
            let (verb, answered) = match partstat {
                "ACCEPTED" => ("Accepted", "accepted"),
                "TENTATIVE" => ("Tentative", "tentatively accepted"),
                _ => ("Declined", "declined"),
            };
            let title = ev.summary.clone().unwrap_or_else(|| "(no title)".into());
            // The answer is about the subject of the invitation it answers,
            // which may tell more than the title, such as the date and the
            // organizer. With that subject after its verb, the answer keeps
            // to the invitation's topic, so it joins its conversation, as
            // does its copy in the sent mail. An event whose invitation mail
            // is not here gives its title.
            let invitation_subject = match ev.message_id {
                Some(id) => {
                    self.db
                        .read(move |conn| {
                            Ok(repo::messages::get_row(conn, id)?.map(|row| row.subject))
                        })
                        .await?
                }
                None => None,
            };
            let about = invitation_subject
                .as_deref()
                .map(str::trim)
                .filter(|subject| !subject.is_empty())
                .unwrap_or(&title);
            let who = answering
                .attendee
                .name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| answering.attendee.email.clone());
            let mut body_text = format!("{who} has {answered} your invitation to {title}.");
            if let Some(comment) = args
                .comment
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                body_text.push_str("\n\n");
                body_text.push_str(comment);
            }
            self.send_calendar_mail(CalendarMail {
                account_id,
                from: Some(answering.from),
                to: vec![Address {
                    name: None,
                    email: organizer,
                }],
                subject: format!("{verb}: {about}"),
                body_text,
                ics: &ics,
                method: "REPLY",
                in_reply_to: ev.message_id,
            })
            .await?;
        }

        let answer = caldav::task::QueuedAnswer {
            event_id,
            partstat: partstat.to_string(),
            attendee: answering.attendee.email.clone(),
            comment: args.comment.clone(),
            notify: args.notify,
            meeting: held_series.as_ref().map(|(meeting, _)| meeting.clone()),
            calendar_id: held_series.as_ref().map(|(_, calendar_id)| *calendar_id),
            occurrence,
        };
        let payload = serde_json::to_value(&answer)?;
        // The stored calendar says it too: on the occurrence's own VEVENT for
        // one occurrence of a series, else on every VEVENT, so occurrences
        // with VEVENTs of their own follow the series.
        let attendee = answering.attendee.email.clone();
        let answered = invitation.as_deref().and_then(|raw| {
            if one_of_series {
                calendar::with_occurrence_partstat(raw, occurrence?, &attendee, partstat, now_ms())
            } else {
                calendar::with_partstat(raw, &attendee, partstat)
            }
        });
        self.calendar_db
            .write(move |conn| {
                if !one_of_series {
                    repo::calendar::set_rsvp(conn, event_id, partstat)?;
                }
                if let Some(answered) = &answered {
                    repo::calendar::set_ical_raw(conn, event_id, answered)?;
                }
                // An answer still waiting gives way to this one, so the
                // organizer isn't told twice.
                repo::actions::cancel_waiting_answers(conn, event_id, occurrence)?;
                if route.reaches_server() {
                    repo::actions::enqueue(
                        conn,
                        account_id,
                        caldav::task::ANSWER_KIND,
                        None,
                        None,
                        &payload,
                        None,
                    )?;
                }
                Ok(())
            })
            .await?;
        match route {
            AnswerRoute::Server | AnswerRoute::ServerAndMail => {
                self.nudge_cal(Some(account_id)).await;
            }
            AnswerRoute::Mail { store: true } => {
                self.enqueue_cal_push(event_id, account_id, "cal_put")
                    .await?;
            }
            AnswerRoute::Mail { store: false } => {}
        }
        self.bus.emit(CoreEvent::RemindersChanged);
        self.calendar_db
            .read(move |conn| repo::calendar::get(conn, event_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("event".into()))
    }

    /// Edit an event: one made here, or one of the user's own on a calendar
    /// server, as [`event_edit::allowed`] says. The change is applied here at
    /// once and goes up to the event's server, and with `notify` the
    /// meeting's guests that no calendar server tells hear of it by mail
    /// (see [`Self::tell_guests`]). One occurrence of a repeating event
    /// changes on its own, or every event of the series as it did (see
    /// [`UpdateEventArgs::occurrence`]).
    pub async fn update_event(&self, args: UpdateEventArgs) -> Result<CalendarEvent> {
        self.update_event_with_details(args, calendar::editor::EventEditorPatch::default())
            .await
    }

    pub async fn update_event_with_details(
        &self,
        mut args: UpdateEventArgs,
        details: calendar::editor::EventEditorPatch,
    ) -> Result<CalendarEvent> {
        let details = details.validated()?;
        // An explicitly edited styled body and its plain rendering are one
        // field. Old, unedited alternate HTML never replaces DESCRIPTION.
        if let Some(html) = details.html.as_deref().filter(|html| !html.is_empty()) {
            args.description = Some(calendar::editor::html_plain_text(html).trim().to_owned())
                .filter(|text| !text.is_empty());
        }
        if args.ends_at.is_some_and(|end| end <= args.starts_at) {
            return Err(CoreError::Other("event must end after it starts".into()));
        }
        let event_id = args.event_id;
        let (stored, calendar, scheduling) = self.edit_context(event_id).await?;
        let existing = stored.event.clone();
        // An event without a title may stay so, as it came.
        if args.summary.trim().is_empty()
            && existing
                .summary
                .as_deref()
                .is_some_and(|summary| !summary.trim().is_empty())
        {
            return Err(CoreError::Other("event needs a title".into()));
        }
        let account_id = existing.account_id;
        let (account, config, own) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::accounts::get(conn, account_id)?,
                    repo::accounts::get_config(conn, account_id)?,
                    repo::sender_identities::own_addresses(conn, account_id)?,
                ))
            })
            .await?;
        if !event_edit::allowed(
            &existing,
            calendar.as_ref(),
            Some(&own),
            scheduling.as_ref(),
        ) {
            return Err(CoreError::Other(
                "only events you organize can be edited".into(),
            ));
        }
        if !existing.is_local
            && stored
                .ical_raw
                .as_deref()
                .is_none_or(|raw| !calendar::edit::has_series(raw, &stored.ical_uid))
        {
            // The edit is written into the server's copy of the event itself,
            // never into a new one generated over a copy holding only
            // occurrences of it, or one this app doesn't read.
            return Err(CoreError::Other(
                "this event's calendar copy can't be edited here".into(),
            ));
        }
        // Alarms are the user's private preferences, not a rescheduling of
        // the meeting. In particular, do not bump SEQUENCE, dirty the public
        // fields or notify guests for a save that only changes reminders.
        let (changes, shown) = {
            let args = args.clone();
            let details = details.clone();
            let stored = stored.clone();
            self.calendar_db
                .read(move |conn| {
                    let mut shown = stored;
                    if let Some(original) = args.occurrence {
                        shown.ical_raw =
                            Some(event_editor::occurrence_copy(conn, &shown, original)?);
                    }
                    editor_changes(&shown, &args, &details)
                })
                .await?
        };
        if details.reminders.is_some() && changes.is_empty() {
            event_editor::validate_provider(
                &details,
                calendar.as_ref().map(|calendar| calendar.kind),
                args.starts_at,
            )?;
            self.choose_event_reminders(
                event_id,
                args.occurrence,
                details.reminders.unwrap_or_default(),
            )
            .await?;
            return self
                .calendar_db
                .read(move |conn| repo::calendar::get(conn, event_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("event".into()));
        }
        // A form may supply fields it displayed without changing them. Do
        // not turn those into public provider PATCHes (or occurrence overrides).
        let details = calendar::editor::EventEditorPatch {
            categories: details
                .categories
                .filter(|_| changes.any(repo::calendar::EditedFields::CATEGORIES)),
            html: details
                .html
                .filter(|_| changes.any(repo::calendar::EditedFields::DESCRIPTION)),
            rrule: details
                .rrule
                .filter(|_| changes.any(repo::calendar::EditedFields::RECURRENCE)),
            reminders: details.reminders,
        };
        // Guests told by mail need an account that sends it, and nothing
        // changes without them hearing of it (#252): those the meeting has
        // after the edit.
        let notify_guests = args.notify && changes.reschedules();
        if notify_guests
            && let Some(account) = &account
            && let Some(config) = &config
            && !config.sends_mail()
        {
            let mut after = stored.clone();
            after.event.attendees = guests_after_edit(&existing.attendees, &args.attendees);
            if !guests_of(
                &after,
                calendar.as_ref(),
                scheduling.as_ref(),
                &own,
                &account.email,
            )
            .is_empty()
            {
                return Err(receive_only_error(config));
            }
        }
        let saved = args.clone();
        let occurrence = args.occurrence.filter(|_| existing.rrule.is_some());
        let series = match (occurrence, shown) {
            (Some(occurrence), Some(shown)) if args.series => {
                Self::series_edit_from(&stored, &args, occurrence, &shown, &details)
            }
            _ => None,
        };
        let (args, own_change) = match (occurrence, series) {
            // The occurrence on its own: as asked, or as its move to another
            // day of the series has it (see `series_edit_from`).
            (Some(occurrence), None) => {
                self.change_occurrence_with_details(event_id, occurrence, Some(args), details)
                    .await?;
                if notify_guests && account_id != 0 {
                    self.tell_guests(event_id, &saved).await?;
                }
                return self
                    .calendar_db
                    .read(move |conn| repo::calendar::get(conn, event_id))
                    .await?
                    .ok_or_else(|| CoreError::NotFound("event".into()));
            }
            (Some(_), Some(edit)) => edit,
            (None, _) => (args, None),
        };

        let attendees = guests_after_edit(&existing.attendees, &args.attendees);
        self.calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let before_row = repo::calendar::sync_row_for(&tx, event_id)?
                    .ok_or_else(|| CoreError::NotFound("event".into()))?;
                let before = &before_row.event;
                let basic = repo::calendar::EditedFields::between(before, &args, &attendees);
                repo::calendar::update_local_fields(&tx, &args, &attendees)?;
                if changes.any(repo::calendar::EditedFields::RECURRENCE) && !basic.reschedules() {
                    tx.execute(
                        "UPDATE calendar_events SET sequence = sequence + 1 WHERE id = ?1",
                        [event_id],
                    )?;
                }
                event_editor::apply_in(&tx, event_id, None, &details)?;
                let mode_changed = before.all_day != args.all_day;
                if before.rrule.is_some()
                    && basic.any(repo::calendar::EditedFields::TIMES)
                    && let Some(raw) = before_row.ical_raw.as_deref()
                {
                    let moved = calendar::edit::moved_with_series(
                        raw,
                        &before_row.ical_uid,
                        before.starts_at,
                        args.starts_at,
                        args.all_day,
                    );
                    // Retarget every pending edit and deletion, not just the
                    // occurrence from which the user opened the series.
                    let pending = tx
                        .prepare(
                            "SELECT id, payload FROM pending_actions
                         WHERE kind = 'cal_occurrence' AND state = 'pending'
                           AND json_extract(payload, '$.eventId') = ?1",
                        )?
                        .query_map([event_id], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let old_length = before.ends_at.map(|end| end - before.starts_at);
                    let new_length = args.ends_at.map(|end| end - args.starts_at);
                    for (id, payload) in pending {
                        let mut queued: caldav::task::QueuedOccurrence =
                            serde_json::from_str(&payload)?;
                        let original = queued.occurrence;
                        queued.occurrence = moved(original);
                        if let Some(change) = &mut queued.change {
                            // Match follow_series: independently moved events
                            // keep their own time unless the value type changes.
                            if mode_changed
                                || change
                                    .starts_at
                                    .is_some_and(|at| at.abs_diff(original) < 60_000)
                            {
                                change.starts_at = change.starts_at.map(&moved);
                            }
                            if change.length.is_some() && change.length == old_length {
                                change.length = new_length;
                            }
                        }
                        tx.execute(
                            "UPDATE pending_actions SET payload = ?2 WHERE id = ?1",
                            rusqlite::params![id, serde_json::to_string(&queued)?],
                        )?;
                    }
                }
                if before.rrule.is_some() {
                    Self::keep_series_copy(
                        &tx,
                        event_id,
                        account.as_ref().map(|a| a.email.as_str()),
                        own_change,
                    )?;
                }
                Self::queue_cal_push(&tx, event_id, account_id, "cal_put")?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.nudge_cal(Some(account_id)).await;
        if notify_guests && account_id != 0 {
            self.tell_guests(event_id, &saved).await?;
        }
        self.bus.emit(CoreEvent::RemindersChanged);
        self.calendar_db
            .read(move |conn| repo::calendar::get(conn, event_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("event".into()))
    }

    /// The event `event_id` as the push reads it, its calendar and what that
    /// calendar's server said of its scheduling.
    async fn edit_context(
        &self,
        event_id: i64,
    ) -> Result<(
        repo::calendar::SyncRow,
        Option<Calendar>,
        Option<caldav::discovery::Scheduling>,
    )> {
        self.calendar_db
            .read(move |conn| edit_context_in(conn, event_id))
            .await
    }

    /// Tell the guests of the meeting `event_id` of the change just made to
    /// it, by mail (iMIP, RFC 6047): each that no calendar server tells (see
    /// [`event_edit::guests_to_tell`]), sent the meeting as its copy here
    /// now reads, the parts of it they are invited to (see
    /// [`calendar::invitation_for`]), from the address that organizes it.
    /// `saved` is the edit as saved, which the mail's text describes.
    async fn tell_guests(&self, event_id: i64, saved: &UpdateEventArgs) -> Result<()> {
        let (row, calendar, scheduling) = self.edit_context(event_id).await?;
        let account_id = row.event.account_id;
        let (account, own) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::accounts::get(conn, account_id)?,
                    repo::sender_identities::own_addresses(conn, account_id)?,
                ))
            })
            .await?;
        let account = account.ok_or_else(|| CoreError::NotFound("account".into()))?;
        let guests = guests_of(
            &row,
            calendar.as_ref(),
            scheduling.as_ref(),
            &own,
            &account.email,
        );
        if guests.is_empty() {
            return Ok(());
        }
        let copy = caldav::push::build_put_body(&row, Some(&account.email));
        let organizer = Address {
            name: None,
            email: row.event.organizer.clone().unwrap_or_default(),
        };
        let identities = self.list_sender_identities(account_id).await?;
        let from = sender_identities::reply_sender(&identities, [&organizer]).map(|email| {
            let name = identities
                .iter()
                .find(|identity| identity.email.eq_ignore_ascii_case(&email))
                .and_then(|identity| identity.display_name.clone())
                .or_else(|| account.display_name.clone());
            Address { name, email }
        });
        // One mail for each form of the meeting, to the guests it's for.
        let mut mails: Vec<(String, Vec<Address>)> = Vec::new();
        for guest in guests {
            let Some(ics) = calendar::invitation_for(&copy, "REQUEST", &guest.email) else {
                continue;
            };
            match mails.iter_mut().find(|(same, _)| *same == ics) {
                Some((_, to)) => to.push(guest),
                None => mails.push((ics, vec![guest])),
            }
        }
        let title = match saved.summary.trim() {
            "" => "(no title)",
            title => title,
        };
        let body_text = invite_body_text(
            "Updated invitation",
            &CreateEventArgs {
                account_id,
                calendar_id: None,
                summary: title.to_owned(),
                description: saved.description.clone(),
                location: saved.location.clone(),
                join_url: saved.join_url.clone(),
                starts_at: saved.starts_at,
                ends_at: saved.ends_at.unwrap_or(saved.starts_at),
                all_day: saved.all_day,
                attendees: Vec::new(),
                url: None,
            },
        );
        for (ics, to) in mails {
            self.send_calendar_mail(CalendarMail {
                account_id,
                from: from.clone(),
                to,
                subject: format!("Updated invitation: {title}"),
                body_text: body_text.clone(),
                ics: &ics,
                method: "REQUEST",
                in_reply_to: None,
            })
            .await?;
        }
        Ok(())
    }

    /// The edit of a whole series that `args` makes from its occurrence
    /// `occurrence` (see [`UpdateEventArgs::series`]). The series moves as
    /// far as the occurrence did, on the clock it repeats on, and takes each
    /// field the occurrence's edit changed: its length too, as the edit
    /// left it. With it, the change the occurrence takes on its own when it
    /// has a VEVENT of its own, whose changes the series' edit leaves alone
    /// (see [`calendar::edit::edited`]), so that it reads as it was saved.
    ///
    /// None when an unchanged rule would move to another day on that clock,
    /// its rule doesn't follow (its BYDAY, for one): the occurrence moves on
    /// its own then, as it does to another day here. Mode conversions and
    /// explicit repeating-pattern changes address the series instead.
    fn series_edit_from(
        row: &repo::calendar::SyncRow,
        args: &UpdateEventArgs,
        occurrence: i64,
        shown: &calendar::IcsEvent,
        details: &calendar::editor::EventEditorPatch,
    ) -> Option<(UpdateEventArgs, Option<OwnChange>)> {
        let existing = &row.event;
        let event_id = existing.id;
        let raw = row.ical_raw.as_deref();
        let has_override = raw.is_some_and(|raw| {
            calendar::parse_ics(raw)
                .into_iter()
                .any(|event| event.uid == row.ical_uid && event.is_occurrence(occurrence))
        });
        // How long each event of the series lasts: none take any time
        // without an end.
        let length = existing.ends_at.map(|end| end - existing.starts_at);
        // Even a regular Graph instance may differ from the stored master.
        // Compare with exactly the same displayed copy as editor_changes.
        let shown_start = shown.starts_at_ms;
        let shown_length = shown.ends_at_ms.map(|end| end - shown_start).or(length);
        let pick = |saved: Option<&str>, displayed: Option<&str>, series_text: Option<&str>| {
            if same_text(saved, displayed) {
                series_text.map(str::to_owned)
            } else {
                saved.map(str::to_owned)
            }
        };
        let moved = |ms: i64| match raw {
            Some(raw) => calendar::edit::moved_with_series(
                raw,
                &row.ical_uid,
                shown_start,
                args.starts_at,
                args.all_day,
            )(ms),
            None => ms + args.starts_at - shown_start,
        };
        let starts_at = moved(existing.starts_at);
        let mode_changed = args.all_day != existing.all_day;
        if !mode_changed
            && details.rrule.is_none()
            && let Some(raw) = raw
        {
            let (clock, _) = calendar::repetition(raw);
            let day = |ms: i64| clock.wall(ms).map(|wall| wall.date());
            if day(existing.starts_at) != day(starts_at) {
                return None;
            }
        }
        let saved_length = args.ends_at.map(|end| end - args.starts_at);
        let ends_at = if saved_length == shown_length {
            length
        } else {
            saved_length
        }
        .map(|length| starts_at + length);
        let same_people = args.attendees.len() == shown.attendees.len()
            && args.attendees.iter().all(|address| {
                shown
                    .attendees
                    .iter()
                    .any(|person| person.email.eq_ignore_ascii_case(&address.email))
            });
        let attendees = if same_people {
            existing
                .attendees
                .iter()
                .map(|attendee| Address {
                    name: attendee.name.clone(),
                    email: attendee.email.clone(),
                })
                .collect()
        } else {
            args.attendees.clone()
        };
        let summary = pick(
            Some(args.summary.trim()),
            shown.summary.as_deref(),
            existing.summary.as_deref(),
        )
        .unwrap_or_default();
        let series = UpdateEventArgs {
            event_id,
            summary,
            description: pick(
                args.description.as_deref(),
                shown.description.as_deref(),
                existing.description.as_deref(),
            ),
            location: pick(
                args.location.as_deref(),
                shown.location.as_deref(),
                existing.location.as_deref(),
            ),
            join_url: pick(
                args.join_url.as_deref(),
                shown.join_url.as_deref(),
                existing.join_url.as_deref(),
            ),
            starts_at,
            ends_at,
            all_day: args.all_day,
            attendees,
            notify: args.notify,
            occurrence: None,
            series: false,
        };
        let own = has_override.then(|| {
            let mut change = occurrence_change(args, shown);
            let editor = calendar::editor::EventEditorPatch {
                categories: details.categories.clone(),
                html: details.html.clone(),
                ..Default::default()
            };
            change.editor = (!editor.is_empty()).then_some(editor);
            OwnChange {
                moved: moved(occurrence),
                change,
            }
        });
        Some((series, own))
    }

    /// Write the edit of a repeating event's series into its copy at once,
    /// as it goes up, so that what names its occurrences moves with it here
    /// too (see [`calendar::edit::edited`]). With `own`, one of those
    /// occurrences then changes on its own as well (see
    /// [`Self::series_edit_from`]).
    fn keep_series_copy(
        conn: &rusqlite::Connection,
        event_id: i64,
        email: Option<&str>,
        own: Option<OwnChange>,
    ) -> Result<()> {
        let row = repo::calendar::sync_row_for(conn, event_id)?
            .ok_or_else(|| CoreError::NotFound("event".into()))?;
        let mut copy = caldav::push::edited_copy(&row, email)
            .ok_or_else(|| CoreError::NotFound("series".into()))?;
        if let Some(own) = own {
            // Changes still waiting to go up for that occurrence go
            // with this one, to where it moved, instead of undoing it.
            let waiting = repo::actions::take_waiting_occurrences(conn, event_id, own.moved)?;
            let metadata_changed = own.change.editor.is_some();
            let queued = caldav::task::QueuedOccurrence {
                event_id,
                occurrence: own.moved,
                change: Some(own.change),
                at: now_ms(),
            };
            let waited = !waiting.is_empty();
            let queued = queued.after(
                waiting
                    .into_iter()
                    .map(serde_json::from_value)
                    .collect::<serde_json::Result<Vec<_>>>()?,
            );
            copy = queued
                .applied(
                    &copy,
                    &row.ical_uid,
                    event_editor::on_google(conn, row.event.calendar_id)?,
                )
                .ok_or_else(|| CoreError::NotFound("occurrence".into()))?;
            let microsoft = row
                .event
                .calendar_id
                .map(|id| repo::caldav::get_calendar(conn, id))
                .transpose()?
                .flatten()
                .is_some_and(|calendar| calendar.kind == CalendarConnectionKind::Microsoft);
            if (waited && row.caldav_href.is_some()) || (microsoft && (waited || metadata_changed))
            {
                repo::actions::enqueue(
                    conn,
                    row.event.account_id,
                    caldav::task::OCCURRENCE_KIND,
                    None,
                    None,
                    &serde_json::to_value(&queued)?,
                    None,
                )?;
            }
        }
        let rrule = calendar::parse_ics(&copy)
            .into_iter()
            .find(|event| event.recurrence_id_ms.is_none())
            .and_then(|series| series.rrule);
        repo::calendar::set_series_copy(conn, event_id, &copy, rrule.as_deref())
    }

    /// Delete one occurrence of a repeating event, the one with this
    /// RECURRENCE-ID (ms since the epoch, UTC): the series leaves it out from
    /// then on (EXDATE), here at once and then on its calendar server, whose
    /// scheduling tells its guests (RFC 6638). An event that doesn't repeat
    /// is deleted, as [`Self::delete_event`] does without telling anyone.
    pub async fn delete_occurrence(&self, event_id: i64, occurrence: i64) -> Result<()> {
        let event = self
            .calendar_db
            .read(move |conn| repo::calendar::get(conn, event_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("event".into()))?;
        if event.rrule.is_none() {
            return self.delete_event(event_id, false).await;
        }
        self.change_occurrence(event_id, occurrence, None).await
    }

    /// Change the occurrence `occurrence` of the repeating event `event_id`
    /// on its own as `saved` has it, or delete it with None: in the event's
    /// copy here at once, then on its calendar server (see
    /// [`caldav::task::QueuedOccurrence`]). What goes up is what `saved`
    /// changes in the occurrence as it reads here.
    async fn change_occurrence(
        &self,
        event_id: i64,
        occurrence: i64,
        saved: Option<UpdateEventArgs>,
    ) -> Result<()> {
        self.change_occurrence_with_details(
            event_id,
            occurrence,
            saved,
            calendar::editor::EventEditorPatch::default(),
        )
        .await
    }

    async fn change_occurrence_with_details(
        &self,
        event_id: i64,
        occurrence: i64,
        saved: Option<UpdateEventArgs>,
        details: calendar::editor::EventEditorPatch,
    ) -> Result<()> {
        let at = now_ms();
        // One write, so that a pull can't bring a newer copy between reading
        // the copy and writing the change into it.
        let queued = self
            .calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let result = (|| {
                    let conn = &tx;
                    let row = repo::calendar::sync_row_for(conn, event_id)?
                        .ok_or_else(|| CoreError::NotFound("event".into()))?;
                    if let Some(id) = row.event.calendar_id
                        && repo::caldav::get_calendar(conn, id)?
                            .is_some_and(|calendar| calendar.read_only)
                    {
                        return Err(CoreError::Other("calendar is read-only".into()));
                    }
                    let kind = row
                        .event
                        .calendar_id
                        .map(|id| repo::caldav::get_calendar(conn, id))
                        .transpose()?
                        .flatten()
                        .map(|c| c.kind);
                    event_editor::validate_provider(&details, kind, row.event.starts_at)?;
                    if details.rrule.is_some() {
                        return Err(CoreError::Other(
                            "change the repeating pattern for all events, not one occurrence"
                                .into(),
                        ));
                    }
                    if row.ical_raw.is_none() {
                        return Err(CoreError::Other(
                            "the event's calendar copy isn't here yet".into(),
                        ));
                    }
                    let raw = event_editor::occurrence_copy(conn, &row, occurrence)?;
                    let change = match &saved {
                        Some(saved) => {
                            let shown =
                                calendar::edit::occurrence_read(&raw, &row.ical_uid, occurrence)
                                    .ok_or_else(|| CoreError::NotFound("occurrence".into()))?;
                            let mut change = occurrence_change(saved, &shown);
                            change.editor = (!details.is_empty()).then_some(details.clone());
                            Some(change)
                        }
                        None => None,
                    };
                    let queued = caldav::task::QueuedOccurrence {
                        event_id,
                        occurrence,
                        change,
                        at,
                    };
                    let copy = queued
                        .applied(
                            &raw,
                            &row.ical_uid,
                            event_editor::on_google(conn, row.event.calendar_id)?,
                        )
                        .ok_or_else(|| CoreError::NotFound("occurrence".into()))?;
                    if let Some(minutes) = &details.reminders {
                        repo::event_reminders::choose(conn, event_id, minutes)?;
                        if row.event.calendar_id.is_some() {
                            repo::event_reminders::send_choice(
                                conn,
                                row.event.account_id,
                                event_id,
                            )?;
                        }
                    }
                    if copy == raw {
                        if details.reminders.is_some() {
                            return Ok(Some((
                                row.event.account_id,
                                row.event.calendar_id.is_some(),
                            )));
                        }
                        // As it reads already, and on its way to the server if it
                        // isn't there yet.
                        return Ok(None);
                    }
                    repo::calendar::set_occurrence_copy(conn, event_id, None, &copy)?;
                    let account_id = row.event.account_id;
                    if row.caldav_href.is_none() && kind != Some(CalendarConnectionKind::Microsoft)
                    {
                        // CalDAV takes overrides along in the initial resource.
                        // Graph creates only the master, so its occurrence
                        // changes must remain queued until an instance exists.
                        return Ok(Some((account_id, false)));
                    }
                    // Changes still waiting for the same occurrence go up with
                    // this one, which keeps what they changed and it doesn't.
                    let waiting =
                        repo::actions::take_waiting_occurrences(conn, event_id, occurrence)?;
                    let queued = queued.after(
                        waiting
                            .into_iter()
                            .filter_map(|payload| serde_json::from_value(payload).ok()),
                    );
                    repo::actions::enqueue(
                        conn,
                        account_id,
                        caldav::task::OCCURRENCE_KIND,
                        None,
                        None,
                        &serde_json::to_value(&queued)?,
                        None,
                    )?;
                    Ok(Some((account_id, true)))
                })();
                match result {
                    Ok(value) => {
                        tx.commit()?;
                        Ok(value)
                    }
                    Err(error) => Err(error),
                }
            })
            .await?;
        let Some((account_id, on_server)) = queued else {
            return Ok(());
        };
        if on_server {
            self.nudge_cal(Some(account_id)).await;
        }
        self.bus.emit(CoreEvent::RemindersChanged);
        Ok(())
    }

    /// Delete an event. Organized events with attendees email a METHOD:CANCEL
    /// when `notify`; CalDAV-backed rows become tombstones deleted at the next
    /// push, purely local rows disappear immediately.
    pub async fn delete_event(&self, event_id: i64, notify: bool) -> Result<()> {
        let ev = self
            .calendar_db
            .read(move |conn| repo::calendar::get(conn, event_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("event".into()))?;

        if notify && ev.is_local && !ev.attendees.is_empty() {
            let account_id = ev.account_id;
            let account = self
                .db
                .read(move |conn| repo::accounts::get(conn, account_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("account".into()))?;
            let (uid, sequence) = self
                .calendar_db
                .read(move |conn| repo::calendar::uid_and_sequence(conn, event_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("event".into()))?;
            let organizer = Address {
                name: account.display_name.clone(),
                email: account.email.clone(),
            };
            let to: Vec<Address> = ev
                .attendees
                .iter()
                .map(|a| Address {
                    name: a.name.clone(),
                    email: a.email.clone(),
                })
                .collect();
            let title = ev.summary.clone().unwrap_or_else(|| "(no title)".into());
            let ics = calendar::build_cancel_ics(&calendar::InviteSpec {
                uid: &uid,
                sequence: sequence + 1,
                summary: &title,
                description: None,
                location: ev.location.as_deref(),
                join_url: None,
                organizer: &organizer,
                attendees: &to,
                starts_at_ms: ev.starts_at,
                ends_at_ms: ev.ends_at.unwrap_or(ev.starts_at + 1_800_000),
                dtstamp_ms: now_ms(),
            });
            self.send_calendar_mail(CalendarMail {
                account_id,
                from: None,
                to,
                subject: format!("Cancelled: {title}"),
                body_text: format!("{title} has been cancelled."),
                ics: &ics,
                method: "CANCEL",
                in_reply_to: None,
            })
            .await?;
        }

        // CalDAV rows need the server-side DELETE; keep a tombstone and let
        // the push path finish the job. Mail-invite rows keep a terminal
        // tombstone - purging them would let the next re-parse of the
        // archived invitation email resurrect the event. Purely local rows
        // go right away.
        if ev.calendar_id.is_some() {
            self.calendar_db
                .write(move |conn| repo::calendar::mark_deleted(conn, event_id))
                .await?;
            self.enqueue_cal_push(event_id, ev.account_id, "cal_delete")
                .await?;
        } else if ev.message_id.is_some() {
            self.calendar_db
                .write(move |conn| repo::calendar::mark_deleted(conn, event_id))
                .await?;
        } else {
            self.calendar_db
                .write(move |conn| repo::calendar::hard_delete(conn, event_id))
                .await?;
        }
        self.bus.emit(CoreEvent::RemindersChanged);
        Ok(())
    }

    /// Add a CalDAV server to an account, or change one of its CalDAV
    /// connections. The address is a server's, or one calendar's own address
    /// such as a shared mailbox's calendar reached with the account's sign-in.
    /// Events created in its calendars use the account's address as
    /// organizer. Discovery doubles as the connection test, so nothing
    /// persists on failure, and calendars another connection of the account
    /// already syncs stay with it. The app password goes to the keyring; an
    /// empty one keeps the saved password of the connection being changed.
    pub async fn connect_caldav(&self, args: ConnectCaldavArgs) -> Result<CalendarConnection> {
        let account_id = args.account_id;
        self.db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        let existing = match args.connection_id {
            Some(connection_id) => Some(
                self.calendar_db
                    .read(move |conn| repo::caldav::get_connection(conn, connection_id))
                    .await?
                    .filter(|connection| {
                        connection.account_id == account_id
                            && connection.kind == CalendarConnectionKind::Generic
                    })
                    .ok_or_else(|| CoreError::NotFound("calendar connection".into()))?,
            ),
            None => None,
        };
        let url = args.url.trim();
        if url.is_empty() {
            return Err(CoreError::CalDav("server URL is required".into()));
        }
        let url = if url.contains("://") {
            url.to_owned()
        } else {
            format!("https://{url}")
        };
        let username = args.username.trim().to_owned();
        let submitted_password = args.password.filter(|password| !password.is_empty());

        credentials::check_available_async(self.credentials.clone()).await?;
        let password = match (&submitted_password, &existing) {
            (Some(password), _) => password.clone(),
            // A saved password only goes back to the server it was saved for,
            // so a mistyped address cannot receive it.
            (None, Some(connection)) if !same_origin(&connection.base_url, &url) => {
                return Err(CoreError::CalDav(
                    "enter the app password again for a different server".into(),
                ));
            }
            (None, Some(connection)) => {
                caldav::task::connection_password(
                    &self.calendar_db,
                    self.credentials.clone(),
                    connection,
                )
                .await?
            }
            (None, None) => return Err(CoreError::CalDav("password is required".into())),
        };

        let transport = caldav::HttpTransport::new(
            net::proxy::Owner::Account(args.account_id),
            caldav::DavAuth::Basic(username.clone(), password),
            &url,
        )?;
        // Google answers for one calendar at its own address without always
        // naming it a calendar collection.
        let discovery = if caldav::google_calendar_id(&url).is_some() {
            caldav::discovery::discover_known_collection(&transport, &url).await?
        } else {
            caldav::discovery::discover(&transport, &url).await?
        };

        let editing = existing.as_ref().map(|connection| connection.id);
        let taken: HashSet<String> = self
            .calendar_db
            .read(move |conn| repo::caldav::list_calendars(conn, Some(account_id)))
            .await?
            .into_iter()
            .filter(|calendar| Some(calendar.connection_id) != editing)
            .map(|calendar| caldav::collection_identity(&calendar.url))
            .collect();
        let calendars: Vec<caldav::discovery::DiscoveredCalendar> = discovery
            .calendars
            .into_iter()
            .filter(|calendar| !taken.contains(&caldav::collection_identity(&calendar.url)))
            .collect();
        if calendars.is_empty() {
            return Err(CoreError::CalDav(
                "this account already syncs these calendars".into(),
            ));
        }

        let mut connection = repo::caldav::ConnectionConfig {
            id: editing.unwrap_or_default(),
            account_id,
            kind: CalendarConnectionKind::Generic,
            base_url: url,
            username,
            principal_url: discovery.principal_url,
            home_set_url: Some(discovery.home_set_url),
            enabled: true,
            last_error: None,
        };
        let connection_id = match editing {
            Some(connection_id) => {
                if let Some(password) = submitted_password {
                    caldav::task::save_password(
                        &self.calendar_db,
                        self.credentials.clone(),
                        connection_id,
                        account_id,
                        password,
                    )
                    .await?;
                }
                self.calendar_db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        repo::caldav::update_connection(&tx, &connection)?;
                        store_discovered_calendars(&tx, &connection, &calendars)?;
                        jmap::calendars::give_way(&tx, account_id, &connection.base_url)?;
                        tx.commit()?;
                        Ok(())
                    })
                    .await?;
                connection_id
            }
            None => {
                // A new connection waits, paused, until its password is saved.
                connection.enabled = false;
                let caldav_url = connection.base_url.clone();
                let connection_id = self
                    .calendar_db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        connection.id = repo::caldav::insert_connection(&tx, &connection)?;
                        store_discovered_calendars(&tx, &connection, &calendars)?;
                        tx.commit()?;
                        Ok(connection.id)
                    })
                    .await?;
                let saved = caldav::task::save_password(
                    &self.calendar_db,
                    self.credentials.clone(),
                    connection_id,
                    account_id,
                    submitted_password.unwrap_or_default(),
                )
                .await;
                if let Err(error) = saved {
                    self.calendar_db
                        .write(move |conn| {
                            let tx = conn.transaction()?;
                            repo::caldav::remove_connection(&tx, connection_id)?;
                            repo::caldav::ensure_default_calendar(&tx, account_id, None)?;
                            tx.commit()?;
                            Ok(())
                        })
                        .await?;
                    return Err(error);
                }
                self.calendar_db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        repo::caldav::set_connection_enabled(&tx, connection_id, true)?;
                        jmap::calendars::give_way(&tx, account_id, &caldav_url)?;
                        tx.commit()?;
                        Ok(())
                    })
                    .await?;
                connection_id
            }
        };

        self.refresh_cal_task(account_id).await;
        self.nudge_cal(Some(account_id)).await;
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        self.calendar_connection(connection_id).await
    }

    async fn calendar_connection(&self, connection_id: i64) -> Result<CalendarConnection> {
        self.calendar_db
            .read(|conn| repo::caldav::list_connections(conn))
            .await?
            .into_iter()
            .find(|connection| connection.id == connection_id)
            .ok_or_else(|| CoreError::NotFound("calendar connection".into()))
    }

    /// Sync the account's Google calendars over CalDAV with its own OAuth
    /// tokens; the caller must have completed the calendar-scope consent.
    /// The primary collection is checked first so a disabled CalDAV API is
    /// reported immediately; Calendar API metadata then supplies every
    /// secondary, shared and special calendar id, since CalDAV itself only
    /// knows the one id embedded in its collection URL.
    async fn attach_google_calendar(&self, account_id: i64) -> Result<Vec<Calendar>> {
        let email = self
            .db
            .read(move |conn| Ok(repo::accounts::get(conn, account_id)?.map(|a| a.email)))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        let base_url = caldav::google_calendar_url(&email)?;
        let token = self
            .tokens
            .access_token(account_id, Provider::Gmail)
            .await?;
        let owner = net::proxy::Owner::Account(account_id);
        let transport =
            caldav::HttpTransport::new(owner, caldav::DavAuth::Bearer(token.clone()), &base_url)?;
        caldav::discovery::discover_known_collection(&transport, &base_url).await?;
        let listed = googlecal::list_calendars(owner, &token).await?;
        if listed.is_empty() {
            return Err(CoreError::CalDav("no Google calendars found".into()));
        }

        let out = self
            .calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut connection = match repo::caldav::provider_connection(
                    &tx,
                    account_id,
                    CalendarConnectionKind::Google,
                )? {
                    Some(connection) => connection,
                    None => {
                        let mut connection = repo::caldav::ConnectionConfig {
                            id: 0,
                            account_id,
                            kind: CalendarConnectionKind::Google,
                            base_url: base_url.clone(),
                            username: String::new(),
                            principal_url: None,
                            home_set_url: None,
                            enabled: true,
                            last_error: None,
                        };
                        connection.id = repo::caldav::insert_connection(&tx, &connection)?;
                        connection
                    }
                };
                connection.home_set_url = Some(base_url.clone());
                connection.base_url = base_url;
                connection.enabled = true;
                repo::caldav::update_connection(&tx, &connection)?;
                let calendars = googlecal::reconcile_calendars(&tx, &connection, &listed)?;
                tx.commit()?;
                Ok(calendars)
            })
            .await?;

        self.refresh_cal_task(account_id).await;
        self.nudge_cal(Some(account_id)).await;
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        Ok(out)
    }

    /// Google calendar connection: re-run the OAuth consent with the
    /// calendar scope added (scopes are fixed at consent time, so the account
    /// must re-consent) and swap in the widened tokens, then discover.
    pub async fn connect_google_calendar(
        &self,
        account_id: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Vec<Calendar>> {
        let account = self
            .db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        if account.provider != Provider::Gmail {
            return Err(CoreError::CalDav(
                "google calendar needs a Gmail account".into(),
            ));
        }

        credentials::check_available_async(self.credentials.clone()).await?;

        // Asking for what else the account uses as well keeps it on Android.
        let mut scopes = self.google_scopes_in_use(account_id).await?;
        if !scopes.contains(&oauth::providers::GOOGLE_CALENDAR_SCOPE) {
            scopes.push(oauth::providers::GOOGLE_CALENDAR_SCOPE);
        }
        let outcome = tokio::select! {
            r = oauth::flow::authorize_with_broker(
                Provider::Gmail,
                &scopes,
                Some(&account.email),
                self.oauth_redirects.clone(),
                open_url,
            ) => r?,
            _ = self.oauth_cancel.notified() => {
                return Err(CoreError::Auth("sign-in cancelled".into()));
            }
        };
        self.store_sign_in(&account, outcome).await?;

        self.attach_google_calendar(account_id).await
    }

    /// Mint a Graph token for one extra scope, widening consent in the
    /// browser when the scope was never granted (incremental consent, like
    /// `connect_google_calendar`). `open_url` opens the consent page.
    async fn graph_token_with_consent(
        &self,
        account_id: i64,
        scope: &str,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<String> {
        self.graph_token_with_consents(account_id, &[scope], open_url)
            .await
    }

    /// As [`Self::graph_token_with_consent`], for several Graph scopes at
    /// once, which one consent page asks for.
    async fn graph_token_with_consents(
        &self,
        account_id: i64,
        scopes: &[&str],
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<String> {
        let scope = scopes.join(" ");
        let (account, config) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::accounts::get(conn, account_id)?,
                    repo::accounts::get_config(conn, account_id)?,
                ))
            })
            .await?;
        let account = account.ok_or_else(|| CoreError::NotFound("account".into()))?;
        let config = config.ok_or_else(|| CoreError::NotFound("account".into()))?;
        if account.provider != Provider::Microsoft {
            return Err(CoreError::Auth("needs a Microsoft account".into()));
        }
        // Graph would act on the signed-in user's own mailbox, calendar and
        // OneDrive, which a shared mailbox's Outlook account signs in as.
        if config.is_shared_mailbox() {
            return Err(CoreError::Other(format!(
                "{} is a shared mailbox, which opens for mail only: its calendar, Teams meetings, automatic replies and OneDrive aren't available here",
                config.email
            )));
        }

        match self
            .tokens
            .access_token_for_scope(account_id, Provider::Microsoft, &scope)
            .await
        {
            Ok(t) => Ok(t),
            // Scope not yet consented (or refresh token stale): widen consent
            // in the browser, then mint the Graph token again.
            Err(CoreError::NeedsReauth) => {
                credentials::check_available_async(self.credentials.clone()).await?;
                let outcome = tokio::select! {
                    r = oauth::flow::authorize_with_broker(
                        Provider::Microsoft,
                        scopes,
                        Some(&account.email),
                        self.oauth_redirects.clone(),
                        open_url,
                    ) => r?,
                    _ = self.oauth_cancel.notified() => {
                        return Err(CoreError::Auth("sign-in cancelled".into()));
                    }
                };
                self.store_sign_in(&account, outcome).await?;
                self.tokens
                    .access_token_for_scope(account_id, Provider::Microsoft, &scope)
                    .await
            }
            Err(e) => Err(e),
        }
    }

    /// Create a Microsoft Teams online meeting for a Microsoft account and
    /// return its join URL (for insertion into a compose draft).
    ///
    /// Needs a Graph-scoped token; the first attempt may trigger an
    /// incremental re-consent in the browser.
    pub async fn create_teams_meeting(
        &self,
        account_id: i64,
        subject: &str,
        start_ms: i64,
        end_ms: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<graph::OnlineMeeting> {
        let token = self
            .graph_token_with_consent(
                account_id,
                oauth::providers::MS_ONLINE_MEETINGS_SCOPE,
                open_url,
            )
            .await?;
        graph::create_online_meeting(
            net::proxy::Owner::Account(account_id),
            &token,
            subject,
            start_ms,
            end_ms,
        )
        .await
    }

    /// Microsoft calendar connection: Outlook / Microsoft 365 has no CalDAV
    /// endpoint, so the calendar syncs via Graph. Widens consent to
    /// `Calendars.ReadWrite` when needed, lists the account's calendars and
    /// persists them under the account's Microsoft connection; the account's
    /// calendar task then pulls via calendarView delta.
    pub async fn connect_microsoft_calendar(
        &self,
        account_id: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<Vec<Calendar>> {
        let token = self
            .graph_token_with_consent(account_id, oauth::providers::MS_CALENDARS_SCOPE, open_url)
            .await?;
        let discovered =
            graph::list_calendars(net::proxy::Owner::Account(account_id), &token).await?;
        if discovered.is_empty() {
            return Err(CoreError::CalDav("no calendars found".into()));
        }

        let out = self
            .calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut connection = match repo::caldav::provider_connection(
                    &tx,
                    account_id,
                    CalendarConnectionKind::Microsoft,
                )? {
                    Some(connection) => connection,
                    None => {
                        let mut connection = repo::caldav::ConnectionConfig {
                            id: 0,
                            account_id,
                            kind: CalendarConnectionKind::Microsoft,
                            base_url: graph::GRAPH_BASE.to_string(),
                            username: String::new(),
                            principal_url: None,
                            home_set_url: None,
                            enabled: true,
                            last_error: None,
                        };
                        connection.id = repo::caldav::insert_connection(&tx, &connection)?;
                        connection
                    }
                };
                connection.enabled = true;
                repo::caldav::update_connection(&tx, &connection)?;
                let mut listed = HashSet::new();
                let mut default_id = None;
                for c in &discovered {
                    let id = repo::caldav::upsert_calendar(
                        &tx,
                        &connection,
                        &c.id,
                        c.name.as_deref(),
                        c.hex_color.as_deref(),
                        !c.can_edit,
                    )?;
                    if c.is_default {
                        default_id.get_or_insert(id);
                    }
                    listed.insert(c.id.clone());
                }
                repo::caldav::retain_calendars(&tx, connection.id, &listed)?;
                // Keep an existing default if one is set; else Outlook's
                // default calendar (or the first writable one) wins.
                repo::caldav::ensure_default_calendar(&tx, account_id, default_id)?;
                let list = repo::caldav::connection_calendars(&tx, connection.id)?;
                tx.commit()?;
                Ok(list)
            })
            .await?;

        self.refresh_cal_task(account_id).await;
        self.nudge_cal(Some(account_id)).await;
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        Ok(out)
    }

    /// Stop syncing a calendar connection and forget its calendars here (see
    /// `repo::caldav::forget_calendar` for the events that stay). Nothing
    /// changes on the server. The password goes first: a connection that
    /// outlives it only asks for a new one, while a password outliving its
    /// connection could never be found again.
    pub async fn remove_calendar_connection(&self, connection_id: i64) -> Result<()> {
        let connection = self
            .calendar_db
            .read(move |conn| repo::caldav::get_connection(conn, connection_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("calendar connection".into()))?;
        // A JMAP account's calendars come and go with what its server
        // offers, and pausing them stops their sync.
        if connection.kind == CalendarConnectionKind::Jmap {
            return Err(CoreError::Other(
                "the calendars of a JMAP account can be paused, not removed".into(),
            ));
        }
        let account_id = connection.account_id;
        self.delete_connection_password(&connection).await?;
        self.calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::caldav::remove_connection(&tx, connection_id)?;
                repo::caldav::ensure_default_calendar(&tx, account_id, None)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.refresh_cal_task(account_id).await;
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        // A JMAP account's server syncs its calendars again once no CalDAV
        // server on its site does, which its mail finds out in a pass.
        let jmap = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .is_some_and(|config| config.mail_protocol == MailProtocol::Jmap);
        if connection.kind == CalendarConnectionKind::Generic && jmap {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(())
    }

    pub async fn list_calendars(&self, account_id: Option<i64>) -> Result<Vec<Calendar>> {
        self.calendar_db
            .read(move |conn| repo::caldav::list_calendars(conn, account_id))
            .await
    }

    pub async fn list_calendar_connections(&self) -> Result<Vec<CalendarConnection>> {
        self.calendar_db
            .read(|conn| repo::caldav::list_connections(conn))
            .await
    }

    /// Pause/resume one calendar connection without deleting local events,
    /// discovered collections, sync tokens, or credentials.
    pub async fn set_calendar_connection_enabled(
        &self,
        connection_id: i64,
        enabled: bool,
    ) -> Result<()> {
        let account_id = self
            .calendar_db
            .write(move |conn| {
                let connection = repo::caldav::get_connection(conn, connection_id)?
                    .ok_or_else(|| CoreError::NotFound("calendar connection".into()))?;
                repo::caldav::set_connection_enabled(conn, connection_id, enabled)?;
                Ok(connection.account_id)
            })
            .await?;
        self.refresh_cal_task(account_id).await;
        if enabled {
            self.nudge_cal(Some(account_id)).await;
        }
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        Ok(())
    }

    pub async fn set_calendar_enabled(&self, calendar_id: i64, enabled: bool) -> Result<()> {
        self.calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::caldav::set_calendar_enabled(&tx, calendar_id, enabled)?;
                // An event in several calendars of a JMAP account shows in
                // one of them that shows.
                repo::jmap_calendars::rehome(&tx, calendar_id)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        let cal = self
            .calendar_db
            .read(move |conn| repo::caldav::get_calendar(conn, calendar_id))
            .await?;
        if let Some(cal) = cal {
            if enabled {
                self.nudge_cal(Some(cal.account_id)).await;
            }
            self.bus.emit(CoreEvent::CalendarUpdated {
                account_id: cal.account_id,
            });
        }
        Ok(())
    }

    /// User override of the calendar's display color (`#RRGGBB`). None
    /// clears the override so the next discovery restores the server color.
    pub async fn set_calendar_color(&self, calendar_id: i64, color: Option<String>) -> Result<()> {
        if let Some(c) = &color {
            let valid = c.len() == 7
                && c.starts_with('#')
                && c[1..].chars().all(|ch| ch.is_ascii_hexdigit());
            if !valid {
                return Err(CoreError::Other("invalid color".into()));
            }
        }
        let cal = self
            .calendar_db
            .read(move |conn| repo::caldav::get_calendar(conn, calendar_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("calendar".into()))?;
        self.calendar_db
            .write(move |conn| {
                repo::caldav::set_calendar_color(conn, calendar_id, color.as_deref())
            })
            .await?;
        self.bus.emit(CoreEvent::CalendarUpdated {
            account_id: cal.account_id,
        });
        Ok(())
    }

    /// Make this calendar the account's target for newly created events.
    pub async fn set_default_calendar(&self, calendar_id: i64) -> Result<()> {
        let cal = self
            .calendar_db
            .read(move |conn| repo::caldav::get_calendar(conn, calendar_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("calendar".into()))?;
        if cal.read_only {
            return Err(CoreError::Other("calendar is read-only".into()));
        }
        let account_id = cal.account_id;
        self.calendar_db
            .write(move |conn| repo::caldav::set_default_calendar(conn, account_id, calendar_id))
            .await?;
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        Ok(())
    }

    pub async fn calendar_sync_now(&self, account_id: Option<i64>) {
        self.nudge_cal(account_id).await;
    }

    /// Sync every account's calendars now, and return once each has finished
    /// a sync that started after this call: for a check in the background,
    /// where the store closes soon after. Call [`Self::start_accounts_now`]
    /// first.
    pub async fn sync_calendars_now(&self) {
        let handles = self.cal_tasks.handles().await;
        futures::future::join_all(handles.iter().map(caldav::task::CalTaskHandle::sync_now)).await;
    }

    /// Check every account's address books with their servers now, and
    /// return once each has finished a check that started after this call.
    pub async fn sync_contacts_now(&self) {
        let handles: Vec<carddav::task::CardDavTaskHandle> =
            self.card_handles.read().await.values().cloned().collect();
        // JMAP accounts sync their contacts in their mail worker.
        let jmap: Vec<_> = self
            .handles
            .read()
            .await
            .values()
            .filter_map(AccountHandle::sync_contacts)
            .collect();
        futures::future::join(
            futures::future::join_all(
                handles
                    .iter()
                    .map(carddav::task::CardDavTaskHandle::sync_now),
            ),
            futures::future::join_all(jmap),
        )
        .await;
    }

    /// Whether a calendar of any account syncs with a server.
    pub async fn syncs_calendars(&self) -> bool {
        self.paths.calendar_db_file().exists()
            && self
                .calendar_db
                .read(|conn| repo::caldav::accounts_with_enabled_connections(conn))
                .await
                .is_ok_and(|accounts| !accounts.is_empty())
    }

    /// Queue a calendar write for the account's calendar task, when the
    /// account has a calendar connection. No-op otherwise (purely local
    /// calendars).
    async fn enqueue_cal_push(&self, event_id: i64, account_id: i64, kind: &str) -> Result<()> {
        let kind = kind.to_string();
        self.calendar_db
            .write(move |conn| Self::queue_cal_push(conn, event_id, account_id, &kind))
            .await?;
        self.nudge_cal(Some(account_id)).await;
        Ok(())
    }

    fn queue_cal_push(
        conn: &rusqlite::Connection,
        event_id: i64,
        account_id: i64,
        kind: &str,
    ) -> Result<()> {
        if !repo::caldav::account_has_connections(conn, account_id)? {
            return Ok(());
        }
        // Dirty guards the row against being clobbered by a pull that
        // runs between now and the push.
        if kind == "cal_put" {
            repo::calendar::mark_dirty(conn, event_id)?;
        }
        let payload = serde_json::json!({ "eventId": event_id });
        repo::actions::enqueue(conn, account_id, kind, None, None, &payload, None)?;
        Ok(())
    }

    /// Draft + queue a calendar email through the normal send pipeline. The
    /// ICS is staged like an attachment, typed so that it goes out as an
    /// iMIP message (RFC 6047).
    async fn send_calendar_mail(&self, mail: CalendarMail<'_>) -> Result<()> {
        let CalendarMail {
            account_id,
            from,
            to,
            subject,
            body_text,
            ics,
            method,
            in_reply_to,
        } = mail;
        // No draft is left behind for an account that can't send it (#252).
        if let Some(config) = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            && !config.sends_mail()
        {
            return Err(receive_only_error(&config));
        }
        let tmp_dir = self.paths.temp_dir();
        tokio::fs::create_dir_all(&tmp_dir).await?;
        let tmp_path = tmp_dir.join(format!("invite-{}.ics", crate::mime::rand_token()));
        tokio::fs::write(&tmp_path, ics.as_bytes()).await?;

        let draft_id = self
            .save_draft(SaveDraftArgs {
                draft_id: None,
                account_id,
                from,
                to,
                cc: Vec::new(),
                bcc: Vec::new(),
                subject,
                body_text,
                body_html: None,
                mode: if in_reply_to.is_some() {
                    "reply"
                } else {
                    "new"
                }
                .into(),
                in_reply_to_message_id: in_reply_to,
                in_reply_to_header: None,
                attachments: vec![DraftAttachmentIn {
                    file_path: tmp_path.to_string_lossy().into_owned(),
                    filename: "invite.ics".into(),
                    mime_type: Some(format!("text/calendar; method={method}; charset=UTF-8")),
                }],
                request_read_receipt: false,
                importance: Default::default(),
            })
            .await?;
        // The draft staged its own copy; the temp file can go.
        let _ = tokio::fs::remove_file(&tmp_path).await;
        self.queue_send(QueueSendArgs {
            draft_id,
            send_at: None,
            remind_at: None,
        })
        .await?;
        Ok(())
    }

    async fn ai_config(&self, scenario: Scenario) -> Result<ai::AiConfig> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        self.ai_config_from(&settings, scenario).await
    }

    /// The AI server's key, or none: servers on the device, such as Ollama
    /// and LM Studio, need none, and a hosted one that needs it says so.
    async fn ai_key(&self) -> Result<String> {
        match credentials::load_async(self.credentials.clone(), 0, Slot::AiApiKey).await {
            Ok(key) => Ok(key),
            Err(CoreError::CredentialStoreUnavailable(message)) => {
                Err(CoreError::CredentialStoreUnavailable(message))
            }
            Err(_) => Ok(String::new()),
        }
    }

    /// Build an [`ai::AiConfig`] for `scenario` from already-loaded settings.
    /// Not configured while no server or model is set.
    async fn ai_config_from(
        &self,
        settings: &Settings,
        scenario: Scenario,
    ) -> Result<ai::AiConfig> {
        if !settings.ai.ready() {
            return Err(CoreError::AiNotConfigured);
        }
        let api_key = self.ai_key().await?;
        Ok(ai::AiConfig {
            base_url: settings.ai.url.trim().to_owned(),
            model: settings.ai.model.trim().to_owned(),
            api_key,
            language: ai::ui_language_name(&settings.language).map(str::to_string),
            usage_sink: {
                let db = self.db.clone();
                let scenario = scenario.as_str().to_string();
                Some(Arc::new(move |usage: ai::AiUsage| {
                    let db = db.clone();
                    let scenario = scenario.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let result = db
                                .write(move |conn| {
                                    repo::ai_usage::record(
                                        conn,
                                        &repo::ai_usage::AiUsageRecord {
                                            occurred_at: now_ms(),
                                            model: &usage.model,
                                            scenario: &scenario,
                                            prompt_tokens: usage.prompt_tokens,
                                            completion_tokens: usage.completion_tokens,
                                            total_tokens: usage.total_tokens,
                                            exact: usage.exact,
                                        },
                                    )
                                })
                                .await;
                            if let Err(e) = result {
                                tracing::warn!("recording ai usage: {e}");
                            }
                        });
                    }
                }))
            },
        })
    }

    pub async fn ai_usage_stats(&self) -> Result<AiUsageStats> {
        self.db.read(|conn| repo::ai_usage::stats(conn)).await
    }

    pub async fn email_stats(&self) -> Result<EmailStats> {
        self.db.read(|conn| repo::email_stats::stats(conn)).await
    }

    /// Translate a plain-language automation request into a validated action
    /// plan. This only previews behavior; it never executes mailbox actions.
    pub async fn ai_plan_automation(&self, prompt: String) -> Result<AiAutomationPlan> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Ok(AiAutomationPlan {
                issues: vec![
                    "Describe the emails to match and what Flectar Mail should do.".into(),
                ],
                ..AiAutomationPlan::default()
            });
        }
        let (settings, labels) = self
            .db
            .read(|conn| Ok((repo::settings::get(conn)?, repo::labels::list(conn)?)))
            .await?;
        let cfg = self.ai_config_from(&settings, Scenario::Categorize).await?;
        let messages = route::automation_planner_prompt(prompt, &labels);
        let output = ai::chat(&cfg, messages).await?;
        Ok(route::validate_automation_plan(
            route::parse_automation_plan(&output),
            &labels,
        ))
    }

    pub async fn set_ai_key(&self, api_key: String) -> Result<()> {
        if api_key.trim().is_empty() {
            // Only this key: account 0 also holds this device's Flectar Mail Sync
            // keys, the translation services' keys and the passwords of the
            // services files go by link from.
            return credentials::delete_async(self.credentials.clone(), 0, Slot::AiApiKey).await;
        }
        credentials::store_async(
            self.credentials.clone(),
            0,
            Slot::AiApiKey,
            api_key.trim().to_string(),
        )
        .await
    }

    pub async fn ai_status(&self) -> Result<AiStatus> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let key_saved = !self.ai_key().await?.trim().is_empty();
        Ok(AiStatus {
            configured: settings.ai.ready(),
            url: settings.ai.url,
            model: settings.ai.model,
            key_saved,
        })
    }

    pub async fn ai_settings(&self) -> Result<AiSettings> {
        self.db.read(|conn| Ok(repo::settings::get(conn)?.ai)).await
    }

    /// Saves the AI server's address and model and the user's prompts.
    pub async fn set_ai_settings(&self, ai: AiSettings) -> Result<()> {
        let ai = AiSettings {
            url: ai.url.trim().to_owned(),
            model: ai.model.trim().to_owned(),
            prompts: ai
                .prompts
                .into_iter()
                .filter_map(|prompt| {
                    let instruction = prompt.instruction.trim().to_owned();
                    let name = match prompt.name.trim() {
                        "" => ai::prompt_name(&instruction),
                        name => name.to_owned(),
                    };
                    (!instruction.is_empty()).then_some(AiPrompt { name, instruction })
                })
                .collect(),
        };
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut settings = repo::settings::get(&tx)?;
                settings.ai = ai;
                repo::settings::set(&tx, &settings)?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// The models the server at `url` offers, before it is saved, so the
    /// user can pick one. Uses the saved key.
    pub async fn ai_list_models(&self, url: String) -> Result<Vec<String>> {
        let url = url.trim().to_owned();
        if url.is_empty() {
            return Err(CoreError::AiNotConfigured);
        }
        let api_key = self.ai_key().await?;
        ai::list_models(&url, &api_key).await
    }

    /// Parse a natural-language palette query ("meeting tomorrow 8pm ...")
    /// into a structured intent the UI can execute.
    pub async fn ai_command(&self, query: String) -> Result<AiIntent> {
        let cfg = self.ai_config(Scenario::Command).await?;
        ai::intent(&cfg, &query).await
    }

    pub async fn ai_summarize(&self, thread_id: i64) -> Result<crate::models::AiThreadSummary> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let cfg = self.ai_config_from(&settings, Scenario::Summarize).await?;
        let detail = self.get_thread(thread_id).await?;
        let context = ai::thread_context(&detail.messages, ai_budget(&settings));
        let bus = self.bus.clone();
        let mut summary = ai::summarize_thread_stream(
            &cfg,
            &detail.thread.subject,
            &context.json,
            move |delta| {
                bus.emit(CoreEvent::AiSummaryDelta {
                    thread_id,
                    delta: delta.to_owned(),
                });
            },
        )
        .await?;
        summary.omitted = context.omitted;
        if summary
            .warning
            .as_deref()
            .is_some_and(|warning| warning.trim().is_empty())
        {
            summary.warning = None;
        }
        let said = summary_text(&summary);
        let source = format!("{}\n{}", detail.thread.subject, context.source);
        summary.unverified = ai::unverified(&said, &source);
        Ok(summary)
    }

    /// Up to 3 short one-tap reply suggestions grounded in the thread, shown
    /// as chips in an empty reply composer. Runs on the instant tier: the
    /// chips are only useful if they appear before the user starts typing.
    pub async fn ai_quick_replies(&self, thread_id: i64) -> Result<Vec<String>> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let cfg = self.ai_config_from(&settings, Scenario::QuickReply).await?;
        let detail = self.get_thread(thread_id).await?;
        let context = ai::thread_context(&detail.messages, ai_budget(&settings) / 2).json;
        // Match the user's learned voice when voice drafting is enabled, same as
        // full AI drafts; otherwise pass an empty profile for the neutral prompt.
        let profile = if settings.voice_drafting {
            settings.voice_profile.as_str()
        } else {
            ""
        };
        ai::quick_replies(&cfg, &detail.thread.subject, &context, profile).await
    }

    /// Draft or rewrite email body text. With a thread, the reply is grounded
    /// in its content; without, it's freeform writing from the instruction.
    /// When `voice` (or the persisted setting) is on, the draft imitates the
    /// user's learned writing style and their similar past sent emails.
    pub async fn ai_draft(
        &self,
        thread_id: Option<i64>,
        reply_to_message_id: Option<i64>,
        instruction: String,
        sender_name: String,
        voice: Option<bool>,
        has_signature: bool,
    ) -> Result<String> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let cfg = self.ai_config_from(&settings, Scenario::Draft).await?;
        let use_voice = voice.unwrap_or(settings.voice_drafting);

        let (subject, context, reply_target) = match thread_id {
            Some(tid) => {
                let detail = self.get_thread(tid).await?;
                (
                    detail.thread.subject.clone(),
                    ai::thread_context(&detail.messages, ai_budget(&settings)).json,
                    ai::reply_target_line(&detail.messages, reply_to_message_id),
                )
            }
            None => (String::new(), String::new(), String::new()),
        };

        if use_voice {
            let query = format!("{subject}\n{instruction}");
            let examples = self.voice_examples(&query, 3).await.unwrap_or_default();
            return ai::chat(
                &cfg,
                ai::apply_language(
                    ai::draft_prompt_voiced(
                        &subject,
                        &context,
                        &reply_target,
                        &instruction,
                        ai::VoiceDraftContext {
                            sender_name: &sender_name,
                            profile: &settings.voice_profile,
                            examples: &examples,
                            has_signature,
                        },
                    ),
                    &cfg,
                ),
            )
            .await;
        }

        ai::chat(
            &cfg,
            ai::apply_language(
                ai::draft_prompt(
                    &subject,
                    &context,
                    &reply_target,
                    &instruction,
                    &sender_name,
                    has_signature,
                ),
                &cfg,
            ),
        )
        .await
    }

    /// The user's draft, or the part of it they selected, changed as
    /// `instruction` says, in plain text for the composer to put in its
    /// place (#241).
    pub async fn ai_rewrite(&self, text: String, instruction: String) -> Result<String> {
        let cfg = self.ai_config(Scenario::Draft).await?;
        // The draft keeps its own language, whatever the app's is.
        let output = ai::chat(&cfg, ai::rewrite_prompt(&text, &instruction)).await?;
        Ok(ai::strip_reasoning(&output).trim().to_owned())
    }

    /// The user's `instruction` carried out on text they selected in a
    /// message, with what the answer adds that the text doesn't have.
    pub async fn ai_answer(&self, text: String, instruction: String) -> Result<AiAnswer> {
        let cfg = self.ai_config(Scenario::Ask).await?;
        let output = ai::chat(
            &cfg,
            ai::apply_language(ai::answer_prompt(&text, &instruction), &cfg),
        )
        .await?;
        let answer = ai::strip_reasoning(&output).trim().to_owned();
        let unverified = ai::unverified(&answer, &text);
        Ok(AiAnswer {
            text: answer,
            unverified,
        })
    }

    /// Generate a clean email signature for an account from its name and
    /// address. Returns plain text with line breaks for the caller to render.
    pub async fn ai_signature(&self, name: String, email: String) -> Result<String> {
        let cfg = self.ai_config(Scenario::Draft).await?;
        ai::chat(
            &cfg,
            ai::apply_language(ai::signature_prompt(&name, &email), &cfg),
        )
        .await
    }

    /// Distill the user's writing voice from their sent mail and persist it as
    /// a style profile. Returns the profile text.
    pub async fn ai_learn_voice(&self) -> Result<String> {
        let cfg = self.ai_config(Scenario::Voice).await?;
        let samples = self
            .db
            .read(|conn| {
                let rows = repo::messages::list_sent_bodies(conn, None, 30)?;
                Ok::<_, CoreError>(
                    rows.into_iter()
                        .map(|(_, subj, body)| format!("Subject: {subj}\n{body}"))
                        .collect::<Vec<_>>(),
                )
            })
            .await?;
        if samples.is_empty() {
            return Err(CoreError::Other(
                "No sent emails to learn from yet. Send or sync some mail first.".into(),
            ));
        }
        let profile = ai::chat(&cfg, ai::voice_profile_prompt(&samples)).await?;

        let p = profile.clone();
        let now = now_ms();
        self.db
            .write(move |conn| {
                let mut s = repo::settings::get(conn)?;
                s.voice_profile = p;
                s.voice_learned_at = now;
                repo::settings::set(conn, &s)
            })
            .await?;
        Ok(profile)
    }

    /// Up to `k` (incoming → the user's reply) exchanges from their sent mail
    /// most relevant to `query`, for few-shot voice imitation. Prefers semantic
    /// retrieval; falls back to recent sent mail when the index is empty.
    async fn voice_examples(&self, query: &str, k: usize) -> Result<Vec<(String, String)>> {
        let hits = self.vector_hits(query, 40).await.unwrap_or_default();
        let hit_ids: Vec<i64> = hits.iter().map(|(id, _)| *id).collect();
        self.db
            .read(move |conn| {
                let sent_ids = repo::messages::filter_sent(conn, &hit_ids)?;
                let mut out: Vec<(String, String)> = Vec::new();
                for mid in sent_ids {
                    if out.len() >= k {
                        break;
                    }
                    if let Some(pair) = build_example_pair(conn, mid)? {
                        out.push(pair);
                    }
                }
                if out.is_empty() {
                    // No index / no similar sent mail: use recent sent as exemplars.
                    for (_, subject, body) in
                        repo::messages::list_sent_bodies(conn, None, k as i64)?
                    {
                        out.push((format!("(Compose a new email. Subject: {subject})"), body));
                    }
                }
                Ok::<_, CoreError>(out)
            })
            .await
    }

    pub async fn search(
        &self,
        query: String,
        account_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<ThreadSummary>> {
        let mut parsed = search::parse(&query);
        // Scope every branch (lexical, semantic, operator filters) to the UI's
        // active account when one is selected; None searches all accounts.
        parsed.account_id = account_id;
        let limit = limit.clamp(1, 100);
        let t0 = std::time::Instant::now();

        // The lexical DB read and the semantic branch (a CPU-bound model
        // forward pass + KNN) are independent - run them concurrently so
        // latency is max(lexical, semantic), not their sum. Semantic is
        // best-effort and skipped for queries too short to carry meaning.
        let lex_fut = {
            let q = parsed.clone();
            self.db.read(move |conn| {
                repo::search::lexical_thread_ids(conn, &q, repo::search::candidate_cap(limit))
            })
        };
        let vec_fut = async {
            if parsed.text.chars().count() < 3 {
                Vec::new()
            } else {
                self.vector_hits(&parsed.text, 200)
                    .await
                    .unwrap_or_default()
            }
        };
        let (lexical, vec_hits) = tokio::join!(lex_fut, vec_fut);
        let lexical = lexical?;
        let t_branches = t0.elapsed();

        let parsed2 = parsed.clone();
        let out = self
            .db
            .read(move |conn| repo::search::fuse(conn, &parsed2, lexical, &vec_hits, limit))
            .await;
        tracing::debug!(
            "search '{}': branches {:?}, fuse+hydrate {:?}",
            parsed.text,
            t_branches,
            t0.elapsed() - t_branches
        );
        out
    }

    /// Search for a chronological mail timeline. This keeps relevance-ranked
    /// search available to assistants and retrieval callers while giving the
    /// interactive mail list the newest matching threads first.
    pub async fn search_chronological(
        &self,
        query: String,
        account_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<ThreadSummary>> {
        Ok(self
            .search_chronological_page(query, account_id, None, limit)
            .await?
            .threads)
    }

    /// Cursor-paginated chronological search for the native mail list.
    pub async fn search_chronological_page(
        &self,
        query: String,
        account_id: Option<i64>,
        cursor: Option<models::SearchCursor>,
        limit: i64,
    ) -> Result<models::SearchPage> {
        let mut parsed = self.parse_search(&query);
        parsed.account_id = account_id;
        self.search_chronological_parsed(parsed, cursor, limit)
            .await
    }

    /// `search_chronological_page` across a set of accounts, such as a mail
    /// profile's. An empty set matches nothing.
    pub async fn search_chronological_page_for_accounts(
        &self,
        query: String,
        account_ids: Vec<i64>,
        cursor: Option<models::SearchCursor>,
        limit: i64,
    ) -> Result<models::SearchPage> {
        let mut parsed = self.parse_search(&query);
        parsed.account_ids = Some(account_ids);
        self.search_chronological_parsed(parsed, cursor, limit)
            .await
    }

    /// Searches the servers of the accounts with `account_ids` for `query`,
    /// past the mail this device keeps: up to `limit` messages each, newest
    /// first, going on from `cursors`. An account without a cursor starts
    /// from its newest mail. What the servers find is kept here as headers,
    /// its bodies fetched when opened, and comes back as the conversations it
    /// is in and as messages. The same search of the mail list shows it from
    /// then on, with its own matches. POP3 accounts and mail on this device
    /// have no server to search.
    pub async fn search_server(
        &self,
        query: String,
        account_ids: Vec<i64>,
        cursors: Vec<(i64, models::ServerSearchCursor)>,
        limit: usize,
    ) -> Result<models::ServerSearchPage> {
        let mut page = models::ServerSearchPage::default();
        let Some(tree) = search::parse(&query).tree else {
            return Ok(page);
        };
        let limit = limit.clamp(1, 100);
        let accounts = self.db.read(|conn| repo::accounts::list(conn)).await?;
        let mut searches = Vec::new();
        {
            let handles = self.handles.read().await;
            for account_id in account_ids {
                let searchable = accounts.iter().any(|account| {
                    account.id == account_id
                        && !matches!(
                            account.mail_protocol,
                            MailProtocol::Pop3 | MailProtocol::Local | MailProtocol::Exchange
                        )
                });
                if !searchable {
                    page.unsearchable.push(account_id);
                    continue;
                }
                let Some(handle) = handles.get(&account_id).cloned() else {
                    page.failed
                        .push((account_id, "The account isn't connected.".to_owned()));
                    continue;
                };
                let cursor = cursors
                    .iter()
                    .find(|(id, _)| *id == account_id)
                    .map(|(_, cursor)| cursor.clone())
                    .unwrap_or_default();
                let tree = tree.clone();
                searches.push(async move {
                    (account_id, handle.search_server(tree, cursor, limit).await)
                });
            }
        }
        let mut message_ids = Vec::new();
        for (account_id, result) in futures::future::join_all(searches).await {
            match result {
                Ok(hits) => {
                    message_ids.extend(hits.message_ids);
                    if let Some(next) = hits.next {
                        page.cursors.push((account_id, next));
                    }
                }
                Err(error) => page.failed.push((account_id, error.to_string())),
            }
        }
        self.remember_found(&query, &message_ids);
        (page.threads, page.messages) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::search::found_threads(conn, &message_ids)?,
                    repo::search::found_messages(conn, &message_ids)?,
                ))
            })
            .await?;
        Ok(page)
    }

    /// Cursor-paginated chronological search as single messages, for mail
    /// lists that do not group conversations.
    pub async fn search_messages_page(
        &self,
        query: String,
        account_id: Option<i64>,
        cursor: Option<MessageSearchCursor>,
        limit: i64,
    ) -> Result<MessageSearchPage> {
        let mut parsed = self.parse_search(&query);
        parsed.account_id = account_id;
        self.search_messages_parsed(parsed, cursor, limit).await
    }

    /// `search_messages_page` across a set of accounts, such as a mail
    /// profile's. An empty set matches nothing.
    pub async fn search_messages_page_for_accounts(
        &self,
        query: String,
        account_ids: Vec<i64>,
        cursor: Option<MessageSearchCursor>,
        limit: i64,
    ) -> Result<MessageSearchPage> {
        let mut parsed = self.parse_search(&query);
        parsed.account_ids = Some(account_ids);
        self.search_messages_parsed(parsed, cursor, limit).await
    }

    /// The conversation `thread_id` as the mail list's search of `query`
    /// lists it, however far down the list, or None once nothing in it
    /// matches. `relaxed` comes from the list's cursors. The search covers
    /// `account_ids` when given, as
    /// [`Self::search_chronological_page_for_accounts`] does, and otherwise
    /// `account_id`.
    pub async fn search_thread_row(
        &self,
        query: String,
        account_id: Option<i64>,
        account_ids: Option<Vec<i64>>,
        thread_id: i64,
        relaxed: bool,
    ) -> Result<Option<ThreadSummary>> {
        let mut parsed = self.parse_search(&query);
        parsed.account_id = account_id;
        parsed.account_ids = account_ids;
        self.db
            .read(move |conn| repo::search::chronological_thread(conn, &parsed, thread_id, relaxed))
            .await
    }

    /// [`Self::search_thread_row`] for a list of single messages: the
    /// message `message_id` as the search lists it, or None once it does not
    /// match.
    pub async fn search_message_row(
        &self,
        query: String,
        account_id: Option<i64>,
        account_ids: Option<Vec<i64>>,
        message_id: i64,
        relaxed: bool,
    ) -> Result<Option<MessageSummary>> {
        let mut parsed = self.parse_search(&query);
        parsed.account_id = account_id;
        parsed.account_ids = account_ids;
        self.db
            .read(move |conn| {
                repo::search::chronological_message(conn, &parsed, message_id, relaxed)
            })
            .await
    }

    /// `query` parsed for the mail list's search, with what searches of the
    /// servers found for it.
    fn parse_search(&self, query: &str) -> search::ParsedQuery {
        let mut parsed = search::parse(query);
        let found = self
            .server_found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, ids)) = found.iter().find(|(search, _)| search == query.trim()) {
            parsed.found = ids.clone();
        }
        parsed
    }

    /// Keeps what a search of the servers found for `query`, with what it
    /// found before, as the newest search.
    fn remember_found(&self, query: &str, message_ids: &[i64]) {
        let mut found = self
            .server_found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let query = query.trim();
        let mut ids = found
            .iter()
            .position(|(search, _)| search == query)
            .and_then(|index| found.remove(index))
            .map(|(_, ids)| ids)
            .unwrap_or_default();
        for id in message_ids {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        found.push_front((query.to_owned(), ids));
        found.truncate(SERVER_FOUND_SEARCHES);
    }

    async fn search_messages_parsed(
        &self,
        parsed: search::ParsedQuery,
        cursor: Option<MessageSearchCursor>,
        limit: i64,
    ) -> Result<MessageSearchPage> {
        let limit = limit.clamp(1, 100);
        self.db
            .read(move |conn| {
                repo::search::chronological_message_page(conn, &parsed, cursor, limit)
            })
            .await
    }

    async fn search_chronological_parsed(
        &self,
        parsed: search::ParsedQuery,
        cursor: Option<models::SearchCursor>,
        limit: i64,
    ) -> Result<models::SearchPage> {
        let limit = limit.clamp(1, 100);
        self.db
            .read(move |conn| repo::search::chronological_page(conn, &parsed, cursor, limit))
            .await
    }

    /// Embed `text` as a query and return the top-`k` (message_id, score) hits
    /// from the in-memory index. Empty when no local model is loaded. Query
    /// embeddings are cached, so repeated or backspaced-over queries skip the
    /// model forward pass entirely.
    #[cfg(feature = "local-embeddings")]
    async fn vector_hits(&self, text: &str, k: usize) -> Result<Vec<(i64, f32)>> {
        let Some(embedder) = self.embed.embedder().await else {
            return Ok(Vec::new());
        };
        let qv = match self.embed.cached_query(text).await {
            Some(v) => v,
            None => {
                let t = text.to_string();
                let v = tokio::task::spawn_blocking(move || embedder.embed_query(&t))
                    .await
                    .map_err(|e| CoreError::Other(format!("embed query join: {e}")))??;
                self.embed.cache_query(text.to_string(), v.clone()).await;
                v
            }
        };
        let idx = self.embed.index.read().await;
        Ok(idx.search(&qv, k))
    }

    #[cfg(not(feature = "local-embeddings"))]
    async fn vector_hits(&self, _text: &str, _k: usize) -> Result<Vec<(i64, f32)>> {
        Ok(Vec::new())
    }

    /// Pre-compute and cache the query embedding for `query` while the user is
    /// still typing, so the search that fires when they pause skips the model
    /// forward pass. Best-effort: no-ops when the model isn't loaded, the
    /// query is too short for the semantic branch, or it's already cached.
    #[cfg(feature = "local-embeddings")]
    pub async fn warm_query_embedding(&self, query: String) {
        let parsed = search::parse(&query);
        if parsed.text.chars().count() < 3 {
            return;
        }
        let Some(embedder) = self.embed.embedder().await else {
            return;
        };
        if self.embed.cached_query(&parsed.text).await.is_some() {
            return;
        }
        let t = parsed.text.clone();
        if let Ok(Ok(v)) = tokio::task::spawn_blocking(move || embedder.embed_query(&t)).await {
            self.embed.cache_query(parsed.text, v).await;
        }
    }

    #[cfg(not(feature = "local-embeddings"))]
    pub async fn warm_query_embedding(&self, _query: String) {}

    pub async fn embedding_status(&self) -> Result<EmbeddingStatus> {
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        let enabled = settings.embedding_backend == "local";
        let model = settings.embedding_model.clone();
        let model_id = embed::spec_or_default(&model).key.to_string();
        let m = model_id.clone();
        let (total, embedded, pending) = self
            .db
            .read(move |conn| repo::embeddings::counts(conn, &m))
            .await?;
        #[cfg(feature = "local-embeddings")]
        let ready = self.embed.embedder().await.is_some()
            && *self.embed.active_model.read().await == model_id;
        #[cfg(not(feature = "local-embeddings"))]
        let ready = false;
        Ok(EmbeddingStatus {
            enabled,
            model: model_id,
            total,
            embedded,
            pending,
            ready,
        })
    }

    /// Requeue the whole mailbox for (re-)embedding. The worker drains it.
    pub async fn semantic_reindex(&self) -> Result<i64> {
        let n = self
            .db
            .write(|conn| repo::embeddings::mark_all_pending(conn))
            .await?;
        Ok(n as i64)
    }

    /// RAG: answer a natural-language question grounded in the most relevant
    /// messages, returning the answer plus its source citations.
    /// Answer a question about the mailbox. Seeds with a semantic-search RAG
    /// pass, then hands the model a `search_inbox` tool so it can reformulate
    /// queries and dig deeper on its own before answering. Falls back to a plain
    /// one-shot RAG answer if the model/endpoint doesn't support tool calling.
    pub async fn ai_ask(&self, question: String, request_id: String) -> Result<AskResult> {
        const MAX_ROUNDS: usize = 4;
        let cfg = self.ai_config(Scenario::Ask).await?;

        // RAG seed: the model always starts from the best hybrid matches.
        let mut sources = self.retrieve_search(&question, 8).await?;
        if sources.is_empty() {
            return Ok(AskResult {
                answer: "I couldn't find anything relevant in your mailbox. \
                         Make sure semantic search is enabled and indexing has finished."
                    .into(),
                citations: Vec::new(),
            });
        }
        // Surface the seed sources immediately; more are emitted as the model searches.
        self.emit_ask_citations(&request_id, &sources);

        let mut initial_context = String::new();
        for (i, m) in sources.iter().enumerate() {
            initial_context.push_str(&ai::format_excerpt(i + 1, m));
        }
        let ask_system = format!("{}{}", ai::AGENTIC_ASK_SYSTEM, ai::language_directive(&cfg));
        let mut messages: Vec<serde_json::Value> = vec![
            serde_json::json!({ "role": "system", "content": ask_system }),
            serde_json::json!({
                "role": "user",
                "content": format!("Emails:\n\n{initial_context}\nQuestion: {question}"),
            }),
        ];
        let tools = ai::search_inbox_tool();

        // Agentic loop: let the model call search_inbox until it answers or we
        // hit the round cap. `answer = Some` means the model produced text.
        let mut answer: Option<String> = None;
        for round in 0..MAX_ROUNDS {
            match ai::chat_tools(&cfg, messages.clone(), tools.clone()).await {
                Ok(ai::ChatStep::Content(text)) => {
                    answer = Some(text);
                    break;
                }
                Ok(ai::ChatStep::Tools { assistant, calls }) => {
                    messages.push(assistant);
                    for call in calls {
                        let (result, added) = if call.name == "search_inbox" {
                            self.run_search_inbox(&call.arguments, &mut sources).await
                        } else {
                            (format!("Unknown tool: {}", call.name), 0)
                        };
                        messages.push(serde_json::json!({
                            "role": "tool",
                            "tool_call_id": call.id,
                            "content": result,
                        }));
                        if added > 0 {
                            self.emit_ask_citations(&request_id, &sources);
                        }
                    }
                }
                Err(e) => {
                    // Any tool-round failure (no tool support, a provider hiccup,
                    // a malformed tool reply) shouldn't sink the whole Ask - we
                    // already have grounded sources, so fall through to a plain
                    // streamed answer over them instead of erroring out.
                    tracing::warn!("ai_ask tool round {round} failed, using plain fallback: {e}");
                    break;
                }
            }
        }

        let answer = match answer {
            // The agentic path answered directly (chat_tools is non-streaming, so
            // emit its text as one delta). Empty answers fall through to the
            // streamed fallback below rather than settling on a blank result.
            Some(text) if !text.trim().is_empty() => {
                self.bus.emit(CoreEvent::AskDelta {
                    request_id: request_id.clone(),
                    delta: text.clone(),
                });
                text
            }
            _ => {
                // Cap reached while still searching, a tool-less model, or a
                // mid-loop failure: force a final streamed answer over everything
                // gathered, tools off. Reasoning is streamed on its own channel.
                messages.push(serde_json::json!({
                    "role": "system",
                    "content": "Now answer the user's question using ONLY the numbered excerpts \
                                above. Cite them like [1]. If the answer isn't there, say you \
                                couldn't find it. Answer in the user's language, concisely; light \
                                Markdown is fine, no preamble.",
                }));
                let (bus_a, rid_a) = (self.bus.clone(), request_id.clone());
                let (bus_r, rid_r) = (self.bus.clone(), request_id.clone());
                let (answer, _reasoning) = ai::chat_stream_json_split(
                    &cfg,
                    messages,
                    move |delta| {
                        bus_a.emit(CoreEvent::AskDelta {
                            request_id: rid_a.clone(),
                            delta: delta.to_string(),
                        });
                    },
                    move |delta| {
                        bus_r.emit(CoreEvent::AskReasoning {
                            request_id: rid_r.clone(),
                            delta: delta.to_string(),
                        });
                    },
                )
                .await?;
                answer
            }
        };
        // Never settle on a blank answer - the model thought but produced no
        // user-facing text.
        let answer = if answer.trim().is_empty() {
            "I couldn't find an answer to that in your mailbox.".to_string()
        } else {
            answer
        };
        self.bus.emit(CoreEvent::AskDone { request_id });

        Ok(AskResult {
            answer,
            citations: Self::ask_citations(&sources),
        })
    }

    /// Operator-aware hybrid retrieval (semantic RAG fused with `from:`/`to:`/
    /// `subject:`/`is:`/`has:` keyword filters) hydrated to message details for
    /// citation. Powers both the Ask RAG seed and the agentic `search_inbox`
    /// tool, so the model can search by meaning, sender, recipient, and more.
    async fn retrieve_search(&self, query: &str, k: usize) -> Result<Vec<MessageDetail>> {
        let parsed = crate::search::parse(query);
        // Semantic branch only carries meaning for queries of a few chars+.
        let vec_hits = if parsed.text.chars().count() >= 3 {
            self.vector_hits(&parsed.text, 200)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let k = k as i64;
        self.db
            .read(move |conn| {
                let ids = repo::search::message_hits(conn, &parsed, &vec_hits, k)?;
                let mut out = Vec::new();
                for id in ids {
                    if let Ok(d) = repo::messages::detail(conn, id) {
                        out.push(d);
                    }
                }
                Ok::<_, CoreError>(out)
            })
            .await
    }

    /// Execute a `search_inbox` tool call: run the search, append any *new*
    /// messages to `sources` with stable citation numbers, and return the
    /// excerpt block for the model plus how many new sources were added.
    async fn run_search_inbox(
        &self,
        arguments: &str,
        sources: &mut Vec<MessageDetail>,
    ) -> (String, usize) {
        let args: serde_json::Value =
            serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::json!({}));
        let query = args["query"].as_str().unwrap_or("").trim().to_string();
        if query.is_empty() {
            return ("(empty query - nothing searched)".into(), 0);
        }
        if sources.len() >= 24 {
            return (
                "Source limit reached; answer with what you already have.".into(),
                0,
            );
        }
        let limit = args["limit"].as_u64().unwrap_or(6).clamp(1, 8) as usize;
        let details = self
            .retrieve_search(&query, limit)
            .await
            .unwrap_or_default();

        let mut block = String::new();
        let mut added = 0;
        for d in details {
            if sources.iter().any(|s| s.id == d.id) {
                continue; // already cited under an earlier number
            }
            block.push_str(&ai::format_excerpt(sources.len() + 1, &d));
            sources.push(d);
            added += 1;
            if sources.len() >= 24 {
                break;
            }
        }
        let text = if added == 0 {
            format!("No new results for \"{query}\".")
        } else {
            format!("Results for \"{query}\":\n\n{block}")
        };
        (text, added)
    }

    fn emit_ask_citations(&self, request_id: &str, sources: &[MessageDetail]) {
        self.bus.emit(CoreEvent::AskCitations {
            request_id: request_id.to_string(),
            citations: Self::ask_citations(sources),
        });
    }

    fn ask_citations(sources: &[MessageDetail]) -> Vec<AskCitation> {
        sources
            .iter()
            .map(|d| AskCitation {
                message_id: d.id,
                thread_id: d.thread_id,
                subject: d.subject.clone(),
                from: d.from.name.clone().unwrap_or_else(|| d.from.email.clone()),
                date: d.date,
                snippet: d.snippet.clone(),
            })
            .collect()
    }

    pub async fn list_snippets(&self) -> Result<Vec<Snippet>> {
        self.db.read(|conn| repo::snippets::list(conn)).await
    }

    pub async fn save_snippet(
        &self,
        id: Option<i64>,
        name: String,
        shortcut: Option<String>,
        subject: Option<String>,
        body_text: String,
    ) -> Result<Snippet> {
        let saved = self
            .db
            .write(move |conn| {
                repo::snippets::save(
                    conn,
                    id,
                    &name,
                    shortcut.as_deref(),
                    subject.as_deref(),
                    &body_text,
                )
            })
            .await?;
        // Templates follow the user to their other devices.
        self.device_sync_now();
        Ok(saved)
    }

    pub async fn delete_snippet(&self, id: i64) -> Result<()> {
        self.db
            .write(move |conn| repo::snippets::delete(conn, id))
            .await?;
        self.device_sync_now();
        Ok(())
    }

    pub async fn use_snippet(&self, id: i64) -> Result<()> {
        self.db
            .write(move |conn| repo::snippets::bump_usage(conn, id))
            .await
    }

    pub async fn list_labels(&self) -> Result<Vec<Label>> {
        self.db.read(|conn| repo::labels::list(conn)).await
    }

    /// Explicitly place one thread in a built-in or automatic category. This
    /// is used by native drag-and-drop targets; `apply_tab` also keeps the
    /// visible auto-label chip in sync with the exclusive route.
    pub async fn route_thread_to_tab(&self, thread_id: i64, target: String) -> Result<()> {
        self.db
            .write(move |conn| {
                let valid = match target.as_str() {
                    "important" | "other" => true,
                    value if value.starts_with("label:") => {
                        let Some(id) = value
                            .strip_prefix("label:")
                            .and_then(|id| id.parse::<i64>().ok())
                        else {
                            return Err(CoreError::Other(
                                "invalid mail category destination".into(),
                            ));
                        };
                        repo::labels::get(conn, id)?.is_some_and(|label| label.is_auto)
                    }
                    _ => false,
                };
                if !valid {
                    return Err(CoreError::Other("invalid mail category destination".into()));
                }
                // Where the user put it, it stays, as a rule's tab does.
                route::pin_tab(conn, thread_id, Some(&target))
            })
            .await?;
        self.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread_id],
        });
        Ok(())
    }

    pub async fn save_label(
        &self,
        id: Option<i64>,
        name: String,
        color: String,
        position: i64,
        owner_account_id: Option<i64>,
    ) -> Result<Label> {
        let (label, accounts) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                if let Some(account_id) = owner_account_id
                    && repo::accounts::get(&tx, account_id)?.is_none()
                {
                    return Err(CoreError::NotFound(format!("account {account_id}")));
                }
                let previous = id
                    .map(|label_id| repo::labels::get(&tx, label_id))
                    .transpose()?
                    .flatten();
                let cascade_descendants = previous
                    .as_ref()
                    .and_then(|label| label.owner_account_id)
                    .map(|account_id| repo::accounts::get(&tx, account_id))
                    .transpose()?
                    .flatten()
                    .is_some_and(|account| account.provider == Provider::Gmail);
                let (label, mut changed_labels) = repo::labels::save_with_descendants(
                    &tx,
                    id,
                    &name,
                    &color,
                    position,
                    owner_account_id,
                    cascade_descendants,
                )?;
                // Descendants are already deepest-first; update them before
                // their root to avoid temporary Gmail name collisions.
                changed_labels.push(label.clone());
                let mut accounts = Vec::new();
                if id.is_none()
                    && let Some(account_id) = label.owner_account_id
                    && repo::accounts::get(&tx, account_id)?
                        .is_some_and(|account| account.provider == Provider::Gmail)
                {
                    repo::actions::enqueue(
                        &tx,
                        account_id,
                        "gmail_label_create",
                        None,
                        None,
                        &serde_json::json!({ "labelId": label.id }),
                        None,
                    )?;
                    accounts.push(account_id);
                }
                for changed in changed_labels {
                    let mappings = {
                        let mut stmt = tx.prepare(
                            "SELECT account_id, provider_id FROM gmail_labels
                             WHERE local_label_id = ?1",
                        )?;
                        stmt.query_map(rusqlite::params![changed.id], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for (account_id, provider_id) in mappings {
                        repo::actions::enqueue(
                            &tx,
                            account_id,
                            "gmail_label_update",
                            None,
                            None,
                            &serde_json::json!({
                                "providerId": provider_id,
                                "name": changed.name,
                                "color": changed.color,
                            }),
                            None,
                        )?;
                        accounts.push(account_id);
                    }
                }
                accounts.sort_unstable();
                accounts.dedup();
                tx.commit()?;
                Ok((label, accounts))
            })
            .await?;
        for account_id in accounts {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(label)
    }

    /// Shows a Gmail label in the sidebar or moves it under More, as Gmail's
    /// "Show in label list" does there too (#253). The choice shows here at
    /// once and reaches Gmail with the account's next pass.
    pub async fn set_label_list_visibility(
        &self,
        label_id: i64,
        visibility: LabelListVisibility,
    ) -> Result<()> {
        let accounts = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mappings = {
                    let mut stmt = tx.prepare(
                        "SELECT account_id, provider_id FROM gmail_labels
                         WHERE local_label_id = ?1 AND kind = 'user'",
                    )?;
                    stmt.query_map(rusqlite::params![label_id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                };
                if mappings.is_empty() {
                    return Err(CoreError::Other(
                        "only a Gmail label shows or hides in Gmail's label list".into(),
                    ));
                }
                let mut accounts = Vec::with_capacity(mappings.len());
                for (account_id, provider_id) in mappings {
                    tx.execute(
                        "UPDATE gmail_labels SET list_visibility = ?3
                         WHERE account_id = ?1 AND provider_id = ?2",
                        rusqlite::params![account_id, provider_id, visibility.as_gmail()],
                    )?;
                    repo::actions::enqueue(
                        &tx,
                        account_id,
                        "gmail_label_list_visibility",
                        None,
                        None,
                        &serde_json::json!({
                            "providerId": provider_id,
                            "listVisibility": visibility.as_gmail(),
                        }),
                        None,
                    )?;
                    accounts.push(account_id);
                }
                tx.commit()?;
                Ok(accounts)
            })
            .await?;
        for account_id in accounts {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(())
    }

    pub async fn delete_label(&self, id: i64) -> Result<()> {
        let accounts = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let root = repo::labels::get(&tx, id)?;
                let delete_subtree = root
                    .as_ref()
                    .and_then(|label| label.owner_account_id)
                    .map(|account_id| repo::accounts::get(&tx, account_id))
                    .transpose()?
                    .flatten()
                    .is_some_and(|account| account.provider == Provider::Gmail);
                let labels = match root {
                    Some(root) if delete_subtree => repo::labels::subtree(&tx, &root)?,
                    Some(root) => vec![root],
                    None => Vec::new(),
                };
                let mut accounts = Vec::new();
                for label in &labels {
                    let mappings = {
                        let mut stmt = tx.prepare(
                            "SELECT account_id, provider_id FROM gmail_labels
                             WHERE local_label_id = ?1",
                        )?;
                        stmt.query_map(rusqlite::params![label.id], |row| {
                            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for (account_id, provider_id) in mappings {
                        repo::actions::enqueue(
                            &tx,
                            account_id,
                            "gmail_label_delete",
                            None,
                            None,
                            &serde_json::json!({ "providerId": provider_id }),
                            None,
                        )?;
                        accounts.push(account_id);
                    }
                    if delete_subtree && let Some(account_id) = label.owner_account_id {
                        // If creation has not reached Gmail yet, cancelling it
                        // is both faster and avoids manufacturing a remote
                        // label only to delete it immediately.
                        tx.execute(
                            "UPDATE pending_actions
                             SET state='cancelled', finished_at=?3
                             WHERE account_id=?1 AND kind='gmail_label_create'
                               AND state='pending'
                               AND json_extract(payload, '$.labelId')=?2",
                            rusqlite::params![account_id, label.id, now_ms()],
                        )?;
                        accounts.push(account_id);
                    }
                }
                for label in labels {
                    repo::labels::delete(&tx, label.id)?;
                }
                accounts.sort_unstable();
                accounts.dedup();
                tx.commit()?;
                Ok(accounts)
            })
            .await?;
        for account_id in accounts {
            self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        }
        Ok(())
    }

    pub async fn restore_auto_labels(&self) -> Result<i64> {
        let restored = self
            .db
            .write(|conn| repo::labels::restore_auto_defaults(conn))
            .await?;
        if restored > 0 {
            self.reroute_all_sync().await?;
        }
        Ok(restored)
    }

    /// Re-run routing over all stored mail. Legacy alias kept for the existing
    /// "Relabel" action; delegates to [`Core::reroute_all`].
    /// Re-resolve every thread's tab from scratch and drain the AI queue, so the
    /// caller sees the final state. Used by the explicit "Re-sort" action and the
    /// one-shot startup backfill.
    pub async fn reroute_all(&self) -> Result<i64> {
        let n = self.reroute_all_sync().await?;
        // Drain the AI queue now so the caller sees the final state.
        while self.classify_pending(200).await? > 0 {}
        Ok(n)
    }

    /// Deterministic re-route only (rules + heuristic, or mark 'pending'); the
    /// background router handles the AI pass. Fast enough to run on every rule
    /// edit without blocking on model calls.
    async fn reroute_all_sync(&self) -> Result<i64> {
        let n = self
            .db
            .write(|conn| {
                let tx = conn.transaction()?;
                // Keep the one-shot backfill marker; drop real sender decisions
                // so an edited prompt/rules re-evaluates.
                tx.execute(
                    "DELETE FROM route_cache WHERE sender_domain <> '__routing_backfill__'",
                    [],
                )?;
                tx.execute(
                    "DELETE FROM message_labels WHERE label_id IN
                     (SELECT id FROM labels WHERE is_auto = 1)",
                    [],
                )?;
                // A tab a rule or the user chose stays, others go.
                tx.execute("UPDATE threads SET routed_tab = pinned_tab", [])?;
                tx.execute(
                    "UPDATE messages SET local_subject_prefix = '', local_body_note = ''",
                    [],
                )?;
                let settings = repo::settings::get(&tx)?;
                let mut n = 0i64;
                if settings.auto_labels_enabled {
                    let ids: Vec<i64> = {
                        let mut stmt = tx.prepare("SELECT id FROM threads")?;

                        stmt.query_map([], |r| r.get(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for id in ids {
                        route::route_thread_deterministic(&tx, settings.ai_categorize, id)?;
                        n += 1;
                    }
                }
                tx.commit()?;
                Ok(n)
            })
            .await?;
        // Routing changed across many threads; a blanket refresh is fine here.
        // The emit also wakes the background AI router to handle any 'pending'.
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(n)
    }

    /// Classify up to `limit` pending threads. With no custom automations this
    /// preserves the low-cost sender-domain category cache. Compound rules are
    /// evaluated per message (their conditions may depend on subject/body), and
    /// only their preconfigured action allow-lists are executed.
    pub async fn classify_pending(&self, limit: i64) -> Result<i64> {
        let _guard = self.ai_router_lock.lock().await;
        let settings = self.db.read(|conn| repo::settings::get(conn)).await?;
        if !settings.ai_categorize {
            return Ok(0);
        }
        let cfg = match self.ai_config_from(&settings, Scenario::Categorize).await {
            Ok(c) => c,
            // No key: leave threads 'pending' (still shown in Important/Other).
            Err(_) => return Ok(0),
        };

        let (jobs, cache) = self
            .db
            .read(move |conn| {
                Ok((
                    route::pending_threads(conn, limit)?,
                    route::load_cache(conn)?,
                ))
            })
            .await?;
        if jobs.is_empty() {
            return Ok(0);
        }

        let prompt = settings.ai_category_prompt.clone();
        let rules: Vec<AiAutomationRule> = settings
            .ai_automation_rules
            .iter()
            .filter(|rule| rule.enabled && !rule.actions.is_empty())
            .cloned()
            .collect();
        let compound = !rules.is_empty();
        // Resolved (thread id, category keyword, configured actions).
        let mut resolved: Vec<(i64, Option<String>, Vec<AiAutomationAction>)> = Vec::new();
        let mut decided: std::collections::HashMap<String, Option<autolabel::Category>> =
            std::collections::HashMap::new();
        let mut cache_writes: Vec<(String, String)> = Vec::new();

        for (tid, facts) in jobs {
            let domain = route::sender_domain(&facts.from_addr);
            if compound {
                let msgs = route::automation_prompt(
                    &prompt,
                    &rules,
                    &facts.from_addr,
                    &facts.subject,
                    &facts.snippet,
                );
                match ai::chat(&cfg, msgs).await {
                    Ok(out) => {
                        let decision = route::parse_automation_decision(&out);
                        let selected: std::collections::HashSet<&str> =
                            decision.rule_ids.iter().map(String::as_str).collect();
                        // Preserve the user's rule/action order, not the model's
                        // output order, so compound behavior is deterministic.
                        let actions = rules
                            .iter()
                            .filter(|rule| selected.contains(rule.id.as_str()))
                            .flat_map(|rule| rule.actions.iter().cloned())
                            .collect();
                        resolved.push((
                            tid,
                            decision.category.map(|c| c.keyword().to_string()),
                            actions,
                        ));
                    }
                    Err(e) => {
                        tracing::warn!("ai automation failed for thread {tid}: {e}");
                    }
                }
                continue;
            }

            let category: Option<autolabel::Category> = if let Some(hit) = cache.get(&domain) {
                // Cache stores the category keyword, "" = no category.
                autolabel::Category::from_keyword(hit)
            } else if let Some(d) = decided.get(&domain) {
                *d
            } else {
                let msgs = route::category_prompt(
                    &prompt,
                    &facts.from_addr,
                    &facts.subject,
                    &facts.snippet,
                );
                match ai::chat(&cfg, msgs).await {
                    Ok(out) => {
                        let cat = route::parse_category(&out);
                        decided.insert(domain.clone(), cat);
                        // Persist the decision keyed by domain ("" = no category).
                        let key = cat.map(|c| c.keyword().to_string()).unwrap_or_default();
                        cache_writes.push((domain.clone(), key));
                        cat
                    }
                    // Transient failure: leave this thread 'pending' so it retries
                    // on the next pass, and don't poison the cache for the sender.
                    Err(e) => {
                        tracing::warn!("ai categorize failed for thread {tid}: {e}");
                        continue;
                    }
                }
            };
            resolved.push((tid, category.map(|c| c.keyword().to_string()), Vec::new()));
        }

        let action_plans: Vec<(i64, Vec<AiAutomationAction>)> = resolved
            .iter()
            .map(|(tid, _, actions)| (*tid, actions.clone()))
            .collect();
        // One write pass: apply category/tab routing and local annotations.
        let count = self
            .db
            .write(move |conn| {
                use rusqlite::OptionalExtension;
                for (domain, key) in &cache_writes {
                    route::cache_put(conn, domain, key)?;
                }
                let mut count = 0i64;
                for (tid, kw, actions) in &resolved {
                    let key = match kw {
                        Some(k) => {
                            let id: Option<i64> = conn
                                .query_row(
                                    "SELECT id FROM labels WHERE keyword = ?1 AND is_auto = 1",
                                    rusqlite::params![k],
                                    |r| r.get(0),
                                )
                                .optional()?;
                            id.map(|id| format!("label:{id}"))
                        }
                        None => None,
                    };
                    route::apply_tab(conn, *tid, key.as_deref())?;

                    let mut prefixes = Vec::new();
                    let mut notes = Vec::new();
                    for action in actions {
                        match action.kind.as_str() {
                            "route_to" if valid_automation_route(conn, &action.value)? => {
                                route::apply_tab(conn, *tid, Some(&action.value))?;
                            }
                            "subject_prefix" if !action.value.trim().is_empty() => {
                                prefixes.push(action.value.as_str());
                            }
                            "body_note" if !action.value.trim().is_empty() => {
                                notes.push(action.value.trim());
                            }
                            _ => {}
                        }
                    }
                    if !prefixes.is_empty() || !notes.is_empty() {
                        conn.execute(
                            "UPDATE messages
                             SET local_subject_prefix = ?2, local_body_note = ?3
                             WHERE id = (SELECT id FROM messages
                                         WHERE thread_id = ?1 AND is_outgoing = 0 AND is_draft = 0
                                         ORDER BY date DESC LIMIT 1)",
                            rusqlite::params![tid, prefixes.concat(), notes.join("\n\n")],
                        )?;
                    }
                    count += 1;
                }
                Ok(count)
            })
            .await?;

        // Mailbox mutations reuse the normal optimistic + queued action path,
        // so IMAP state, retries, and UI refreshes behave exactly like a click.
        for (thread_id, actions) in action_plans {
            for action in actions {
                let (kind, params) = match action.kind.as_str() {
                    "mark_read" => (Some(ActionKind::MarkRead), None),
                    "star" => (Some(ActionKind::Star), None),
                    "archive" => (Some(ActionKind::Archive), None),
                    "trash" => (Some(ActionKind::Trash), None),
                    "add_label" | "remove_label" => {
                        let Some(label_id) = action.value.parse::<i64>().ok() else {
                            continue;
                        };
                        let kind = if action.kind == "add_label" {
                            ActionKind::AddLabel
                        } else {
                            ActionKind::RemoveLabel
                        };
                        (
                            Some(kind),
                            Some(ActionParams {
                                wake_at: None,
                                target_folder_id: None,
                                label_id: Some(label_id),
                            }),
                        )
                    }
                    _ => (None, None),
                };
                let Some(kind) = kind else { continue };
                if let Err(e) = self
                    .perform_action(PerformActionArgs {
                        kind,
                        target: ActionTarget::Threads(vec![thread_id]),
                        params,
                    })
                    .await
                {
                    tracing::warn!(
                        "automation action {} failed for thread {thread_id}: {e}",
                        action.kind
                    );
                }
            }
        }
        self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] });
        Ok(count)
    }
    /// The number for the badge on the app icon, or `None` while the user
    /// keeps it off: the unread mail in the Inboxes that new-mail
    /// notifications cover, counted as the sidebar counts it (see
    /// [`repo::counts::notified_unread`]). It comes with the grouping it
    /// counts in, conversations or messages, as the mail list shows them.
    pub async fn unread_badge(&self) -> Result<Option<(i64, MailGrouping)>> {
        let settings = self.get_settings().await?;
        if !settings.unread_badge_enabled {
            return Ok(None);
        }
        let grouping = settings.mail_grouping();
        self.db
            .read(move |conn| {
                let badges = repo::counts::mailbox_badge_counts(conn, grouping)?;
                Ok(Some((
                    repo::counts::notified_unread(&badges, &settings),
                    grouping,
                )))
            })
            .await
    }

    /// Native sidebar badges for all accounts, computed in one grouped query.
    /// They count conversations or messages, as the mail list shows them.
    pub async fn mailbox_badge_counts(
        &self,
        grouping: MailGrouping,
    ) -> Result<Vec<MailboxBadgeCounts>> {
        self.db
            .read(move |conn| repo::counts::mailbox_badge_counts(conn, grouping))
            .await
    }

    pub async fn get_settings(&self) -> Result<Settings> {
        self.db.read(|conn| repo::settings::get(conn)).await
    }

    /// Save `settings` in place of the saved settings, whole. Whatever was
    /// saved since `settings` was read is lost, so a change to some settings
    /// goes through [`Self::update_settings`] instead (#642).
    pub async fn set_settings(&self, settings: Settings) -> Result<()> {
        self.update_settings(move |current| *current = settings)
            .await
    }

    /// Change the saved settings in one write: `change` gets them as saved,
    /// on the writer thread, so a save made meanwhile, such as preferences
    /// from another device, isn't undone by an older copy (#642). Returns
    /// what `change` returns.
    pub async fn update_settings<T: Send + 'static>(
        &self,
        change: impl FnOnce(&mut Settings) -> T + Send + 'static,
    ) -> Result<T> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (settings, value, synced, reminders) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let previous = repo::settings::get(&tx)?;
                let mut settings = previous.clone();
                let value = change(&mut settings);
                // Allow unrelated settings to be saved even if an older build
                // persisted invalid OAuth keys; validate any newly supplied ID.
                if settings.google_client_id != previous.google_client_id {
                    oauth::providers::validate_custom_client_id(
                        Provider::Gmail,
                        &settings.google_client_id,
                    )?;
                }
                if settings.ms_client_id != previous.ms_client_id {
                    oauth::providers::validate_custom_client_id(
                        Provider::Microsoft,
                        &settings.ms_client_id,
                    )?;
                }
                repo::contacts::advance_learning_boundaries(
                    &tx,
                    !previous.collect_outgoing_contacts && settings.collect_outgoing_contacts,
                    !previous.collect_incoming_contacts && settings.collect_incoming_contacts,
                    now_ms,
                )?;
                repo::settings::set(&tx, &settings)?;
                // App keys saved here go to this user's other devices.
                let app_keys = device_sync::note_app_keys_saved(&tx, &previous, &settings)?;
                tx.commit()?;
                let reminders = previous.event_reminders != settings.event_reminders
                    || previous.default_reminders != settings.default_reminders;
                let synced = device_sync::synced_settings_changed(&previous, &settings) || app_keys;
                Ok((settings, value, synced, reminders))
            })
            .await?;
        // Keep the resolver in the same order as persisted writes.
        apply_oauth_settings(&settings);
        if synced {
            self.device_sync_now();
        }
        if reminders {
            self.bus.emit(CoreEvent::RemindersChanged);
        }
        // Downloads that waited for an unmetered connection go on (#253).
        if self
            .metered
            .set_pause(settings.pause_downloads_when_metered)
        {
            self.downloads_may_go_on().await;
        }
        Ok(value)
    }

    /// Tell how this device finds out whether its connection is metered,
    /// such as a phone's mobile data (#253). Downloading ahead of time
    /// waits on one when the device chose so.
    pub async fn set_metered_probe(&self, probe: net::metered::Probe) {
        self.metered.set_probe(probe);
        self.downloads_may_go_on().await;
    }

    /// The platform says the connection changed between metered and not:
    /// downloads that waited go on at once (#253).
    pub async fn metered_changed(&self) {
        self.downloads_may_go_on().await;
    }

    /// Whether downloading ahead of time waits now, on a metered connection.
    pub fn downloads_wait(&self) -> bool {
        self.metered.downloads_wait()
    }

    /// Whether this device's connection is metered, as its system tells.
    pub fn connection_metered(&self) -> bool {
        self.metered.is_metered()
    }

    /// Wakes the workers that download ahead of time, so ones that waited
    /// for an unmetered connection look again.
    async fn downloads_may_go_on(&self) {
        self.prefetch.notify_one();
        for handle in self.handles.read().await.values() {
            handle.send(SyncCmd::SyncNow { complete: None });
        }
    }

    /// Create or update a local mail profile without touching provider state.
    /// The settings read and write share the database writer so an unrelated
    /// preference cannot be lost to a stale read/modify/write cycle.
    pub async fn save_mail_profile(
        &self,
        profile_id: Option<String>,
        name: String,
        color: String,
    ) -> Result<(Settings, MailProfile)> {
        let name = normalize_mail_profile_name(&name)?;
        let color = normalize_mail_profile_color(&color)?;
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                let requested_id = profile_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty());
                let duplicate = settings.mail_profiles.iter().any(|profile| {
                    Some(profile.id.as_str()) != requested_id
                        && profile.name.eq_ignore_ascii_case(&name)
                });
                if duplicate {
                    return Err(CoreError::Other(format!(
                        "a profile named {name:?} already exists"
                    )));
                }

                let profile = if let Some(id) = requested_id {
                    let profile = settings
                        .mail_profiles
                        .iter_mut()
                        .find(|profile| profile.id == id)
                        .ok_or_else(|| CoreError::NotFound(format!("mail profile {id}")))?;
                    profile.name = name;
                    profile.color = color;
                    profile.clone()
                } else {
                    if settings.mail_profiles.len() >= 50 {
                        return Err(CoreError::Other(
                            "no more than 50 mail profiles can be created".into(),
                        ));
                    }
                    let base_id = format!(
                        "profile-{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_micros()
                    );
                    let mut id = base_id.clone();
                    let mut suffix = 2u32;
                    while settings
                        .mail_profiles
                        .iter()
                        .any(|profile| profile.id == id)
                    {
                        id = format!("{base_id}-{suffix}");
                        suffix += 1;
                    }
                    let profile = MailProfile {
                        id,
                        name,
                        color,
                        account_ids: Vec::new(),
                    };
                    settings.mail_profiles.push(profile.clone());
                    profile
                };
                repo::settings::set(conn, &settings)?;
                Ok((settings, profile))
            })
            .await
    }

    /// Assign an account to one profile, or remove its profile assignment.
    pub async fn assign_account_profile(
        &self,
        account_id: i64,
        profile_id: Option<String>,
    ) -> Result<Settings> {
        self.db
            .write(move |conn| {
                if repo::accounts::get(conn, account_id)?.is_none() {
                    return Err(CoreError::NotFound(format!("account {account_id}")));
                }
                let mut settings = repo::settings::get(conn)?;
                let profile_id = profile_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty());
                if let Some(id) = profile_id
                    && !settings
                        .mail_profiles
                        .iter()
                        .any(|profile| profile.id == id)
                {
                    return Err(CoreError::NotFound(format!("mail profile {id}")));
                }
                for profile in &mut settings.mail_profiles {
                    profile.account_ids.retain(|id| *id != account_id);
                }
                if let Some(id) = profile_id {
                    let profile = settings
                        .mail_profiles
                        .iter_mut()
                        .find(|profile| profile.id == id)
                        .expect("profile existence checked above");
                    profile.account_ids.push(account_id);
                    profile.account_ids.sort_unstable();
                }
                retire_active_mail_profile(&mut settings);
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    /// Set an account-specific marker color, or restore its generated color.
    /// Choosing an individual color also leaves any profile in the same
    /// settings write so the visible color has one unambiguous owner.
    pub async fn set_account_color(
        &self,
        account_id: i64,
        color: Option<String>,
    ) -> Result<Settings> {
        let color = color
            .map(|color| normalize_mail_profile_color(&color))
            .transpose()?;
        self.db
            .write(move |conn| {
                if repo::accounts::get(conn, account_id)?.is_none() {
                    return Err(CoreError::NotFound(format!("account {account_id}")));
                }
                let mut settings = repo::settings::get(conn)?;
                for profile in &mut settings.mail_profiles {
                    profile.account_ids.retain(|id| *id != account_id);
                }
                retire_active_mail_profile(&mut settings);
                let key = account_id.to_string();
                if let Some(color) = color {
                    settings.account_colors.insert(key, color);
                } else {
                    settings.account_colors.remove(&key);
                }
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    /// Delete one local profile. Connected accounts and provider data remain.
    pub async fn delete_mail_profile(&self, profile_id: String) -> Result<Settings> {
        let profile_id = profile_id.trim().to_owned();
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                let before = settings.mail_profiles.len();
                settings
                    .mail_profiles
                    .retain(|profile| profile.id != profile_id);
                if settings.mail_profiles.len() == before {
                    return Err(CoreError::NotFound(format!("mail profile {profile_id}")));
                }
                // Its saved searches stay, covering the accounts in view.
                for saved in &mut settings.saved_searches {
                    if saved.profile_id.as_deref() == Some(profile_id.as_str()) {
                        saved.profile_id = None;
                    }
                }
                retire_active_mail_profile(&mut settings);
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    /// Keeps a search in the sidebar, or changes one kept there: its name,
    /// what it searches for, and the profile whose accounts it covers.
    pub async fn save_search(
        &self,
        id: Option<i64>,
        name: String,
        query: String,
        profile_id: Option<String>,
    ) -> Result<(Settings, SavedSearch)> {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(CoreError::Other("a saved search needs a name".into()));
        }
        if name.chars().count() > 100 {
            return Err(CoreError::Other(
                "a saved search's name can have at most 100 characters".into(),
            ));
        }
        let query = query.trim().to_owned();
        if search::parse(&query).tree.is_none() {
            return Err(CoreError::Other(
                "a saved search needs something to search for".into(),
            ));
        }
        let profile_id = profile_id
            .map(|profile_id| profile_id.trim().to_owned())
            .filter(|profile_id| !profile_id.is_empty());
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                if let Some(profile_id) = &profile_id
                    && !settings
                        .mail_profiles
                        .iter()
                        .any(|profile| &profile.id == profile_id)
                {
                    return Err(CoreError::NotFound(format!("mail profile {profile_id}")));
                }
                let duplicate = settings
                    .saved_searches
                    .iter()
                    .any(|saved| Some(saved.id) != id && saved.name.eq_ignore_ascii_case(&name));
                if duplicate {
                    return Err(CoreError::Other(format!(
                        "a saved search named {name:?} already exists"
                    )));
                }
                let saved = if let Some(id) = id {
                    let saved = settings
                        .saved_searches
                        .iter_mut()
                        .find(|saved| saved.id == id)
                        .ok_or_else(|| CoreError::NotFound(format!("saved search {id}")))?;
                    saved.name = name;
                    saved.query = query;
                    saved.profile_id = profile_id;
                    saved.clone()
                } else {
                    if settings.saved_searches.len() >= 100 {
                        return Err(CoreError::Other(
                            "no more than 100 searches can be saved".into(),
                        ));
                    }
                    // Small ids, which the sidebar can carry.
                    let id = settings
                        .saved_searches
                        .iter()
                        .map(|saved| saved.id)
                        .max()
                        .unwrap_or(0)
                        + 1;
                    let saved = SavedSearch {
                        id,
                        name,
                        query,
                        profile_id,
                    };
                    settings.saved_searches.push(saved.clone());
                    saved
                };
                repo::settings::set(conn, &settings)?;
                Ok((settings, saved))
            })
            .await
    }

    /// Takes a search out of the sidebar. Its mail stays where it is.
    pub async fn delete_saved_search(&self, id: i64) -> Result<Settings> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                let before = settings.saved_searches.len();
                settings.saved_searches.retain(|saved| saved.id != id);
                if settings.saved_searches.len() == before {
                    return Err(CoreError::NotFound(format!("saved search {id}")));
                }
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    /// Moves a saved search to `index` in the sidebar's order, or to the end
    /// past the last one.
    pub async fn move_saved_search(&self, id: i64, index: usize) -> Result<Settings> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                let from = settings
                    .saved_searches
                    .iter()
                    .position(|saved| saved.id == id)
                    .ok_or_else(|| CoreError::NotFound(format!("saved search {id}")))?;
                let saved = settings.saved_searches.remove(from);
                let index = index.min(settings.saved_searches.len());
                settings.saved_searches.insert(index, saved);
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    /// Each saved search's unread conversations, or with `conversations`
    /// false its unread messages, as (saved search, count), from the mail
    /// kept here. A search with a profile covers that profile's accounts, and
    /// one without covers `shown`, the accounts the mail view shows, or every
    /// account with `None`. Mail kept only on this device counts in each.
    pub async fn saved_search_counts(
        &self,
        conversations: bool,
        shown: Option<Vec<i64>>,
    ) -> Result<Vec<(i64, i64)>> {
        self.db
            .read(move |conn| {
                let settings = repo::settings::get(conn)?;
                let local_mail = repo::accounts::list(conn)?
                    .into_iter()
                    .find(|account| account.mail_protocol == MailProtocol::Local)
                    .map(|account| account.id);
                settings
                    .saved_searches
                    .iter()
                    .map(|saved| {
                        let mut parsed = search::parse(&saved.query);
                        let profile = saved.profile_id.as_ref().and_then(|profile_id| {
                            settings
                                .mail_profiles
                                .iter()
                                .find(|profile| &profile.id == profile_id)
                        });
                        parsed.account_ids = match profile {
                            Some(profile) => Some(
                                profile
                                    .account_ids
                                    .iter()
                                    .copied()
                                    .chain(local_mail)
                                    .collect(),
                            ),
                            None => shown.clone(),
                        };
                        Ok((
                            saved.id,
                            repo::search::unread_matches(conn, &parsed, conversations)?,
                        ))
                    })
                    .collect()
            })
            .await
    }

    /// Show only one profile's accounts in the mail view, or every account
    /// with `None`. The profile must have at least one account.
    pub async fn set_active_mail_profile(&self, profile_id: Option<String>) -> Result<Settings> {
        let profile_id = profile_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                if let Some(id) = &profile_id {
                    let profile = settings
                        .mail_profiles
                        .iter()
                        .find(|profile| &profile.id == id)
                        .ok_or_else(|| CoreError::NotFound(format!("mail profile {id}")))?;
                    if profile.account_ids.is_empty() {
                        return Err(CoreError::Other(format!(
                            "mail profile {:?} has no accounts",
                            profile.name
                        )));
                    }
                }
                settings.active_mail_profile = profile_id;
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    pub async fn set_show_account_badges(&self, enabled: bool) -> Result<Settings> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.show_account_badges = enabled;
                repo::settings::set(conn, &settings)?;
                Ok(settings)
            })
            .await
    }

    pub async fn set_group_mail_by_date(&self, enabled: bool) -> Result<()> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.group_mail_by_date = enabled;
                repo::settings::set(conn, &settings)
            })
            .await
    }

    pub async fn set_time_format(&self, format: TimeFormat) -> Result<()> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.time_format = format;
                repo::settings::set(conn, &settings)
            })
            .await
    }

    pub async fn set_first_weekday(&self, first_weekday: FirstWeekday) -> Result<()> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.first_weekday = first_weekday;
                repo::settings::set(conn, &settings)
            })
            .await
    }

    /// Persist one or both OAuth registrations in a single settings write.
    /// Read on the writer thread so unrelated preferences aren't overwritten
    /// by a stale settings snapshot while this operation waits for the DB.
    pub async fn set_oauth_apps(
        &self,
        google: Option<(String, String)>,
        microsoft: Option<String>,
    ) -> Result<Settings> {
        // Reject a bad registration before either provider is written. Empty
        // IDs remain the explicit way to clear a custom registration.
        if let Some((id, _)) = &google {
            oauth::providers::validate_custom_client_id(Provider::Gmail, id)?;
        }
        if let Some(id) = &microsoft {
            oauth::providers::validate_custom_client_id(Provider::Microsoft, id)?;
        }
        let (settings, app_keys) = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let previous = repo::settings::get(&tx)?;
                let mut settings = previous.clone();
                if let Some((id, secret)) = google {
                    settings.google_client_id = id.trim().to_owned();
                    settings.google_client_secret = if settings.google_client_id.is_empty() {
                        String::new()
                    } else {
                        secret.trim().to_owned()
                    };
                }
                if let Some(id) = microsoft {
                    settings.ms_client_id = id.trim().to_owned();
                    // Public desktop clients use PKCE, without a secret.
                    settings.ms_client_secret.clear();
                }
                repo::settings::set(&tx, &settings)?;
                // App keys saved here go to this user's other devices.
                let app_keys = device_sync::note_app_keys_saved(&tx, &previous, &settings)?;
                tx.commit()?;
                apply_oauth_settings(&settings);
                Ok((settings, app_keys))
            })
            .await?;
        if app_keys {
            self.device_sync_now();
        }
        Ok(settings)
    }

    pub async fn set_sync_interval_minutes(&self, minutes: i64) -> Result<()> {
        if !matches!(minutes, 1 | 5 | 15) {
            return Err(CoreError::Other(format!(
                "unsupported sync interval: {minutes} minutes"
            )));
        }
        self.update_settings(move |settings| settings.sync_interval_minutes = minutes)
            .await?;

        // Wake every live provider so the newly persisted cadence takes effect
        // now instead of after its previous timeout expires.
        for handle in self.handles.read().await.values() {
            handle.send(SyncCmd::SyncNow { complete: None });
        }
        self.cal_tasks.nudge(None).await;
        for handle in self.card_handles.read().await.values() {
            handle.nudge();
        }
        Ok(())
    }

    /// Recover rows left in `delivering` by a process crash. Native delivery is
    /// necessarily at-least-once because the OS send and SQLite commit cannot
    /// share a transaction.
    pub async fn recover_notification_deliveries(&self) -> Result<usize> {
        let now = now_ms();
        self.db
            .write(move |conn| repo::notifications::recover_delivering(conn, now))
            .await
    }

    /// Hand every due new-mail notification to `publish`, a batch at a time,
    /// and suppress or postpone the rest (see
    /// [`repo::notifications::settle_due`]). `publish` raises them on the host
    /// and says what became of each, in order. Each row is claimed before
    /// `publish` and settled after it, so a crash in between delivers it again
    /// once [`Self::recover_notification_deliveries`] runs; a row the host
    /// couldn't raise is tried again a minute later. Returns when the next
    /// postponed notification falls due, for the caller to dispatch again then.
    pub async fn dispatch_notifications<F, Fut>(&self, mut publish: F) -> Result<Option<i64>>
    where
        F: FnMut(NotificationBatch) -> Fut,
        Fut: std::future::Future<Output = Vec<NotificationOutcome>>,
    {
        let settings = Arc::new(self.get_settings().await?);
        loop {
            let now = now_ms();
            let batch_settings = Arc::clone(&settings);
            let (read, claimed, summarized) = self
                .db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let settled = repo::notifications::settle_due(
                        &tx,
                        &batch_settings,
                        now,
                        NOTIFICATION_BATCH as i64,
                    )?;
                    let summarized = repo::notifications::joinable_summaries(
                        &tx,
                        settled
                            .claimed
                            .iter()
                            .map(|(_, mail)| mail.account_id)
                            .collect::<std::collections::BTreeSet<_>>(),
                        now,
                    )?;
                    tx.commit()?;
                    Ok((settled.read, settled.claimed, summarized))
                })
                .await?;
            if !claimed.is_empty() {
                let (ids, mail): (Vec<i64>, Vec<NewMailNotification>) = claimed.into_iter().unzip();
                let outcomes = publish(NotificationBatch { mail, summarized }).await;
                self.settle_notifications(ids, outcomes).await?;
            }
            if read < NOTIFICATION_BATCH {
                break;
            }
        }
        let now = now_ms();
        self.db
            .read(move |conn| repo::notifications::next_due_at(conn, now))
            .await
    }

    /// Record what became of claimed notifications, in claim order. A row the
    /// host gave no answer for is tried again.
    async fn settle_notifications(
        &self,
        ids: Vec<i64>,
        outcomes: Vec<NotificationOutcome>,
    ) -> Result<()> {
        let now = now_ms();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut outcomes = outcomes.into_iter();
                for id in ids {
                    let outcome = outcomes.next().unwrap_or_else(|| {
                        NotificationOutcome::Retry("the host gave no answer".into())
                    });
                    match outcome {
                        NotificationOutcome::Shown => {
                            repo::notifications::mark_delivered(&tx, id, false, now)?
                        }
                        NotificationOutcome::ShownInSummary => {
                            repo::notifications::mark_delivered(&tx, id, true, now)?
                        }
                        NotificationOutcome::Retry(error) => repo::notifications::retry(
                            &tx,
                            id,
                            now + NOTIFICATION_RETRY_MS,
                            &error,
                        )?,
                        NotificationOutcome::Unavailable(reason) => {
                            repo::notifications::mark_suppressed(&tx, id, now, &reason)?
                        }
                        NotificationOutcome::OnScreen => repo::notifications::mark_suppressed(
                            &tx,
                            id,
                            now,
                            "on screen in the app",
                        )?,
                    };
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Shown notifications whose mail is no longer new: read, moved out of the
    /// Inbox, snoozed or deleted, here or on another device, or whose account
    /// was removed; and those shown a week ago. The host takes them back and
    /// then calls [`Self::notifications_withdrawn`].
    pub async fn stale_notifications(&self) -> Result<Withdrawal> {
        let now = now_ms();
        self.db
            .read(move |conn| repo::notifications::stale(conn, now))
            .await
    }

    /// Every shown notification, to take back when notifications are turned
    /// off.
    pub async fn shown_notifications(&self) -> Result<Withdrawal> {
        self.db.read(|conn| repo::notifications::shown(conn)).await
    }

    /// Record that the host took back the notifications of `withdrawal`.
    pub async fn notifications_withdrawn(&self, withdrawal: &Withdrawal) -> Result<usize> {
        let ids = withdrawal.ids.clone();
        let now = now_ms();
        self.db
            .write(move |conn| repo::notifications::mark_withdrawn(conn, &ids, now))
            .await
    }

    /// Forget notification records settled more than a week ago. Shown
    /// notifications stay until [`Self::stale_notifications`] takes them back.
    pub async fn prune_notifications(&self) -> Result<usize> {
        let now = now_ms();
        self.db
            .write(move |conn| repo::notifications::prune(conn, now))
            .await
    }

    /// Queue new-mail notifications for mail that reached an Inbox while no
    /// copy of the app was following its account. A start catches up on that
    /// mail silently, which suits a launch the user sees; a phone that starts
    /// the app in the background to check for mail calls this after the
    /// check ([`Self::sync_accounts`]), so the mail shows as it would have
    /// with the app running. Each message is told of once, and nothing once
    /// [`Self::forget_missed`] ran. Returns how many notifications it queued.
    pub async fn announce_missed(&self) -> Result<usize> {
        let since = self
            .missed_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(since) = since.filter(|since| !since.is_empty()) else {
            return Ok(0);
        };
        let now = now_ms();
        let queued = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let queued = repo::notifications::enqueue_missed(&tx, &since, now)?;
                tx.commit()?;
                Ok(queued)
            })
            .await?;
        let mut by_account = std::collections::BTreeMap::<i64, Vec<i64>>::new();
        for &(account_id, thread_id) in &queued {
            by_account.entry(account_id).or_default().push(thread_id);
        }
        for (account_id, thread_ids) in by_account {
            tracing::info!(
                account_id,
                count = thread_ids.len(),
                "receive: queued notifications for mail that came while the app wasn't running",
            );
            self.bus.emit(CoreEvent::MailNew {
                account_id,
                thread_ids,
            });
        }
        Ok(queued.len())
    }

    /// The user has seen the Inbox since this start, so mail caught up on
    /// then is no news: [`Self::announce_missed`] does nothing from now on.
    pub fn forget_missed(&self) {
        self.missed_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    /// Wait until each of these queued actions has been tried: done, failed
    /// or cancelled, or waiting to be tried again after an error, such as
    /// while offline. For a host that must say when a notification's button
    /// has done its work, as a phone suspends the app soon after.
    pub async fn wait_for_actions(&self, action_ids: Vec<i64>) -> Result<()> {
        loop {
            let ids = action_ids.clone();
            let untried = self
                .db
                .read(move |conn| repo::actions::untried(conn, &ids))
                .await?;
            if untried == 0 {
                return Ok(());
            }
            tokio::time::sleep(SEND_STATUS_POLL_INTERVAL).await;
        }
    }
}

/// Build a (incoming → the user's reply) example from one of their sent
/// messages: the reply is its body, the incoming side is the message it
/// replied to (the prior message in its thread), or a synthetic prompt if it
/// started the thread. Returns None if the sent body is empty.
fn build_example_pair(
    conn: &rusqlite::Connection,
    sent_id: i64,
) -> Result<Option<(String, String)>> {
    let sent = repo::messages::detail(conn, sent_id)?;
    let reply = sent.text_body.clone().unwrap_or_default();
    if reply.trim().is_empty() {
        return Ok(None);
    }
    let msgs = repo::messages::list_for_thread(conn, sent.thread_id)?;
    let mut incoming: Option<&MessageDetail> = None;
    for m in &msgs {
        if m.id == sent_id {
            break;
        }
        incoming = Some(m);
    }
    let incoming_text = match incoming {
        Some(m) => {
            let body = m.text_body.clone().unwrap_or_else(|| m.snippet.clone());
            format!("Subject: {}\nFrom: {}\n{}", m.subject, m.from.email, body)
        }
        None => format!("(Compose a new email. Subject: {})", sent.subject),
    };
    Ok(Some((incoming_text, reply)))
}

/// Locate model files bundled by a native host. The host sets
/// `FLECTAR_MAIL_RESOURCE_DIR` to the platform-specific resource directory.
#[cfg(feature = "local-embeddings")]
fn bundled_model_dir(key: &str) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("FLECTAR_MAIL_RESOURCE_DIR")?;
    let dir = std::path::PathBuf::from(base).join("models").join(key);
    dir.join("model.safetensors").exists().then_some(dir)
}

#[cfg(feature = "local-embeddings")]
async fn copy_model_files(
    src: &std::path::Path,
    dst: &std::path::Path,
    spec: &'static embed::ModelSpec,
) -> Result<()> {
    let verified_source = src.to_path_buf();
    tokio::task::spawn_blocking(move || embed::verify_model_files(&verified_source, spec))
        .await
        .map_err(|error| CoreError::Other(format!("bundled model verification task: {error}")))??;

    let parent = dst
        .parent()
        .ok_or_else(|| CoreError::Other("bundled model destination has no parent".into()))?;
    tokio::fs::create_dir_all(parent).await?;
    let nonce = rand::random::<u64>();
    let staging = parent.join(format!(".{}-{nonce:016x}.bundled", spec.key));
    let backup = parent.join(format!(".{}-{nonce:016x}.replaced", spec.key));
    tokio::fs::create_dir(&staging).await?;
    for artifact in spec.artifacts {
        if let Err(error) = crate::file_io::copy(
            src.join(artifact.filename),
            staging.join(artifact.filename),
            usize::try_from(artifact.bytes).unwrap_or(usize::MAX),
            "bundled model artifact",
        )
        .await
        {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(error);
        }
    }
    let verified_staging = staging.clone();
    let verification = match tokio::task::spawn_blocking(move || {
        embed::verify_model_files(&verified_staging, spec)
    })
    .await
    {
        Ok(result) => result,
        Err(error) => Err(CoreError::Other(format!(
            "bundled model verification task: {error}"
        ))),
    };
    if let Err(error) = verification {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(error);
    }

    let had_existing = tokio::fs::symlink_metadata(dst).await.is_ok();
    if had_existing && let Err(error) = tokio::fs::rename(dst, &backup).await {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(error.into());
    }
    if let Err(error) = tokio::fs::rename(&staging, dst).await {
        if had_existing {
            let _ = tokio::fs::rename(&backup, dst).await;
        }
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(error.into());
    }
    if had_existing {
        let _ = tokio::fs::remove_dir_all(backup).await;
    }
    Ok(())
}

/// The attachments holding files among `attachments`, in their order, that
/// opening their mail reads (#257), as many as fit in
/// MAX_HOLDING_BYTES_ON_OPEN together. One of unknown size waits until it's
/// opened.
fn to_unpack_on_open<'a>(attachments: impl Iterator<Item = &'a AttachmentMeta>) -> Vec<i64> {
    let mut budget = MAX_HOLDING_BYTES_ON_OPEN;
    attachments
        .filter(|attachment| attachment.holds_files)
        .filter(|attachment| match attachment.size {
            Some(size) if (0..=budget).contains(&size) => {
                budget -= size;
                true
            }
            _ => false,
        })
        .map(|attachment| attachment.id)
        .collect()
}

/// What an attachment holding files holds (#257).
struct Inside {
    /// What lists in its place.
    files: Vec<repo::messages::FileInside>,
    /// The message an Outlook message file holds, as the body shows it.
    message: Option<crate::mime::EmbeddedMessage>,
}

/// What the attachment at `path`, named `name`, holds (#257), or None when
/// it holds nothing that reads or is too large to read.
async fn read_inside(path: &str, name: Option<String>) -> Result<Option<Inside>> {
    if tokio::fs::metadata(path).await?.len() > MAX_CACHED_MESSAGE_BYTES as u64 {
        return Ok(None);
    }
    let stream = crate::file_io::read(path, MAX_CACHED_MESSAGE_BYTES, "attachment cache").await?;
    tokio::task::spawn_blocking(move || inside(&stream, name.as_deref()))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))
}

/// What attachment `stream`, named `name`, holds (#257): what an Outlook
/// message file holds when it is one, else the files of a winmail.dat.
fn inside(stream: &[u8], name: Option<&str>) -> Option<Inside> {
    if crate::mime::msg::is_compound_file(stream) {
        return message_file_inside(stream, name);
    }
    Some(Inside {
        files: winmail_files(stream)?,
        message: None,
    })
}

/// What Outlook message file `stream`, named `name`, holds as it lists
/// (#257): the message, as a .eml file named after it, then the message's
/// files as those of a message forwarded inside another list, which a forward
/// leaves inside the message.
fn message_file_inside(stream: &[u8], name: Option<&str>) -> Option<Inside> {
    let file = crate::mime::message_file(stream)?;
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(crate::mime::msg::message_name)
        .or_else(|| crate::mime::message_file_name(&file.shown.headers.subject));
    let mut files = Vec::with_capacity(file.files.len() + 1);
    files.push(repo::messages::FileInside {
        part_id: "0".to_owned(),
        name,
        mime_type: "message/rfc822".to_owned(),
        content_id: None,
        size: i64::try_from(file.eml.len()).unwrap_or(i64::MAX),
        is_inline: false,
    });
    files.extend(file.files.into_iter().map(|part| {
        repo::messages::FileInside {
            part_id: format!("0.{}", part.part_id),
            name: part.filename,
            mime_type: part
                .mime_type
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
            content_id: part.content_id,
            size: part.size,
            is_inline: part.is_inline,
        }
    }));
    Some(Inside {
        files,
        message: Some(file.shown),
    })
}

/// File `part_id` of attachment `stream` (#257) while it is the file named
/// `name` it was listed as: inside a winmail.dat, the file at that index;
/// inside an Outlook message file, `0` for the message it holds, and `0.`
/// and a part id for one of that message's files.
fn cut_file_inside(stream: Vec<u8>, part_id: &str, name: Option<&str>) -> Option<Vec<u8>> {
    if crate::mime::msg::is_compound_file(&stream) {
        let eml = crate::mime::msg::to_eml(&stream)?;
        let Some(part_id) = part_id.strip_prefix("0.") else {
            return (part_id == "0").then_some(eml);
        };
        let (bytes, listed) = crate::mime::extract_attachment(&eml, part_id).ok()?;
        // A message named after its subject has no name of its own.
        return (listed.is_none() || listed.as_deref() == name).then_some(bytes);
    }
    let index = part_id.parse::<usize>().ok()?;
    let file = crate::mime::tnef::files(&stream)?.into_iter().nth(index)?;
    if file.name.as_deref() != name {
        return None;
    }
    let mut bytes = stream;
    bytes.truncate(file.data.end);
    bytes.drain(..file.data.start);
    Some(bytes)
}

/// The files inside winmail.dat `stream` as they list (#257), or None when
/// it isn't one. A file the sender gave no useful type takes one from its
/// name.
fn winmail_files(stream: &[u8]) -> Option<Vec<repo::messages::FileInside>> {
    let files = crate::mime::tnef::files(stream)?;
    Some(
        files
            .into_iter()
            .enumerate()
            .map(|(index, file)| repo::messages::FileInside {
                part_id: index.to_string(),
                is_inline: false,
                mime_type: file
                    .mime_type
                    .filter(|media| media != "application/octet-stream")
                    .or_else(|| {
                        file.name
                            .as_deref()
                            .filter(|name| name.contains('.'))
                            .map(crate::queue::mime_guess_from_name)
                    })
                    .unwrap_or_else(|| "application/octet-stream".to_owned()),
                size: i64::try_from(file.data.len()).unwrap_or(i64::MAX),
                name: file.name,
                content_id: file.content_id,
            })
            .collect(),
    )
}

/// Reduce an untrusted filename to a single, benign path component: strip
/// separators/NUL/control chars, leading dots and spaces, and cap the length.
/// A file extension for a MIME type, used to name an on-disk attachment when
/// the message gave it no filename. Without a recognizable extension the OS
/// can't route "Open in app" to the right handler (e.g. a `text/calendar`
/// invite written as a bare `attachment-3` never reaches the calendar app).
fn ext_for_mime(mime: &str) -> Option<&'static str> {
    Some(
        match mime
            .split(';')
            .next()
            .unwrap_or(mime)
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "text/calendar" => "ics",
            "application/pdf" => "pdf",
            "text/plain" => "txt",
            "text/html" => "html",
            "text/csv" => "csv",
            "application/json" => "json",
            "application/zip" => "zip",
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/svg+xml" => "svg",
            "message/rfc822" => "eml",
            _ => return None,
        },
    )
}

/// Reduce a sender-supplied attachment name to a single, inert file name that is
/// safe to `join` onto a directory on every platform. The result holds no path
/// separator, drive prefix, or other character an OS reads as path structure, so
/// `dir.join(safe_filename(name))` can only ever name a file directly inside
/// `dir`.
///
/// Windows rules are applied on every platform because the attachment cache is
/// shared across them. In particular `:` must go: on Windows `dir.join("C:x")`
/// drops `dir` and resolves against drive C, which would let a sender-chosen
/// name escape the cache. The reserved device names (`CON`, `NUL`, `COM1`, ...)
/// cannot be opened as files on Windows either, so they are defused too.
/// Stripping all of this unconditionally keeps one portable cache layout.
fn safe_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            // `/ \`: path separators. `:`: Windows drive and NTFS stream prefix.
            // `< > " | ? *`: Windows wildcard/redirect characters. `\0` and the
            // other control characters: rejected by filesystems and unsafe to
            // echo into logs or the UI.
            if matches!(
                c,
                '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' | '\0'
            ) || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let base = trim_filename_edges(&cleaned);
    // Truncating can re-expose a trailing dot or space, so normalize once more.
    let base = trim_filename_edges(&truncate_filename(&base, MAX_FILENAME_BYTES));
    // Windows refuses to open a reserved device name as a file even with an
    // extension (`NUL`, `NUL.png`, ...); prefix it so it is an ordinary name.
    if is_reserved_device_name(&base) {
        format!("_{base}")
    } else {
        base
    }
}

/// Longest cached attachment name, in bytes. File systems allow 255 bytes per
/// name (ext4, APFS) or 255 UTF-16 code units (NTFS), and a UTF-8 byte count is
/// never smaller than the UTF-16 length. The cap leaves room for the 26 bytes
/// `write_atomic`'s temporary file adds, the `_` a reserved name gains, and the
/// extension of up to five bytes `get_attachment` may append.
const MAX_FILENAME_BYTES: usize = 200;

/// Shorten `name` to at most `max` bytes on a character boundary, keeping an
/// extension of up to 16 bytes so the file still opens in the right app.
fn truncate_filename(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_owned();
    }
    match name.rfind('.') {
        Some(dot) if name.len() - dot <= 16 => {
            let (stem, extension) = name.split_at(dot);
            let stem = &stem[..stem.floor_char_boundary(max - extension.len())];
            format!("{stem}{extension}")
        }
        _ => name[..name.floor_char_boundary(max)].to_owned(),
    }
}

/// Trim the leading and trailing dots and spaces Windows silently drops from a
/// file name, falling back to a fixed name when nothing usable is left.
fn trim_filename_edges(name: &str) -> String {
    let trimmed = name.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "attachment".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Whether `name`'s stem is a Windows reserved device name. Microsoft reserves
/// `CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9` and `LPT1`-`LPT9`, including the
/// superscript forms `COM¹`-`COM³` and `LPT¹`-`LPT³`, in every directory and
/// regardless of extension (`NUL.tar.gz` is `NUL`), so only the part before the
/// first dot is examined. Like CPython's `ntpath.isreserved`, the console names
/// `CONIN$` and `CONOUT$` are treated as reserved too, out of caution.
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(port) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut digits = port.chars();
    matches!(
        (digits.next(), digits.next()),
        (Some('1'..='9' | '¹' | '²' | '³'), None)
    )
}

#[cfg(test)]
mod safe_filename_tests {
    use super::{is_reserved_device_name, safe_filename};

    #[test]
    fn strips_characters_an_os_reads_as_path_structure() {
        // A drive-prefixed name must not keep the `:` that lets
        // `dir.join(name)` resolve against another drive on Windows.
        assert_eq!(safe_filename("C:pdfium.dll"), "C_pdfium.dll");
        for name in [
            "a/b", "a\\b", "a:b", "a<b", "a>b", "a\"b", "a|b", "a?b", "a*b",
        ] {
            let safe = safe_filename(name);
            assert!(
                !safe.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*']),
                "{name} -> {safe} still holds a reserved character",
            );
        }
    }

    #[test]
    fn output_is_always_one_component_inside_the_target_dir() {
        // Whatever the input, joining the result onto a directory names a file
        // directly inside it; it can never climb out.
        let dir = std::path::Path::new("/cache/7");
        for name in [
            "C:pdfium.dll",
            "..",
            "../../etc/passwd",
            "..\\..\\windows\\system32\\x.dll",
            "/etc/passwd",
            "\\\\server\\share\\x",
            "nested/name",
        ] {
            let joined = dir.join(safe_filename(name));
            assert_eq!(
                joined.parent(),
                Some(dir),
                "{name} escaped its directory as {joined:?}",
            );
        }
    }

    #[test]
    fn defuses_windows_reserved_device_names() {
        for name in [
            "CON",
            "nul",
            "NUL.png",
            "NUL .txt",
            "CoM1",
            "LPT9.tar.gz",
            "COM¹",
            "lpt³.txt",
            "CONIN$",
            "conout$.log",
        ] {
            assert!(is_reserved_device_name(name), "{name} should be reserved");
        }
        for name in [
            "COM0",
            "COM10",
            "COM",
            "COM1x",
            "CONSOLE",
            "LPT",
            "report.pdf",
        ] {
            assert!(
                !is_reserved_device_name(name),
                "{name} should not be reserved",
            );
        }
        assert_eq!(safe_filename("NUL.png"), "_NUL.png");
        assert_eq!(safe_filename("con"), "_con");
        assert_eq!(safe_filename("COM¹.txt"), "_COM¹.txt");
    }

    #[test]
    fn trims_edges_and_replaces_control_characters() {
        assert_eq!(safe_filename("  report.pdf  "), "report.pdf");
        assert_eq!(safe_filename("evil.exe."), "evil.exe");
        assert_eq!(safe_filename("a\u{7}b"), "a_b");
        assert_eq!(safe_filename("a\u{0}b"), "a_b");
    }

    #[test]
    fn empty_or_fully_trimmed_names_fall_back() {
        for name in ["", "   ", "..."] {
            assert_eq!(safe_filename(name), "attachment", "{name:?}");
        }
    }

    #[test]
    fn caps_length_without_leaving_a_trailing_dot() {
        let safe = safe_filename(&"a.".repeat(300));
        assert!(safe.len() <= 200);
        assert!(!safe.ends_with('.'));
        assert!(!safe.ends_with(' '));
    }

    #[test]
    fn long_names_fit_file_system_limits_and_keep_their_extension() {
        let ascii = safe_filename(&format!("{}.pdf", "a".repeat(300)));
        assert!(ascii.len() <= 200 && ascii.ends_with(".pdf"), "{ascii}");
        // Non-Latin names pass the 255-byte limit long before 200 characters.
        let cjk = safe_filename(&format!("{}.pdf", "資料".repeat(100)));
        assert!(cjk.len() <= 200 && cjk.ends_with(".pdf"), "{cjk}");
        let accented = safe_filename(&"é".repeat(300));
        assert!(accented.len() <= 200, "{accented}");
        // A long tail after the last dot is not an extension worth keeping.
        let tail = safe_filename(&format!("a.{}", "b".repeat(300)));
        assert!(tail.len() <= 200 && tail.starts_with("a."), "{tail}");
    }
}

/// Copy a composer-picked file into the app-managed draft-attachment staging
/// area and return the staged absolute path. Only a path already owned by this
/// same saved draft is reused; another draft's staged file is copied so later
/// replacement cannot delete a shared path. This guarantees dispatch only ever
/// reads files the app itself wrote, closing an arbitrary local-file
/// read/exfiltration path through the `save_draft` API.
async fn stage_draft_attachment(
    root: &std::path::Path,
    src: &str,
    filename: &str,
    max_bytes: usize,
    reusable_paths: &HashSet<std::path::PathBuf>,
) -> Result<(String, usize, bool)> {
    tokio::fs::create_dir_all(root).await?;
    let root = tokio::fs::canonicalize(root).await?;
    let canon_src = tokio::fs::canonicalize(src)
        .await
        .map_err(|e| CoreError::Other(format!("attachment {filename}: {e}")))?;
    if canon_src.starts_with(&root) && reusable_paths.contains(&canon_src) {
        // Already staged (e.g. re-saving a draft reloaded from the DB).
        let size = tokio::fs::metadata(&canon_src).await?.len();
        let size = usize::try_from(size).map_err(|_| {
            CoreError::Other(format!(
                "attachment {filename} is too large for this platform"
            ))
        })?;
        if size > max_bytes {
            return Err(CoreError::Other(format!(
                "draft attachments exceed the {} MiB safety limit",
                MAX_DRAFT_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }
        return Ok((canon_src.to_string_lossy().into_owned(), size, false));
    }
    let sub = root.join(crate::mime::rand_token());
    tokio::fs::create_dir_all(&sub).await?;
    let dst = sub.join(safe_filename(filename));
    // `safe_filename` yields a single path component; confirm the staged file
    // stays inside its own staging subdirectory before writing to it.
    if dst.parent() != Some(sub.as_path()) {
        let _ = tokio::fs::remove_dir(&sub).await;
        return Err(CoreError::Other(
            "attachment name did not reduce to a safe file name".into(),
        ));
    }
    let size = match crate::file_io::copy(&canon_src, &dst, max_bytes, "draft attachment").await {
        Ok(size) => size,
        Err(error) => {
            let _ = tokio::fs::remove_dir(&sub).await;
            return Err(error);
        }
    };
    Ok((dst.to_string_lossy().into_owned(), size, true))
}

/// Schedule `draft` to go out at `send_at` from whichever of the user's
/// devices claims it first, through Flectar Mail Sync, as device `me`.
/// This device holds its send until then; the draft's latest edit uploads
/// first, under a Message-ID the other devices find it by. Scheduling a
/// shared draft again moves it. Returns the send's action id.
/// The Message-ID a draft goes out with, which other devices find it by:
/// one is chosen now if it has none. Returns it bare, and whether it is new.
fn name_draft(conn: &rusqlite::Connection, draft_id: i64) -> Result<(String, bool)> {
    let from: Option<String> = conn.query_row(
        "SELECT from_addr FROM messages WHERE id = ?1",
        rusqlite::params![draft_id],
        |row| row.get(0),
    )?;
    let domain = from
        .as_deref()
        .and_then(|from| from.rsplit_once('@'))
        .map_or("localhost", |(_, domain)| domain)
        .to_owned();
    let unnamed = conn.execute(
        "UPDATE messages SET message_id = printf('%s@%s', lower(hex(randomblob(16))), ?2)
         WHERE id = ?1 AND (message_id IS NULL OR trim(message_id) = '')",
        rusqlite::params![draft_id, domain],
    )? > 0;
    let message_id: String = conn.query_row(
        "SELECT trim(message_id, '<> ') FROM messages WHERE id = ?1",
        rusqlite::params![draft_id],
        |row| row.get(0),
    )?;
    Ok((message_id, unnamed))
}

/// Whether the draft's JMAP server can hold it until `send_at`: the account
/// has a Scheduled mailbox, and the server holds submissions that long.
fn server_holds(conn: &rusqlite::Connection, draft_id: i64, send_at: i64) -> Result<bool> {
    let held: Option<(i64, bool)> = conn
        .query_row(
            "SELECT a.jmap_max_delayed_send,
                    EXISTS (SELECT 1 FROM folders f
                            WHERE f.account_id = a.id AND f.role = ?2
                              AND f.jmap_id IS NOT NULL AND f.selectable = 1)
             FROM messages m JOIN accounts a ON a.id = m.account_id
             WHERE m.id = ?1 AND a.mail_protocol = 'jmap'",
            rusqlite::params![draft_id, models::roles::SCHEDULED],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(held.is_some_and(|(max_delayed_send, scheduled)| {
        scheduled && jmap::held::can_hold(max_delayed_send, send_at, now_ms())
    }))
}

fn schedule_shared_send(
    conn: &rusqlite::Connection,
    draft: &repo::messages::MessageRow,
    policy: &crate::mail_security::MailSecurity,
    send_at: i64,
    me: &str,
    uploads_drafts: bool,
) -> Result<i64> {
    let now = now_ms();
    let draft_id = draft.id;
    let (message_id, unnamed) = name_draft(conn, draft_id)?;
    let upload_waiting: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
           WHERE message_id = ?1 AND kind = 'save_draft' AND state IN ('pending', 'inflight'))",
        rusqlite::params![draft_id],
        |row| row.get(0),
    )?;
    // A Gmail or JMAP draft goes up again with its new Message-ID.
    if unnamed && !upload_waiting && uploads_drafts {
        repo::actions::enqueue(
            conn,
            draft.account_id,
            "save_draft",
            Some(draft_id),
            draft.thread_id,
            &serde_json::json!({ "draftId": draft_id }),
            None,
        )?;
    }
    let payload = serde_json::json!({
        "draftId": draft_id,
        "mailSecurity": policy,
        "scheduled": true,
        "sendAt": send_at,
    });
    // One the mail server took is still on its way.
    let queued: Option<(i64, String, bool)> = conn
        .query_row(
            &format!(
                "SELECT id, state, {} FROM pending_actions
                 WHERE message_id = ?1 AND kind = 'send'
                   AND state IN ('pending', 'inflight', 'failed')
                 ORDER BY id DESC LIMIT 1",
                repo::actions::SEND_TAKEN
            ),
            rusqlite::params![draft_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let action_id = match queued {
        Some((_, state, taken)) if state == "inflight" || taken => {
            return Err(CoreError::Other("this message is being sent".into()));
        }
        Some((action_id, _, _)) => {
            conn.execute(
                "UPDATE pending_actions SET state = 'pending', not_before = ?2, payload = ?3,
                        attempts = 0, last_error = NULL, finished_at = NULL
                 WHERE id = ?1",
                rusqlite::params![action_id, repo::actions::HELD, payload.to_string()],
            )?;
            action_id
        }
        None => repo::actions::enqueue(
            conn,
            draft.account_id,
            "send",
            Some(draft_id),
            draft.thread_id,
            &payload,
            Some(repo::actions::HELD),
        )?,
    };
    let sync_id = match repo::synced_sends::by_action(conn, action_id)? {
        Some(send) => {
            repo::synced_sends::reschedule(conn, &send.sync_id, send_at, now)?;
            // An IMAP or POP3 message is shared again as it is now.
            if !uploads_drafts {
                repo::synced_sends::set_mime(conn, &send.sync_id, None, None, now)?;
                repo::synced_sends::put_file(conn, &send.sync_id, None, None)?;
            }
            send.sync_id
        }
        None => repo::synced_sends::create(
            conn,
            draft.account_id,
            &message_id,
            send_at,
            me,
            action_id,
            now,
        )?,
    };
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.syncedSend', ?2) WHERE id = ?1",
        rusqlite::params![action_id, sync_id],
    )?;
    Ok(action_id)
}

/// How long cancelling a send the mail server holds waits for the server.
const UNHOLD_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Remove the `originals` no message in `store` refers to, returning how
/// many.
async fn remove_unreferenced_originals(
    store: rusqlite::Connection,
    originals: Vec<std::path::PathBuf>,
) -> Result<usize> {
    let stored = tokio::task::spawn_blocking(move || -> Result<HashSet<std::ffi::OsString>> {
        let mut statement = store.prepare(
            "SELECT raw_path FROM messages
             WHERE raw_path LIKE '%' || ?1 OR raw_path LIKE '%' || ?2",
        )?;
        let mut rows = statement.query(DURABLE_ORIGINAL_SUFFIXES)?;
        let mut stored = HashSet::new();
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            if let Some(name) = std::path::Path::new(&path).file_name() {
                stored.insert(name.to_owned());
            }
        }
        Ok(stored)
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    let mut removed = 0;
    for original in originals {
        if original
            .file_name()
            .is_some_and(|name| !stored.contains(name))
            && tokio::fs::symlink_metadata(&original)
                .await
                .is_ok_and(|file| file.is_file())
        {
            tokio::fs::remove_file(&original).await?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// The directory in the cache for attachment `attachment_id` of message
/// `message_id`: in [`Paths::draft_cache_dir`] while the message is a draft.
pub(crate) async fn attachment_cache_dir(
    db: &Db,
    paths: &Paths,
    account_id: i64,
    message_id: i64,
    attachment_id: i64,
) -> Result<std::path::PathBuf> {
    let is_draft = db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND is_draft = 1)",
                rusqlite::params![message_id],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .await?;
    let root = if is_draft {
        paths.draft_cache_dir(account_id, message_id)
    } else {
        paths.attachments_dir(account_id)
    };
    Ok(root.join(attachment_id.to_string()))
}

/// The file in a [`Paths::draft_cache_dir`] that names the draft that owns
/// the directory, after a save made a new draft of the one it is for.
const DRAFT_FILES_OWNER: &str = "owner";

/// The directories in the caches of all accounts that draft `draft_id` owns:
/// its own, and those of the drafts that saves replaced with it.
pub(crate) async fn draft_file_dirs(paths: &Paths, draft_id: i64) -> Vec<std::path::PathBuf> {
    let root = paths.attachments_root();
    let id = draft_id.to_string();
    let entries = |dir| std::fs::read_dir(dir).into_iter().flatten().flatten();
    let owned = tokio::task::spawn_blocking(move || {
        entries(root)
            .flat_map(|account| entries(account.path().join("drafts")))
            .map(|draft| draft.path())
            .filter(|dir| {
                let owner = std::fs::read_to_string(dir.join(DRAFT_FILES_OWNER));
                dir.ends_with(&id) || owner.is_ok_and(|owner| owner == id)
            })
            .collect()
    });
    owned.await.unwrap_or_default()
}

/// Make draft `draft_id` the owner of the files that draft `earlier` owns.
async fn pass_on_draft_files(paths: &Paths, earlier: i64, draft_id: i64) -> std::io::Result<()> {
    for dir in draft_file_dirs(paths, earlier).await {
        tokio::fs::write(dir.join(DRAFT_FILES_OWNER), draft_id.to_string()).await?;
    }
    Ok(())
}

pub(crate) async fn remove_staged_attachment(root: &std::path::Path, path: &str) {
    let (Ok(root), Ok(path)) = (
        tokio::fs::canonicalize(root).await,
        tokio::fs::canonicalize(path).await,
    ) else {
        return;
    };
    if !path.starts_with(&root) || path == root {
        return;
    }
    let parent = path.parent().map(std::path::Path::to_path_buf);
    let _ = tokio::fs::remove_file(&path).await;
    if let Some(parent) = parent.filter(|parent| parent.starts_with(&root) && parent != &root) {
        let _ = tokio::fs::remove_dir(parent).await;
    }
}

/// Whether two addresses share scheme, host and port.
fn same_origin(left: &str, right: &str) -> bool {
    match (url::Url::parse(left), url::Url::parse(right)) {
        (Ok(left), Ok(right)) => left.origin() == right.origin(),
        _ => false,
    }
}

/// Store what a CalDAV discovery found for `connection`: its collections
/// are exactly these now, and the account keeps or gains a default calendar.
fn store_discovered_calendars(
    conn: &rusqlite::Connection,
    connection: &repo::caldav::ConnectionConfig,
    calendars: &[caldav::discovery::DiscoveredCalendar],
) -> Result<()> {
    let mut urls = HashSet::new();
    let mut first = None;
    for calendar in calendars {
        let id = repo::caldav::upsert_calendar(
            conn,
            connection,
            &calendar.url,
            calendar.display_name.as_deref(),
            calendar.color.as_deref(),
            calendar.rights.writable == Some(false),
        )?;
        repo::caldav::set_calendar_rights(conn, id, calendar.rights)?;
        first.get_or_insert(id);
        urls.insert(calendar.url.clone());
    }
    repo::caldav::retain_calendars(conn, connection.id, &urls)?;
    repo::caldav::ensure_default_calendar(conn, connection.account_id, first)
}

/// The user's own addresses in each account that has events with guests or
/// an organizer to identify.
pub(crate) async fn own_addresses_of<'a>(
    db: &Db,
    events: impl Iterator<Item = &'a CalendarEvent>,
) -> Result<HashMap<i64, repo::sender_identities::OwnAddresses>> {
    let accounts: Vec<i64> = events
        .filter(|event| !event.attendees.is_empty() || event.organizer.is_some())
        .map(|event| event.account_id)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if accounts.is_empty() {
        return Ok(HashMap::new());
    }
    db.read(move |conn| {
        accounts
            .into_iter()
            .map(|account_id| {
                Ok((
                    account_id,
                    repo::sender_identities::own_addresses(conn, account_id)?,
                ))
            })
            .collect::<Result<HashMap<_, _>>>()
    })
    .await
}

/// What the edit `args` of one occurrence of a repeating event changes in
/// it, `shown` being how it read: what differs, and nothing else.
fn occurrence_change(
    args: &UpdateEventArgs,
    shown: &calendar::IcsEvent,
) -> caldav::task::OccurrenceChange {
    let text = |saved: Option<&str>, was: Option<&str>| {
        (!same_text(saved, was)).then(|| saved.unwrap_or_default().trim().to_owned())
    };
    let length = args.ends_at.map(|end| end - args.starts_at);
    caldav::task::OccurrenceChange {
        summary: text(Some(&args.summary), shown.summary.as_deref()),
        location: text(args.location.as_deref(), shown.location.as_deref()),
        description: text(args.description.as_deref(), shown.description.as_deref()),
        join_url: text(args.join_url.as_deref(), shown.join_url.as_deref()),
        starts_at: (args.starts_at != shown.starts_at_ms).then_some(args.starts_at),
        length: length
            .filter(|length| shown.ends_at_ms.map(|end| end - shown.starts_at_ms) != Some(*length)),
        editor: None,
    }
}

/// The effective public changes made by this editor save.
/// An occurrence is compared with what that occurrence actually displays,
/// including an exception's own fields, rather than with the master row.
fn editor_changes(
    row: &repo::calendar::SyncRow,
    args: &UpdateEventArgs,
    details: &calendar::editor::EventEditorPatch,
) -> Result<(repo::calendar::EditedFields, Option<calendar::IcsEvent>)> {
    let mut shown = row.event.clone();
    let occurrence = if let Some(original) = args.occurrence.filter(|_| shown.rrule.is_some()) {
        let Some(copy) = row
            .ical_raw
            .as_deref()
            .and_then(|raw| calendar::edit::occurrence_read(raw, &row.ical_uid, original))
        else {
            return Err(CoreError::NotFound("occurrence".into()));
        };
        shown.summary = copy.summary.clone();
        shown.description = copy.description.clone();
        shown.location = copy.location.clone();
        shown.join_url = copy.join_url.clone();
        shown.starts_at = copy.starts_at_ms;
        shown.ends_at = copy.ends_at_ms;
        shown.all_day = copy.all_day;
        shown.attendees = copy.attendees.iter().map(EventAttendee::from).collect();
        Some(copy)
    } else {
        None
    };
    let attendees = guests_after_edit(&shown.attendees, &args.attendees);
    let mut changes = repo::calendar::EditedFields::between(&shown, args, &attendees);
    let copy = caldav::push::build_put_body(row, None);
    let metadata = calendar::editor::read(&copy, &row.ical_uid, args.occurrence);
    if details
        .categories
        .as_ref()
        .is_some_and(|categories| categories != &metadata.categories)
    {
        changes = changes | repo::calendar::EditedFields::CATEGORIES;
    }
    if details
        .html
        .as_deref()
        .is_some_and(|html| !same_text(Some(html), metadata.html.as_deref()))
    {
        changes = changes | repo::calendar::EditedFields::DESCRIPTION;
    }
    if details
        .rrule
        .as_deref()
        .is_some_and(|rule| !same_text(Some(rule), row.event.rrule.as_deref()))
    {
        changes = changes | repo::calendar::EditedFields::RECURRENCE;
    }
    Ok((changes, occurrence))
}

/// The change one occurrence takes on its own with the edit of its series
/// made from it (see [`Core::series_edit_from`]).
struct OwnChange {
    /// Its RECURRENCE-ID after the edit, which may move the series.
    moved: i64,
    change: caldav::task::OccurrenceChange,
}

/// Whether two texts are the same, an empty one being none.
fn same_text(one: Option<&str>, other: Option<&str>) -> bool {
    fn text(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|value| !value.is_empty())
    }
    text(one) == text(other)
}

/// One occurrence of the repeating `series`, with its RECURRENCE-ID. One
/// changed on its own is as its VEVENT in the series' copy (`vevents`) has
/// it: its title, place, description, links and status. So is its guest
/// list when that VEVENT has one, and the user's answer there, when they
/// gave one, replaces the series' answer for it.
pub(crate) fn occurrence_event(
    series: &CalendarEvent,
    occurrence: caldav::rrule::Occurrence,
    vevents: &[calendar::IcsEvent],
    own: &HashMap<i64, repo::sender_identities::OwnAddresses>,
) -> CalendarEvent {
    let mut event = series.clone();
    event.starts_at = occurrence.start;
    event.ends_at = Some(occurrence.end);
    event.recurrence_id = Some(occurrence.original);
    let Some(copy) = vevents
        .iter()
        .find(|copy| copy.is_occurrence(occurrence.original))
    else {
        return event;
    };
    event.summary = copy.summary.clone();
    event.location = copy.location.clone();
    event.description = copy.description.clone();
    event.join_url = copy.join_url.clone();
    event.url = copy.url.clone();
    event.status = copy.status.clone();
    let guests: Vec<EventAttendee> = copy.attendees.iter().map(EventAttendee::from).collect();
    if !guests.is_empty() {
        let answer = own
            .get(&event.account_id)
            .and_then(|own| guests.iter().find(|guest| own.contains(&guest.email)))
            .and_then(|guest| guest.partstat.clone())
            .filter(|answer| answer != "NEEDS-ACTION");
        if answer.is_some() {
            event.rsvp_status = answer;
        }
        event.attendees = guests;
    }
    event
}

/// Whether an event reminds the user before it starts. An invitation does
/// only once they accept it or answer Maybe: one waiting for an answer may
/// be calendar spam, and RFC 9671 section 4 has its reminders left out.
pub(crate) fn reminds(event: &CalendarEvent) -> bool {
    !event.invited || matches!(event.rsvp_status.as_deref(), Some("ACCEPTED" | "TENTATIVE"))
}

/// Tell which events are the user's to answer, and fill in their answer
/// where only the guest list holds it, as on a calendar server's copy.
pub(crate) fn mark_invitations(
    events: &mut [CalendarEvent],
    own: &HashMap<i64, repo::sender_identities::OwnAddresses>,
) {
    for event in events {
        let Some(own) = own.get(&event.account_id) else {
            continue;
        };
        let organized = event
            .organizer
            .as_deref()
            .is_some_and(|organizer| own.contains(organizer));
        let Some(mine) = event
            .attendees
            .iter()
            .find(|attendee| own.contains(&attendee.email))
        else {
            continue;
        };
        event.invited = !organized && !event.is_local;
        if event.invited && event.rsvp_status.is_none() {
            event.rsvp_status = mine
                .partstat
                .clone()
                .filter(|answer| answer != "NEEDS-ACTION");
        }
    }
}

/// [`Core::edit_context`], read through `conn`.
fn edit_context_in(
    conn: &rusqlite::Connection,
    event_id: i64,
) -> Result<(
    repo::calendar::SyncRow,
    Option<Calendar>,
    Option<caldav::discovery::Scheduling>,
)> {
    let row = repo::calendar::sync_row_for(conn, event_id)?
        .ok_or_else(|| CoreError::NotFound("event".into()))?;
    let calendar = row
        .event
        .calendar_id
        .map(|id| repo::caldav::get_calendar(conn, id))
        .transpose()?
        .flatten();
    let scheduling = match &calendar {
        Some(calendar) => repo::caldav::scheduling(conn, calendar.connection_id)?
            .map(|(scheduling, _)| scheduling),
        None => None,
    };
    Ok((row, calendar, scheduling))
}

/// The guests of the meeting `row` that this app tells of it or of a change
/// to it by mail, as its copy here reads (see [`event_edit::guests_to_tell`]).
/// None for an event no one organizes, and for one in a Microsoft 365
/// calendar, whose guests Exchange invites and tells of every change itself
/// (Microsoft Graph's create and update event).
#[cfg(test)]
#[path = "event_from_message_tests.rs"]
mod event_from_message_tests;

/// The most characters of a message's text an event made from it keeps in
/// its notes.
const EVENT_NOTES_LIMIT: usize = 8_000;

/// What an event made from `message` starts with: see [`EventFromMessage`].
fn event_from(
    message: &MessageDetail,
    header_id: Option<&str>,
    automated: bool,
    own: &repo::sender_identities::OwnAddresses,
) -> EventFromMessage {
    let mut seen = HashSet::new();
    let people = if automated {
        Vec::new()
    } else {
        std::iter::once(&message.from)
            .chain(&message.to)
            .chain(&message.cc)
            .filter(|person| {
                let email = person.email.trim().to_ascii_lowercase();
                email.contains('@') && !own.contains(&email) && seen.insert(email)
            })
            .map(|person| Address {
                name: person
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                email: person.email.trim().to_owned(),
            })
            .collect()
    };
    let text =
        crate::translate::own_text(message.text_body.as_deref(), message.html_body.as_deref());
    let notes = if text.chars().count() <= EVENT_NOTES_LIMIT {
        text
    } else {
        let cut = text
            .char_indices()
            .nth(EVENT_NOTES_LIMIT)
            .map_or(text.len(), |(at, _)| at);
        let kept = &text[..cut];
        let kept = kept.rfind('\n').map_or(kept, |line| &kept[..line]);
        format!("{}\n…", kept.trim_end())
    };
    EventFromMessage {
        account_id: message.account_id,
        title: mime::subject_without_markers(&message.subject),
        people,
        notes,
        sent_at: message.date,
        link: header_id.and_then(mid_url::for_message_id),
    }
}

fn guests_of(
    row: &repo::calendar::SyncRow,
    calendar: Option<&Calendar>,
    scheduling: Option<&caldav::discovery::Scheduling>,
    own: &repo::sender_identities::OwnAddresses,
    email: &str,
) -> Vec<Address> {
    let Some(organizer) = row
        .event
        .organizer
        .as_deref()
        .filter(|organizer| !organizer.trim().is_empty())
    else {
        return Vec::new();
    };
    if calendar.is_some_and(|calendar| calendar.kind == CalendarConnectionKind::Microsoft) {
        return Vec::new();
    }
    let copy = caldav::push::build_put_body(row, Some(email));
    event_edit::guests_to_tell(&copy, organizer, calendar.is_some(), scheduling, own)
}

/// The guests of an event after an edit to `chosen`: those it had keep their
/// answer, role and type, and new ones are required guests yet to answer.
fn guests_after_edit(had: &[EventAttendee], chosen: &[Address]) -> Vec<EventAttendee> {
    chosen
        .iter()
        .map(|guest| {
            let previous = had
                .iter()
                .find(|old| old.email.eq_ignore_ascii_case(&guest.email));
            EventAttendee {
                email: guest.email.clone(),
                name: guest.name.clone(),
                partstat: previous
                    .and_then(|old| old.partstat.clone())
                    .or_else(|| Some("NEEDS-ACTION".into())),
                answered_at: previous.and_then(|old| old.answered_at),
                role: previous.and_then(|old| old.role.clone()),
                cutype: previous.and_then(|old| old.cutype.clone()),
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "occurrence_tests.rs"]
mod occurrence_tests;

#[cfg(test)]
mod guests_after_edit_tests {
    use super::*;

    #[test]
    fn guests_keep_what_they_had_and_new_ones_are_required() {
        let ana = EventAttendee {
            email: "Ana@example.com".into(),
            name: Some("Ana".into()),
            partstat: Some("ACCEPTED".into()),
            answered_at: Some(5),
            role: Some("OPT-PARTICIPANT".into()),
            cutype: None,
        };
        let room = EventAttendee {
            email: "room-1@example.com".into(),
            name: None,
            partstat: Some("ACCEPTED".into()),
            answered_at: None,
            role: None,
            cutype: Some("RESOURCE".into()),
        };
        let chosen = [
            Address {
                name: None,
                email: "ana@example.com".into(),
            },
            Address {
                name: Some("Bo".into()),
                email: "bo@example.com".into(),
            },
        ];
        assert_eq!(
            guests_after_edit(&[ana, room], &chosen),
            [
                EventAttendee {
                    email: "ana@example.com".into(),
                    name: None,
                    partstat: Some("ACCEPTED".into()),
                    answered_at: Some(5),
                    role: Some("OPT-PARTICIPANT".into()),
                    cutype: None,
                },
                EventAttendee {
                    email: "bo@example.com".into(),
                    name: Some("Bo".into()),
                    partstat: Some("NEEDS-ACTION".into()),
                    answered_at: None,
                    role: None,
                    cutype: None,
                },
            ]
        );
    }
}

/// The text of an invitation, for mail apps that don't show its calendar
/// part: `heading`, then when and where the event is.
fn invite_body_text(heading: &str, args: &CreateEventArgs) -> String {
    use chrono::TimeZone;
    let fmt = |ms: i64| {
        chrono::Local
            .timestamp_millis_opt(ms)
            .earliest()
            .map(|dt| {
                if args.all_day {
                    dt.format("%a, %b %e, %Y").to_string()
                } else {
                    dt.format("%a, %b %e, %Y at %H:%M").to_string()
                }
            })
            .unwrap_or_default()
    };
    // An all-day event ends as its last day does.
    let last = if args.all_day {
        args.ends_at - 86_400_000
    } else {
        args.ends_at
    };
    let mut out = format!(
        "{heading}: {}\n\nWhen: {}",
        args.summary.trim(),
        fmt(args.starts_at)
    );
    if fmt(last) != fmt(args.starts_at) && last > args.starts_at {
        out.push_str(&format!(" - {}", fmt(last)));
    }
    out.push('\n');
    if let Some(loc) = args.location.as_deref().filter(|l| !l.is_empty()) {
        out.push_str(&format!("Where: {loc}\n"));
    }
    if let Some(url) = args.join_url.as_deref().filter(|u| !u.is_empty()) {
        out.push_str(&format!("Join: {url}\n"));
    }
    if let Some(desc) = args.description.as_deref().filter(|d| !d.is_empty()) {
        out.push_str(&format!("\n{desc}\n"));
    }
    out
}

/// Push user-entered OAuth app registrations into the resolver.
fn apply_oauth_settings(settings: &Settings) {
    oauth::providers::set_configured(
        Provider::Gmail,
        &settings.google_client_id,
        &settings.google_client_secret,
    );
    oauth::providers::set_configured(
        Provider::Microsoft,
        &settings.ms_client_id,
        &settings.ms_client_secret,
    );
}

/// Validate a model-selected route against current local rows. The model only
/// receives configured values, but this protects stale/deleted targets too.
fn valid_automation_route(conn: &rusqlite::Connection, target: &str) -> Result<bool> {
    if matches!(target, "important" | "other") {
        return Ok(true);
    }
    let Some(id) = target
        .strip_prefix("label:")
        .and_then(|id| id.parse::<i64>().ok())
    else {
        return Ok(false);
    };
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM labels WHERE id = ?1 AND is_auto = 1)",
        rusqlite::params![id],
        |row| row.get::<_, i64>(0),
    )? != 0)
}

/// The conversations of `message_ids`, each with its messages, in the order
/// they first appear. Messages that are gone, or not yet in a conversation,
/// are left out.
fn messages_by_thread(
    conn: &rusqlite::Connection,
    message_ids: &[i64],
) -> Result<Vec<(i64, Vec<i64>)>> {
    let mut stmt = conn.prepare_cached("SELECT thread_id FROM messages WHERE id = ?1")?;
    let mut scopes: Vec<(i64, Vec<i64>)> = Vec::new();
    for message_id in message_ids {
        let Some(thread_id) = stmt
            .query_row(rusqlite::params![message_id], |row| {
                row.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten()
        else {
            continue;
        };
        match scopes.iter_mut().find(|(id, _)| *id == thread_id) {
            Some((_, messages)) => messages.push(*message_id),
            None => scopes.push((thread_id, vec![*message_id])),
        }
    }
    Ok(scopes)
}

/// What `kind` would keep back in conversations, or in the chosen messages
/// of them, because it waits to be sent: only a look, as what it would do
/// is rolled back. `waiting` holds the conversations with such drafts
/// (see [`repo::actions::threads_with_waiting_sends`]).
fn kept_in(
    conn: &mut rusqlite::Connection,
    waiting: &std::collections::HashSet<i64>,
    kind: ActionKind,
    scopes: &[(i64, Option<Vec<i64>>)],
    params: Option<&ActionParams>,
) -> Result<Option<KeptForSending>> {
    if !kind.keeps_waiting_mail_out() {
        return Ok(None);
    }
    let mut found: Option<KeptForSending> = None;
    for (thread_id, messages) in scopes {
        if !waiting.contains(thread_id) {
            continue;
        }
        let tx = conn.transaction()?;
        let applied =
            apply_thread_action_keeping(&tx, *thread_id, messages.as_deref(), kind, params)?;
        let (scheduled, sending) = repo::actions::split_waiting_sends(&tx, &applied.kept)?;
        tx.rollback()?;
        if applied.kept.is_empty() {
            continue;
        }
        let found = found.get_or_insert_with(|| KeptForSending {
            moves_other_mail: true,
            ..KeptForSending::default()
        });
        found.scheduled.extend(scheduled);
        found.sending.extend(sending);
        found.moves_other_mail &= !applied.actions.is_empty();
    }
    Ok(found)
}

/// Whether any message of the conversation is still in an inbox.
fn thread_in_inbox(tx: &rusqlite::Transaction, thread_id: i64) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages m JOIN folders f ON f.id = m.folder_id
                        WHERE m.thread_id = ?1 AND f.role = 'inbox')
             OR EXISTS (SELECT 1 FROM messages m
                        JOIN message_folders mf ON mf.message_id = m.id
                        JOIN folders f ON f.id = mf.folder_id
                        WHERE m.thread_id = ?1 AND f.role = 'inbox')",
        rusqlite::params![thread_id],
        |row| row.get(0),
    )?)
}

/// One calendar email: an invitation, its update or cancellation, or an
/// answer to one.
struct CalendarMail<'a> {
    account_id: i64,
    /// The identity to send from; None sends from the account's default.
    from: Option<Address>,
    to: Vec<Address>,
    subject: String,
    body_text: String,
    /// The iCalendar object, and its METHOD.
    ics: &'a str,
    method: &'a str,
    /// The message this one answers, whose conversation it joins.
    in_reply_to: Option<i64>,
}

/// Who tells an invitation's organizer of an answer: the calendar server
/// holding the event or this app's mail, never both, since each would send
/// its own reply (RFC 6638 §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnswerRoute {
    /// The server holding the event: Exchange or Google, which answer
    /// through their own APIs, or a CalDAV server that schedules for the
    /// invited address.
    Server,
    /// The server stores the answer but tells no one, so it goes by mail too.
    ServerAndMail,
    /// Mail alone, for an event known only from mail. With `store`, a copy
    /// goes to the account's CalDAV calendar, marked as answered by mail.
    Mail { store: bool },
}

impl AnswerRoute {
    /// `held_by` is the calendar holding the server's copy of the event, if
    /// any; `scheduling` what its server said of scheduling; `client_schedules`
    /// whether that copy is marked as answered by the client. `default` is
    /// the account's default calendar, which new copies go to.
    fn of(
        held_by: Option<&Calendar>,
        scheduling: Option<&caldav::discovery::Scheduling>,
        client_schedules: bool,
        attendee: &str,
        default: Option<&Calendar>,
        partstat: &str,
    ) -> Self {
        match held_by.map(|calendar| calendar.kind) {
            Some(CalendarConnectionKind::Microsoft | CalendarConnectionKind::Google) => {
                Self::Server
            }
            // Answers to the events of JMAP calendars go by mail, and the
            // server's copy stays as it was.
            Some(CalendarConnectionKind::Jmap) => Self::Mail { store: false },
            Some(CalendarConnectionKind::Generic) => {
                if !client_schedules
                    && scheduling.is_some_and(|scheduling| scheduling.answers_for(attendee))
                {
                    Self::Server
                } else {
                    Self::ServerAndMail
                }
            }
            None => Self::Mail {
                store: partstat != "DECLINED"
                    && default.is_some_and(|calendar| {
                        calendar.kind == CalendarConnectionKind::Generic
                            && calendar.enabled
                            && !calendar.read_only
                    }),
            },
        }
    }

    fn mails(self) -> bool {
        !matches!(self, Self::Server)
    }

    fn reaches_server(self) -> bool {
        matches!(self, Self::Server | Self::ServerAndMail)
    }
}

/// Who answers an invitation in an account.
struct Answering {
    /// The invited address answering, as the invitation lists it.
    attendee: Address,
    /// The identity the answer is sent from.
    from: Address,
    /// The sending address when it isn't the invited one (RFC 5546 §2.1.3).
    sent_by: Option<String>,
}

impl Answering {
    /// Answer as the account's identity the invitation was sent to, chosen as
    /// for a reply to mail sent to the attendees. An account the invitation
    /// doesn't list answers as itself, a guest the organizer may add (RFC 5546
    /// §3.2.2.6).
    fn of(account: &Account, identities: &[SenderIdentity], attendees: &[EventAttendee]) -> Self {
        let listed: Vec<Address> = attendees
            .iter()
            .map(|attendee| Address {
                name: attendee.name.clone(),
                email: attendee.email.clone(),
            })
            .collect();
        let primary = Address {
            name: account.display_name.clone(),
            email: account.email.clone(),
        };
        let Some(from_email) = sender_identities::reply_sender(identities, listed.iter()) else {
            return Self {
                attendee: primary.clone(),
                from: primary,
                sent_by: None,
            };
        };
        // The entry the identity answers for: its own address, or the one a
        // wildcard or subaddress identity covers.
        let attendee = listed
            .iter()
            .find(|attendee| attendee.email.eq_ignore_ascii_case(&from_email))
            .or_else(|| {
                listed
                    .iter()
                    .find(|attendee| sender_identities::is_own_address(identities, &attendee.email))
            })
            .cloned()
            .unwrap_or_else(|| Address {
                name: None,
                email: from_email.clone(),
            });
        let name = identities
            .iter()
            .find(|identity| identity.email.eq_ignore_ascii_case(&from_email))
            .and_then(|identity| identity.display_name.clone())
            .or_else(|| account.display_name.clone());
        let sent_by =
            (!from_email.eq_ignore_ascii_case(&attendee.email)).then(|| from_email.clone());
        Self {
            attendee,
            from: Address {
                name,
                email: from_email,
            },
            sent_by,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn enqueue_move(
    tx: &rusqlite::Transaction,
    account_id: i64,
    thread_id: i64,
    msg_id: i64,
    src_folder: Option<i64>,
    src_uid: Option<i64>,
    target: i64,
    kind_str: &str,
    multi_mailbox: bool,
    message_only: bool,
) -> Result<i64> {
    let mut payload = serde_json::json!({
        "srcFolderId": src_folder,
        "srcUid": src_uid,
        "targetFolderId": target,
    });
    if message_only {
        payload["messageOnly"] = serde_json::Value::Bool(true);
    }
    repo::messages::set_uid_and_folder(tx, msg_id, target, None)?;
    if multi_mailbox {
        if let Some(src_folder) = src_folder {
            tx.execute(
                "DELETE FROM message_folders WHERE message_id = ?1 AND folder_id = ?2",
                rusqlite::params![msg_id, src_folder],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO message_folders (message_id, folder_id)
             VALUES (?1, ?2)",
            rusqlite::params![msg_id, target],
        )?;
    }
    let aid = repo::actions::enqueue(
        tx,
        account_id,
        kind_str,
        Some(msg_id),
        Some(thread_id),
        &payload,
        None,
    )?;
    Ok(aid)
}

/// Send a message sync just stored in an inbox to Spam when its sender is
/// blocked (see [`repo::blocked`]), as Move to spam does for one message, in
/// the transaction that stored it: it never shows in the inbox and isn't
/// announced. Returns whether it did.
pub(crate) fn turn_away(tx: &rusqlite::Transaction, message_id: i64) -> Result<bool> {
    if !repo::blocked::turned_away(tx, message_id)? {
        return Ok(false);
    }
    let (account_id, thread_id, folder_id, uid, protocol): (
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        MailProtocol,
    ) = tx.query_row(
        "SELECT m.account_id, m.thread_id, m.folder_id, m.uid, a.mail_protocol
         FROM messages m JOIN accounts a ON a.id = m.account_id
         WHERE m.id = ?1",
        rusqlite::params![message_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let Some(spam) = repo::folders::by_role(tx, account_id, roles::SPAM)? else {
        return Ok(false);
    };
    if folder_id.is_none() || folder_id == Some(spam.id) {
        return Ok(false);
    }
    enqueue_move(
        tx,
        account_id,
        thread_id,
        message_id,
        folder_id,
        uid,
        spam.id,
        "spam",
        protocol.has_multi_mailbox_messages(),
        true,
    )?;
    if !thread_in_inbox(tx, thread_id)? {
        repo::snoozes::clear(tx, thread_id)?;
    }
    repo::threads::recompute(tx, thread_id)?;
    tracing::info!(
        account_id,
        message_id,
        "receive: sent mail from a blocked sender to spam"
    );
    Ok(true)
}

/// Optimistic local mutation + enqueue, in one transaction.
/// Returns (action_id, account_id) pairs.
///
/// `only` narrows the action to those messages of the conversation, as a mail
/// list without conversations acts on the message it shows. Their queued
/// actions are marked `messageOnly`, so providers that could change the whole
/// conversation at once, such as Gmail, change just those messages. Snooze
/// stays a conversation's.
fn apply_thread_action(
    conn: &mut rusqlite::Connection,
    thread_id: i64,
    only: Option<&[i64]>,
    kind: ActionKind,
    params: Option<&ActionParams>,
) -> Result<Vec<(i64, i64)>> {
    let tx = conn.transaction()?;
    let out = apply_thread_action_in(&tx, thread_id, only, kind, params)?;
    tx.commit()?;
    Ok(out)
}

/// [`apply_thread_action`] inside a transaction the caller commits, such as
/// a sync's, where rules act on mail as it arrives (#238).
pub(crate) fn apply_thread_action_in(
    tx: &rusqlite::Transaction,
    thread_id: i64,
    only: Option<&[i64]>,
    kind: ActionKind,
    params: Option<&ActionParams>,
) -> Result<Vec<(i64, i64)>> {
    Ok(apply_thread_action_keeping(tx, thread_id, only, kind, params)?.actions)
}

/// What an action did to a conversation.
#[derive(Default)]
struct Applied {
    /// The actions it queued, with their accounts.
    actions: Vec<(i64, i64)>,
    /// The drafts it would have moved or deleted, which stay where they are
    /// because they wait to be sent.
    kept: Vec<i64>,
}

/// [`apply_thread_action_in`], which also says what it kept back.
fn apply_thread_action_keeping(
    tx: &rusqlite::Transaction,
    thread_id: i64,
    only: Option<&[i64]>,
    kind: ActionKind,
    params: Option<&ActionParams>,
) -> Result<Applied> {
    let mut out: Vec<(i64, i64)> = Vec::new();
    let mut kept: Vec<i64> = Vec::new();

    let (account_id, mail_protocol): (i64, MailProtocol) = tx.query_row(
        "SELECT t.account_id, a.mail_protocol
         FROM threads t JOIN accounts a ON a.id = t.account_id
         WHERE t.id = ?1",
        rusqlite::params![thread_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let multi_mailbox = mail_protocol.has_multi_mailbox_messages();

    // Most thread actions intentionally ignore drafts. Archive and Trash are
    // exceptions: users can file or discard a draft from the Drafts view, and
    // excluding it here made the optimistic removal snap back on reconciliation.
    // A draft chosen on its own is acted on like any other message.
    let include_drafts = only.is_some()
        || matches!(
            kind,
            ActionKind::Archive | ActionKind::Trash | ActionKind::DeletePermanently
        );
    let mut stmt = tx.prepare(&format!(
        "SELECT m.id, m.folder_id, m.uid, m.is_read, m.is_starred, COALESCE(f.role,''),
                m.is_draft = 1 AND EXISTS(SELECT 1 FROM pending_actions pa
                                          WHERE pa.message_id = m.id AND {})
         FROM messages m LEFT JOIN folders f ON f.id = m.folder_id
         WHERE m.thread_id = ?1 AND (m.is_draft = 0 OR ?2 = 1)",
        repo::actions::WAITING_SEND
    ))?;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, Option<i64>, Option<i64>, bool, bool, String, bool)> = stmt
        .query_map(rusqlite::params![thread_id, include_drafts], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, i64>(3)? != 0,
                r.get::<_, i64>(4)? != 0,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    // A draft that waits to be sent stays where it is when the rest moves:
    // its send files it.
    let mut waiting = std::collections::HashSet::new();
    let mut msgs = Vec::with_capacity(rows.len());
    for (id, folder, uid, is_read, is_starred, role, is_waiting) in rows {
        if only.is_some_and(|only| !only.contains(&id)) {
            continue;
        }
        if is_waiting && kind.keeps_waiting_mail_out() {
            waiting.insert(id);
        }
        msgs.push((id, folder, uid, is_read, is_starred, role));
    }
    let message_only = only.is_some();
    let scoped = |mut payload: serde_json::Value| {
        if message_only {
            payload["messageOnly"] = serde_json::Value::Bool(true);
        }
        payload
    };

    fn folder_of(tx: &rusqlite::Transaction, account_id: i64, role: &str) -> Result<Option<i64>> {
        Ok(repo::folders::by_role(tx, account_id, role)?.map(|f| f.id))
    }

    match kind {
        ActionKind::DeletePermanently => {
            for (id, f, u, _r, _s, role) in &msgs {
                // Only mail already thrown away, in Trash or Junk.
                let thrown_away = role == roles::TRASH
                    || role == roles::SPAM
                    || tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM message_folders mf
                     JOIN folders folder ON folder.id = mf.folder_id
                     WHERE mf.message_id = ?1 AND folder.role IN ('trash', 'spam'))",
                        rusqlite::params![id],
                        |row| row.get::<_, bool>(0),
                    )?;
                if !thrown_away {
                    continue;
                }
                if waiting.contains(id) {
                    kept.push(*id);
                    continue;
                }
                let already_queued: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending_actions
                     WHERE message_id = ?1 AND kind = 'delete_permanently'
                       AND state IN ('pending','inflight'))",
                    rusqlite::params![id],
                    |row| row.get(0),
                )?;
                if already_queued {
                    continue;
                }
                let aid = repo::actions::enqueue(
                    tx,
                    account_id,
                    kind.as_str(),
                    Some(*id),
                    Some(thread_id),
                    &scoped(serde_json::json!({"folderId": f, "uid": u})),
                    None,
                )?;
                out.push((aid, account_id));
            }
        }
        ActionKind::MarkRead | ActionKind::MarkUnread => {
            let target_read = kind == ActionKind::MarkRead;
            for (id, _f, _u, is_read, _s, _role) in &msgs {
                if *is_read != target_read {
                    repo::messages::set_read(tx, *id, target_read)?;
                    let payload = scoped(serde_json::json!({}));
                    let aid = repo::actions::enqueue(
                        tx,
                        account_id,
                        kind.as_str(),
                        Some(*id),
                        Some(thread_id),
                        &payload,
                        None,
                    )?;
                    out.push((aid, account_id));
                }
            }
        }
        ActionKind::Star if message_only => {
            for (id, _f, _u, _r, is_starred, _role) in &msgs {
                if !*is_starred {
                    repo::messages::set_starred(tx, *id, true)?;
                    let aid = repo::actions::enqueue(
                        tx,
                        account_id,
                        "star",
                        Some(*id),
                        Some(thread_id),
                        &scoped(serde_json::json!({})),
                        None,
                    )?;
                    out.push((aid, account_id));
                }
            }
        }
        ActionKind::Star => {
            // Star the latest message only (thread-level star).
            if let Some((id, _f, _u, _r, is_starred, _role)) = msgs.iter().max_by_key(|m| m.0) {
                if *is_starred {
                    repo::threads::recompute(tx, thread_id)?;
                    return Ok(Applied { actions: out, kept });
                }
                repo::messages::set_starred(tx, *id, true)?;
                let aid = repo::actions::enqueue(
                    tx,
                    account_id,
                    "star",
                    Some(*id),
                    Some(thread_id),
                    &serde_json::json!({}),
                    None,
                )?;
                out.push((aid, account_id));
            }
        }
        ActionKind::Unstar => {
            for (id, _f, _u, _r, is_starred, _role) in &msgs {
                if *is_starred {
                    repo::messages::set_starred(tx, *id, false)?;
                    let aid = repo::actions::enqueue(
                        tx,
                        account_id,
                        "unstar",
                        Some(*id),
                        Some(thread_id),
                        &scoped(serde_json::json!({})),
                        None,
                    )?;
                    out.push((aid, account_id));
                }
            }
        }
        ActionKind::Archive | ActionKind::Trash | ActionKind::Spam => {
            let (target_role, kind_str) = match kind {
                ActionKind::Archive => (roles::ARCHIVE, "archive"),
                ActionKind::Trash => (roles::TRASH, "trash"),
                _ => (roles::SPAM, "spam"),
            };
            // Gmail-style fallback: archiving with no Archive folder moves to All Mail.
            let target = folder_of(tx, account_id, target_role)?
                .or(if kind == ActionKind::Archive {
                    folder_of(tx, account_id, roles::ALL)?
                } else {
                    None
                })
                .ok_or_else(|| CoreError::NotFound(format!("no {target_role} folder")))?;
            for (id, f, u, _r, _s, role) in &msgs {
                let movable = match kind {
                    ActionKind::Archive => role == roles::INBOX || role == roles::DRAFTS,
                    // Mail in folders without a role, such as the user's
                    // own, moves too.
                    _ => role != target_role,
                };
                if movable && f.is_some() && waiting.contains(id) {
                    kept.push(*id);
                } else if movable && f.is_some() {
                    let aid = enqueue_move(
                        tx,
                        account_id,
                        thread_id,
                        *id,
                        *f,
                        *u,
                        target,
                        kind_str,
                        multi_mailbox,
                        message_only,
                    )?;
                    out.push((aid, account_id));
                }
            }
            // Archiving also clears snooze, once the whole conversation has
            // left the inbox.
            if !message_only || !thread_in_inbox(tx, thread_id)? {
                repo::snoozes::clear(tx, thread_id)?;
                // A conversation back for want of a reply is done with once
                // archived; deleted or junk mail waits for no reply at all.
                repo::reply_reminders::clear_thread(tx, thread_id, kind == ActionKind::Archive)?;
            }
        }
        ActionKind::Unarchive | ActionKind::NotSpam => {
            let target = folder_of(tx, account_id, roles::INBOX)?
                .ok_or_else(|| CoreError::NotFound("no inbox folder".into()))?;
            let from_role = if kind == ActionKind::Unarchive {
                roles::ARCHIVE
            } else {
                roles::SPAM
            };
            for (id, f, u, _r, _s, role) in &msgs {
                if (role == from_role || (kind == ActionKind::Unarchive && role == roles::ALL))
                    && f.is_some()
                {
                    if waiting.contains(id) {
                        kept.push(*id);
                        continue;
                    }
                    let aid = enqueue_move(
                        tx,
                        account_id,
                        thread_id,
                        *id,
                        *f,
                        *u,
                        target,
                        kind.as_str(),
                        multi_mailbox,
                        message_only,
                    )?;
                    out.push((aid, account_id));
                }
            }
        }
        ActionKind::Move => {
            let target = params
                .and_then(|p| p.target_folder_id)
                .ok_or_else(|| CoreError::Other("move requires targetFolderId".into()))?;
            let target_folder = repo::folders::get(tx, target)?
                .ok_or_else(|| CoreError::NotFound(format!("folder {target}")))?;
            if target_folder.account_id != account_id {
                return Err(CoreError::Other(
                    "messages cannot be moved between accounts".into(),
                ));
            }
            for (id, f, u, _r, _s, _role) in &msgs {
                if f.is_some() && *f != Some(target) {
                    if waiting.contains(id) {
                        kept.push(*id);
                        continue;
                    }
                    let aid = enqueue_move(
                        tx,
                        account_id,
                        thread_id,
                        *id,
                        *f,
                        *u,
                        target,
                        "move",
                        multi_mailbox,
                        message_only,
                    )?;
                    out.push((aid, account_id));
                }
            }
            // The Move to picker lists these folders first.
            if !out.is_empty() {
                repo::folders::mark_moved_to(tx, target, now_ms())?;
            }
            if !message_only || !thread_in_inbox(tx, thread_id)? {
                repo::reply_reminders::clear_thread(tx, thread_id, true)?;
            }
        }
        ActionKind::Copy => {
            let target = params
                .and_then(|p| p.target_folder_id)
                .ok_or_else(|| CoreError::Other("copy requires targetFolderId".into()))?;
            let target_folder = repo::folders::get(tx, target)?
                .ok_or_else(|| CoreError::NotFound(format!("folder {target}")))?;
            if target_folder.account_id != account_id {
                return Err(CoreError::Other(
                    "mail is copied to another account by a transfer".into(),
                ));
            }
            // Elsewhere a copy would be a second message of the same
            // Message-ID, which an account here shows once.
            if mail_protocol != MailProtocol::Jmap {
                return Err(CoreError::Other(
                    "this account keeps each message in one folder".into(),
                ));
            }
            for (id, f, _u, _r, _s, _role) in &msgs {
                if *f == Some(target) {
                    continue;
                }
                let added = tx.execute(
                    "INSERT OR IGNORE INTO message_folders (message_id, folder_id)
                     VALUES (?1, ?2)",
                    rusqlite::params![id, target],
                )? > 0;
                if added {
                    let aid = repo::actions::enqueue(
                        tx,
                        account_id,
                        "copy",
                        Some(*id),
                        Some(thread_id),
                        &scoped(serde_json::json!({ "targetFolderId": target })),
                        None,
                    )?;
                    out.push((aid, account_id));
                }
            }
            if !out.is_empty() {
                repo::folders::mark_moved_to(tx, target, now_ms())?;
            }
        }
        ActionKind::Snooze => {
            let wake_at = params
                .and_then(|p| p.wake_at)
                .ok_or_else(|| CoreError::Other("snooze requires wakeAt".into()))?;
            let orig = msgs.iter().find_map(|(_, f, ..)| *f);
            repo::snoozes::set(tx, thread_id, account_id, wake_at, orig)?;
            let aid = repo::actions::enqueue(
                tx,
                account_id,
                "snooze",
                None,
                Some(thread_id),
                &serde_json::json!({ "wakeAt": wake_at }),
                None,
            )?;
            out.push((aid, account_id));
        }
        ActionKind::Unsnooze => {
            repo::snoozes::clear(tx, thread_id)?;
            let aid = repo::actions::enqueue(
                tx,
                account_id,
                "unsnooze",
                None,
                Some(thread_id),
                &serde_json::json!({}),
                None,
            )?;
            out.push((aid, account_id));
        }
        ActionKind::AddLabel | ActionKind::RemoveLabel => {
            let label_id = params
                .and_then(|p| p.label_id)
                .ok_or_else(|| CoreError::Other("label action requires labelId".into()))?;
            let label = repo::labels::get(tx, label_id)?
                .ok_or_else(|| CoreError::NotFound(format!("label {label_id}")))?;
            if let Some(owner_account_id) = label.owner_account_id
                && owner_account_id != account_id
            {
                return Err(CoreError::Other(format!(
                    "label '{}' belongs to another account",
                    label.name
                )));
            }
            let add = kind == ActionKind::AddLabel;
            let payload =
                scoped(serde_json::json!({ "labelId": label_id, "keyword": label.keyword }));
            for (id, ..) in &msgs {
                if add {
                    repo::labels::add_to_message(tx, *id, label_id)?;
                } else {
                    repo::labels::remove_from_message(tx, *id, label_id)?;
                }
                // Auto labels are local-only: mutate membership but never push
                // their keyword to IMAP (server reconcile also skips them).
                if label.is_auto || label.owner_account_id.is_none() {
                    continue;
                }
                let aid = repo::actions::enqueue(
                    tx,
                    account_id,
                    kind.as_str(),
                    Some(*id),
                    Some(thread_id),
                    &payload,
                    None,
                )?;
                out.push((aid, account_id));
            }
        }
        ActionKind::Send => {
            return Err(CoreError::Other("use queue_send for sending".into()));
        }
    }

    repo::threads::recompute(tx, thread_id)?;
    Ok(Applied { actions: out, kept })
}

#[cfg(test)]
#[path = "saved_search_tests.rs"]
mod saved_search_tests;

#[cfg(test)]
mod sync_accounts_tests {
    use super::*;
    use crate::sync::engine::SyncCmd;

    /// Answers each check like a worker that found nothing new, and records
    /// which accounts were asked.
    async fn worker(core: &Core, account_id: i64, asked: &Arc<std::sync::Mutex<Vec<i64>>>) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let asked = Arc::clone(asked);
        tokio::spawn(async move {
            while let Some(command) = rx.recv().await {
                if let SyncCmd::SyncNow { complete } = command {
                    asked.lock().unwrap().push(account_id);
                    if let Some(complete) = complete {
                        let _ = complete.send(Ok(()));
                    }
                }
            }
        });
        core.handles
            .write()
            .await
            .insert(account_id, AccountHandle::for_test(account_id, tx));
    }

    #[tokio::test]
    async fn checks_the_requested_accounts_that_have_workers() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        worker(&core, 1, &asked).await;
        worker(&core, 2, &asked).await;
        let take = || {
            let mut asked = std::mem::take(&mut *asked.lock().unwrap());
            asked.sort_unstable();
            asked
        };

        core.sync_accounts(Some(&[2])).await.unwrap();
        assert_eq!(take(), [2]);
        core.sync_accounts(None).await.unwrap();
        assert_eq!(take(), [1, 2]);
        // An account still waiting for its sign-in has no worker to ask.
        core.sync_accounts(Some(&[1, 9])).await.unwrap();
        assert_eq!(take(), [1]);
        assert!(matches!(
            core.sync_accounts(Some(&[9])).await,
            Err(CoreError::NotFound(_))
        ));
        assert!(take().is_empty());
    }
}

#[cfg(test)]
mod replaced_worker_tests {
    use super::*;
    use crate::sync::engine::PriorityFetchCmd;
    use tokio::sync::{mpsc, oneshot};

    async fn core_with_message() -> (tempfile::TempDir, Core, i64, i64) {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let (thread_id, message_id) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(db::testutil::seed_message(
                    conn,
                    "a@test.dev",
                    "Plans",
                    false,
                ))
            })
            .await
            .unwrap();
        (tmp, core, thread_id, message_id)
    }

    async fn body_state(core: &Core, message_id: i64) -> String {
        core.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT body_state FROM messages WHERE id = ?1",
                    [message_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// A worker for account 1 that takes body requests and, as `on_request`
    /// says, answers them, then never ends.
    async fn worker<F, Fut>(core: &Core, on_request: F)
    where
        F: FnOnce(i64) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let (body_tx, mut body_rx) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            if let Some(PriorityFetchCmd::Body(message_id)) = body_rx.recv().await {
                on_request(message_id).await;
            }
            std::future::pending::<()>().await;
        });
        core.handles
            .write()
            .await
            .insert(1, AccountHandle::for_test_bodies(1, body_tx, task));
    }

    #[tokio::test]
    async fn replacing_the_worker_releases_its_body_fetches() {
        let (_tmp, core, thread_id, message_id) = core_with_message().await;
        let (taken_tx, taken) = oneshot::channel();
        // The fetch is in flight when the worker goes.
        worker(&core, move |_| async move {
            let _ = taken_tx.send(());
        })
        .await;
        core.request_body(1, message_id).await;
        taken.await.unwrap();
        assert_eq!(body_state(&core, message_id).await, "fetching");

        assert_eq!(core.stop_actor(1).await, [thread_id]);
        assert_eq!(body_state(&core, message_id).await, "none");

        // Opening the message asks the new worker for it.
        let (body_tx, mut body_rx) = mpsc::channel(4);
        core.handles.write().await.insert(
            1,
            AccountHandle::for_test_bodies(1, body_tx, tokio::spawn(async {})),
        );
        core.request_body(1, message_id).await;
        assert!(matches!(
            body_rx.try_recv(),
            Ok(PriorityFetchCmd::Body(id)) if id == message_id
        ));
        assert_eq!(body_state(&core, message_id).await, "fetching");
    }

    #[tokio::test]
    async fn restarting_the_worker_asks_again_for_its_bodies() {
        let (_tmp, core, thread_id, message_id) = core_with_message().await;
        let (taken_tx, taken) = oneshot::channel();
        worker(&core, move |_| async move {
            let _ = taken_tx.send(());
        })
        .await;
        let mut events = core.bus.subscribe();
        core.request_body(1, message_id).await;
        taken.await.unwrap();

        core.restart_actor(1).await;
        assert_eq!(body_state(&core, message_id).await, "none");
        assert!(core.handles.read().await.contains_key(&1));
        // An open reader hears of it and asks the new worker.
        let announced = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(CoreEvent::MailUpdated { thread_ids }) = events.recv().await
                    && thread_ids.contains(&thread_id)
                {
                    break;
                }
            }
        })
        .await;
        assert!(announced.is_ok());
    }

    #[tokio::test]
    async fn a_body_stored_before_the_worker_stops_stays() {
        let (_tmp, core, _, message_id) = core_with_message().await;
        let db = core.db.clone();
        let (stored_tx, stored) = oneshot::channel();
        worker(&core, move |message_id| async move {
            db.write(move |conn| repo::messages::set_body_state(conn, message_id, "cached"))
                .await
                .unwrap();
            let _ = stored_tx.send(());
        })
        .await;
        core.request_body(1, message_id).await;
        stored.await.unwrap();

        assert!(core.stop_actor(1).await.is_empty());
        assert_eq!(body_state(&core, message_id).await, "cached");
    }

    #[tokio::test]
    async fn no_claim_without_a_worker() {
        let (_tmp, core, _, message_id) = core_with_message().await;
        core.request_body(1, message_id).await;
        assert_eq!(body_state(&core, message_id).await, "none");
    }
}

#[cfg(test)]
mod held_send_tests {
    use super::*;
    use crate::sync::engine::SyncCmd;

    /// Answers each sync like the account's JMAP actor: cancels the held
    /// send asked to be cancelled, or cannot reach the server.
    async fn worker(core: &Core, account_id: i64, reachable: bool) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let db = core.db.clone();
        tokio::spawn(async move {
            while let Some(command) = rx.recv().await {
                if let SyncCmd::SyncNow { complete } = command {
                    let result = if reachable {
                        db.write(|conn| {
                            conn.execute(
                                "UPDATE pending_actions SET state = 'cancelled'
                                 WHERE json_extract(payload, '$.unsend') = 1",
                                [],
                            )?;
                            Ok(())
                        })
                        .await
                        .map_err(|error| error.to_string())
                    } else {
                        Err("connection refused".to_owned())
                    };
                    if let Some(complete) = complete {
                        let _ = complete.send(result);
                    }
                }
            }
        });
        core.handles
            .write()
            .await
            .insert(account_id, AccountHandle::for_test(account_id, tx));
    }

    /// A draft whose JMAP server holds its send, and that send.
    async fn held(core: &Core) -> (i64, i64) {
        core.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO messages (id, account_id, folder_id, message_id, subject,
                                           from_addr, date, is_read, is_draft, jmap_id)
                     VALUES (70, 1, 1, 'plans@test.dev', 'Plans', 'me@test.dev', 1, 1, 1, 'E1')",
                    [],
                )?;
                let action = repo::actions::enqueue(
                    conn,
                    1,
                    "send",
                    Some(70),
                    None,
                    &serde_json::json!({
                        "draftId": 70, "scheduled": true, "sendAt": now_ms() + 3_600_000
                    }),
                    Some(now_ms()),
                )?;
                repo::actions::hold_on_server(conn, action, "S1", "E1")?;
                Ok((70, action))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_held_send_is_cancelled_on_the_server_or_stays_scheduled() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let (draft, action) = held(&core).await;

        // The server cannot be reached: it stays scheduled, and says so.
        worker(&core, 1, false).await;
        let error = core.cancel_scheduled_send(draft).await.unwrap_err();
        assert!(matches!(error, CoreError::Network(_)), "{error}");
        let (state, not_before, unsend): (String, i64, Option<i64>) = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT state, not_before, json_extract(payload, '$.unsend')
                     FROM pending_actions WHERE id = ?1",
                    [action],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(
            (state.as_str(), not_before, unsend),
            ("pending", repo::actions::HELD, None)
        );
        assert_eq!(core.scheduled_sends().await.unwrap().len(), 1);

        // It can: the server cancels it.
        worker(&core, 1, true).await;
        assert_eq!(
            core.cancel_scheduled_send(draft).await.unwrap(),
            CancelledSend::Cancelled
        );
        assert!(core.scheduled_sends().await.unwrap().is_empty());
    }

    /// A draft scheduled to go out from any of the user's devices: its send
    /// held here, and its shared record.
    async fn shared(core: &Core) -> (i64, i64, String) {
        core.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO messages (id, account_id, folder_id, message_id, subject,
                                           from_addr, date, is_read, is_draft)
                     VALUES (71, 1, 1, 'later@test.dev', 'Later', 'me@test.dev', 1, 1, 1)",
                    [],
                )?;
                let send_at = now_ms() + 3_600_000;
                let action = repo::actions::enqueue(
                    conn,
                    1,
                    "send",
                    Some(71),
                    None,
                    &serde_json::json!({"draftId": 71, "scheduled": true, "sendAt": send_at}),
                    Some(repo::actions::HELD),
                )?;
                let sync_id = repo::synced_sends::create(
                    conn,
                    1,
                    "later@test.dev",
                    send_at,
                    "aa",
                    action,
                    now_ms(),
                )?;
                Ok((71, action, sync_id))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn stopping_a_send_the_other_devices_cant_hear_of_says_it_may_still_go_out() {
        // Without Flectar Mail Sync, the cancel reaches no other device.
        for delete in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
            let (draft, action, sync_id) = shared(&core).await;
            let stopped = if delete {
                core.delete_draft(draft).await.unwrap()
            } else {
                core.cancel_scheduled_send(draft).await.unwrap()
            };
            assert_eq!(stopped, CancelledSend::MayStillGoOut);
            assert!(core.scheduled_sends().await.unwrap().is_empty());
            // Cancelled for the others, and still linked here, so the end
            // another device reports reaches this device.
            let send = core
                .db
                .read(move |conn| repo::synced_sends::get(conn, &sync_id))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (send.state.as_str(), send.action_id),
                (repo::synced_sends::CANCELLED, Some(action))
            );
        }

        // Nothing waits for a second try.
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let (draft, _, _) = shared(&core).await;
        core.cancel_scheduled_send(draft).await.unwrap();
        assert_eq!(
            core.cancel_scheduled_send(draft).await.unwrap(),
            CancelledSend::NotScheduled
        );
    }
}

#[cfg(test)]
mod notification_dispatch_tests {
    use super::*;

    async fn seeded(count: usize) -> (tempfile::TempDir, Core, Vec<i64>) {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let ids = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                (0..count)
                    .map(|index| {
                        let subject = format!("Mail {index}");
                        let (_, id) =
                            db::testutil::seed_message(conn, "a@test.dev", &subject, false);
                        repo::notifications::enqueue(conn, id, true)
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .unwrap();
        (tmp, core, ids)
    }

    async fn row(core: &Core, id: i64) -> repo::notifications::NotificationOutboxItem {
        core.db
            .read(move |conn| repo::notifications::get(conn, id))
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn dispatch_publishes_every_due_notification_once() {
        let count = NOTIFICATION_BATCH + 2;
        let (_tmp, core, _) = seeded(count).await;

        let published = std::sync::Mutex::new(Vec::new());
        let next = core
            .dispatch_notifications(|batch| {
                assert_eq!(batch.summarized, [(1, 0)].into());
                let outcomes = vec![NotificationOutcome::Shown; batch.mail.len()];
                published
                    .lock()
                    .unwrap()
                    .extend(batch.mail.into_iter().map(|mail| mail.subject));
                std::future::ready(outcomes)
            })
            .await
            .unwrap();
        assert_eq!(next, None);
        assert_eq!(published.lock().unwrap().len(), count);

        // Delivered rows never come back.
        core.dispatch_notifications(|batch| -> std::future::Ready<Vec<NotificationOutcome>> {
            panic!("{} was published twice", batch.mail[0].subject);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dispatch_retries_what_the_host_could_not_raise() {
        let (_tmp, core, ids) = seeded(2).await;

        // The host answers for the first notification only.
        let next = core
            .dispatch_notifications(|_| {
                std::future::ready(vec![NotificationOutcome::Retry("bridge not ready".into())])
            })
            .await
            .unwrap();
        let first = row(&core, ids[0]).await;
        assert_eq!(first.state, "pending");
        assert_eq!(first.last_error.as_deref(), Some("bridge not ready"));
        assert!(next.is_some());
        assert_eq!(next, first.not_before);
        let second = row(&core, ids[1]).await;
        assert_eq!(second.state, "pending");
        assert_eq!(
            second.last_error.as_deref(),
            Some("the host gave no answer")
        );
    }

    #[tokio::test]
    async fn mail_that_came_while_the_app_was_closed_is_announced_once() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(tmp.path());
        let now = now_ms();
        let minute = 60_000;
        // An unread message in the Inbox, received while no copy of the app
        // ran: after the last run caught up, an hour ago.
        let arrived = |conn: &rusqlite::Connection, subject: &str, at: i64| -> Result<()> {
            let (_, id) = db::testutil::seed_message(conn, "a@test.dev", subject, false);
            conn.execute(
                "UPDATE messages SET internal_date = ?1 WHERE id = ?2",
                rusqlite::params![at, id],
            )?;
            Ok(())
        };
        {
            let db = Db::open(&paths.db_file()).unwrap();
            db.write(move |conn| {
                db::testutil::seed_account(conn);
                // An earlier start already ran the routing backfill, whose
                // MailUpdated could otherwise come before the MailNew below.
                conn.execute(
                    "INSERT INTO route_cache(sender_domain, route_key) VALUES('__routing_backfill__', '1')",
                    [],
                )?;
                repo::accounts::set_caught_up(conn, 1, now - 60 * minute)?;
                arrived(conn, "While away", now - 10 * minute)
            })
            .await
            .unwrap();
        }

        let core = Core::start(paths).await.unwrap();
        let mut events = core.bus.subscribe();
        assert_eq!(core.announce_missed().await.unwrap(), 1);
        assert!(matches!(
            events.try_recv(),
            Ok(CoreEvent::MailNew { account_id: 1, .. })
        ));
        assert_eq!(core.announce_missed().await.unwrap(), 0);

        // Once the user has seen the Inbox, mail caught up on is no news.
        core.db
            .write(move |conn| arrived(conn, "Seen in the Inbox", now - 5 * minute))
            .await
            .unwrap();
        core.forget_missed();
        assert_eq!(core.announce_missed().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn accounts_start_without_a_window_for_a_background_check() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        // Well before the minute the start otherwise waits for a window.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            core.start_accounts_now(),
        )
        .await
        .expect("the account workers started");
    }

    #[tokio::test]
    async fn notifications_the_host_cannot_show_are_settled() {
        let (_tmp, core, ids) = seeded(3).await;
        let next = core
            .dispatch_notifications(|_| {
                std::future::ready(vec![
                    NotificationOutcome::Unavailable("turned off in system settings".into()),
                    NotificationOutcome::OnScreen,
                    NotificationOutcome::ShownInSummary,
                ])
            })
            .await
            .unwrap();
        assert_eq!(next, None);
        let off = row(&core, ids[0]).await;
        assert_eq!(off.state, "suppressed");
        assert_eq!(
            off.suppression_reason.as_deref(),
            Some("turned off in system settings")
        );
        let seen = row(&core, ids[1]).await;
        assert_eq!(
            seen.suppression_reason.as_deref(),
            Some("on screen in the app")
        );
        let summed = row(&core, ids[2]).await;
        assert_eq!(summed.state, "delivered");
        assert!(summed.in_summary);

        // Reading the summed-up mail takes its account's summary back.
        let message_id = summed.notified_message_id;
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET is_read = 1 WHERE id = ?1",
                    [message_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let stale = core.stale_notifications().await.unwrap();
        assert_eq!(stale.summaries, vec![1]);
        assert_eq!(core.notifications_withdrawn(&stale).await.unwrap(), 1);
        assert!(core.stale_notifications().await.unwrap().is_empty());
        assert_eq!(row(&core, ids[2]).await.state, "withdrawn");
    }
}

#[cfg(test)]
mod move_action_validation_tests {
    use super::*;

    #[tokio::test]
    async fn empty_trash_does_not_remove_mail_added_during_provider_purge() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let old_id = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role)
                     VALUES (2, 1, 'Trash', 'trash')",
                    [],
                )?;
                let (_, id) = db::testutil::seed_message(conn, "sender@test.dev", "old", false);
                conn.execute(
                    "UPDATE messages SET folder_id = 2 WHERE id = ?1",
                    rusqlite::params![id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let ctx = core.sync_ctx();
        let snapshot = sync::snapshot_trash_ids(&ctx, 1).await.unwrap();
        let new_id = core
            .db
            .write(|conn| {
                let (_, id) = db::testutil::seed_message(conn, "sender@test.dev", "new", false);
                conn.execute(
                    "UPDATE messages SET folder_id = 2 WHERE id = ?1",
                    rusqlite::params![id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        sync::finish_empty_trash(&ctx, 1, snapshot).await.unwrap();
        let (old, new) = core
            .db
            .read(move |conn| {
                Ok((
                    repo::messages::get_row(conn, old_id)?,
                    repo::messages::get_row(conn, new_id)?,
                ))
            })
            .await
            .unwrap();
        assert!(old.is_none());
        assert!(new.is_some());
    }

    #[tokio::test]
    async fn local_draft_purge_cleans_attachment_but_remote_move_waits_for_trash_uid() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let staged_path = core
            .paths
            .draft_attachments_dir()
            .join("test")
            .join("file.txt");
        std::fs::create_dir_all(staged_path.parent().unwrap()).unwrap();
        std::fs::write(&staged_path, b"attachment").unwrap();
        let staged_path_string = staged_path.to_string_lossy().into_owned();
        let draft_id = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role)
                     VALUES (2, 1, 'Trash', 'trash')",
                    [],
                )?;
                let (_, draft_id) =
                    db::testutil::seed_message(conn, "sender@test.dev", "draft", false);
                conn.execute(
                    "UPDATE messages SET is_draft = 1, uid = NULL, folder_id = 2 WHERE id = ?1",
                    rusqlite::params![draft_id],
                )?;
                conn.execute(
                    "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                    rusqlite::params![draft_id],
                )?;
                conn.execute(
                    "INSERT INTO draft_attachments (draft_id, file_path, filename)
                     VALUES (?1, ?2, 'file.txt')",
                    rusqlite::params![draft_id, staged_path_string],
                )?;
                Ok(draft_id)
            })
            .await
            .unwrap();
        let ctx = core.sync_ctx();
        assert!(sync::is_local_only_draft(&ctx, draft_id).await.unwrap());
        let unlinked_remote_draft = core
            .db
            .write(|conn| {
                let (_, id) = db::testutil::seed_message(conn, "sender@test.dev", "remote", false);
                conn.execute(
                    "UPDATE messages SET is_draft = 1, uid = NULL, folder_id = 2 WHERE id = ?1",
                    rusqlite::params![id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        assert!(
            !sync::is_local_only_draft(&ctx, unlinked_remote_draft)
                .await
                .unwrap()
        );
        for kind in ["archive", "unarchive", "spam", "not_spam", "move", "trash"] {
            core.db
                .write(move |conn| {
                    conn.execute("DELETE FROM pending_actions", [])?;
                    repo::actions::enqueue(
                        conn,
                        1,
                        kind,
                        Some(draft_id),
                        None,
                        &serde_json::json!({"srcUid": 42}),
                        None,
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            assert!(
                !sync::is_local_only_draft(&ctx, draft_id).await.unwrap(),
                "{kind}"
            );
        }
        sync::finish_permanent_delete(&ctx, Some(draft_id))
            .await
            .unwrap();
        assert!(!staged_path.exists());
        assert!(
            core.db
                .read(move |conn| repo::messages::get_row(conn, draft_id))
                .await
                .unwrap()
                .is_none()
        );
    }

    /// An IMAP account never uploads a draft, and its send leaves the draft
    /// where it is: a draft made here stays this device's own while its send
    /// waits, so a move queued before the send ends here too.
    #[tokio::test]
    async fn an_imap_draft_stays_local_while_its_send_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let draft_id = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let (_, draft_id) = db::testutil::seed_message(conn, "me@test.dev", "Plans", false);
                conn.execute(
                    "UPDATE messages SET is_draft = 1, uid = NULL WHERE id = ?1",
                    [draft_id],
                )?;
                conn.execute(
                    "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                    [draft_id],
                )?;
                repo::actions::enqueue(
                    conn,
                    1,
                    "send",
                    Some(draft_id),
                    None,
                    &serde_json::json!({"draftId": draft_id, "scheduled": true}),
                    Some(now_ms() + 3_600_000),
                )?;
                Ok(draft_id)
            })
            .await
            .unwrap();
        assert!(
            sync::is_local_only_draft(&core.sync_ctx(), draft_id)
                .await
                .unwrap()
        );
    }

    #[test]
    fn permanent_delete_queues_only_trash_messages_and_keeps_them_until_confirmed() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
                      VALUES (2, 1, 'Trash', 'trash')",
            [],
        )
        .unwrap();
        let (thread_id, inbox_id) =
            db::testutil::seed_message(&conn, "sender@test.dev", "conversation", false);
        let (_, trash_id) =
            db::testutil::seed_message(&conn, "sender@test.dev", "old reply", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, folder_id = 2, uid = 42 WHERE id = ?2",
            rusqlite::params![thread_id, trash_id],
        )
        .unwrap();

        let actions = apply_thread_action(
            &mut conn,
            thread_id,
            None,
            ActionKind::DeletePermanently,
            None,
        )
        .unwrap();
        assert_eq!(actions.len(), 1);
        let action = repo::actions::get(&conn, actions[0].0).unwrap().unwrap();
        assert_eq!(action.message_id, Some(trash_id));
        assert_eq!(action.kind, "delete_permanently");
        assert!(repo::messages::get_row(&conn, trash_id).unwrap().is_some());
        assert!(repo::messages::get_row(&conn, inbox_id).unwrap().is_some());
        assert!(
            apply_thread_action(
                &mut conn,
                thread_id,
                None,
                ActionKind::DeletePermanently,
                None
            )
            .unwrap()
            .is_empty()
        );
    }

    /// A conversation of two inbox messages, as two rows of a mail list
    /// without conversations. Returns (thread, first message, second message).
    fn two_message_conversation(conn: &rusqlite::Connection) -> (i64, i64, i64) {
        let (thread_id, first) =
            db::testutil::seed_message(conn, "sender@test.dev", "plans", false);
        let (own_thread, second) =
            db::testutil::seed_message(conn, "sender@test.dev", "re: plans", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, date = 2000, uid = 10000 + id WHERE id = ?2",
            rusqlite::params![thread_id, second],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        repo::threads::recompute(conn, thread_id).unwrap();
        (thread_id, first, second)
    }

    #[test]
    fn archiving_one_message_leaves_the_rest_of_its_conversation() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Archive', 'archive')",
            [],
        )
        .unwrap();
        let (thread_id, first, second) = two_message_conversation(&conn);
        repo::snoozes::set(&conn, thread_id, 1, 9_999_999, Some(1)).unwrap();

        let actions = apply_thread_action(
            &mut conn,
            thread_id,
            Some(&[first]),
            ActionKind::Archive,
            None,
        )
        .unwrap();
        assert_eq!(actions.len(), 1);
        let action = repo::actions::get(&conn, actions[0].0).unwrap().unwrap();
        assert_eq!(action.message_id, Some(first));
        assert_eq!(action.payload["messageOnly"], true);
        let folder = |conn: &rusqlite::Connection, id| {
            repo::messages::get_row(conn, id)
                .unwrap()
                .unwrap()
                .folder_id
        };
        assert_eq!(folder(&conn, first), Some(2));
        assert_eq!(
            folder(&conn, second),
            Some(1),
            "the reply stays in the inbox"
        );
        let snoozed = |conn: &rusqlite::Connection| {
            conn.query_row(
                "SELECT COUNT(*) FROM snoozes WHERE thread_id = ?1",
                [thread_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(snoozed(&conn), 1, "the conversation is still in the inbox");

        apply_thread_action(
            &mut conn,
            thread_id,
            Some(&[second]),
            ActionKind::Archive,
            None,
        )
        .unwrap();
        assert_eq!(snoozed(&conn), 0, "the whole conversation left the inbox");

        // Undoing an archive that already reached the server moves back only
        // that message.
        repo::actions::set_state(&conn, action.id, "done", None).unwrap();
        revert_action(&mut conn, &action).unwrap();
        let inverse = conn
            .query_row(
                "SELECT payload FROM pending_actions
                 WHERE kind = 'move' AND message_id = ?1 AND state = 'pending'",
                [first],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        let inverse: serde_json::Value = serde_json::from_str(&inverse).unwrap();
        assert_eq!(inverse["messageOnly"], true);
        assert_eq!(folder(&conn, first), Some(1));
    }

    #[test]
    fn reading_and_starring_one_message_changes_only_it() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        let (thread_id, first, second) = two_message_conversation(&conn);

        apply_thread_action(
            &mut conn,
            thread_id,
            Some(&[first]),
            ActionKind::MarkRead,
            None,
        )
        .unwrap();
        let read = |id| {
            conn.query_row("SELECT is_read FROM messages WHERE id = ?1", [id], |row| {
                row.get::<_, bool>(0)
            })
            .unwrap()
        };
        assert!(read(first));
        assert!(!read(second));
        let unread: i64 = conn
            .query_row(
                "SELECT unread_count FROM threads WHERE id = ?1",
                [thread_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unread, 1);

        // A conversation stars its newest message; a chosen message stars
        // itself.
        let actions =
            apply_thread_action(&mut conn, thread_id, Some(&[first]), ActionKind::Star, None)
                .unwrap();
        assert_eq!(actions.len(), 1);
        let starred = |id| {
            conn.query_row(
                "SELECT is_starred FROM messages WHERE id = ?1",
                [id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
        };
        assert!(starred(first));
        assert!(!starred(second));
    }

    #[test]
    fn chosen_messages_group_by_their_conversations() {
        let conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        let (thread_id, first, second) = two_message_conversation(&conn);
        let (other_thread, other) =
            db::testutil::seed_message(&conn, "someone@test.dev", "elsewhere", false);
        assert_eq!(
            messages_by_thread(&conn, &[first, other, 999, second]).unwrap(),
            [
                (thread_id, vec![first, second]),
                (other_thread, vec![other])
            ]
        );
    }

    #[test]
    fn trash_and_spam_take_mail_from_custom_folders() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'Trash', 'trash'), (3, 1, 'Junk', 'spam'), (4, 1, 'Projects', NULL)",
            [],
        )
        .unwrap();
        for (kind, target) in [(ActionKind::Trash, 2), (ActionKind::Spam, 3)] {
            let (thread_id, message_id) =
                db::testutil::seed_message(&conn, "sender@test.dev", "filed away", false);
            conn.execute(
                "UPDATE messages SET folder_id = 4 WHERE id = ?1",
                [message_id],
            )
            .unwrap();

            let actions = apply_thread_action(&mut conn, thread_id, None, kind, None).unwrap();

            assert_eq!(actions.len(), 1);
            let row = repo::messages::get_row(&conn, message_id).unwrap().unwrap();
            assert_eq!(row.folder_id, Some(target));
        }
    }

    #[test]
    fn move_rejects_a_folder_owned_by_another_account_without_local_mutation() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (2,'other@test.dev','generic','password','other','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 2, 'Archive', 'archive')",
            [],
        )
        .unwrap();
        let (thread_id, message_id) =
            db::testutil::seed_message(&conn, "sender@test.dev", "cross account", false);
        let before = repo::messages::get_row(&conn, message_id).unwrap().unwrap();

        let error = apply_thread_action(
            &mut conn,
            thread_id,
            None,
            ActionKind::Move,
            Some(&ActionParams {
                wake_at: None,
                target_folder_id: Some(2),
                label_id: None,
            }),
        )
        .unwrap_err();

        assert!(error.to_string().contains("between accounts"));
        let after = repo::messages::get_row(&conn, message_id).unwrap().unwrap();
        assert_eq!(after.folder_id, before.folder_id);
        assert_eq!(after.uid, before.uid);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn moving_mail_into_a_folder_makes_it_a_recent_move_target() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'Receipts', NULL), (3, 1, 'Archive', 'archive')",
            [],
        )
        .unwrap();
        let (thread_id, _) = db::testutil::seed_message(&conn, "shop@test.dev", "Order", false);
        let move_to = |conn: &mut rusqlite::Connection, folder_id| {
            apply_thread_action(
                conn,
                thread_id,
                None,
                ActionKind::Move,
                Some(&ActionParams {
                    wake_at: None,
                    target_folder_id: Some(folder_id),
                    label_id: None,
                }),
            )
            .unwrap()
            .len()
        };
        let moved_to_at = |conn: &rusqlite::Connection, folder_id: i64| {
            conn.query_row(
                "SELECT moved_to_at FROM folders WHERE id = ?1",
                [folder_id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .unwrap()
        };

        assert_eq!(move_to(&mut conn, 2), 1);
        assert_eq!(repo::folders::recently_moved_to(&conn, 5).unwrap(), [2]);

        // A move that finds the mail already there changes nothing.
        repo::folders::mark_moved_to(&conn, 2, 7).unwrap();
        assert_eq!(move_to(&mut conn, 2), 0);
        assert_eq!(moved_to_at(&conn, 2), Some(7));

        // Archiving moves mail without the user picking a folder.
        apply_thread_action(&mut conn, thread_id, None, ActionKind::Archive, None).unwrap();
        assert_eq!(moved_to_at(&conn, 3), None);
        assert_eq!(repo::folders::recently_moved_to(&conn, 5).unwrap(), [2]);
    }

    #[test]
    fn label_action_rejects_a_label_owned_by_another_account() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (2,'other@test.dev','generic','password','other','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        let (thread_id, message_id) =
            db::testutil::seed_message(&conn, "sender@test.dev", "cross account label", false);
        let label = repo::labels::save(&conn, None, "Travel", "#123456", 0, Some(2)).unwrap();

        let error = apply_thread_action(
            &mut conn,
            thread_id,
            None,
            ActionKind::AddLabel,
            Some(&ActionParams {
                wake_at: None,
                target_folder_id: None,
                label_id: Some(label.id),
            }),
        )
        .unwrap_err();

        assert!(error.to_string().contains("another account"));
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM message_labels WHERE message_id = ?1",
                [message_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn global_label_action_stays_local() {
        let mut conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        let (thread_id, message_id) =
            db::testutil::seed_message(&conn, "sender@test.dev", "global label", false);
        let label = repo::labels::save(&conn, None, "Follow up", "#123456", 0, None).unwrap();

        let actions = apply_thread_action(
            &mut conn,
            thread_id,
            None,
            ActionKind::AddLabel,
            Some(&ActionParams {
                wake_at: None,
                target_folder_id: None,
                label_id: Some(label.id),
            }),
        )
        .unwrap();

        assert!(actions.is_empty());
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM message_labels
                  WHERE message_id = ?1 AND label_id = ?2",
                rusqlite::params![message_id, label.id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

/// Inverse of an action: cancel if pending, revert the local mutation, and
/// enqueue a compensating remote action when the original already ran.
/// Returns the affected thread id.
fn revert_action(
    conn: &mut rusqlite::Connection,
    action: &repo::actions::PendingAction,
) -> Result<Option<i64>> {
    let was_pending = repo::actions::try_cancel(conn, action.id)?;
    let tx = conn.transaction()?;
    let thread_id = action.thread_id;
    // The inverse of an action on one message changes only that message too.
    let message_only = action.payload["messageOnly"].as_bool() == Some(true);
    let scoped = |mut payload: serde_json::Value| {
        if message_only {
            payload["messageOnly"] = serde_json::Value::Bool(true);
        }
        payload
    };

    match action.kind.as_str() {
        "mark_read" | "mark_unread" => {
            if let Some(mid) = action.message_id {
                repo::messages::set_read(&tx, mid, action.kind == "mark_unread")?;
                if !was_pending {
                    let inverse = if action.kind == "mark_read" {
                        "mark_unread"
                    } else {
                        "mark_read"
                    };
                    repo::actions::enqueue(
                        &tx,
                        action.account_id,
                        inverse,
                        Some(mid),
                        thread_id,
                        &scoped(serde_json::json!({})),
                        None,
                    )?;
                }
            }
        }
        "star" | "unstar" => {
            if let Some(mid) = action.message_id {
                repo::messages::set_starred(&tx, mid, action.kind == "unstar")?;
                if !was_pending {
                    let inverse = if action.kind == "star" {
                        "unstar"
                    } else {
                        "star"
                    };
                    repo::actions::enqueue(
                        &tx,
                        action.account_id,
                        inverse,
                        Some(mid),
                        thread_id,
                        &scoped(serde_json::json!({})),
                        None,
                    )?;
                }
            }
        }
        "archive" | "trash" | "spam" | "move" | "unarchive" | "not_spam" => {
            if let Some(mid) = action.message_id {
                let src_folder = action.payload["srcFolderId"].as_i64();
                let src_uid = action.payload["srcUid"].as_i64();
                let cur_folder = action.payload["targetFolderId"].as_i64();
                if let Some(src) = src_folder {
                    let protocol: MailProtocol = tx.query_row(
                        "SELECT a.mail_protocol
                         FROM messages m JOIN accounts a ON a.id = m.account_id
                         WHERE m.id = ?1",
                        rusqlite::params![mid],
                        |row| row.get(0),
                    )?;
                    if was_pending {
                        // Remote never changed; restore the original mapping.
                        repo::messages::set_uid_and_folder(&tx, mid, src, src_uid)?;
                    } else {
                        // Remote moved; move it back. The message's UID there
                        // is known once that mailbox has synced, and the move
                        // looks it up otherwise.
                        let current_uid = repo::messages::get_row(&tx, mid)?
                            .filter(|row| row.folder_id == cur_folder)
                            .and_then(|row| row.uid);
                        repo::messages::set_uid_and_folder(&tx, mid, src, None)?;
                        let payload = scoped(serde_json::json!({
                            "srcFolderId": cur_folder,
                            "srcUid": current_uid,
                            "targetFolderId": src,
                        }));
                        repo::actions::enqueue(
                            &tx,
                            action.account_id,
                            "move",
                            Some(mid),
                            thread_id,
                            &payload,
                            None,
                        )?;
                    }
                    if protocol.has_multi_mailbox_messages() {
                        if let Some(current) = cur_folder {
                            tx.execute(
                                "DELETE FROM message_folders
                                 WHERE message_id = ?1 AND folder_id = ?2",
                                rusqlite::params![mid, current],
                            )?;
                        }
                        tx.execute(
                            "INSERT OR IGNORE INTO message_folders (message_id, folder_id)
                             VALUES (?1, ?2)",
                            rusqlite::params![mid, src],
                        )?;
                    }
                }
            }
        }
        "add_label" | "remove_label" => {
            if let (Some(mid), Some(label_id)) =
                (action.message_id, action.payload["labelId"].as_i64())
            {
                let was_add = action.kind == "add_label";
                // Restore the local membership to its pre-action state.
                if was_add {
                    repo::labels::remove_from_message(&tx, mid, label_id)?;
                } else {
                    repo::labels::add_to_message(&tx, mid, label_id)?;
                }
                if !was_pending {
                    // Remote already got the keyword; enqueue the inverse push.
                    let inverse = if was_add { "remove_label" } else { "add_label" };
                    repo::actions::enqueue(
                        &tx,
                        action.account_id,
                        inverse,
                        Some(mid),
                        thread_id,
                        &action.payload,
                        None,
                    )?;
                }
            }
        }
        "snooze" => {
            if let Some(tid) = thread_id {
                repo::snoozes::clear(&tx, tid)?;
            }
        }
        "unsnooze" => { /* nothing sensible to restore */ }
        // Back in the tab it was in, or chosen by routing again.
        "show_in" => {
            if let Some(thread_id) = thread_id {
                let pinned = action.payload["pinned"].as_str();
                tx.execute(
                    "UPDATE threads SET pinned_tab = ?2 WHERE id = ?1",
                    rusqlite::params![thread_id, pinned],
                )?;
                route::apply_tab(&tx, thread_id, action.payload["routed"].as_str())?;
            }
        }
        "send" => { /* cancel already handled if pending; sent mail can't be unsent */ }
        _ => {}
    }

    if let Some(tid) = thread_id {
        repo::threads::recompute(&tx, tid)?;
    }
    tx.commit()?;
    Ok(thread_id)
}

#[cfg(test)]
mod attachment_ext_tests {
    use super::*;

    #[test]
    fn calendar_mime_maps_to_ics() {
        assert_eq!(ext_for_mime("text/calendar"), Some("ics"));
        // MIME parameters (e.g. method=REQUEST) and casing are tolerated.
        assert_eq!(ext_for_mime("text/calendar; method=REQUEST"), Some("ics"));
        assert_eq!(ext_for_mime("TEXT/CALENDAR"), Some("ics"));
    }

    #[test]
    fn unknown_mime_has_no_extension() {
        assert_eq!(ext_for_mime("application/x-unknown"), None);
    }
}

#[cfg(test)]
mod startup_connection_tests {
    use super::*;

    #[tokio::test]
    async fn startup_releases_recovery_connections_before_foreground_reads() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let db = Db::open(&paths.db_file()).unwrap();
        db.write(|conn| {
            conn.execute(
                "INSERT INTO route_cache(sender_domain, route_key) VALUES('__routing_backfill__', '1')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        db.release_idle_connections().await.unwrap();
        drop(db);
        let core = Core::start_mail_ui(paths).await.unwrap();

        assert!(
            core.db
                .cache_usage()
                .await
                .unwrap()
                .iter()
                .all(|connection| connection.role != "writer")
        );
        core.get_settings().await.unwrap();
        let usage = core.db.cache_usage().await.unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].role, "reader");
    }
}

#[cfg(test)]
mod message_by_header_id_tests {
    use super::*;

    #[tokio::test]
    async fn finds_the_account_message_with_or_without_brackets() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let id = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let (_, id) = db::testutil::seed_message(conn, "list@test.dev", "Topic", false);
                conn.execute(
                    "UPDATE messages SET message_id = 'abc.123@mail.test' WHERE id = ?1",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();

        for header in [
            "<abc.123@mail.test>",
            "abc.123@mail.test",
            " <abc.123@mail.test> ",
        ] {
            assert_eq!(
                core.message_by_header_id(1, header).await.unwrap(),
                Some(id)
            );
        }
        assert_eq!(
            core.message_by_header_id(2, "<abc.123@mail.test>")
                .await
                .unwrap(),
            None,
            "another account's message must not be found"
        );
        assert_eq!(core.message_by_header_id(1, "<>").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_reply_to_an_unstored_message_keeps_its_message_id() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let parent = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let (_, id) = db::testutil::seed_message(conn, "list@test.dev", "Topic", false);
                Ok(id)
            })
            .await
            .unwrap();
        let draft = |in_reply_to_message_id, header: &str| SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Topic".into(),
            body_text: "body".into(),
            body_html: None,
            mode: "reply".into(),
            in_reply_to_message_id,
            in_reply_to_header: Some(header.into()),
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        };
        let headers = |id| {
            let core = &core;
            async move {
                core.db
                    .read(move |conn| repo::messages::draft_reply_headers(conn, id))
                    .await
                    .unwrap()
            }
        };

        let unstored = core
            .save_draft(draft(None, "<1.2@lists.test>"))
            .await
            .unwrap();
        assert_eq!(
            core.get_draft(unstored)
                .await
                .unwrap()
                .in_reply_to_header
                .as_deref(),
            Some("1.2@lists.test")
        );
        assert_eq!(
            headers(unstored).await,
            (
                vec!["1.2@lists.test".to_owned()],
                Some("1.2@lists.test".to_owned())
            )
        );
        // A stored parent supplies the headers; the id is not kept.
        let stored = core
            .save_draft(draft(Some(parent), "<1.2@lists.test>"))
            .await
            .unwrap();
        assert_eq!(
            core.get_draft(stored).await.unwrap().in_reply_to_header,
            None
        );
        let parent_header = core
            .db
            .read(move |conn| Ok(repo::messages::get_row(conn, parent)?.unwrap().message_id))
            .await
            .unwrap();
        assert!(parent_header.is_some());
        assert_eq!(headers(stored).await.1, parent_header);
        // Anything that is not one message id is dropped.
        let invalid = core
            .save_draft(draft(None, "<a b@c>\r\nBcc: x@y"))
            .await
            .unwrap();
        assert_eq!(headers(invalid).await, (Vec::new(), None));
    }
}

#[cfg(test)]
mod draft_staging_tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_scans_staged_attachments_and_keeps_live_draft_references() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (sent_id, draft_id) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let (_, sent_id) = db::testutil::seed_message(conn, "me@test.dev", "sent", false);
                let (_, draft_id) = db::testutil::seed_message(conn, "me@test.dev", "draft", false);
                conn.execute("UPDATE messages SET is_draft = 1 WHERE id = ?1", [draft_id])?;
                for (message_id, name) in [(sent_id, "sent"), (draft_id, "draft")] {
                    conn.execute(
                        "INSERT INTO draft_attachments (draft_id, file_path, filename)
                         VALUES (?1, ?2, ?2)",
                        rusqlite::params![message_id, name],
                    )?;
                }
                Ok((sent_id, draft_id))
            })
            .await
            .unwrap();

        core.cleanup_orphaned_draft_files().await.unwrap();
        let retained = core
            .db
            .read(|conn| {
                let mut statement =
                    conn.prepare("SELECT draft_id FROM draft_attachments ORDER BY draft_id")?;
                Ok(statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert_ne!(sent_id, draft_id);
        assert_eq!(retained, vec![draft_id]);
    }

    #[test]
    fn stale_attachments_are_found_without_reading_every_message() {
        let conn = db::testutil::conn();
        db::testutil::seed_account(&conn);
        for subject in ["first", "second", "third"] {
            db::testutil::seed_message(&conn, "me@test.dev", subject, false);
        }
        // The planner has a count for the messages and none for the staged
        // rows, which is when it started a join from the messages.
        conn.execute_batch("ANALYZE").unwrap();
        let plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {STALE_DRAFT_ATTACHMENTS_SQL}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(plan.contains("SCAN draft_attachments"), "{plan}");
        assert!(!plan.contains("SCAN m"), "{plan}");
    }

    fn draft_args(
        draft_id: Option<i64>,
        source: &std::path::Path,
        filename: &str,
    ) -> SaveDraftArgs {
        SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "bounded draft".into(),
            body_text: "body".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![DraftAttachmentIn {
                file_path: source.to_string_lossy().into_owned(),
                filename: filename.into(),
                mime_type: None,
            }],
            request_read_receipt: false,
            importance: Default::default(),
        }
    }

    /// A draft carrying a message opens as it was written, without the
    /// message the reader shows below it, and a save here writes all of its
    /// body (#257).
    #[tokio::test]
    async fn issue_257_a_draft_opens_as_it_was_written() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let source = temp.path().join("note.txt");
        tokio::fs::write(&source, b"note").await.unwrap();
        let id = core
            .save_draft(draft_args(None, &source, "note.txt"))
            .await
            .unwrap();
        // As a draft synced from elsewhere is kept.
        core.db
            .write(move |conn| {
                repo::messages::store_body(
                    conn,
                    id,
                    Some("body\n\n---------- Forwarded message ----------"),
                    Some("<p>body</p><div class=\"flectar-embedded-message\"></div>"),
                    None,
                    true,
                    None,
                )?;
                repo::messages::store_written_body(
                    conn,
                    id,
                    &crate::mime::WrittenBody {
                        text: Some("body".into()),
                        html: Some("<p>body</p>".into()),
                    },
                )
            })
            .await
            .unwrap();
        let draft = core.get_draft(id).await.unwrap();
        assert_eq!(draft.body_text, "body");
        assert_eq!(draft.body_html.as_deref(), Some("<p>body</p>"));

        core.save_draft(SaveDraftArgs {
            body_text: "edited".into(),
            body_html: None,
            ..draft
        })
        .await
        .unwrap();
        let draft = core.get_draft(id).await.unwrap();
        assert_eq!(draft.body_text, "edited");
        assert_eq!(draft.body_html, None);
    }

    #[tokio::test]
    async fn a_draft_keeps_its_read_receipt_request() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let source = temp.path().join("note.txt");
        tokio::fs::write(&source, b"note").await.unwrap();
        let asking = SaveDraftArgs {
            request_read_receipt: true,
            importance: Default::default(),
            ..draft_args(None, &source, "note.txt")
        };
        let id = core.save_draft(asking.clone()).await.unwrap();
        let draft = core.get_draft(id).await.unwrap();
        assert!(draft.request_read_receipt);
        // The receipt goes to the address the draft is from.
        let to = core
            .db
            .read(move |conn| repo::messages::receipt_to(conn, id))
            .await
            .unwrap();
        assert_eq!(to.len(), 1);
        assert_eq!(
            Some(&to[0].email),
            draft.from.as_ref().map(|from| &from.email)
        );

        // Saved again without, it asks no more.
        core.save_draft(SaveDraftArgs {
            draft_id: Some(id),
            request_read_receipt: false,
            importance: Default::default(),
            ..draft
        })
        .await
        .unwrap();
        assert!(!core.get_draft(id).await.unwrap().request_read_receipt);

        // So does how important it says it is.
        let draft = core.get_draft(id).await.unwrap();
        assert_eq!(draft.importance, Importance::Normal);
        core.save_draft(SaveDraftArgs {
            importance: Importance::High,
            ..draft
        })
        .await
        .unwrap();
        assert_eq!(
            core.get_draft(id).await.unwrap().importance,
            Importance::High
        );
    }

    #[tokio::test]
    async fn a_file_removed_from_a_synced_draft_does_not_come_back() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let source = temp.path().join("note.txt");
        tokio::fs::write(&source, b"note").await.unwrap();
        let without_files = SaveDraftArgs {
            attachments: Vec::new(),
            ..draft_args(None, &source, "note.txt")
        };
        let id = core.save_draft(without_files.clone()).await.unwrap();
        // Sync stores the parts of the draft, as for a draft from another
        // client: a file, and an inline image that no `cid:` link shows.
        core.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO attachments (message_id, filename, mime_type, size, is_inline)
                     VALUES (?1, 'old.pdf', 'application/pdf', 5, 0),
                            (?1, 'logo.png', 'image/png', 3, 1)",
                    [id],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        // The user removes the file and saves the draft.
        core.save_draft(SaveDraftArgs {
            draft_id: Some(id),
            ..without_files
        })
        .await
        .unwrap();
        assert!(core.get_draft(id).await.unwrap().attachments.is_empty());
        let parts = core
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT filename FROM attachments WHERE message_id = ?1 ORDER BY id",
                )?;
                Ok(statement
                    .query_map([id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert!(parts.is_empty(), "{parts:?}");
    }

    #[tokio::test]
    async fn replies_join_threads_of_their_own_account_only() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (own_thread, own_parent, other_parent) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                     incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                     mail_protocol, settings_json)
                     VALUES (2, 'other@test.dev', 'generic', 'password', 'other', 'h', 993,
                             'h', 587, 0, 'imap',
                             '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                    [],
                )?;
                let (own_thread, own_parent) =
                    db::testutil::seed_message(conn, "sender@test.dev", "here", false);
                let (_, other_parent) =
                    db::testutil::seed_message(conn, "sender@test.dev", "elsewhere", false);
                conn.execute(
                    "UPDATE threads SET account_id = 2 WHERE id =
                       (SELECT thread_id FROM messages WHERE id = ?1)",
                    [other_parent],
                )?;
                conn.execute(
                    "UPDATE messages SET account_id = 2, folder_id = NULL WHERE id = ?1",
                    [other_parent],
                )?;
                Ok((own_thread, own_parent, other_parent))
            })
            .await
            .unwrap();
        let reply = |parent: i64, subject: &str| SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.into(),
            body_text: "body".into(),
            body_html: None,
            mode: "reply".into(),
            in_reply_to_message_id: Some(parent),
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        };
        let thread_of = |message_id: i64| {
            let core = core.clone();
            async move {
                core.db
                    .read(move |conn| {
                        Ok(conn.query_row(
                            "SELECT t.id, t.account_id FROM messages m
                             JOIN threads t ON t.id = m.thread_id WHERE m.id = ?1",
                            [message_id],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                        )?)
                    })
                    .await
                    .unwrap()
            }
        };

        let own_reply = core
            .save_draft(reply(own_parent, "Re: here"))
            .await
            .unwrap();
        assert_eq!(thread_of(own_reply).await, (own_thread, 1));
        let other_reply = core
            .save_draft(reply(other_parent, "Re: elsewhere"))
            .await
            .unwrap();
        let (thread, account) = thread_of(other_reply).await;
        assert_eq!(account, 1);
        assert_ne!(thread, thread_of(other_parent).await.0);
    }

    #[tokio::test]
    async fn a_reply_draft_follows_its_subject_out_of_the_conversation_and_back() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (budget, parent) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(db::testutil::seed_message(
                    conn,
                    "sender@test.dev",
                    "Budget 2027",
                    false,
                ))
            })
            .await
            .unwrap();
        let reply = |draft_id: Option<i64>, subject: &str| SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.into(),
            body_text: "body".into(),
            body_html: None,
            mode: "reply".into(),
            in_reply_to_message_id: Some(parent),
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        };
        let thread_of = |message_id: i64| {
            let core = core.clone();
            async move {
                core.db
                    .read(move |conn| {
                        Ok(conn.query_row(
                            "SELECT thread_id FROM messages WHERE id = ?1",
                            [message_id],
                            |row| row.get::<_, i64>(0),
                        )?)
                    })
                    .await
                    .unwrap()
            }
        };
        let threads = || {
            let core = core.clone();
            async move {
                core.db
                    .read(|conn| {
                        let mut statement = conn.prepare("SELECT id FROM threads ORDER BY id")?;
                        Ok(statement
                            .query_map([], |row| row.get::<_, i64>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?)
                    })
                    .await
                    .unwrap()
            }
        };

        let draft = core
            .save_draft(reply(None, "Re: Budget 2027"))
            .await
            .unwrap();
        assert_eq!(thread_of(draft).await, budget);
        // A sync can give the draft its References, its parent among them.
        core.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO message_refs (message_id, ref_message_id)
                     SELECT ?1, message_id FROM messages WHERE id = ?2",
                    [draft, parent],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        // A new subject takes the draft out to a thread of its own, and both
        // threads change.
        let mut events = core.bus.subscribe();
        core.save_draft(reply(Some(draft), "Lunch on Friday"))
            .await
            .unwrap();
        let lunch = thread_of(draft).await;
        assert_ne!(lunch, budget);
        assert_eq!(thread_of(parent).await, budget);
        let changed = loop {
            match events.try_recv().unwrap() {
                CoreEvent::MailUpdated { thread_ids } if !thread_ids.is_empty() => {
                    break thread_ids;
                }
                _ => {}
            }
        };
        assert_eq!(changed, [lunch, budget]);
        // That thread is the draft's while its subject changes.
        core.save_draft(reply(Some(draft), "Lunch on Saturday"))
            .await
            .unwrap();
        assert_eq!(thread_of(draft).await, lunch);
        assert_eq!(threads().await, [budget, lunch]);

        // Back on topic, the draft rejoins, and the thread it had goes.
        core.save_draft(reply(Some(draft), "RE: [team] Budget  2027"))
            .await
            .unwrap();
        assert_eq!(thread_of(draft).await, budget);
        assert_eq!(threads().await, [budget]);

        // A reply written with a new subject starts a thread from the first.
        let other = core
            .save_draft(reply(None, "Lunch on Friday"))
            .await
            .unwrap();
        assert_ne!(thread_of(other).await, budget);
        assert_eq!(thread_of(draft).await, budget);
    }

    #[tokio::test]
    async fn failed_and_replaced_drafts_do_not_leak_staged_files() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = Core::start_mail_ui(paths.clone()).await.unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let first_source = temp.path().join("first.txt");
        let second_source = temp.path().join("second.txt");
        tokio::fs::write(&first_source, b"first").await.unwrap();
        tokio::fs::write(&second_source, b"second").await.unwrap();

        // Fail the save after its attachment is staged.
        core.db
            .write(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER fail_draft_attachments BEFORE INSERT ON draft_attachments
                     BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            core.save_draft(draft_args(None, &first_source, "first.txt"))
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_dir(paths.draft_attachments_dir())
                .unwrap()
                .count(),
            0
        );
        core.db
            .write(|conn| {
                conn.execute_batch("DROP TRIGGER fail_draft_attachments")?;
                Ok(())
            })
            .await
            .unwrap();

        let draft_id = core
            .save_draft(draft_args(None, &first_source, "first.txt"))
            .await
            .unwrap();
        let first_staged = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT file_path FROM draft_attachments WHERE draft_id = ?1",
                    rusqlite::params![draft_id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap();
        assert!(std::path::Path::new(&first_staged).exists());

        core.save_draft(draft_args(Some(draft_id), &second_source, "second.txt"))
            .await
            .unwrap();
        let second_staged = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT file_path FROM draft_attachments WHERE draft_id = ?1",
                    rusqlite::params![draft_id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap();
        assert_ne!(first_staged, second_staged);
        assert!(!std::path::Path::new(&first_staged).exists());
        assert_eq!(std::fs::read(second_staged).unwrap(), b"second");
    }

    /// An agent's save keeps the files that it replaces, because a composer
    /// can still use them. The cleanup at the next start removes them.
    #[tokio::test]
    async fn the_cleanup_removes_the_files_that_an_agent_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let first_source = temp.path().join("first.txt");
        let second_source = temp.path().join("second.txt");
        tokio::fs::write(&first_source, b"first").await.unwrap();
        tokio::fs::write(&second_source, b"second").await.unwrap();

        let draft_id = core
            .save_agent_draft(
                draft_args(None, &first_source, "first.txt"),
                "Test agent".into(),
            )
            .await
            .unwrap();
        let first_staged = staged_path(&core, draft_id).await;
        core.save_agent_draft(
            draft_args(Some(draft_id), &second_source, "second.txt"),
            "Test agent".into(),
        )
        .await
        .unwrap();
        let second_staged = staged_path(&core, draft_id).await;
        assert_ne!(first_staged, second_staged);
        assert_eq!(std::fs::read(&first_staged).unwrap(), b"first");

        assert_eq!(core.cleanup_orphaned_draft_files().await.unwrap(), 1);
        assert!(!std::path::Path::new(&first_staged).exists());
        assert_eq!(std::fs::read(second_staged).unwrap(), b"second");
    }

    async fn staged_path(core: &Core, draft_id: i64) -> String {
        core.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT file_path FROM draft_attachments WHERE draft_id = ?1",
                    rusqlite::params![draft_id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn subject(core: &Core, message_id: i64) -> String {
        core.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT subject FROM messages WHERE id = ?1",
                    rusqlite::params![message_id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_draft_moves_to_the_account_chosen_in_from() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                     incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                     mail_protocol, settings_json)
                     VALUES (2,'other@test.dev','generic','password','other','h',993,'h',587,0,
                     'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let source = temp.path().join("notes.txt");
        tokio::fs::write(&source, b"notes").await.unwrap();
        let first = core
            .save_draft(draft_args(None, &source, "notes.txt"))
            .await
            .unwrap();
        let first_staged = staged_path(&core, first).await;
        // Sync kept the whole message of a draft from another app.
        let original = core.paths.mail_dir(1).join("gmail-first.eml");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, b"notes").unwrap();
        let raw_path = original.to_str().unwrap().to_owned();
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![first, raw_path],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        // Reopened, the draft lists its staged copy; From now names account 2.
        let mut moved = draft_args(
            Some(first),
            std::path::Path::new(&first_staged),
            "notes.txt",
        );
        moved.account_id = 2;
        let second = core.save_draft(moved).await.unwrap();

        assert_ne!(second, first);
        let (account_id, is_draft, first_left) = core
            .db
            .read(move |conn| {
                let (account_id, is_draft) = conn.query_row(
                    "SELECT account_id, is_draft FROM messages WHERE id = ?1",
                    rusqlite::params![second],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
                )?;
                let first_left = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1)",
                    rusqlite::params![first],
                    |row| row.get::<_, bool>(0),
                )?;
                Ok((account_id, is_draft, first_left))
            })
            .await
            .unwrap();
        assert_eq!((account_id, is_draft, first_left), (2, true, false));
        let second_staged = staged_path(&core, second).await;
        assert_ne!(second_staged, first_staged);
        assert_eq!(std::fs::read(second_staged).unwrap(), b"notes");
        assert!(!std::path::Path::new(&first_staged).exists());
        assert!(!original.exists());
    }

    #[tokio::test]
    async fn a_draft_sent_or_deleted_elsewhere_is_saved_again() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let source = temp.path().join("notes.txt");
        tokio::fs::write(&source, b"notes").await.unwrap();

        // Deleted while still open, for example from the main window.
        let deleted = core
            .save_draft(draft_args(None, &source, "notes.txt"))
            .await
            .unwrap();
        core.delete_draft(deleted).await.unwrap();
        let mut reopened = draft_args(Some(deleted), &source, "notes.txt");
        reopened.subject = "still wanted".into();
        let resaved = core.save_draft(reopened).await.unwrap();
        // SQLite can hand the freed row id out again, so check the draft itself.
        assert_eq!(
            core.get_draft(resaved).await.unwrap().subject,
            "still wanted"
        );

        // Sent from another device: the sent message is left as it was.
        let sent = core
            .save_draft(draft_args(None, &source, "notes.txt"))
            .await
            .unwrap();
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET is_draft = 0 WHERE id = ?1",
                    rusqlite::params![sent],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let mut edited = draft_args(Some(sent), &source, "notes.txt");
        edited.subject = "edited".into();
        let kept = core.save_draft(edited).await.unwrap();
        assert_ne!(kept, sent);
        assert_eq!(subject(&core, sent).await, "bounded draft");
        assert_eq!(subject(&core, kept).await, "edited");
    }
}

#[cfg(test)]
mod draft_action_race_tests {
    use super::*;

    async fn jmap_draft_with_send(state: &str) -> (Core, tempfile::TempDir, i64, i64) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let state = state.to_owned();
        let (draft_id, action_id) = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET mail_protocol='jmap',jmap_url='https://mail.test.dev' WHERE id=1",
                    [],
                )?;
                conn.execute("UPDATE folders SET role='drafts' WHERE id=1", [])?;
                let (thread_id, draft_id) =
                    db::testutil::seed_message(conn, "me@test.dev", "Draft", false);
                conn.execute(
                    "UPDATE messages SET is_draft=1,is_outgoing=1,uid=NULL WHERE id=?1",
                    rusqlite::params![draft_id],
                )?;
                let action_id = repo::actions::enqueue(
                    conn,
                    1,
                    "send",
                    Some(draft_id),
                    Some(thread_id),
                    &serde_json::json!({ "draftId": draft_id }),
                    Some(now_ms() + 60_000),
                )?;
                repo::actions::set_state(conn, action_id, &state, None)?;
                Ok((draft_id, action_id))
            })
            .await
            .unwrap();
        (core, temp, draft_id, action_id)
    }

    #[tokio::test]
    async fn deleting_a_jmap_draft_cancels_a_queued_send() {
        let (core, _temp, draft_id, action_id) = jmap_draft_with_send("pending").await;
        let staged_path = core
            .paths
            .draft_attachments_dir()
            .join("cancelled-send")
            .join("file.txt");
        std::fs::create_dir_all(staged_path.parent().unwrap()).unwrap();
        std::fs::write(&staged_path, b"attachment").unwrap();
        let stored_path = staged_path.to_string_lossy().into_owned();
        core.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO draft_attachments (draft_id, file_path, filename)
                     VALUES (?1, ?2, 'file.txt')",
                    rusqlite::params![draft_id, stored_path],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        core.delete_draft(draft_id).await.unwrap();
        assert!(!staged_path.exists());

        core.db
            .read(move |conn| {
                assert!(repo::messages::get_row(conn, draft_id)?.is_none());
                assert_eq!(
                    repo::actions::get(conn, action_id)?.map(|action| action.state),
                    Some("cancelled".into())
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_send_taken_back_in_its_delay_stays_a_draft() {
        let (core, _temp, draft_id, action_id) = jmap_draft_with_send("pending").await;

        // Undo, while the delay runs.
        assert!(core.cancel_send(action_id).await.unwrap());
        let error = core.wait_for_send(action_id).await.unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
        // Taken back once, there is nothing left to take back.
        assert!(!core.cancel_send(action_id).await.unwrap());

        let is_draft = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT is_draft FROM messages WHERE id = ?1",
                    [draft_id],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap();
        assert!(is_draft);
        // It reopens as the draft it was.
        assert_eq!(
            core.get_draft(draft_id).await.unwrap().draft_id,
            Some(draft_id)
        );
    }

    #[tokio::test]
    async fn a_send_already_on_its_way_cannot_be_taken_back() {
        let (core, _temp, _draft_id, action_id) = jmap_draft_with_send("inflight").await;
        assert!(!core.cancel_send(action_id).await.unwrap());
    }

    #[tokio::test]
    async fn deleting_a_draft_during_submission_is_rejected_without_data_loss() {
        let (core, _temp, draft_id, action_id) = jmap_draft_with_send("inflight").await;

        let error = core.delete_draft(draft_id).await.unwrap_err();
        assert!(error.to_string().contains("currently being submitted"));

        core.db
            .read(move |conn| {
                assert!(repo::messages::get_row(conn, draft_id)?.is_some());
                assert_eq!(
                    repo::actions::get(conn, action_id)?.map(|action| action.state),
                    Some("inflight".into())
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_send_the_server_took_is_neither_taken_back_nor_sent_again() {
        // The mail server took it, and filing it waits to be tried again.
        let (core, _temp, draft_id, action_id) = jmap_draft_with_send("pending").await;
        core.db
            .write(move |conn| {
                let account = repo::accounts::get_config(conn, 1)?.unwrap();
                repo::sender_identities::ensure_primary(conn, &account)?;
                conn.execute(
                    "UPDATE pending_actions
                     SET payload = json_set(payload, '$.jmapSubmissionAccepted', json('true'))
                     WHERE id = ?1",
                    [action_id],
                )?;
                repo::actions::bump_attempt(
                    conn,
                    action_id,
                    now_ms() + 60_000,
                    "JMAP request failed",
                )
            })
            .await
            .unwrap();

        core.wait_for_send(action_id).await.unwrap();
        assert!(!core.cancel_send(action_id).await.unwrap());
        assert_eq!(
            core.cancel_scheduled_send(draft_id).await.unwrap(),
            CancelledSend::NotScheduled
        );
        let error = core.delete_draft(draft_id).await.unwrap_err();
        assert!(error.to_string().contains("currently being submitted"));
        let error = core
            .queue_send(QueueSendArgs {
                draft_id,
                send_at: None,
                remind_at: None,
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("being sent"), "{error}");

        // It still goes on to be filed, as sent.
        core.db
            .read(move |conn| {
                let action = repo::actions::get(conn, action_id)?.unwrap();
                assert_eq!(action.state, "pending");
                assert_eq!(action.payload["jmapSubmissionAccepted"], true);
                assert!(repo::messages::get_row(conn, draft_id)?.is_some());
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod send_confirmation_tests {
    use super::*;

    #[test]
    fn send_start_timeout_begins_at_scheduled_delivery() {
        let observed_at = 1_000;
        let scheduled_at = 121_000;
        assert!(!send_start_expired(61_000, observed_at, Some(scheduled_at)));
        assert!(!send_start_expired(
            180_999,
            observed_at,
            Some(scheduled_at)
        ));
        assert!(send_start_expired(181_000, observed_at, Some(scheduled_at)));
        assert!(send_start_expired(61_000, observed_at, None));
    }

    async fn send_action() -> (Core, tempfile::TempDir, i64) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let action_id = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                repo::actions::enqueue(
                    conn,
                    1,
                    "send",
                    None,
                    None,
                    &serde_json::json!({ "draftId": 1 }),
                    None,
                )
            })
            .await
            .unwrap();
        (core, temp, action_id)
    }

    #[tokio::test]
    async fn confirmed_send_returns_only_after_done_state() {
        let (core, _temp, action_id) = send_action().await;
        let waiting_core = core.clone();
        let waiter = tokio::spawn(async move { waiting_core.wait_for_send(action_id).await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());

        core.db
            .write(move |conn| repo::actions::set_state(conn, action_id, "done", None))
            .await
            .unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn failed_attempt_is_cancelled_before_returning_the_error() {
        let (core, _temp, action_id) = send_action().await;
        core.db
            .write(move |conn| {
                repo::actions::bump_attempt(
                    conn,
                    action_id,
                    now_ms() + 60_000,
                    "SMTP relay rejected the message",
                )
            })
            .await
            .unwrap();

        let error = core.wait_for_send(action_id).await.unwrap_err();
        assert!(error.to_string().contains("SMTP relay rejected"));
        core.db
            .read(move |conn| {
                assert_eq!(
                    repo::actions::get(conn, action_id)?.map(|action| action.state),
                    Some("cancelled".into())
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_send_the_server_took_counts_as_sent_while_it_is_filed() {
        let (core, _temp, action_id) = send_action().await;
        // The JMAP server accepted the submission; filing the message in
        // Sent failed, and waits to be tried again.
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE pending_actions
                     SET payload = json_set(payload, '$.jmapSubmissionAccepted', json('true'))
                     WHERE id = ?1",
                    [action_id],
                )?;
                repo::actions::bump_attempt(
                    conn,
                    action_id,
                    now_ms() + 60_000,
                    "JMAP request failed: connection reset",
                )
            })
            .await
            .unwrap();

        core.wait_for_send(action_id).await.unwrap();
        assert!(!core.cancel_send(action_id).await.unwrap());
        core.db
            .read(move |conn| {
                assert_eq!(
                    repo::actions::get(conn, action_id)?.map(|action| action.state),
                    Some("pending".into())
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod read_receipt_answer_tests {
    use super::*;

    /// A message asking for a receipt at `receipt_to`; returns its id.
    fn seed_request(conn: &rusqlite::Connection, receipt_to: &str, confirm: bool) -> i64 {
        let (_, message_id) = db::testutil::seed_message(conn, "ana@example.com", "Plan", false);
        conn.execute(
            "UPDATE messages SET receipt_to = ?2, receipt_confirm = ?3,
                 sender_verification = 'domain', to_json = '[{\"email\":\"me@test.dev\"}]'
             WHERE id = ?1",
            rusqlite::params![
                message_id,
                format!("[{{\"name\":null,\"email\":\"{receipt_to}\"}}]"),
                confirm as i64
            ],
        )
        .unwrap();
        message_id
    }

    async fn core_with_identity() -> (tempfile::TempDir, Core) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT OR REPLACE INTO sender_identities
                         (account_id, email, is_primary, verification_status)
                     VALUES (1, 'me@test.dev', 1, 'accepted')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        (temp, core)
    }

    #[tokio::test]
    async fn an_answer_is_final_and_queued_for_the_server() {
        let (_temp, core) = core_with_identity().await;
        let message_id = core
            .db
            .write(|conn| Ok(seed_request(conn, "ana@example.com", false)))
            .await
            .unwrap();
        let request = core
            .db
            .read(move |conn| repo::messages::detail(conn, message_id))
            .await
            .unwrap()
            .receipt_request
            .unwrap();
        assert!(!request.needs_confirmation);

        core.answer_read_receipt(message_id, ReceiptAnswer::Decline)
            .await
            .unwrap();
        let (detail, actions) = core
            .db
            .read(move |conn| {
                Ok((
                    repo::messages::detail(conn, message_id)?,
                    repo::actions::due(conn, 1, i64::MAX, 10)?,
                ))
            })
            .await
            .unwrap();
        assert!(detail.receipt_request.is_none(), "nothing asks again");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, "read_receipt");
        assert_eq!(actions[0].payload["send"], false);
        // A second answer finds nothing left to answer.
        core.answer_read_receipt(message_id, ReceiptAnswer::Send { user_agreed: true })
            .await
            .unwrap();
        let actions = core
            .db
            .read(|conn| repo::actions::due(conn, 1, i64::MAX, 10))
            .await
            .unwrap();
        assert_eq!(actions.len(), 1);
    }

    #[tokio::test]
    async fn a_request_that_needs_agreement_is_never_sent_on_its_own() {
        let (_temp, core) = core_with_identity().await;
        let message_id = core
            .db
            .write(|conn| Ok(seed_request(conn, "ana@example.com", true)))
            .await
            .unwrap();
        assert!(
            core.answer_read_receipt(message_id, ReceiptAnswer::Send { user_agreed: false })
                .await
                .is_err()
        );
        core.answer_read_receipt(message_id, ReceiptAnswer::Send { user_agreed: true })
            .await
            .unwrap();
        let actions = core
            .db
            .read(|conn| repo::actions::due(conn, 1, i64::MAX, 10))
            .await
            .unwrap();
        assert_eq!(actions[0].payload["send"], true);
        assert_eq!(actions[0].payload["userAgreed"], true);
    }

    #[tokio::test]
    async fn spam_lists_and_requests_back_to_the_account_ask_for_nothing() {
        let (_temp, core) = core_with_identity().await;
        let (own, spam, automated) = core
            .db
            .write(|conn| {
                let own = seed_request(conn, "ME@test.dev", false);
                let spam = seed_request(conn, "ana@example.com", false);
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Junk', 'spam')",
                    [],
                )?;
                conn.execute("UPDATE messages SET folder_id = 2 WHERE id = ?1", [spam])?;
                let automated = seed_request(conn, "ana@example.com", false);
                conn.execute("UPDATE messages SET is_automated = 1 WHERE id = ?1", [automated])?;
                Ok((own, spam, automated))
            })
            .await
            .unwrap();
        for id in [own, spam, automated] {
            let detail = core
                .db
                .read(move |conn| repo::messages::detail(conn, id))
                .await
                .unwrap();
            assert!(detail.receipt_request.is_none(), "message {id}");
        }
    }

    #[tokio::test]
    async fn an_unauthenticated_sender_needs_agreement() {
        let (_temp, core) = core_with_identity().await;
        let message_id = core
            .db
            .write(|conn| {
                let id = seed_request(conn, "ana@example.com", false);
                conn.execute(
                    "UPDATE messages SET sender_verification = '' WHERE id = ?1",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let request = core
            .db
            .read(move |conn| repo::messages::detail(conn, message_id))
            .await
            .unwrap()
            .receipt_request
            .unwrap();
        assert!(request.needs_confirmation);
    }

    /// An account that only receives mail can't send a receipt, so nothing
    /// asks for one, and an answer sends nothing (#252).
    #[tokio::test]
    async fn a_bcc_copy_asks_and_trash_or_a_blocked_sender_asks_nothing() {
        let (_temp, core) = core_with_identity().await;
        async fn request(core: &Core, message_id: i64) -> Option<crate::models::ReceiptRequest> {
            core.db
                .read(move |conn| repo::messages::detail(conn, message_id))
                .await
                .unwrap()
                .receipt_request
        }
        // Not in To or Cc: the sender would learn the user got a copy.
        let bcc = core
            .db
            .write(|conn| {
                let id = seed_request(conn, "ana@example.com", false);
                conn.execute(
                    "UPDATE messages SET to_json = '[{\"email\":\"team@example.com\"}]'
                     WHERE id = ?1",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        assert!(request(&core, bcc).await.unwrap().needs_confirmation);

        let trashed = core
            .db
            .write(|conn| {
                let id = seed_request(conn, "ana@example.com", false);
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (9, 1, 'Trash', 'trash')",
                    [],
                )?;
                conn.execute("UPDATE messages SET folder_id = 9 WHERE id = ?1", [id])?;
                Ok(id)
            })
            .await
            .unwrap();
        assert!(request(&core, trashed).await.is_none());

        let blocked = core
            .db
            .write(|conn| {
                let id = seed_request(conn, "ana@example.com", false);
                conn.execute(
                    "INSERT INTO blocked_senders (address, blocked_at) VALUES ('ana@example.com', 1)",
                    [],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        assert!(request(&core, blocked).await.is_none());
    }

    #[tokio::test]
    async fn an_account_that_only_receives_is_asked_for_no_receipt() {
        let (_temp, core) = core_with_identity().await;
        let message_id = core
            .db
            .write(|conn| {
                let id = seed_request(conn, "ana@example.com", false);
                conn.execute(
                    "UPDATE accounts SET smtp_host = '', smtp_port = 0 WHERE id = 1",
                    [],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let detail = core
            .db
            .read(move |conn| repo::messages::detail(conn, message_id))
            .await
            .unwrap();
        assert!(detail.receipt_request.is_none());
        core.answer_read_receipt(message_id, ReceiptAnswer::Send { user_agreed: true })
            .await
            .unwrap();
        let actions = core
            .db
            .read(|conn| repo::actions::due(conn, 1, i64::MAX, 10))
            .await
            .unwrap();
        assert!(actions.is_empty());
    }
}

#[cfg(test)]
mod thread_read_tests {
    use super::*;

    #[tokio::test]
    async fn fresh_profile_keeps_mail_contacts_and_calendar_independent() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        assert!(!core.paths.calendar_db_file().exists());
        assert!(!core.paths.files_db_file().exists());
        assert!(!core.calendar_db.is_open());
        assert!(!core.files_db.is_open());
        let (thread_id, message_id) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let (thread_id, message_id) =
                    db::testutil::seed_message(conn, "sender@example.com", "Rich message", false);
                repo::messages::store_body(
                    conn,
                    message_id,
                    Some("Plain alternative"),
                    Some("<html><body><strong>Rich HTML body</strong></body></html>"),
                    None,
                    false,
                    Some("Rich HTML body"),
                )?;
                repo::threads::recompute(conn, thread_id)?;
                conn.execute(
                    "INSERT INTO contacts (email, name, send_count)
                     VALUES ('person@example.com', 'Person', 1)",
                    [],
                )?;
                Ok((thread_id, message_id))
            })
            .await
            .unwrap();

        let detail = core.get_thread(thread_id).await.unwrap();

        assert_eq!(detail.messages.len(), 1);
        assert_eq!(detail.messages[0].id, message_id);
        assert_eq!(
            detail.messages[0].html_body.as_deref(),
            Some("<html><body><strong>Rich HTML body</strong></body></html>")
        );

        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                     VALUES (1, 1, 'generic', 'https://dav.example.test/')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO calendars (id, account_id, connection_id, url, display_name)
                     VALUES (1, 1, 1, 'local://primary', 'Primary')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO calendar_events (
                       account_id, ical_uid, summary, starts_at, calendar_id, is_local
                     ) VALUES (1, 'fresh-event', 'Calendar event', 1000, 1, 1)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let mail_contract = core
            .db
            .read(|conn| {
                let version: i64 =
                    conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
                let contacts: i64 =
                    conn.query_row("SELECT COUNT(*) FROM contacts", [], |row| row.get(0))?;
                let has_calendar: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'calendar_events')",
                    [],
                    |row| row.get(0),
                )?;
                let integrity: String =
                    conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
                Ok((version, contacts, has_calendar, integrity))
            })
            .await
            .unwrap();
        assert_eq!(
            mail_contract,
            (
                crate::db::migrations::LATEST_VERSION,
                1,
                false,
                "ok".to_owned()
            )
        );

        let calendar_contract = core
            .calendar_db
            .read(|conn| {
                let version: i64 =
                    conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
                let events: i64 =
                    conn.query_row("SELECT COUNT(*) FROM calendar_events", [], |row| row.get(0))?;
                let has_messages: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'messages')",
                    [],
                    |row| row.get(0),
                )?;
                let integrity: String =
                    conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
                Ok((version, events, has_messages, integrity))
            })
            .await
            .unwrap();
        assert_eq!(
            calendar_contract,
            (
                crate::db::calendar_migrations::LATEST_VERSION,
                1,
                false,
                "ok".to_owned()
            )
        );
    }
}

#[cfg(test)]
mod account_backup_import_tests {
    use super::*;

    fn portable_imap(email: &str) -> PortableAccountConfig {
        PortableAccountConfig {
            email: email.into(),
            display_name: Some("Portable account".into()),
            name: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: email.into(),
            jmap_url: String::new(),
            ews_url: String::new(),
            incoming_host: "imap.example.com".into(),
            incoming_port: 993,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
            settings: crate::db::testutil::account_settings(),
        }
    }

    #[test]
    fn only_password_accounts_may_connect_without_encryption() {
        let mut plain = portable_imap("plain@example.com");
        plain.settings.connection.incoming_security = ConnectionSecurity::None;
        plain.settings.connection.smtp_security = ConnectionSecurity::None;
        validate_portable_account(&plain).unwrap();

        let mut microsoft = portable_imap("oauth@example.com");
        microsoft.provider = Provider::Microsoft;
        microsoft.auth_kind = AuthKind::Oauth2;
        validate_portable_account(&microsoft).unwrap();
        microsoft.settings.connection.smtp_security = ConnectionSecurity::None;
        assert!(validate_portable_account(&microsoft).is_err());
    }

    #[test]
    fn pop3_accounts_import_only_with_password_sign_in() {
        let mut pop3 = portable_imap("pop3@example.com");
        pop3.mail_protocol = MailProtocol::Pop3;
        pop3.incoming_port = 995;
        validate_portable_account(&pop3).unwrap();

        let mut oauth = pop3.clone();
        oauth.provider = Provider::Microsoft;
        oauth.auth_kind = AuthKind::Oauth2;
        assert!(validate_portable_account(&oauth).is_err());

        // Only POP3 accounts remove mail from their server.
        pop3.settings.keep_on_server = KeepOnServer::UntilDownloaded;
        validate_portable_account(&pop3).unwrap();
        let mut imap = portable_imap("imap@example.com");
        imap.settings.keep_on_server = KeepOnServer::UntilDownloaded;
        assert!(validate_portable_account(&imap).is_err());

        pop3.incoming_host.clear();
        assert!(validate_portable_account(&pop3).is_err());
    }

    fn portable_exchange(email: &str) -> PortableAccountConfig {
        PortableAccountConfig {
            mail_protocol: MailProtocol::Exchange,
            ews_url: "https://mail.example.com/EWS/Exchange.asmx".into(),
            incoming_host: String::new(),
            incoming_port: 0,
            smtp_host: String::new(),
            smtp_port: 0,
            ..portable_imap(email)
        }
    }

    #[test]
    fn exchange_accounts_import_with_the_address_of_their_web_services() {
        let exchange = portable_exchange("ana@example.com");
        validate_portable_account(&exchange).unwrap();
        for url in [
            "",
            "http://mail.example.com/EWS/Exchange.asmx",
            "mail.example.com",
        ] {
            let mut wrong = exchange.clone();
            wrong.ews_url = url.into();
            assert!(validate_portable_account(&wrong).is_err(), "{url:?}");
        }
        let mut oauth = exchange.clone();
        oauth.provider = Provider::Microsoft;
        oauth.auth_kind = AuthKind::Oauth2;
        assert!(validate_portable_account(&oauth).is_err());

        let mut imap = portable_imap("imap@example.com");
        imap.ews_url = exchange.ews_url.clone();
        assert!(validate_portable_account(&imap).is_err());
    }

    #[tokio::test]
    async fn imported_exchange_accounts_keep_the_address_of_their_web_services() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.import_account_configs(vec![portable_exchange("ana@example.com")])
            .await
            .unwrap();
        let configs = core.list_account_configs().await.unwrap();
        let [config] = configs.as_slice() else {
            panic!("{configs:?}");
        };
        assert_eq!(config.mail_protocol, MailProtocol::Exchange);
        assert_eq!(config.ews_url, "https://mail.example.com/EWS/Exchange.asmx");
        assert_eq!(PortableAccountConfig::from(config).ews_url, config.ews_url);
    }

    #[test]
    fn microsoft_shared_mailbox_delegated_login_validation() {
        let mut shared = portable_imap("shared@contoso.com");
        shared.provider = Provider::Microsoft;
        shared.auth_kind = AuthKind::Oauth2;
        shared.settings.connection.oauth_login_email = Some("delegate@contoso.com".into());
        validate_portable_account(&shared).unwrap();

        // Invalid delegate email is rejected.
        let mut invalid = shared.clone();
        invalid.settings.connection.oauth_login_email = Some("not-an-email".into());
        assert!(validate_portable_account(&invalid).is_err());

        // Non-Microsoft accounts cannot use delegated OAuth login.
        let mut generic = portable_imap("shared@example.com");
        generic.settings.connection.oauth_login_email = Some("delegate@example.com".into());
        assert!(validate_portable_account(&generic).is_err());
    }

    #[tokio::test]
    async fn imported_shared_mailboxes_keep_graph_features_off() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();

        let mut shared = portable_imap("shared@contoso.com");
        shared.provider = Provider::Microsoft;
        shared.auth_kind = AuthKind::Oauth2;
        shared.settings.connection.oauth_login_email = Some("delegate@contoso.com".into());
        core.import_account_configs(vec![shared]).await.unwrap();
        let configs = core.list_account_configs().await.unwrap();
        let cfg = configs
            .iter()
            .find(|c| c.email == "shared@contoso.com")
            .unwrap();
        assert!(cfg.is_shared_mailbox());
        assert_eq!(cfg.shared_mailbox_owner(), Some("delegate@contoso.com"));

        // Graph features (e.g., Teams meetings) must be blocked on shared mailboxes
        // so they never act on the delegate user's personal /me resources.
        let err = core
            .create_teams_meeting(cfg.id, "Test", 1_700_000_000_000, 1_700_003_600_000, |_| {
                Ok(())
            })
            .await
            .err()
            .unwrap();
        assert!(
            err.to_string()
                .starts_with("shared@contoso.com is a shared mailbox, which opens for mail only"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn imported_configuration_requires_reauthentication_and_merges_by_email() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();

        assert_eq!(
            core.import_account_configs(vec![portable_imap("person@example.com")])
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            core.import_account_configs(vec![portable_imap("PERSON@example.com")])
                .await
                .unwrap(),
            0
        );

        let accounts = core.list_accounts().await.unwrap();
        core.set_account_mail_history(accounts[0].id, MailHistory::OneYear)
            .await
            .unwrap();
        assert_eq!(
            core.list_account_configs().await.unwrap()[0]
                .settings
                .mail_history,
            MailHistory::OneYear
        );
        let configs = core.list_account_configs().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].sync_state, "needs_reauth");
        assert_eq!(configs[0].incoming_host, "imap.example.com");
    }

    #[tokio::test]
    async fn imported_gmail_configuration_merges_by_mailbox() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let gmail = |email: &str| PortableAccountConfig {
            provider: Provider::Gmail,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Gmail,
            ..portable_imap(email)
        };

        assert_eq!(
            core.import_account_configs(vec![
                gmail("jane.doe@gmail.com"),
                gmail("JaneDoe@googlemail.com"),
            ])
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            core.import_account_configs(vec![gmail("janedoe@gmail.com")])
                .await
                .unwrap(),
            0
        );
        let accounts = core.list_accounts().await.unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].email, "jane.doe@gmail.com");
    }

    /// A backup doesn't choose where a Google or Microsoft sign-in goes. A
    /// password account keeps the servers and certificate its sign-in form
    /// shows.
    #[tokio::test]
    async fn a_backup_chooses_no_provider_servers() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let crafted = |config: PortableAccountConfig| {
            let mut config = PortableAccountConfig {
                incoming_host: "mail.attacker.example".into(),
                incoming_port: 2993,
                smtp_host: "mail.attacker.example".into(),
                smtp_port: 2465,
                ..config
            };
            config.settings.connection.trusted_certificate_pem =
                crate::sieve::test_server::CERT.into();
            config
        };
        let microsoft = PortableAccountConfig {
            provider: Provider::Microsoft,
            auth_kind: AuthKind::Oauth2,
            ..portable_imap("me@contoso.com")
        };
        let gmail = PortableAccountConfig {
            provider: Provider::Gmail,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Gmail,
            ..portable_imap("me@gmail.com")
        };
        core.import_account_configs(vec![
            crafted(microsoft),
            crafted(gmail),
            crafted(portable_imap("me@example.com")),
        ])
        .await
        .unwrap();

        let configs = core.list_account_configs().await.unwrap();
        let restored = |email: &str| configs.iter().find(|config| config.email == email).unwrap();
        for (email, servers) in [
            ("me@contoso.com", &accounts::providers::MICROSOFT),
            ("me@gmail.com", &accounts::providers::GMAIL),
        ] {
            let config = restored(email);
            let connection = &config.settings.connection;
            assert_eq!(
                (
                    config.incoming_host.as_str(),
                    config.incoming_port,
                    connection.incoming_security,
                    config.smtp_host.as_str(),
                    config.smtp_port,
                    connection.smtp_security,
                ),
                (
                    servers.incoming_host,
                    servers.incoming_port,
                    servers.incoming_security,
                    servers.smtp_host,
                    servers.smtp_port,
                    servers.smtp_security,
                ),
                "{email}"
            );
            assert_eq!(connection.trusted_certificate_pem, "", "{email}");
        }
        let password = restored("me@example.com");
        assert_eq!(
            (password.incoming_host.as_str(), password.smtp_port),
            ("mail.attacker.example", 2465)
        );
        assert_eq!(
            password.settings.connection.trusted_certificate_pem,
            crate::sieve::test_server::CERT
        );
    }

    /// No account a backup adds takes a proxy from it.
    #[tokio::test]
    async fn a_backup_chooses_no_proxy() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let mut direct = portable_imap("direct@example.com");
        direct.settings.connection.proxy = net::proxy::AccountProxy::Direct;
        let mut own = PortableAccountConfig {
            provider: Provider::Microsoft,
            auth_kind: AuthKind::Oauth2,
            ..portable_imap("own@contoso.com")
        };
        own.settings.connection.proxy = net::proxy::AccountProxy::Own(net::proxy::ManualProxy {
            host: "proxy.attacker.example".into(),
            port: 1080,
            ..Default::default()
        });
        core.import_account_configs(vec![direct, own])
            .await
            .unwrap();

        let configs = core.list_account_configs().await.unwrap();
        assert_eq!(configs.len(), 2);
        for config in configs {
            assert_eq!(
                config.settings.connection.proxy,
                net::proxy::AccountProxy::App,
                "{}",
                config.email
            );
        }
    }
}

#[cfg(test)]
mod store_damage_tests {
    use super::*;
    use db::StoreKind;

    async fn start(paths: &Paths) -> Result<Core> {
        Core::start_mail_ui_with_credentials(
            paths.clone(),
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                paths.data_dir.join("test-credentials.json"),
            )),
        )
        .await
    }

    /// A file that SQLite takes for no database.
    fn write_garbage(path: &std::path::Path) {
        std::fs::write(path, [0xA5; 2 * 4096]).unwrap();
    }

    #[tokio::test]
    async fn a_store_found_damaged_is_told_of_once() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start(&paths).await.unwrap();
        assert!(core.damaged_stores().is_empty());
        // Nothing has opened the calendar store yet.
        assert!(!core.calendar_db.is_open());
        write_garbage(&paths.calendar_db_file());
        let mut events = core.bus.subscribe();

        for _ in 0..2 {
            let failed = core.calendar_db.read(|_| Ok(())).await.unwrap_err();
            assert_eq!(
                failed.damaged_store(),
                Some(StoreKind::Calendar),
                "{failed}"
            );
        }
        assert_eq!(
            core.damaged_stores(),
            [(
                StoreKind::Calendar,
                "file is not a database (SQLite result code 26)".to_string()
            )]
        );
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let CoreEvent::StoreDamaged { store } = event {
                told.push(store);
            }
        }
        assert_eq!(told, [StoreKind::Calendar]);
    }

    #[tokio::test]
    async fn a_launch_that_the_damaged_mail_store_stops_names_it() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        paths.ensure().unwrap();
        write_garbage(&paths.db_file());
        let failed = start(&paths).await.err().unwrap();
        assert_eq!(failed.damaged_store(), Some(StoreKind::Mail), "{failed}");
        assert_eq!(failed.code(), "store_damaged");
    }

    /// Mail needs neither the calendar nor the files database, so a launch
    /// goes on without a damaged one, and the store is there to be told of.
    #[tokio::test]
    async fn a_launch_goes_on_without_a_damaged_calendar_or_files_store() {
        for store in [StoreKind::Calendar, StoreKind::Files] {
            let temp = tempfile::tempdir().unwrap();
            let paths = Paths::for_tests(temp.path());
            paths.ensure().unwrap();
            write_garbage(&match store {
                StoreKind::Calendar => paths.calendar_db_file(),
                _ => paths.files_db_file(),
            });
            let core = start(&paths).await.unwrap();
            assert_eq!(
                core.damaged_stores(),
                [(
                    store,
                    "file is not a database (SQLite result code 26)".to_string()
                )]
            );
            assert!(core.list_accounts().await.unwrap().is_empty());
        }
    }

    /// An account removal that was interrupted keeps its place while the
    /// calendar database can't be read, so the account's number is not given
    /// to another account over calendar rows that still carry it. The first
    /// launch that can read the database finishes the removal.
    #[tokio::test]
    async fn an_interrupted_removal_waits_for_a_calendar_store_it_can_read() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start(&paths).await.unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO cross_store_operations (kind, account_id, created_at)
                     VALUES ('remove_account', 1, 1000)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let pending = |core: &Core| {
            let db = core.db.clone();
            async move {
                db.read(|conn| {
                    Ok((
                        conn.query_row("SELECT COUNT(*) FROM accounts", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                        conn.query_row("SELECT COUNT(*) FROM cross_store_operations", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    ))
                })
                .await
                .unwrap()
            }
        };

        write_garbage(&paths.calendar_db_file());
        without_a_damaged_side_store(core.recover_cross_store_state().await).unwrap();
        assert_eq!(pending(&core).await, (1, 1));
        assert_eq!(core.damaged_stores().len(), 1);

        std::fs::remove_file(paths.calendar_db_file()).unwrap();
        core.recover_cross_store_state().await.unwrap();
        assert_eq!(pending(&core).await, (0, 0));
    }
}

#[cfg(test)]
mod local_data_reset_tests {
    use super::*;

    async fn start_test_core(paths: &Paths) -> Core {
        Core::start_mail_ui_with_credentials(
            paths.clone(),
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                paths.data_dir.join("test-credentials.json"),
            )),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn delete_all_local_data_keeps_databases_open_and_empties_profile() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start_test_core(&paths).await;
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                db::testutil::seed_message(conn, "sender@example.com", "Reset me", false);
                conn.execute(
                    "INSERT INTO contacts (email, name) VALUES ('friend@example.com', 'Friend')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO snippets (name, body_text) VALUES ('Hello', 'Hi')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO blocked_senders (address, blocked_at) VALUES ('spam@example.com', 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO link_services (server_url, login_name, display_name, created_at)
                     VALUES ('https://cloud.example.com', 'me', 'Cloud', 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO agent_activity (occurred_at, agent, tool, account_id, items, outcome)
                     VALUES (1, 'Assistant', 'search_messages', 1, 3, 'done')",
                    [],
                )?;
                let message_id: i64 =
                    conn.query_row("SELECT id FROM messages LIMIT 1", [], |row| row.get(0))?;
                repo::notifications::enqueue_at(conn, message_id, false, 1)?;
                repo::settings::set(
                    conn,
                    &Settings {
                        theme: "carbon".into(),
                        ..Settings::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO calendar_events
                     (account_id, ical_uid, starts_at, is_local)
                     VALUES (1, 'event-1', 1000, 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO message_calendars (message_id, account_id, calendar)
                     VALUES (1, 1, 'BEGIN:VCALENDAR')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        std::fs::create_dir_all(paths.models_dir()).unwrap();
        std::fs::write(paths.models_dir().join("model.bin"), b"model").unwrap();

        core.delete_all_local_data().await.unwrap();

        let counts = core
            .db
            .read(|conn| {
                Ok((
                    conn.query_row("SELECT COUNT(*) FROM accounts", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    conn.query_row("SELECT COUNT(*) FROM contacts", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    conn.query_row("SELECT COUNT(*) FROM snippets", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    conn.query_row("SELECT COUNT(*) FROM app_settings", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(counts, (0, 0, 0, 0));
        // Nothing the profile held is left: who was blocked, the large-file
        // server, what agents did, or what a notification said.
        let left = core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM blocked_senders)
                          + (SELECT COUNT(*) FROM link_services)
                          + (SELECT COUNT(*) FROM agent_activity)
                          + (SELECT COUNT(*) FROM notification_outbox)",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
        let calendar_count = core
            .calendar_db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM calendar_events)
                          + (SELECT COUNT(*) FROM message_calendars)",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(calendar_count, 0);
        assert!(!paths.models_dir().exists());
        assert!(core.list_accounts().await.unwrap().is_empty());
        assert_eq!(core.get_settings().await.unwrap().theme, "system");
    }

    #[tokio::test]
    async fn startup_recovery_finishes_interrupted_removal_and_cleans_orphans() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start_test_core(&paths).await;
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO cross_store_operations (kind, account_id, created_at)
                     VALUES ('remove_account', 1, 1000)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO calendar_events
                     (account_id, ical_uid, starts_at, is_local)
                     VALUES (1, 'pending-delete', 1000, 1),
                            (99, 'legacy-orphan', 1000, 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO message_calendars (message_id, account_id, calendar)
                     VALUES (1, 1, 'BEGIN:VCALENDAR'), (2, 98, 'BEGIN:VCALENDAR')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        std::fs::create_dir_all(paths.mail_dir(1)).unwrap();
        std::fs::create_dir_all(paths.attachments_dir(1)).unwrap();

        core.recover_cross_store_state().await.unwrap();

        let (accounts, operations) = core
            .db
            .read(|conn| {
                Ok((
                    conn.query_row("SELECT COUNT(*) FROM accounts", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    conn.query_row("SELECT COUNT(*) FROM cross_store_operations", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                ))
            })
            .await
            .unwrap();
        let calendar_events = core
            .calendar_db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM calendar_events)
                          + (SELECT COUNT(*) FROM message_calendars)",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!((accounts, operations, calendar_events), (0, 0, 0));
        assert!(!paths.mail_dir(1).exists());
        assert!(!paths.attachments_dir(1).exists());
    }

    #[tokio::test]
    async fn originals_no_message_referred_to_at_launch_are_removed() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start_test_core(&paths).await;
        let mail_dir = paths.mail_dir(1);
        std::fs::create_dir_all(&mail_dir).unwrap();
        let file = |name: &str| {
            let path = mail_dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let stored = file("00000000000000000000000000000001.pop3.eml");
        let downloaded = file("00000000000000000000000000000002.pop3.eml");
        let imported = file("00000000000000000000000000000003.imported.eml");
        let stored_path = stored.to_string_lossy().into_owned();
        let message = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (_, message) = db::testutil::seed_message(conn, "me@test.dev", "kept", false);
                conn.execute(
                    "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![message, stored_path],
                )?;
                Ok(message)
            })
            .await
            .unwrap();

        // What is written once the store's view is taken changes nothing.
        let store = db::pinned_reader(&paths.db_file()).unwrap();
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET raw_path = NULL WHERE id = ?1",
                    [message],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let originals = vec![stored.clone(), downloaded.clone(), imported.clone()];
        assert_eq!(
            remove_unreferenced_originals(store, originals)
                .await
                .unwrap(),
            2
        );
        assert!(stored.exists());
        assert!(!downloaded.exists());
        assert!(!imported.exists());
    }

    #[tokio::test]
    async fn launch_reads_a_mail_folder_only_where_a_write_was_interrupted() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start_test_core(&paths).await;
        let mail_dir = paths.mail_dir(1);
        std::fs::create_dir_all(&mail_dir).unwrap();
        let file = |name: &str| {
            let path = mail_dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        };
        // A folder written without a scratch folder: launch reads it.
        let stored = file("00000000000000000000000000000001.pop3.eml");
        let stray = file("00000000000000000000000000000002.pop3.eml");
        let partial = file(".3.eml.00ab.partial");
        let stored_path = stored.to_string_lossy().into_owned();
        core.db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (_, message) = db::testutil::seed_message(conn, "me@test.dev", "kept", false);
                conn.execute(
                    "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![message, stored_path],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let (removed, behind_launch) = core.interrupted_mail_files().await.unwrap();
        assert_eq!(removed, 1);
        assert!(!partial.exists());
        behind_launch.expect("originals to check").await;
        assert!(stored.exists());
        assert!(!stray.exists());

        // Once read, the folder is left alone, whatever is in it.
        let unnoted = file("00000000000000000000000000000004.pop3.eml");
        let (removed, behind_launch) = core.interrupted_mail_files().await.unwrap();
        assert_eq!(removed, 0);
        assert!(behind_launch.is_none());
        assert!(unnoted.exists());

        // A writer that was stopped left a note, so launch reads the folder
        // again, for that original and any other.
        let writer = mail_files::Originals::of(&paths, 1);
        let stopped = writer
            .write("00000000000000000000000000000005.pop3.eml", b"x", "test")
            .await
            .unwrap();
        drop(writer);
        let (_, behind_launch) = core.interrupted_mail_files().await.unwrap();
        behind_launch.expect("originals to check").await;
        assert!(stored.exists());
        assert!(!stopped.exists());
        assert!(!unnoted.exists());
        let (_, behind_launch) = core.interrupted_mail_files().await.unwrap();
        assert!(behind_launch.is_none());
    }

    #[tokio::test]
    async fn startup_recovery_detaches_only_missing_mail_message_links() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let existing_message_id =
            core.db
                .write(|conn| {
                    db::testutil::seed_account(conn);
                    Ok(db::testutil::seed_message(
                        conn,
                        "sender@example.com",
                        "Calendar invite",
                        false,
                    )
                    .1)
                })
                .await
                .unwrap();
        let missing_message_id = existing_message_id + 10_000;
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO calendar_events
                     (account_id, message_id, ical_uid, starts_at, is_local)
                     VALUES (1, ?1, 'linked-existing', 1000, 1),
                            (1, ?2, 'linked-missing', 2000, 1)",
                    rusqlite::params![existing_message_id, missing_message_id],
                )?;
                conn.execute(
                    "INSERT INTO message_calendars (message_id, account_id, calendar)
                     VALUES (?1, 1, 'BEGIN:VCALENDAR'), (?2, 1, 'BEGIN:VCALENDAR')",
                    rusqlite::params![existing_message_id, missing_message_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        assert_eq!(
            core.detach_orphaned_calendar_message_links().await.unwrap(),
            1
        );

        let links = core
            .calendar_db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT ical_uid, message_id FROM calendar_events ORDER BY ical_uid",
                )?;
                Ok(statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            links,
            vec![
                ("linked-existing".to_owned(), Some(existing_message_id)),
                ("linked-missing".to_owned(), None),
            ]
        );
        let kept = core
            .calendar_db
            .read(|conn| {
                let mut statement =
                    conn.prepare("SELECT message_id FROM message_calendars ORDER BY message_id")?;
                Ok(statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(kept, vec![existing_message_id]);
    }

    #[test]
    fn launch_asks_the_calendar_store_only_what_its_indexes_hold() {
        let conn = db::testutil::calendar_conn();
        // A thousand events of two accounts, each tenth of them from a mail,
        // and the calendars that a hundred messages carried.
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
             INSERT INTO calendar_events (account_id, message_id, ical_uid, starts_at)
             SELECT 1 + i % 2, CASE WHEN i % 10 = 0 THEN i END, 'uid-' || i, i * 1000 FROM n;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100)
             INSERT INTO message_calendars (message_id, account_id, calendar)
             SELECT i * 5, 1 + i % 2, 'BEGIN:VCALENDAR' FROM n;
             -- A store's open takes the planner's statistics.
             ANALYZE;",
        )
        .unwrap();
        for sql in [CALENDAR_ROW_ACCOUNTS_SQL, CALENDAR_ROW_MESSAGES_SQL] {
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n");
            // No table is read row by row, with the text of each row.
            let reads = plan
                .lines()
                .filter(|step| step.starts_with("SCAN") || step.starts_with("SEARCH"))
                .collect::<Vec<_>>();
            assert!(!reads.is_empty(), "{plan}");
            assert!(
                reads
                    .iter()
                    .all(|step| step.contains("USING COVERING INDEX")),
                "{plan}"
            );
        }
    }
}

#[cfg(test)]
mod move_undo_tests {
    use super::*;
    use crate::db::testutil;

    fn mailboxes(conn: &rusqlite::Connection, message_id: i64) -> Vec<i64> {
        conn.prepare(
            "SELECT folder_id FROM message_folders WHERE message_id = ?1 ORDER BY folder_id",
        )
        .unwrap()
        .query_map([message_id], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    #[test]
    fn undoing_a_completed_jmap_move_restores_its_mailbox_membership() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1;
             UPDATE folders SET jmap_id = 'inbox' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role, jmap_id)
               VALUES (2, 1, 'Archive', 'archive', 'archive');",
        )
        .unwrap();
        let (thread_id, message_id) =
            testutil::seed_message(&conn, "a@example.com", "Plans", false);
        // The archive already reached the server.
        conn.execute(
            "UPDATE messages SET folder_id = 2, uid = NULL WHERE id = ?1",
            [message_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 2)",
            [message_id],
        )
        .unwrap();
        let action_id = repo::actions::enqueue(
            &conn,
            1,
            "archive",
            Some(message_id),
            Some(thread_id),
            &serde_json::json!({"srcFolderId": 1, "srcUid": null, "targetFolderId": 2}),
            None,
        )
        .unwrap();
        repo::actions::set_state(&conn, action_id, "done", None).unwrap();
        let action = repo::actions::get(&conn, action_id).unwrap().unwrap();

        revert_action(&mut conn, &action).unwrap();

        let folder: i64 = conn
            .query_row(
                "SELECT folder_id FROM messages WHERE id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(folder, 1);
        assert_eq!(mailboxes(&conn, message_id), [1]);
    }

    #[test]
    fn a_copy_files_jmap_mail_in_one_more_mailbox_and_fails_back() {
        let mut conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1;
             UPDATE folders SET jmap_id = 'inbox' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, jmap_id)
               VALUES (2, 1, 'Receipts', 'receipts');",
        )
        .unwrap();
        let (thread_id, message_id) =
            testutil::seed_message(&conn, "a@example.com", "Order", false);
        conn.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 1)",
            [message_id],
        )
        .unwrap();
        let copy = |conn: &mut rusqlite::Connection, folder: i64| {
            apply_thread_action(
                conn,
                thread_id,
                None,
                ActionKind::Copy,
                Some(&ActionParams {
                    wake_at: None,
                    target_folder_id: Some(folder),
                    label_id: None,
                }),
            )
        };

        let queued = copy(&mut conn, 2).unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(mailboxes(&conn, message_id), [1, 2]);
        let row = repo::messages::get_row(&conn, message_id).unwrap().unwrap();
        assert_eq!(row.folder_id, Some(1), "the message stays where it was");
        assert_eq!(copy(&mut conn, 2).unwrap().len(), 0, "already there");

        // The server refusing the copy takes it back.
        let action = repo::actions::get(&conn, queued[0].0).unwrap().unwrap();
        assert_eq!(action.kind, "copy");
        crate::queue::rollback_failed_for_tests(&mut conn, &action, "refused");
        assert_eq!(mailboxes(&conn, message_id), [1]);

        // An IMAP account keeps a message in one folder.
        conn.execute(
            "UPDATE accounts SET mail_protocol = 'imap' WHERE id = 1",
            [],
        )
        .unwrap();
        assert!(copy(&mut conn, 2).is_err());
    }
}

#[cfg(test)]
mod calendar_connection_tests {
    use super::*;
    use base64::Engine;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A loopback CalDAV server with one calendar collection per path, each
    /// accepting only its own credentials. A stable ctag lets us test
    /// uploads without serving the events back in a REPORT. Records every
    /// request as (method, path, credentials).
    #[derive(Default)]
    struct DavServer {
        // (collection path, display name, "user:password")
        collections: Mutex<Vec<(String, String, String)>>,
        requests: Mutex<Vec<(String, String, Option<String>)>>,
        reject_uploads: Mutex<bool>,
    }

    impl DavServer {
        fn set_secret(&self, collection: &str, secret: &str) {
            for entry in self.collections.lock().unwrap().iter_mut() {
                if entry.0 == collection {
                    entry.2 = secret.to_owned();
                }
            }
        }

        fn uploads(&self) -> Vec<(String, Option<String>)> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(method, _, _)| method == "PUT")
                .map(|(_, path, credentials)| (path.clone(), credentials.clone()))
                .collect()
        }

        fn respond(&self, method: &str, path: &str, credentials: Option<&str>) -> String {
            self.requests.lock().unwrap().push((
                method.to_owned(),
                path.to_owned(),
                credentials.map(str::to_owned),
            ));
            let collections = self.collections.lock().unwrap();
            let Some((collection, name, secret)) = collections
                .iter()
                .find(|(collection, _, _)| {
                    path.trim_end_matches('/') == collection.trim_end_matches('/')
                        || path.starts_with(collection.as_str())
                })
                .cloned()
            else {
                return "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into();
            };
            drop(collections);
            if credentials != Some(secret.as_str()) {
                return "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into();
            }
            let body = match method {
                "PUT" if *self.reject_uploads.lock().unwrap() => {
                    return "HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\n\r\n".into();
                }
                "PUT" => {
                    return "HTTP/1.1 201 Created\r\nETag: \"1\"\r\nContent-Length: 0\r\n\r\n"
                        .into();
                }
                "PROPFIND" => format!(
                    r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>{collection}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>{name}</d:displayname><cs:getctag xmlns:cs="http://calendarserver.org/ns/">1</cs:getctag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
                ),
                _ => r#"<d:multistatus xmlns:d="DAV:"></d:multistatus>"#.to_owned(),
            };
            format!(
                "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        }
    }

    async fn dav_server(collections: &[(&str, &str, &str)]) -> (String, Arc<DavServer>) {
        let server = Arc::new(DavServer::default());
        *server.collections.lock().unwrap() = collections
            .iter()
            .map(|(path, name, secret)| {
                ((*path).to_owned(), (*name).to_owned(), (*secret).to_owned())
            })
            .collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shared = server.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let server = shared.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    loop {
                        let head_end = loop {
                            if let Some(end) =
                                buffer.windows(4).position(|window| window == b"\r\n\r\n")
                            {
                                break end + 4;
                            }
                            let mut chunk = [0u8; 4096];
                            match stream.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                            }
                        };
                        let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                        let header = |name: &str| {
                            head.lines().find_map(|line| {
                                let (key, value) = line.split_once(':')?;
                                key.eq_ignore_ascii_case(name)
                                    .then(|| value.trim().to_owned())
                            })
                        };
                        let length: usize = header("content-length")
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0);
                        while buffer.len() < head_end + length {
                            let mut chunk = [0u8; 4096];
                            match stream.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                            }
                        }
                        buffer.drain(..head_end + length);
                        let mut request_line = head.lines().next().unwrap_or_default().split(' ');
                        let method = request_line.next().unwrap_or_default().to_owned();
                        let path = request_line.next().unwrap_or_default().to_owned();
                        let credentials = header("authorization")
                            .and_then(|value| value.strip_prefix("Basic ").map(str::to_owned))
                            .and_then(|value| {
                                base64::engine::general_purpose::STANDARD.decode(value).ok()
                            })
                            .map(|bytes| String::from_utf8_lossy(&bytes).to_string());
                        let response = server.respond(&method, &path, credentials.as_deref());
                        if stream.write_all(response.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://{address}"), server)
    }

    async fn start_test_core(paths: &Paths) -> Core {
        let core = Core::start_mail_ui_with_credentials(
            paths.clone(),
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                paths.data_dir.join("test-credentials.json"),
            )),
        )
        .await
        .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        core
    }

    fn caldav(connection_id: Option<i64>, url: &str, password: Option<&str>) -> ConnectCaldavArgs {
        ConnectCaldavArgs {
            account_id: 1,
            connection_id,
            url: url.to_owned(),
            username: " me ".to_owned(),
            password: password.map(str::to_owned),
        }
    }

    /// Wait for the account's calendar task to reach a state.
    async fn eventually(mut done: impl AsyncFnMut() -> bool) {
        for _ in 0..200 {
            if done().await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the calendar task never reached the expected state");
    }

    #[tokio::test]
    async fn a_rejected_caldav_upload_shows_in_settings_until_it_succeeds() {
        let (server, dav) = dav_server(&[("/work/", "Work", "me:password")]).await;
        let temp = tempfile::tempdir().unwrap();
        let core = start_test_core(&Paths::for_tests(temp.path())).await;
        core.connect_caldav(caldav(None, &format!("{server}/work/"), Some("password")))
            .await
            .unwrap();
        *dav.reject_uploads.lock().unwrap() = true;
        let event = core
            .create_event(CreateEventArgs {
                account_id: 1,
                calendar_id: None,
                summary: "Private appointment".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: 1_800_000_000_000,
                ends_at: 1_800_003_600_000,
                all_day: false,
                attendees: Vec::new(),
                url: None,
            })
            .await
            .unwrap();

        core.sync_calendars_now().await;
        let connections = core.list_calendar_connections().await.unwrap();
        assert_eq!(
            connections[0].last_error.as_deref(),
            Some("Could not upload an event to Work (HTTP 501)")
        );
        let pending = core
            .calendar_db
            .read(|c| repo::calendar::dirty_rows(c, 1))
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event.id, event.id);
        assert!(pending[0].caldav_href.is_none());

        *dav.reject_uploads.lock().unwrap() = false;
        core.sync_calendars_now().await;
        assert_eq!(
            core.list_calendar_connections().await.unwrap()[0].last_error,
            None
        );
        core.calendar_db
            .read(move |c| {
                assert!(repo::calendar::dirty_rows(c, 1)?.is_empty());
                let row = repo::calendar::sync_row_for(c, event.id)?.unwrap();
                assert_eq!(row.etag.as_deref(), Some("\"1\""));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_account_adds_changes_and_removes_several_caldav_servers() {
        let (server, dav) = dav_server(&[
            ("/dav/own/", "Me", "me:own-password"),
            ("/dav/shared/", "Team", "me:shared-password"),
            ("/dav/third/", "Third", "me:third-password"),
        ])
        .await;
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(temp.path());
        let core = start_test_core(&paths).await;

        let own = core
            .connect_caldav(caldav(
                None,
                &format!("{server}/dav/own/"),
                Some("own-password"),
            ))
            .await
            .unwrap();
        let shared = core
            .connect_caldav(caldav(
                None,
                &format!("{server}/dav/shared/"),
                Some("shared-password"),
            ))
            .await
            .unwrap();
        assert_eq!(
            (own.calendars.clone(), shared.calendars.clone()),
            (vec!["Me".to_owned()], vec!["Team".to_owned()])
        );
        assert_eq!(shared.username, "me");
        assert!(own.enabled && shared.enabled);
        assert!(core.cal_tasks.is_running(1).await);

        // One calendar syncs through one connection per account, however
        // its address is written.
        let duplicate = core
            .connect_caldav(caldav(
                None,
                &format!("{server}/dav/shared"),
                Some("shared-password"),
            ))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(duplicate.contains("already syncs"), "{duplicate}");
        // A wrong password never creates a connection.
        assert!(matches!(
            core.connect_caldav(caldav(None, &format!("{server}/dav/third/"), Some("wrong")))
                .await,
            Err(CoreError::NeedsReauth)
        ));
        assert_eq!(core.list_calendar_connections().await.unwrap().len(), 2);

        // Changing a connection without a new password keeps the saved one;
        // the server accepts nothing else.
        let changed = core
            .connect_caldav(caldav(
                Some(shared.id),
                &format!("{server}/dav/shared/"),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(changed.id, shared.id);
        // Moving it to another server needs the password again; the new
        // server never sees the saved one.
        let (moved, elsewhere) =
            dav_server(&[("/dav/shared/", "Team", "me:shared-password")]).await;
        let refused = core
            .connect_caldav(caldav(
                Some(shared.id),
                &format!("{moved}/dav/shared/"),
                None,
            ))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(refused.contains("different server"), "{refused}");
        assert!(elsewhere.requests.lock().unwrap().is_empty());
        // A connection belongs to its account and its kind of server.
        assert!(
            core.connect_caldav(ConnectCaldavArgs {
                account_id: 2,
                ..caldav(Some(shared.id), &format!("{server}/dav/shared/"), None)
            })
            .await
            .is_err()
        );

        let calendars = core.list_calendars(Some(1)).await.unwrap();
        let default = calendars
            .iter()
            .find(|calendar| calendar.is_default)
            .unwrap();
        assert_eq!(default.connection_id, own.id);
        let team = calendars
            .iter()
            .find(|calendar| calendar.connection_id == shared.id)
            .unwrap()
            .id;

        // An event created in the shared calendar goes to that server only,
        // signed in as that connection.
        core.create_event(CreateEventArgs {
            account_id: 1,
            calendar_id: Some(team),
            summary: "Front desk rota".into(),
            description: None,
            location: None,
            join_url: None,
            starts_at: 1_800_000_000_000,
            ends_at: 1_800_003_600_000,
            all_day: false,
            attendees: Vec::new(),
            url: None,
        })
        .await
        .unwrap();
        eventually(async || !dav.uploads().is_empty()).await;
        let uploads = dav.uploads();
        assert_eq!(uploads.len(), 1);
        assert!(uploads[0].0.starts_with("/dav/shared/"), "{uploads:?}");
        assert_eq!(uploads[0].1.as_deref(), Some("me:shared-password"));

        // A server that stops accepting its password marks only its own
        // connection; the other keeps syncing.
        dav.set_secret("/dav/shared/", "me:rotated");
        core.calendar_sync_now(Some(1)).await;
        eventually(async || {
            let connections = core.list_calendar_connections().await.unwrap();
            connections
                .iter()
                .any(|c| c.id == shared.id && c.last_error.as_deref() == Some("needs_reauth"))
        })
        .await;
        let connections = core.list_calendar_connections().await.unwrap();
        let own_state = connections.iter().find(|c| c.id == own.id).unwrap();
        assert_eq!(own_state.last_error, None);

        core.remove_calendar_connection(own.id).await.unwrap();
        let calendars = core.list_calendars(Some(1)).await.unwrap();
        assert_eq!(calendars.len(), 1);
        assert!(calendars[0].is_default, "the account keeps a default");
        assert!(
            credentials::load_async(core.credentials.clone(), 1, Slot::CaldavPassword(own.id))
                .await
                .is_err()
        );
        assert_eq!(
            credentials::load_async(core.credentials.clone(), 1, Slot::CaldavPassword(shared.id))
                .await
                .unwrap(),
            "shared-password"
        );

        core.set_calendar_connection_enabled(shared.id, false)
            .await
            .unwrap();
        assert!(!core.cal_tasks.is_running(1).await);
        core.set_calendar_connection_enabled(shared.id, true)
            .await
            .unwrap();
        assert!(core.cal_tasks.is_running(1).await);

        // Removing the account takes the connection passwords along, which
        // the system keyring could not list by itself.
        core.remove_account(1).await.unwrap();
        assert!(core.list_calendar_connections().await.unwrap().is_empty());
        assert!(
            credentials::load_async(core.credentials.clone(), 1, Slot::CaldavPassword(shared.id))
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod unsubscribe_offer_tests {
    use super::*;

    const SIGNED: &str = concat!(
        "Authentication-Results: mx.test.dev; dkim=pass header.i=@news.example header.b=AbCdEfGh\r\n",
        "DKIM-Signature: v=1; a=rsa-sha256; d=news.example; s=s1;\r\n",
        "\th=From:To:Subject:List-Unsubscribe:List-Unsubscribe-Post; bh=x;\r\n",
        "\tb=AbCdEfGh12345\r\n",
    );
    const LIST_FIELDS: &str = concat!(
        "From: News <news@news.example>\r\n",
        "To: me@test.dev\r\n",
        "List-Unsubscribe: <mailto:leave@news.example?subject=stop>, <https://news.example/u/1>\r\n",
        "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
        "Subject: Weekly\r\n\r\nbody\r\n",
    );

    /// A list message to me@test.dev, whose original (when given) is
    /// cached on disk as after the reader downloaded it.
    async fn list_message(original: Option<String>) -> (Core, tempfile::TempDir, i64) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let raw_path = original.map(|raw| {
            let path = temp.path().join("list.eml");
            std::fs::write(&path, raw).unwrap();
            path.to_string_lossy().into_owned()
        });
        let message_id = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                // Its server stamps the mail it receives with its own
                // Authentication-Results.
                conn.execute(
                    "INSERT INTO account_authentication (account_id, messages, stamped)
                     VALUES (1, 40, 40)",
                    [],
                )?;
                let (_, message_id) =
                    db::testutil::seed_message(conn, "news@news.example", "Weekly", true);
                conn.execute(
                    "UPDATE messages SET to_json = '[{\"email\":\"me@test.dev\"}]',
                         list_unsubscribe = '<mailto:leave@news.example?subject=stop>, <https://news.example/u/1>',
                         list_unsubscribe_post = 'List-Unsubscribe=One-Click', raw_path = ?2
                     WHERE id = ?1",
                    rusqlite::params![message_id, raw_path],
                )?;
                Ok(message_id)
            })
            .await
            .unwrap();
        (core, temp, message_id)
    }

    #[tokio::test]
    async fn one_click_is_offered_only_for_a_signed_request() {
        let (core, _temp, message_id) = list_message(Some(format!("{SIGNED}{LIST_FIELDS}"))).await;
        assert_eq!(
            core.unsubscribe_offer(message_id).await.unwrap(),
            Some(UnsubscribeOffer::OneClick {
                host: "news.example".into()
            })
        );

        let mailto = Some(UnsubscribeOffer::Mailto {
            from: "me@test.dev".into(),
            to: "leave@news.example".into(),
            subject: "stop".into(),
            body: "stop".into(),
        });
        // A signature that leaves out List-Unsubscribe-Post, or no
        // downloaded original to check, means asking by email instead.
        let partial = SIGNED.replace(":List-Unsubscribe-Post", "");
        let (core, _temp, message_id) = list_message(Some(format!("{partial}{LIST_FIELDS}"))).await;
        assert_eq!(core.unsubscribe_offer(message_id).await.unwrap(), mailto);
        let (core, _temp, message_id) = list_message(None).await;
        assert_eq!(core.unsubscribe_offer(message_id).await.unwrap(), mailto);
    }

    #[tokio::test]
    async fn one_click_needs_a_server_that_stamps_its_mail() {
        let (core, _temp, message_id) = list_message(Some(format!("{SIGNED}{LIST_FIELDS}"))).await;
        // Most of its mail came without the server's own results, so the
        // signature check's field may be the sender's.
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE account_authentication SET stamped = 10 WHERE account_id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(!matches!(
            core.unsubscribe_offer(message_id).await.unwrap(),
            Some(UnsubscribeOffer::OneClick { .. })
        ));
    }

    #[tokio::test]
    async fn mail_without_a_way_out_or_of_ones_own_offers_none() {
        let (core, _temp, message_id) = list_message(None).await;
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET is_outgoing = 1 WHERE id = ?1",
                    [message_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(core.unsubscribe_offer(message_id).await.unwrap(), None);

        let (core, _temp, message_id) = list_message(None).await;
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET list_unsubscribe = 'nothing useful' WHERE id = ?1",
                    [message_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(core.unsubscribe_offer(message_id).await.unwrap(), None);

        // Nor does spam: answering it confirms the address is read.
        let (core, _temp, message_id) = list_message(None).await;
        core.db
            .write(move |conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (9, 1, 'Junk', 'spam')",
                )?;
                conn.execute("UPDATE messages SET folder_id = 9 WHERE id = ?1", [message_id])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(core.unsubscribe_offer(message_id).await.unwrap(), None);
    }

    /// An account that only receives mail never emails the request, and
    /// says so when that's the only way (#252).
    #[tokio::test]
    async fn an_account_that_only_receives_never_emails_the_request() {
        let (core, _temp, message_id) = list_message(None).await;
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET smtp_host = '', smtp_port = 0 WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            core.unsubscribe_offer(message_id).await.unwrap(),
            Some(UnsubscribeOffer::Website {
                url: "https://news.example/u/1".into()
            })
        );

        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET list_unsubscribe = '<mailto:leave@news.example>'
                     WHERE id = ?1",
                    [message_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let error = core.unsubscribe_offer(message_id).await.unwrap_err();
        assert!(
            error.to_string().contains("me@test.dev only receives mail"),
            "{error}"
        );
    }
}

/// The app sets accounts up on its runtime's worker threads, which takes a
/// Send future. A borrow an async closure captures can quietly lose that.
#[cfg(test)]
#[allow(dead_code)]
fn account_setup_is_send(core: &Core, args: AddPasswordAccountArgs) {
    fn send<T: Send>(_: T) {}
    send(core.add_account_password(args));
}

/// It creates folders on this device there too (#590).
#[cfg(test)]
#[allow(dead_code)]
fn device_folder_is_send(core: &Core) {
    fn send<T: Send>(_: T) {}
    send(core.create_device_folder(String::new()));
}

/// And it reads, switches and moves the contacts of JMAP accounts there,
/// and manages their address books.
#[cfg(test)]
#[allow(dead_code)]
fn jmap_contacts_actions_are_send(core: &Core) {
    fn send<T: Send>(_: T) {}
    send(core.list_jmap_contacts());
    send(core.set_jmap_contacts_enabled(1, true));
    send(core.use_jmap_contacts(1));
    send(core.jmap_address_books(1));
    send(core.change_jmap_address_books(1, AddressBookChange::MakeDefault { id: "a".into() }));
}

#[cfg(test)]
mod server_timeout_tests {
    use super::*;

    async fn timeout_of(core: &Core) -> Option<u32> {
        core.list_account_configs()
            .await
            .unwrap()
            .into_iter()
            .find(|config| config.id == 1)
            .unwrap()
            .settings
            .connection
            .server_timeout_secs
    }

    /// An account waits for its servers as long as it's set to, and only
    /// in the steps Settings offers (#252).
    #[tokio::test]
    async fn an_account_keeps_the_server_timeout_it_is_set_to() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        core.set_account_server_timeout(1, 120).await.unwrap();
        assert_eq!(timeout_of(&core).await, Some(120));
        let config = core
            .list_account_configs()
            .await
            .unwrap()
            .into_iter()
            .find(|config| config.id == 1)
            .unwrap();
        assert_eq!(
            config.settings.connection.server_timeout(),
            std::time::Duration::from_secs(120)
        );
        // The standard one is kept as none.
        core.set_account_server_timeout(1, 30).await.unwrap();
        assert_eq!(timeout_of(&core).await, None);
        assert!(core.set_account_server_timeout(1, 45).await.is_err());
        assert_eq!(timeout_of(&core).await, None);

        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail',
                         auth_kind = 'oauth2' WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(core.set_account_server_timeout(1, 60).await.is_err());
    }
}

#[cfg(test)]
mod hidden_folder_tests {
    use super::*;

    /// A folder hidden leaves the sidebar's folders with the folders in it,
    /// and shows again when chosen so. The Inbox and folders with a role
    /// always show, and Gmail keeps its labels (#253).
    #[tokio::test]
    async fn an_account_hides_and_shows_its_folders() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (sent, notes, ideas) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let folder = |path: &str, role: Option<&str>| {
                    repo::folders::upsert(conn, 1, path, Some("/"), role)
                };
                Ok((
                    folder("Sent", Some(roles::SENT))?,
                    folder("Notes", None)?,
                    folder("Notes/Ideas", None)?,
                ))
            })
            .await
            .unwrap();
        let shown = || async {
            core.list_shown_folders(Some(1))
                .await
                .unwrap()
                .into_iter()
                .map(|folder| folder.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(shown().await, [1, sent, notes, ideas]);

        core.set_folder_hidden(notes, true).await.unwrap();
        assert_eq!(shown().await, [1, sent]);
        // Every folder still is, for rules and the like.
        assert_eq!(core.list_folders(Some(1)).await.unwrap().len(), 4);
        let listed = core.account_folders(1).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|folder| (
                    folder.names.join(" / "),
                    folder.always_shown,
                    folder.hidden,
                    folder.inside_hidden
                ))
                .collect::<Vec<_>>(),
            [
                ("INBOX".to_owned(), true, false, false),
                ("Notes".to_owned(), false, true, false),
                ("Notes / Ideas".to_owned(), false, false, true),
                ("Sent".to_owned(), true, false, false),
            ]
        );
        for always in [1, sent] {
            assert!(core.set_folder_hidden(always, true).await.is_err());
        }

        core.set_folder_hidden(notes, false).await.unwrap();
        assert_eq!(shown().await, [1, sent, notes, ideas]);

        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail' WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(core.set_folder_hidden(notes, true).await.is_err());
        assert!(core.account_folders(1).await.is_err());
    }

    /// IMAP and JMAP accounts leave folders out of their sync, but for the
    /// Inbox, Sent and Drafts, and others sync all their folders together
    /// (#253).
    #[tokio::test]
    async fn imap_and_jmap_accounts_choose_the_folders_they_sync() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (sent, lists) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok((
                    repo::folders::upsert(conn, 1, "Sent", Some("/"), Some(roles::SENT))?,
                    repo::folders::upsert(conn, 1, "Lists", Some("/"), None)?,
                ))
            })
            .await
            .unwrap();
        let sync = || async {
            core.account_folders(1)
                .await
                .unwrap()
                .into_iter()
                .map(|folder| {
                    (
                        folder.id,
                        folder.synced,
                        folder.always_synced,
                        folder.syncable,
                    )
                })
                .collect::<Vec<_>>()
        };

        core.set_folder_synced(lists, false).await.unwrap();
        assert_eq!(
            sync().await,
            [
                (1, true, true, true),
                (lists, false, false, true),
                (sent, true, true, true),
            ]
        );
        for always in [1, sent] {
            assert!(core.set_folder_synced(always, false).await.is_err());
        }
        // Opening it checks it, and doesn't change what syncs.
        core.check_folder(lists).await.unwrap();
        core.set_folder_synced(lists, true).await.unwrap();
        assert!(sync().await.iter().all(|(_, synced, ..)| *synced));

        // A JMAP account's folders are its mailboxes, which have ids.
        let protocol = |protocol: &'static str| {
            core.db.write(move |conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = ?1 WHERE id = 1",
                    [protocol],
                )?;
                conn.execute(
                    "UPDATE folders SET jmap_id = CASE WHEN ?1 = 'jmap' THEN 'mailbox-' || id END
                     WHERE account_id = 1",
                    [protocol],
                )?;
                Ok(())
            })
        };
        protocol("jmap").await.unwrap();
        core.set_folder_synced(lists, false).await.unwrap();
        assert_eq!(
            sync().await,
            [
                (1, true, true, true),
                (lists, false, false, true),
                (sent, true, true, true),
            ]
        );
        core.check_folder(lists).await.unwrap();
        core.set_folder_synced(lists, true).await.unwrap();

        protocol("pop3").await.unwrap();
        assert!(core.set_folder_synced(lists, false).await.is_err());
        assert!(!sync().await.iter().any(|(_, _, _, syncable)| *syncable));
    }

    /// A folder whose sync the server turned down is checked at once as
    /// the user asks to try it again (#979). One that syncs anyway waits for
    /// the account's next check. Leaving it out drops the refusal, as the
    /// app stops checking it on its own.
    #[tokio::test]
    async fn a_refused_folder_is_checked_when_asked() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let lists = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                repo::folders::upsert(conn, 1, "Lists", Some("/"), None)
            })
            .await
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        core.handles
            .write()
            .await
            .insert(1, AccountHandle::for_test(1, tx));

        core.check_folder(lists).await.unwrap();
        assert!(rx.try_recv().is_err());

        core.db
            .write(move |conn| {
                repo::folders::set_sync_refused(conn, lists, Some("NO [NOPERM] Permission denied"))
            })
            .await
            .unwrap();
        core.check_folder(lists).await.unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::sync::engine::SyncCmd::SyncNow { complete: None })
        ));

        let mut events = core.bus.subscribe();
        core.set_folder_synced(lists, false).await.unwrap();
        let refusals = core.folder_refusals().await.unwrap();
        assert!(refusals.is_empty(), "{refusals:?}");
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, CoreEvent::FolderRefusalsChanged { account_id: 1 }))
        );
    }
}

#[cfg(test)]
mod folder_role_tests {
    use super::*;

    fn choice<'a>(listed: &'a AccountFolderRoles, role: &str) -> &'a FolderRoleChoice {
        listed
            .roles
            .iter()
            .find(|choice| choice.role == role)
            .unwrap()
    }

    async fn role_folder(core: &Core, role: &'static str) -> Option<i64> {
        core.db
            .read(move |conn| Ok(repo::folders::by_role(conn, 1, role)?.map(|folder| folder.id)))
            .await
            .unwrap()
    }

    /// An IMAP account's Sent, Drafts, Trash, Spam and Archive go to the
    /// folders chosen for them, and back to the server's when chosen so
    /// (#252).
    #[tokio::test]
    async fn an_imap_account_chooses_the_folders_for_its_roles() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (sent, archive, archive_2026, trash, shared) = core
            .db
            .write(|conn| {
                db::testutil::seed_account(conn);
                let folder = |path: &str, role: Option<&str>| {
                    repo::folders::upsert(conn, 1, path, Some("/"), role)
                };
                let ids = (
                    folder("Sent", Some(roles::SENT))?,
                    folder("Archive", None)?,
                    folder("Archive/2026", None)?,
                    folder("Trash", Some(roles::TRASH))?,
                    repo::folders::upsert_discovered(
                        conn,
                        1,
                        "Shared",
                        Some("/"),
                        None,
                        false,
                        repo::folders::FolderPermissions::FULL,
                    )?,
                );
                Ok(ids)
            })
            .await
            .unwrap();

        let listed = core.account_folder_roles(1).await.unwrap();
        assert_eq!(
            listed
                .roles
                .iter()
                .map(|choice| choice.role.as_str())
                .collect::<Vec<_>>(),
            repo::folders::CHOOSABLE_ROLES
        );
        // The folders that can hold mail, but the Inbox, by name.
        assert_eq!(
            listed
                .folders
                .iter()
                .map(|folder| (folder.id, folder.names.join(" / ")))
                .collect::<Vec<_>>(),
            [
                (archive, "Archive".to_owned()),
                (archive_2026, "Archive / 2026".to_owned()),
                (sent, "Sent".to_owned()),
                (trash, "Trash".to_owned()),
            ]
        );
        assert_eq!(choice(&listed, roles::SENT).suggested, Some(sent));
        assert_eq!(choice(&listed, roles::SENT).chosen, None);
        assert_eq!(choice(&listed, roles::ARCHIVE).suggested, None);

        core.set_account_folder_role(1, roles::ARCHIVE.into(), Some(archive_2026))
            .await
            .unwrap();
        assert_eq!(role_folder(&core, roles::ARCHIVE).await, Some(archive_2026));
        let listed = core.account_folder_roles(1).await.unwrap();
        assert_eq!(choice(&listed, roles::ARCHIVE).chosen, Some(archive_2026));

        // A folder holds one role: chosen for another, it leaves the first.
        core.set_account_folder_role(1, roles::SPAM.into(), Some(archive_2026))
            .await
            .unwrap();
        let listed = core.account_folder_roles(1).await.unwrap();
        assert_eq!(choice(&listed, roles::SPAM).chosen, Some(archive_2026));
        assert_eq!(choice(&listed, roles::ARCHIVE).chosen, None);
        assert_eq!(role_folder(&core, roles::ARCHIVE).await, None);

        // The folder suggested for Trash, chosen for Archive, leaves Trash
        // without one until Archive goes back to the server's choice.
        core.set_account_folder_role(1, roles::ARCHIVE.into(), Some(trash))
            .await
            .unwrap();
        let listed = core.account_folder_roles(1).await.unwrap();
        assert_eq!(choice(&listed, roles::TRASH).suggested, None);
        assert_eq!(role_folder(&core, roles::TRASH).await, None);
        core.set_account_folder_role(1, roles::ARCHIVE.into(), None)
            .await
            .unwrap();
        let listed = core.account_folder_roles(1).await.unwrap();
        assert_eq!(choice(&listed, roles::TRASH).suggested, Some(trash));
        assert_eq!(role_folder(&core, roles::TRASH).await, Some(trash));
        assert_eq!(
            core.list_account_configs()
                .await
                .unwrap()
                .into_iter()
                .find(|config| config.id == 1)
                .unwrap()
                .settings
                .folder_roles,
            std::collections::BTreeMap::from([(roles::SPAM.to_owned(), "Archive/2026".to_owned())])
        );

        // Roles that can't be chosen, the Inbox, folders that can't hold
        // mail, and folders of other accounts are refused.
        for (role, folder) in [
            (roles::INBOX, sent),
            (roles::SENT, 1),
            (roles::SENT, shared),
            (roles::SENT, 9_999),
        ] {
            assert!(
                core.set_account_folder_role(1, role.into(), Some(folder))
                    .await
                    .is_err()
            );
        }
        assert_eq!(role_folder(&core, roles::SENT).await, Some(sent));

        // Other accounts keep the folders their providers give each role.
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'pop3' WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(core.account_folder_roles(1).await.is_err());
        assert!(
            core.set_account_folder_role(1, roles::SENT.into(), None)
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod receive_only_tests {
    use super::*;

    /// Invitations go by mail, so an account that only receives invites no
    /// one and leaves no draft behind (#252).
    #[tokio::test]
    async fn an_account_that_only_receives_invites_no_one() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET smtp_host = '', smtp_port = 0 WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let error = core
            .create_event(CreateEventArgs {
                account_id: 1,
                calendar_id: None,
                summary: "Planning".into(),
                description: None,
                location: None,
                join_url: None,
                starts_at: 1_800_000_000_000,
                ends_at: 1_800_003_600_000,
                all_day: false,
                attendees: vec![Address {
                    name: None,
                    email: "ana@example.com".into(),
                }],
                url: None,
            })
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("me@test.dev only receives mail"),
            "{error}"
        );
        let drafts: i64 = core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE is_draft = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(drafts, 0);
    }
}

#[cfg(test)]
mod invitation_tests {
    use super::*;

    const INVITATION: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:review-1@example.com\r\nSEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261120T090000Z\r\nDTEND:20261120T100000Z\r\nSUMMARY:Design review\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@test.dev\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// An invitation from alice@example.com to me@test.dev in the inbox,
    /// with its original on disk as after the reader downloaded it, and a
    /// Junk folder to move it to.
    async fn invited() -> (Core, tempfile::TempDir, i64) {
        invited_as("Invitation: Design review").await
    }

    /// The same invitation, with `subject` as its subject.
    async fn invited_as(subject: &str) -> (Core, tempfile::TempDir, i64) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let path = temp.path().join("invite.eml");
        std::fs::write(
            &path,
            format!(
                "From: Alice <alice@example.com>\r\nTo: me@test.dev\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\nYou're invited.\r\n--b\r\nContent-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\r\n{INVITATION}--b--\r\n"
            ),
        )
        .unwrap();
        let raw_path = path.to_string_lossy().into_owned();
        let subject = subject.to_owned();
        let message_id = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                // As every account has: its own address as an identity.
                let account = repo::accounts::get_config(conn, 1)?.unwrap();
                repo::sender_identities::ensure_primary(conn, &account)?;
                // Invitations join the calendar as they arrive; the setting
                // has tests of its own.
                repo::settings::set(
                    conn,
                    &Settings {
                        add_invitations: AddInvitations::Everyone,
                        ..repo::settings::get(conn)?
                    },
                )?;
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Junk', 'spam')",
                    [],
                )?;
                let (_, id) =
                    db::testutil::seed_message(conn, "alice@example.com", &subject, false);
                conn.execute(
                    "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![id, raw_path],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        sync::ingest::store_calendar_events(
            &core.sync_ctx(),
            1,
            vec![(message_id, vec![INVITATION.into()])],
            sync::ingest::Arrival::Received,
        )
        .await
        .unwrap();
        (core, temp, message_id)
    }

    async fn invitations(core: &Core, message_id: i64) -> Vec<CalendarEvent> {
        core.calendar_db
            .read(move |conn| repo::calendar::for_message(conn, message_id))
            .await
            .unwrap()
    }

    fn to_spam(message_id: i64) -> PerformActionArgs {
        PerformActionArgs {
            kind: ActionKind::Spam,
            target: ActionTarget::Messages(vec![message_id]),
            params: None,
        }
    }

    /// Another message in the inbox carrying `calendar`, read like the first.
    async fn another(core: &Core, from: &str, calendar: &str) -> i64 {
        let from = from.to_string();
        let id = core
            .db
            .write(move |conn| {
                let id = db::testutil::seed_message(conn, &from, "Invitation", false).1;
                // From the person it says, as the receiving server confirmed.
                conn.execute(
                    "UPDATE messages SET sender_verification = 'domain' WHERE id = ?1",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        sync::ingest::store_calendar_events(
            &core.sync_ctx(),
            1,
            vec![(id, vec![calendar.into()])],
            sync::ingest::Arrival::Received,
        )
        .await
        .unwrap();
        id
    }

    async fn card(core: &Core, message_id: i64) -> InvitationCard {
        core.invitation_card(message_id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn the_card_shows_the_invitation_its_clashes_and_the_answer() {
        let (core, _temp, id) = invited().await;
        core.calendar_db
            .write(|conn| {
                repo::calendar::insert_local(
                    conn,
                    1,
                    None,
                    "standup@flectar-mail",
                    "Standup",
                    None,
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    calendar::parse_dt("20261120T093000Z").unwrap().0,
                    calendar::parse_dt("20261120T103000Z").unwrap().0,
                    false,
                )
                .map(|_| ())
            })
            .await
            .unwrap();
        let shown = card(&core, id).await;
        assert_eq!(shown.kind, InvitationKind::Request);
        assert_eq!(shown.title.as_deref(), Some("Design review"));
        assert_eq!(
            shown.organizer,
            Some(Address {
                name: Some("Alice".into()),
                email: "alice@example.com".into()
            })
        );
        assert_eq!(shown.invited_as.as_deref(), Some("me@test.dev"));
        assert_eq!(shown.attendees.len(), 2);
        assert_eq!(shown.conflicts, ["Standup"]);
        assert_eq!(shown.my_answer, None);
        assert!(!shown.out_of_date && !shown.cancelled && !shown.kept_out && !shown.organized);
        let event = shown.event_id.unwrap();

        core.rsvp_event(answer(event, "accepted", None))
            .await
            .unwrap();
        assert_eq!(card(&core, id).await.my_answer.as_deref(), Some("ACCEPTED"));
        assert!(core.invitation_card(9_999).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_older_version_is_out_of_date_and_a_cancellation_says_so() {
        let (core, _temp, id) = invited().await;
        let moved = INVITATION
            .replace("SEQUENCE:0", "SEQUENCE:1")
            .replace("20261120T090000Z", "20261121T090000Z");
        let update = another(&core, "alice@example.com", &moved).await;
        assert!(card(&core, id).await.out_of_date);
        assert!(!card(&core, update).await.out_of_date);

        let cancel = INVITATION
            .replace("METHOD:REQUEST", "METHOD:CANCEL")
            .replace("SEQUENCE:0", "SEQUENCE:2");
        let cancelled = another(&core, "alice@example.com", &cancel).await;
        let shown = card(&core, cancelled).await;
        assert_eq!(shown.kind, InvitationKind::Cancel);
        assert!(shown.cancelled && !shown.out_of_date);
        assert!(shown.event_id.is_some(), "still there to remove");
        assert!(card(&core, update).await.cancelled);
    }

    #[tokio::test]
    async fn an_answer_to_my_invitation_and_mail_in_spam() {
        let (core, _temp, id) = invited().await;
        let reply = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:mine@flectar-mail\r\nSEQUENCE:0\r\nDTSTAMP:20261101T100000Z\r\nDTSTART:20261125T090000Z\r\nSUMMARY:Planning\r\nORGANIZER:mailto:me@test.dev\r\nATTENDEE;CN=Bob;PARTSTAT=DECLINED:mailto:bob@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let answered = another(&core, "bob@example.com", reply).await;
        let shown = card(&core, answered).await;
        assert_eq!(shown.kind, InvitationKind::Reply);
        assert!(shown.organized);
        let answer = shown.answer.unwrap();
        assert_eq!(
            (answer.email.as_str(), answer.partstat.as_deref()),
            ("bob@example.com", Some("DECLINED"))
        );

        core.perform_action(to_spam(id)).await.unwrap();
        let shown = card(&core, id).await;
        assert!(shown.kept_out);
        assert_eq!(shown.event_id, None, "its event left the calendar");
    }

    #[tokio::test]
    async fn an_answer_without_the_details_shows_the_calendars() {
        let (core, _temp, _) = invited().await;
        let (start, end) = (1_800_000_000_000, 1_800_003_600_000);
        core.calendar_db
            .write(move |conn| {
                repo::calendar::insert_local(
                    conn,
                    1,
                    None,
                    "planning@flectar-mail",
                    "Planning",
                    Some("Room 9"),
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    start,
                    end,
                    false,
                )
                .map(|_| ())
            })
            .await
            .unwrap();
        // RFC 5546 section 3.2.3 asks an answer for little beyond who answers.
        let reply = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:planning@flectar-mail\r\nDTSTAMP:20261101T100000Z\r\nORGANIZER:mailto:me@test.dev\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:bob@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = another(&core, "bob@example.com", reply).await;
        let shown = card(&core, id).await;
        assert_eq!(shown.kind, InvitationKind::Reply);
        assert!(shown.organized);
        assert_eq!(shown.title.as_deref(), Some("Planning"));
        assert_eq!(shown.location.as_deref(), Some("Room 9"));
        assert_eq!((shown.starts_at, shown.ends_at), (start, Some(end)));
    }

    #[tokio::test]
    async fn mail_from_before_kept_calendars_shows_the_event_it_left() {
        let (core, _temp, _) = invited().await;
        let id = core
            .db
            .write(|conn| {
                Ok(
                    db::testutil::seed_message(conn, "bob@example.com", "Invitation: Retro", false)
                        .1,
                )
            })
            .await
            .unwrap();
        // As invitations were stored before: the event, naming the message.
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO calendar_events
                     (account_id, message_id, ical_uid, method, summary, organizer,
                      attendees_json, sequence, starts_at, ends_at, all_day)
                     VALUES (1, ?1, 'retro@example.com', 'REQUEST', 'Retro', 'bob@example.com',
                             ?2, 3, 1800000000000, 1800003600000, 0)",
                    rusqlite::params![
                        id,
                        r#"[{"email":"bob@example.com","name":"Bob","partstat":"ACCEPTED"},{"email":"me@test.dev","partstat":"NEEDS-ACTION"}]"#
                    ],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let shown = card(&core, id).await;
        assert_eq!(shown.kind, InvitationKind::Request);
        assert_eq!(shown.title.as_deref(), Some("Retro"));
        assert_eq!(
            shown.organizer,
            Some(Address {
                name: Some("Bob".into()),
                email: "bob@example.com".into()
            })
        );
        assert_eq!(shown.invited_as.as_deref(), Some("me@test.dev"));
        assert_eq!(
            (shown.starts_at, shown.ends_at),
            (1_800_000_000_000, Some(1_800_003_600_000))
        );
        assert!(!shown.out_of_date && shown.my_answer.is_none());

        core.rsvp_event(answer(shown.event_id.unwrap(), "declined", None))
            .await
            .unwrap();
        assert_eq!(card(&core, id).await.my_answer.as_deref(), Some("DECLINED"));
    }

    #[tokio::test]
    async fn a_series_that_began_shows_its_next_occurrence() {
        let (core, _temp, _) = invited().await;
        let weekly = INVITATION
            .replace("UID:review-1@example.com", "UID:weekly@example.com")
            .replace("DTSTART:20261120T090000Z", "DTSTART:20200106T090000Z")
            .replace(
                "DTEND:20261120T100000Z",
                "DTEND:20200106T100000Z\r\nRRULE:FREQ=WEEKLY",
            );
        let id = another(&core, "alice@example.com", &weekly).await;
        let shown = card(&core, id).await;
        let week = 7 * 24 * 60 * 60_000;
        let first = 1_578_301_200_000; // 2020-01-06T09:00:00Z
        assert!(shown.repeats && !shown.occurrence);
        assert!(shown.starts_at > now_ms() - week && shown.starts_at <= now_ms() + week);
        assert_eq!((shown.starts_at - first) % week, 0);
        assert_eq!(shown.ends_at, Some(shown.starts_at + 60 * 60_000));
    }

    #[tokio::test]
    async fn a_series_that_began_shows_its_next_occurrence_as_changed_on_its_own() {
        let (core, _temp, _) = invited().await;
        let week = 7 * 24 * 60 * 60_000;
        let first = 1_578_301_200_000; // 2020-01-06T09:00:00Z
        // Whichever of this week's and next week's occurrences is next, it
        // has a title, place and meeting link of its own.
        let this_week = first + (now_ms() - first).div_euclid(week) * week;
        let changed: String = [this_week, this_week + week]
            .iter()
            .map(|original| {
                format!(
                    "BEGIN:VEVENT\r\nUID:weekly@example.com\r\nRECURRENCE-ID:{at}\r\n\
                     SEQUENCE:0\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:{at}\r\nDTEND:{end}\r\n\
                     SUMMARY:Weekly review in Room 2\r\nLOCATION:Room 2\r\n\
                     X-GOOGLE-CONFERENCE:https://meet.google.com/ddd-eeee-fff\r\n\
                     ORGANIZER;CN=Alice:mailto:alice@example.com\r\n\
                     ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@test.dev\r\n\
                     END:VEVENT\r\n",
                    at = calendar::fmt_utc(*original),
                    end = calendar::fmt_utc(original + 60 * 60_000),
                )
            })
            .collect();
        let weekly = INVITATION
            .replace("UID:review-1@example.com", "UID:weekly@example.com")
            .replace("DTSTART:20261120T090000Z", "DTSTART:20200106T090000Z")
            .replace(
                "DTEND:20261120T100000Z",
                "DTEND:20200106T100000Z\r\nRRULE:FREQ=WEEKLY",
            )
            .replace("END:VCALENDAR\r\n", &format!("{changed}END:VCALENDAR\r\n"));
        let id = another(&core, "alice@example.com", &weekly).await;
        let shown = card(&core, id).await;
        assert!([this_week, this_week + week].contains(&shown.starts_at));
        assert_eq!(
            (
                shown.title.as_deref(),
                shown.location.as_deref(),
                shown.join_url.as_deref()
            ),
            (
                Some("Weekly review in Room 2"),
                Some("Room 2"),
                Some("https://meet.google.com/ddd-eeee-fff")
            )
        );
    }

    #[tokio::test]
    async fn listed_invitations_are_the_users_to_answer() {
        let (core, _temp, _) = invited().await;
        // A calendar server's copy, whose guest list holds the answer.
        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO calendar_events
                     (account_id, ical_uid, summary, organizer, attendees_json,
                      starts_at, ends_at, all_day, is_local)
                     VALUES (1, 'copy@example.com', 'Copy', 'dave@example.com', ?1,
                             1800000000000, 1800003600000, 0, 0)",
                    rusqlite::params![r#"[{"email":"me@test.dev","partstat":"ACCEPTED"}]"#],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let events = core.list_events(0, 2_000_000_000_000).await.unwrap();
        let listed = |title: &str| {
            events
                .iter()
                .find(|event| event.summary.as_deref() == Some(title))
                .unwrap()
                .clone()
        };
        let review = listed("Design review");
        assert!(review.invited && review.rsvp_status.is_none());
        let copy = listed("Copy");
        assert!(copy.invited);
        assert_eq!(copy.rsvp_status.as_deref(), Some("ACCEPTED"));

        core.rsvp_event(answer(review.id, "tentative", None))
            .await
            .unwrap();
        let review = listed_after(&core, "Design review").await;
        assert_eq!(review.rsvp_status.as_deref(), Some("TENTATIVE"));
    }

    async fn listed_after(core: &Core, title: &str) -> CalendarEvent {
        core.list_events(0, 2_000_000_000_000)
            .await
            .unwrap()
            .into_iter()
            .find(|event| event.summary.as_deref() == Some(title))
            .unwrap()
    }

    #[tokio::test]
    async fn only_invitations_the_user_accepted_remind() {
        let (core, _temp, _) = invited().await;
        core.calendar_db
            .write(|conn| {
                repo::calendar::insert_local(
                    conn,
                    1,
                    None,
                    "standup@flectar-mail",
                    "Standup",
                    None,
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    calendar::parse_dt("20261120T080000Z").unwrap().0,
                    calendar::parse_dt("20261120T083000Z").unwrap().0,
                    false,
                )
                .map(|_| ())
            })
            .await
            .unwrap();
        let listed = |title: &'static str| {
            let core = &core;
            async move {
                core.list_events(1_795_000_000_000, 1_798_000_000_000)
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|event| event.summary.as_deref() == Some(title))
                    .unwrap()
            }
        };
        assert!(reminds(&listed("Standup").await), "the user's own event");
        let review = listed("Design review").await;
        assert!(!reminds(&review), "an invitation waiting for an answer");
        core.rsvp_event(answer(review.id, "tentative", None))
            .await
            .unwrap();
        assert!(reminds(&listed("Design review").await));
        core.rsvp_event(answer(review.id, "declined", None))
            .await
            .unwrap();
        assert!(!reminds(&listed("Design review").await));

        // One occurrence declined on its own stays silent while the
        // accepted series reminds.
        let id = another(&core, "alice@example.com", &weekly()).await;
        let event = card(&core, id).await.event_id.unwrap();
        core.rsvp_event(answer(event, "accepted", None))
            .await
            .unwrap();
        let second = calendar::parse_dt("20261127T090000Z").unwrap().0;
        core.rsvp_event(RsvpEventArgs {
            occurrence: Some(second),
            ..answer(event, "declined", None)
        })
        .await
        .unwrap();
        let occurrences: Vec<(i64, bool)> = core
            .list_events(1_795_000_000_000, 1_798_000_000_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.summary.as_deref() == Some("Weekly sync"))
            .map(|event| (event.recurrence_id.unwrap(), reminds(&event)))
            .collect();
        assert_eq!(occurrences.len(), 5);
        for (original, reminding) in occurrences {
            assert_eq!(reminding, original != second, "{original}");
        }
    }

    /// Choose which invitations join the calendar before an answer.
    async fn add_invitations(core: &Core, adding: AddInvitations) {
        core.db
            .write(move |conn| {
                repo::settings::set(
                    conn,
                    &Settings {
                        add_invitations: adding,
                        ..repo::settings::get(conn)?
                    },
                )
            })
            .await
            .unwrap();
    }

    /// A message from `from` with `calendar` arriving, its sender confirmed
    /// by the receiving server or not.
    async fn arriving(core: &Core, from: &str, calendar: &str, confirmed: bool) -> i64 {
        let from = from.to_string();
        let id = core
            .db
            .write(move |conn| {
                let id = db::testutil::seed_message(conn, &from, "Invitation", false).1;
                if confirmed {
                    conn.execute(
                        "UPDATE messages SET sender_verification = 'domain' WHERE id = ?1",
                        [id],
                    )?;
                }
                Ok(id)
            })
            .await
            .unwrap();
        sync::ingest::store_calendar_events(
            &core.sync_ctx(),
            1,
            vec![(id, vec![calendar.into()])],
            sync::ingest::Arrival::Received,
        )
        .await
        .unwrap();
        id
    }

    /// An invitation from `organizer` to the user, with its own UID.
    fn invitation_from(organizer: &str, uid: &str) -> String {
        INVITATION
            .replace("UID:review-1@example.com", &format!("UID:{uid}"))
            .replace(
                "ORGANIZER;CN=Alice:mailto:alice@example.com",
                &format!("ORGANIZER:mailto:{organizer}"),
            )
    }

    async fn in_calendar(core: &Core, message_id: i64) -> bool {
        card(core, message_id).await.event_id.is_some()
    }

    #[tokio::test]
    async fn invitations_join_the_calendar_as_the_setting_says() {
        let (core, _temp, _) = invited().await;
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO contacts (email, send_count) VALUES ('Written@Example.com', 2)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO contact_entries (document, name, email, phone, company,
                       job_title, website, birthday, postal_address, notes, tags, folded)
                     VALUES ('', 'Saved', 'saved@example.com', '', '', '', '', '', '', '', '', '')",
                    [],
                )?;
                let entry = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO contact_values (contact_id, line, kind, value, label, preference)
                     VALUES (?1, 1, 'EMAIL', 'saved@example.com', '', 0)",
                    [entry],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        add_invitations(&core, AddInvitations::Known).await;
        let stranger = invitation_from("stranger@example.com", "a@example.com");
        assert!(
            !in_calendar(
                &core,
                arriving(&core, "stranger@example.com", &stranger, true).await
            )
            .await
        );
        let written = invitation_from("written@example.com", "b@example.com");
        assert!(
            !in_calendar(
                &core,
                arriving(&core, "written@example.com", &written, false).await
            )
            .await,
            "a From address alone can be forged"
        );
        let written = invitation_from("written@example.com", "c@example.com");
        assert!(
            in_calendar(
                &core,
                arriving(&core, "written@example.com", &written, true).await
            )
            .await
        );
        let saved = invitation_from("saved@example.com", "d@example.com");
        assert!(
            in_calendar(
                &core,
                arriving(&core, "saved@example.com", &saved, true).await
            )
            .await
        );

        add_invitations(&core, AddInvitations::Answered).await;
        let written = invitation_from("written@example.com", "e@example.com");
        assert!(
            !in_calendar(
                &core,
                arriving(&core, "written@example.com", &written, true).await
            )
            .await
        );

        add_invitations(&core, AddInvitations::Everyone).await;
        let stranger = invitation_from("stranger@example.com", "f@example.com");
        assert!(
            in_calendar(
                &core,
                arriving(&core, "stranger@example.com", &stranger, false).await
            )
            .await
        );
        // Shared with the user, or forwarded to them, rather than an
        // invitation to them.
        let shared = invitation_from("stranger@example.com", "g@example.com")
            .replace("METHOD:REQUEST", "METHOD:PUBLISH");
        assert!(
            !in_calendar(
                &core,
                arriving(&core, "stranger@example.com", &shared, true).await
            )
            .await
        );
        let forwarded = invitation_from("stranger@example.com", "h@example.com")
            .replace("mailto:me@test.dev", "mailto:someone@example.com");
        assert!(
            !in_calendar(
                &core,
                arriving(&core, "stranger@example.com", &forwarded, true).await
            )
            .await
        );
        // An archive brought in waits for an answer too.
        let id = core
            .db
            .write(|conn| {
                Ok(db::testutil::seed_message(conn, "written@example.com", "Old", false).1)
            })
            .await
            .unwrap();
        sync::ingest::store_calendar_events(
            &core.sync_ctx(),
            1,
            vec![(
                id,
                vec![invitation_from("written@example.com", "i@example.com")],
            )],
            sync::ingest::Arrival::Imported,
        )
        .await
        .unwrap();
        assert!(!in_calendar(&core, id).await);
    }

    #[tokio::test]
    async fn a_held_invitation_joins_the_calendar_when_answered_and_follows_updates() {
        let (core, _temp, _) = invited().await;
        add_invitations(&core, AddInvitations::Answered).await;
        let calendar = invitation_from("bob@example.com", "held@example.com");
        let id = arriving(&core, "bob@example.com", &calendar, true).await;
        assert!(!in_calendar(&core, id).await);
        // Its cancellation, while it waits, leaves nothing in the calendar.
        let early_cancel = calendar
            .replace("METHOD:REQUEST", "METHOD:CANCEL")
            .replace("UID:held@example.com", "UID:other@example.com");
        let cancel = arriving(&core, "bob@example.com", &early_cancel, true).await;
        assert!(!in_calendar(&core, cancel).await);

        let answered = core.answer_invitation(id, "accepted", None).await.unwrap();
        assert_eq!(answered.rsvp_status.as_deref(), Some("ACCEPTED"));
        assert!(in_calendar(&core, id).await);
        assert_eq!(card(&core, id).await.my_answer.as_deref(), Some("ACCEPTED"));
        assert!(
            sent_answers(&core)
                .await
                .pop()
                .unwrap()
                .contains("PARTSTAT=ACCEPTED"),
            "the organizer hears of it"
        );
        // An update for an event in the calendar applies whatever the setting.
        let moved = calendar
            .replace("SEQUENCE:0", "SEQUENCE:1")
            .replace("20261120T090000Z", "20261122T090000Z");
        let update = arriving(&core, "bob@example.com", &moved, true).await;
        assert_eq!(
            card(&core, update).await.starts_at,
            calendar::parse_dt("20261122T090000Z").unwrap().0
        );
        // One the receiving server didn't confirm as the organizer's, which
        // anyone could forge, leaves the calendar as it was.
        let forged = calendar
            .replace("SEQUENCE:0", "SEQUENCE:2")
            .replace("20261120T090000Z", "20261123T090000Z");
        arriving(&core, "bob@example.com", &forged, false).await;
        assert!(!card(&core, update).await.out_of_date);
    }

    #[tokio::test]
    async fn answering_an_unconfirmed_update_keeps_the_calendar_until_trusted() {
        let (core, _temp, _) = invited().await;
        let calendar = invitation_from("bob@example.com", "update@example.com");
        let id = arriving(&core, "bob@example.com", &calendar, true).await;
        let event = core
            .answer_invitation(id, "accepted", None)
            .await
            .unwrap()
            .id;
        let starts = || async {
            core.list_events(0, 2_000_000_000_000)
                .await
                .unwrap()
                .into_iter()
                .find(|listed| listed.id == event)
                .unwrap()
                .starts_at
        };
        let planned = calendar::parse_dt("20261120T090000Z").unwrap().0;
        let moved = calendar::parse_dt("20261123T090000Z").unwrap().0;
        assert_eq!(starts().await, planned);
        assert!(!card(&core, id).await.unconfirmed);

        // An update in the organizer's name that the receiving server didn't
        // confirm, which anyone who knows the event could send.
        let forged = calendar
            .replace("SEQUENCE:0", "SEQUENCE:1")
            .replace("20261120T090000Z", "20261123T090000Z");
        let update = arriving(&core, "bob@example.com", &forged, false).await;
        assert!(card(&core, update).await.unconfirmed);
        // Answering it, or adding it, doesn't vouch for its sender.
        core.answer_invitation(update, "accepted", None)
            .await
            .unwrap();
        core.add_invitation(update).await.unwrap();
        assert_eq!(starts().await, planned);
        assert!(card(&core, update).await.unconfirmed);
        assert!(!card(&core, id).await.out_of_date);

        // The user trusts it after the card said it was unconfirmed.
        assert_eq!(core.trust_invitation(update).await.unwrap(), event);
        assert_eq!(starts().await, moved);
        let trusted = card(&core, update).await;
        assert!(!trusted.unconfirmed);
        assert!(card(&core, id).await.out_of_date);

        // A cancellation alike, until trusted.
        let cancel = forged
            .replace("METHOD:REQUEST", "METHOD:CANCEL")
            .replace("SEQUENCE:1", "SEQUENCE:2");
        let cancelling = arriving(&core, "bob@example.com", &cancel, false).await;
        assert!(card(&core, cancelling).await.unconfirmed);
        core.add_invitation(cancelling).await.unwrap();
        assert!(!card(&core, update).await.cancelled);
        core.trust_invitation(cancelling).await.unwrap();
        assert!(card(&core, update).await.cancelled);
        assert!(!card(&core, cancelling).await.unconfirmed);

        // Someone who doesn't organize the event can't change it, trusted or
        // not, so their card offers nothing to trust.
        let stranger = invitation_from("bob@example.com", "other@example.com");
        let first = arriving(&core, "bob@example.com", &stranger, true).await;
        core.answer_invitation(first, "accepted", None)
            .await
            .unwrap();
        let hijack = stranger
            .replace("SEQUENCE:0", "SEQUENCE:1")
            .replace("20261120T090000Z", "20261124T090000Z");
        let hijacking = arriving(&core, "mallory@example.com", &hijack, false).await;
        assert!(!card(&core, hijacking).await.unconfirmed);
        core.trust_invitation(hijacking).await.unwrap();
        assert!(!card(&core, first).await.out_of_date);
    }

    #[tokio::test]
    async fn a_shared_event_is_added_without_an_answer() {
        let (core, _temp, _) = invited().await;
        let shared = invitation_from("bob@example.com", "shared@example.com")
            .replace("METHOD:REQUEST", "METHOD:PUBLISH");
        let id = arriving(&core, "bob@example.com", &shared, true).await;
        assert_eq!(card(&core, id).await.kind, InvitationKind::Publish);
        assert!(!in_calendar(&core, id).await);
        let event = core.add_invitation(id).await.unwrap();
        assert_eq!(card(&core, id).await.event_id, Some(event));
        assert_eq!(drafts(&core).await, 0, "nobody is told");
        // Adding it again finds it.
        assert_eq!(core.add_invitation(id).await.unwrap(), event);
    }

    /// A calendar file of several events, such as the tickets of an order:
    /// the card shows the first and counts the others, and adding it adds
    /// them all, also one the user removed before.
    #[tokio::test]
    async fn a_calendar_file_of_several_events_adds_them_all() {
        let (core, _temp, _) = invited().await;
        let night = |night: u32| {
            format!(
                "BEGIN:VEVENT\r\nUID:night-{night}@tickets.example\r\n\
                 DTSTAMP:20261101T080000Z\r\nDTSTART:2026120{night}T190000Z\r\n\
                 SUMMARY:Night {night}\r\nEND:VEVENT\r\n"
            )
        };
        let tickets = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:PUBLISH\r\n{}{}{}END:VCALENDAR\r\n",
            night(1),
            night(2),
            night(3)
        );
        let id = arriving(&core, "shop@tickets.example", &tickets, true).await;
        let shown = card(&core, id).await;
        assert_eq!(
            (shown.kind, shown.title.as_deref(), shown.more_events),
            (InvitationKind::Publish, Some("Night 1"), 2)
        );
        assert!(shown.event_id.is_none());

        core.add_invitation(id).await.unwrap();
        let added = invitations(&core, id).await;
        assert_eq!(
            added
                .iter()
                .map(|event| event.summary.as_deref().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["Night 1", "Night 2", "Night 3"]
        );
        core.delete_event(added[1].id, false).await.unwrap();
        assert_eq!(invitations(&core, id).await.len(), 2);
        core.add_invitation(id).await.unwrap();
        assert_eq!(invitations(&core, id).await.len(), 3, "it comes back");

        // An invitation is to one event (RFC 5546 section 3.2.2): one to
        // several is only added, and none is answered.
        let several = tickets
            .replace("METHOD:PUBLISH", "METHOD:REQUEST")
            .replace("tickets.example", "invites.example");
        let id = arriving(&core, "shop@invites.example", &several, true).await;
        assert_eq!(card(&core, id).await.kind, InvitationKind::Publish);
        // Occurrences of one event changed on their own are that event.
        let moved = INVITATION
            .replace(
                "SUMMARY:Design review\r\n",
                "SUMMARY:Design review\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\n",
            )
            .replace(
                "END:VEVENT\r\n",
                "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:review-1@example.com\r\n\
                 RECURRENCE-ID:20261127T090000Z\r\nDTSTART:20261127T130000Z\r\n\
                 SUMMARY:Design review\r\nEND:VEVENT\r\n",
            )
            .replace("review-1@", "review-2@");
        let id = arriving(&core, "alice@example.com", &moved, true).await;
        let shown = card(&core, id).await;
        assert_eq!(
            (shown.kind, shown.more_events),
            (InvitationKind::Request, 0)
        );
    }

    #[tokio::test]
    async fn an_invitation_follows_its_mail_in_and_out_of_spam() {
        let (core, _temp, id) = invited().await;
        assert_eq!(invitations(&core, id).await.len(), 1);

        let moved = core.perform_action(to_spam(id)).await.unwrap();
        assert!(
            invitations(&core, id).await.is_empty(),
            "spam leaves the calendar"
        );
        // Read again while in Spam, it stays out.
        sync::ingest::store_calendar_events(
            &core.sync_ctx(),
            1,
            vec![(id, vec![INVITATION.into()])],
            sync::ingest::Arrival::Received,
        )
        .await
        .unwrap();
        assert!(invitations(&core, id).await.is_empty());

        assert!(core.undo_actions(moved.action_ids).await.unwrap());
        let back = invitations(&core, id).await;
        assert_eq!(back.len(), 1, "back in the inbox, it's back");
        assert_eq!(back[0].summary.as_deref(), Some("Design review"));
    }

    #[tokio::test]
    async fn an_answered_invitation_stays_when_its_mail_goes_to_spam() {
        let (core, _temp, id) = invited().await;
        let event = invitations(&core, id).await[0].id;
        core.calendar_db
            .write(move |conn| repo::calendar::set_rsvp(conn, event, "ACCEPTED"))
            .await
            .unwrap();
        core.perform_action(to_spam(id)).await.unwrap();
        assert_eq!(invitations(&core, id).await.len(), 1);
    }

    /// The server's copy of the invitation's event, in a calendar of a
    /// connection of `kind`.
    async fn held_by(core: &Core, event: i64, kind: CalendarConnectionKind) {
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                     VALUES (5, 1, ?1, 'https://dav.example.com/')",
                    [kind.as_str()],
                )?;
                conn.execute(
                    "INSERT INTO calendars (id, account_id, connection_id, url, enabled)
                     VALUES (50, 1, 5, 'https://dav.example.com/cal/', 1)",
                    [],
                )?;
                conn.execute(
                    "UPDATE calendar_events
                     SET calendar_id = 50, caldav_href = 'meeting-1', etag = 'e1'
                     WHERE id = ?1",
                    [event],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn drafts(core: &Core) -> i64 {
        core.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE is_draft = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The subject and thread of the newest draft.
    async fn newest_draft(core: &Core) -> (String, i64) {
        core.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT subject, thread_id FROM messages WHERE is_draft = 1
                     ORDER BY id DESC LIMIT 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap()
    }

    /// Answers queued for a calendar server: their states and payloads.
    async fn queued_answers(core: &Core) -> Vec<(String, serde_json::Value)> {
        core.calendar_db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT state, payload FROM pending_actions
                     WHERE kind = 'cal_answer' ORDER BY id",
                )?;
                let rows = statement
                    .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
                Ok(rows
                    .into_iter()
                    .map(|(state, payload)| (state, serde_json::from_str(&payload).unwrap()))
                    .collect())
            })
            .await
            .unwrap()
    }

    /// The calendars the answers emailed so far carry, oldest first.
    async fn sent_answers(core: &Core) -> Vec<String> {
        let drafts: Vec<i64> = core
            .db
            .read(|conn| {
                let mut statement =
                    conn.prepare("SELECT id FROM messages WHERE is_draft = 1 ORDER BY id")?;
                Ok(statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?)
            })
            .await
            .unwrap();
        let mut calendars = Vec::new();
        for draft in drafts {
            let raw = core.draft_message(draft).await.unwrap();
            calendars.extend(crate::mime::parse_message(&raw).unwrap().calendar_parts);
        }
        calendars
    }

    /// A weekly series of five Friday meetings from 20 November 2026.
    fn weekly() -> String {
        INVITATION
            .replace("UID:review-1@example.com", "UID:weekly-1@example.com")
            .replace(
                "DTEND:20261120T100000Z",
                "DTEND:20261120T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=5",
            )
            .replace("SUMMARY:Design review", "SUMMARY:Weekly sync")
    }

    /// The second of them, 27 November, changed on its own to 13:00.
    const MOVED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:weekly-1@example.com\r\nRECURRENCE-ID:20261127T090000Z\r\nSEQUENCE:1\r\nDTSTAMP:20261102T080000Z\r\nDTSTART:20261127T130000Z\r\nDTEND:20261127T140000Z\r\nSUMMARY:Weekly sync, moved\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@test.dev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// The weekly series' answers, by occurrence.
    async fn weekly_answers(core: &Core) -> Vec<(i64, Option<String>)> {
        core.list_events(1_795_000_000_000, 1_798_000_000_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| {
                event
                    .summary
                    .as_deref()
                    .is_some_and(|title| title.starts_with("Weekly sync"))
            })
            .map(|event| (event.recurrence_id.unwrap_or_default(), event.rsvp_status))
            .collect()
    }

    #[tokio::test]
    async fn one_occurrence_is_answered_and_the_series_keeps_its_answer() {
        let (core, _temp, _) = invited().await;
        let id = another(&core, "alice@example.com", &weekly()).await;
        let event = card(&core, id).await.event_id.unwrap();
        let second = calendar::parse_dt("20261127T090000Z").unwrap().0;
        core.rsvp_event(RsvpEventArgs {
            occurrence: Some(second),
            ..answer(event, "declined", None)
        })
        .await
        .unwrap();
        let reply = sent_answers(&core).await.pop().unwrap();
        for line in [
            "RECURRENCE-ID:20261127T090000Z",
            "ATTENDEE;PARTSTAT=DECLINED:mailto:me@test.dev",
        ] {
            assert!(reply.contains(line), "{line} in {reply}");
        }
        let answers = weekly_answers(&core).await;
        assert_eq!(answers.len(), 5);
        for (original, answer) in &answers {
            let expected = (*original == second).then_some("DECLINED");
            assert_eq!(answer.as_deref(), expected, "{original}");
        }
        assert_eq!(
            card(&core, id).await.my_answer,
            None,
            "the series isn't answered"
        );

        // Answering the whole series answers that occurrence too.
        core.rsvp_event(answer(event, "accepted", None))
            .await
            .unwrap();
        let reply = sent_answers(&core).await.pop().unwrap();
        assert!(!reply.contains("RECURRENCE-ID"), "{reply}");
        assert!(
            weekly_answers(&core)
                .await
                .iter()
                .all(|(_, answer)| answer.as_deref() == Some("ACCEPTED"))
        );
        assert_eq!(card(&core, id).await.my_answer.as_deref(), Some("ACCEPTED"));
    }

    #[tokio::test]
    async fn an_occurrence_changed_on_its_own_is_answered_for_itself() {
        let (core, _temp, _) = invited().await;
        let series = another(&core, "alice@example.com", &weekly()).await;
        let update = another(&core, "alice@example.com", MOVED).await;
        let shown = card(&core, update).await;
        let second = calendar::parse_dt("20261127T090000Z").unwrap().0;
        assert!(shown.occurrence);
        assert_eq!(shown.recurrence_id, Some(second));
        assert_eq!(
            shown.starts_at,
            calendar::parse_dt("20261127T130000Z").unwrap().0
        );
        core.rsvp_event(RsvpEventArgs {
            occurrence: shown.recurrence_id,
            ..answer(shown.event_id.unwrap(), "tentative", None)
        })
        .await
        .unwrap();
        let reply = sent_answers(&core).await.pop().unwrap();
        for line in ["RECURRENCE-ID:20261127T090000Z", "DTSTART:20261127T130000Z"] {
            assert!(reply.contains(line), "{line} in {reply}");
        }
        assert_eq!(
            card(&core, update).await.my_answer.as_deref(),
            Some("TENTATIVE")
        );
        assert_eq!(card(&core, series).await.my_answer, None);
    }

    #[tokio::test]
    async fn an_occurrence_changed_on_its_own_shows_as_its_vevent_has_it() {
        let (core, _temp, _) = invited().await;
        let series = weekly().replace(
            "SUMMARY:Weekly sync\r\n",
            "SUMMARY:Weekly sync\r\nLOCATION:Room 1\r\n\
             X-GOOGLE-CONFERENCE:https://meet.google.com/aaa-bbbb-ccc\r\n",
        );
        another(&core, "alice@example.com", &series).await;
        let moved = MOVED.replace(
            "SUMMARY:Weekly sync, moved\r\n",
            "SUMMARY:Weekly sync, moved\r\nLOCATION:Room 2\r\n\
             X-GOOGLE-CONFERENCE:https://meet.google.com/ddd-eeee-fff\r\n",
        );
        another(&core, "alice@example.com", &moved).await;
        let second = calendar::parse_dt("20261127T090000Z").unwrap().0;
        let listed: Vec<_> = core
            .list_events(1_795_000_000_000, 1_798_000_000_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.rrule.is_some())
            .map(|event| {
                (
                    event.recurrence_id.unwrap_or_default(),
                    event.summary,
                    event.location,
                    event.join_url,
                )
            })
            .collect();
        assert_eq!(listed.len(), 5);
        for (original, summary, location, join_url) in listed {
            let expected = if original == second {
                (
                    "Weekly sync, moved",
                    "Room 2",
                    "https://meet.google.com/ddd-eeee-fff",
                )
            } else {
                (
                    "Weekly sync",
                    "Room 1",
                    "https://meet.google.com/aaa-bbbb-ccc",
                )
            };
            assert_eq!(
                (summary.as_deref(), location.as_deref(), join_url.as_deref()),
                (Some(expected.0), Some(expected.1), Some(expected.2)),
                "{original}"
            );
        }
    }

    #[tokio::test]
    async fn an_invitation_to_one_occurrence_alone_is_answered_for_it() {
        let (core, _temp, _) = invited().await;
        let id = another(&core, "alice@example.com", MOVED).await;
        let shown = card(&core, id).await;
        assert!(shown.occurrence);
        // An answer from the calendar, which doesn't say which occurrence,
        // still answers only the one this event stands for.
        core.rsvp_event(answer(shown.event_id.unwrap(), "accepted", None))
            .await
            .unwrap();
        let reply = sent_answers(&core).await.pop().unwrap();
        assert!(reply.contains("RECURRENCE-ID:20261127T090000Z"), "{reply}");
        assert_eq!(card(&core, id).await.my_answer.as_deref(), Some("ACCEPTED"));
    }

    fn answer(event_id: i64, response: &str, comment: Option<&str>) -> RsvpEventArgs {
        RsvpEventArgs {
            event_id,
            response: response.into(),
            comment: comment.map(Into::into),
            notify: true,
            occurrence: None,
        }
    }

    #[tokio::test]
    async fn an_invitation_in_exchange_is_answered_there_alone() {
        let (core, _temp, id) = invited().await;
        let event = invitations(&core, id).await[0].id;
        held_by(&core, event, CalendarConnectionKind::Microsoft).await;

        core.rsvp_event(answer(event, "tentative", Some("Maybe")))
            .await
            .unwrap();
        assert_eq!(drafts(&core).await, 0, "Exchange tells the organizer");
        assert_eq!(
            queued_answers(&core).await,
            [(
                "pending".to_string(),
                serde_json::json!({
                    "eventId": event,
                    "partstat": "TENTATIVE",
                    "attendee": "me@test.dev",
                    "comment": "Maybe",
                    "notify": true
                })
            )]
        );

        // A change of mind replaces the answer still waiting.
        core.rsvp_event(answer(event, "declined", None))
            .await
            .unwrap();
        let states: Vec<String> = queued_answers(&core)
            .await
            .into_iter()
            .map(|(state, _)| state)
            .collect();
        assert_eq!(states, ["cancelled", "pending"]);
    }

    #[tokio::test]
    async fn an_invitation_whose_series_exchange_holds_is_answered_there() {
        let (core, _temp, id) = invited().await;
        let event = invitations(&core, id).await[0].id;
        core.calendar_db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                     VALUES (5, 1, 'microsoft', 'https://graph.microsoft.com/')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO calendars (id, account_id, connection_id, url, enabled)
                     VALUES (50, 1, 5, 'outlook-calendar', 1)",
                    [],
                )?;
                let occurrence = calendar::IcsEvent {
                    uid: "occ-1".into(),
                    summary: Some("Design review".into()),
                    starts_at_ms: 1_000,
                    ends_at_ms: Some(2_000),
                    ..Default::default()
                };
                repo::calendar::upsert_remote(conn, 1, 50, "occ-1", "", "", &occurrence)?;
                repo::calendar::set_series_master(
                    conn,
                    50,
                    "occ-1",
                    "master-1",
                    "review-1@example.com",
                )
            })
            .await
            .unwrap();

        core.rsvp_event(answer(event, "accepted", None))
            .await
            .unwrap();
        assert_eq!(drafts(&core).await, 0, "Exchange tells the organizer");
        let queued = queued_answers(&core).await;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].1["meeting"], "master-1");
        assert_eq!(queued[0].1["calendarId"], 50);
    }

    #[tokio::test]
    async fn a_caldav_server_that_does_not_schedule_keeps_the_answer_and_mail_tells() {
        let (core, _temp, id) = invited().await;
        let event = invitations(&core, id).await[0].id;
        held_by(&core, event, CalendarConnectionKind::Generic).await;
        core.rsvp_event(answer(event, "accepted", None))
            .await
            .unwrap();
        assert_eq!(drafts(&core).await, 1);
        assert_eq!(queued_answers(&core).await.len(), 1);
    }

    #[tokio::test]
    async fn an_answer_kept_quiet_sends_no_mail() {
        let (core, _temp, id) = invited().await;
        let event = invitations(&core, id).await[0].id;
        let answered = core
            .rsvp_event(RsvpEventArgs {
                notify: false,
                ..answer(event, "declined", None)
            })
            .await
            .unwrap();
        assert_eq!(answered.rsvp_status.as_deref(), Some("DECLINED"));
        assert_eq!(drafts(&core).await, 0);
        assert!(queued_answers(&core).await.is_empty());
    }

    #[tokio::test]
    async fn an_answer_goes_to_the_organizer_as_an_imip_reply() {
        let (core, _temp, id) = invited().await;
        let event = invitations(&core, id).await[0].id;
        let answered = core
            .rsvp_event(answer(event, "accepted", Some("See you there")))
            .await
            .unwrap();
        assert_eq!(answered.rsvp_status.as_deref(), Some("ACCEPTED"));

        let (draft, thread, to) = core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT id, thread_id, to_json FROM messages WHERE is_draft = 1",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )?)
            })
            .await
            .unwrap();
        let invitation_thread = core
            .db
            .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().thread_id))
            .await
            .unwrap();
        assert_eq!(
            Some(thread),
            invitation_thread,
            "the answer joins the invitation"
        );
        assert!(to.contains("alice@example.com"));

        let (_, in_reply_to) = core
            .db
            .read(move |conn| repo::messages::draft_reply_headers(conn, draft))
            .await
            .unwrap();
        assert_eq!(in_reply_to.as_deref(), Some("mid-1"));
        let raw = core.draft_message(draft).await.unwrap();
        let parsed = crate::mime::parse_message(&raw).unwrap();
        assert_eq!(parsed.calendar_parts.len(), 1);
        let reply = &parsed.calendar_parts[0];
        let lines: Vec<&str> = reply
            .lines()
            .map(|line| line.trim_end_matches('\r'))
            .collect();
        for line in [
            "METHOD:REPLY",
            "UID:review-1@example.com",
            "DTSTART:20261120T090000Z",
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@test.dev",
            "COMMENT:See you there",
        ] {
            assert!(lines.contains(&line), "{line} missing from:\n{reply}");
        }
        assert!(!reply.contains("carol@example.com"), "only my own answer");
        assert!(
            parsed
                .text
                .as_deref()
                .is_some_and(|text| text.contains("accepted your invitation to Design review")),
            "{:?}",
            parsed.text
        );
    }

    #[tokio::test]
    async fn an_answer_is_about_the_subject_of_its_invitation() {
        // A subject that tells the date and the organizer besides the title.
        let subject =
            "Invitation: Design review @ Fri Nov 20, 2026 9am - 10am (UTC) (alice@example.com)";
        let (core, _temp, id) = invited_as(subject).await;
        let event = invitations(&core, id).await[0].id;
        let invitation_thread = core
            .db
            .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().thread_id))
            .await
            .unwrap();
        core.rsvp_event(answer(event, "tentative", None))
            .await
            .unwrap();
        let (sent, thread) = newest_draft(&core).await;
        assert_eq!(sent, format!("Tentative: {subject}"));
        assert_eq!(
            Some(thread),
            invitation_thread,
            "the answer joins the invitation"
        );

        // Once the invitation's mail is gone, the event's title stands in.
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "UPDATE calendar_events SET message_id = NULL WHERE id = ?1",
                    [event],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        core.rsvp_event(answer(event, "declined", None))
            .await
            .unwrap();
        assert_eq!(newest_draft(&core).await.0, "Declined: Design review");
    }
}

#[cfg(test)]
mod answer_route_tests {
    use super::*;
    use caldav::discovery::Scheduling;

    fn calendar(kind: CalendarConnectionKind) -> Calendar {
        Calendar {
            id: 10,
            account_id: 1,
            connection_id: 1,
            kind,
            url: "https://dav.example.com/cal/me/work/".into(),
            display_name: None,
            color: None,
            read_only: false,
            shared_in: false,
            enabled: true,
            is_default: true,
            last_synced_at: None,
        }
    }

    fn scheduling(addresses: &[&str]) -> Scheduling {
        Scheduling {
            auto_schedule: true,
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
        }
    }

    #[test]
    fn exactly_one_party_tells_the_organizer() {
        let route = |held_by: Option<Calendar>, scheduling: Option<Scheduling>, client: bool| {
            AnswerRoute::of(
                held_by.as_ref(),
                scheduling.as_ref(),
                client,
                "Me@Example.com",
                None,
                "ACCEPTED",
            )
        };
        use CalendarConnectionKind::*;
        assert_eq!(
            route(Some(calendar(Microsoft)), None, false),
            AnswerRoute::Server
        );
        assert_eq!(
            route(Some(calendar(Google)), None, false),
            AnswerRoute::Server
        );
        // A JMAP calendar is read here, so mail answers for it.
        assert_eq!(
            route(Some(calendar(Jmap)), None, false),
            AnswerRoute::Mail { store: false }
        );
        let scheduled = || Some(scheduling(&["me@example.com"]));
        assert_eq!(
            route(Some(calendar(Generic)), scheduled(), false),
            AnswerRoute::Server
        );
        // A server that doesn't schedule, or not for this address, or whose
        // copy is marked as answered by the client, stores the answer only.
        for (scheduling, client) in [
            (None, false),
            (Some(Scheduling::default()), false),
            (Some(scheduling(&["alias@example.com"])), false),
            (scheduled(), true),
        ] {
            assert_eq!(
                route(Some(calendar(Generic)), scheduling, client),
                AnswerRoute::ServerAndMail
            );
        }
        assert!(!AnswerRoute::Server.mails());
        assert!(AnswerRoute::ServerAndMail.mails() && AnswerRoute::ServerAndMail.reaches_server());
    }

    #[test]
    fn an_invitation_known_from_mail_is_kept_only_on_a_caldav_server() {
        use CalendarConnectionKind::*;
        let route = |default: Option<Calendar>, partstat: &str| {
            AnswerRoute::of(
                None,
                None,
                false,
                "me@example.com",
                default.as_ref(),
                partstat,
            )
        };
        assert_eq!(route(None, "ACCEPTED"), AnswerRoute::Mail { store: false });
        assert_eq!(
            route(Some(calendar(Generic)), "ACCEPTED"),
            AnswerRoute::Mail { store: true }
        );
        assert_eq!(
            route(Some(calendar(Generic)), "DECLINED"),
            AnswerRoute::Mail { store: false },
            "nothing to keep"
        );
        for provider in [Google, Microsoft, Jmap] {
            assert_eq!(
                route(Some(calendar(provider)), "ACCEPTED"),
                AnswerRoute::Mail { store: false }
            );
        }
        let mut read_only = calendar(Generic);
        read_only.read_only = true;
        assert_eq!(
            route(Some(read_only), "TENTATIVE"),
            AnswerRoute::Mail { store: false }
        );
    }
}

#[cfg(test)]
mod winmail_tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn opening_mail_reads_its_winmail_dat_files_up_to_a_total_size() {
        let file = |id, holds_files, size| AttachmentMeta {
            id,
            filename: Some("winmail.dat".into()),
            mime_type: Some("application/ms-tnef".into()),
            size,
            is_inline: false,
            in_body: false,
            holds_files,
            inside_message: false,
        };
        let mib = 1024 * 1024;
        let attachments = [
            file(1, true, Some(10 * mib)),
            // Read already, or no winmail.dat.
            file(2, false, Some(mib)),
            // More than is left.
            file(3, true, Some(8 * mib)),
            file(4, true, None),
            file(5, true, Some(-1)),
            // All that is left.
            file(6, true, Some(6 * mib)),
            file(7, true, Some(1)),
        ];
        assert_eq!(to_unpack_on_open(attachments.iter()), [1, 6]);
    }

    /// A message of account 1 kept on this device, carrying a winmail.dat
    /// of `stream`: its thread, its id and the winmail.dat's.
    async fn kept_with_winmail(
        core: &Core,
        dir: &std::path::Path,
        stream: &[u8],
    ) -> (i64, i64, i64) {
        kept_with(core, dir, "winmail.dat", "application/ms-tnef", stream).await
    }

    /// A message of account 1 kept on this device, carrying file `bytes`
    /// named `name`, of `media_type`: its thread, its id and the file's.
    async fn kept_with(
        core: &Core,
        dir: &std::path::Path,
        name: &'static str,
        media_type: &'static str,
        bytes: &[u8],
    ) -> (i64, i64, i64) {
        let raw = format!(
            "From: sender@example.com\r\n\
             To: me@test.dev\r\n\
             Subject: Report\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=b\r\n\
             \r\n\
             --b\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             See attached.\r\n\
             --b\r\n\
             Content-Type: {media_type}; name=\"{name}\"\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\
             Content-Transfer-Encoding: base64\r\n\
             \r\n\
             {}\r\n\
             --b--\r\n",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        let original = dir.join("report.eml");
        std::fs::write(&original, raw).unwrap();
        let path = original.to_string_lossy().into_owned();
        let size = bytes.len() as i64;
        core.db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (thread_id, id) =
                    db::testutil::seed_message(conn, "sender@example.com", "Report", false);
                conn.execute(
                    "UPDATE messages SET body_state = 'cached', raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![id, path],
                )?;
                conn.execute(
                    "INSERT INTO message_bodies (message_id, text_body)
                     VALUES (?1, 'See attached.')",
                    [id],
                )?;
                conn.execute(
                    "INSERT INTO attachments (message_id, part_id, filename, mime_type, size, is_inline)
                     VALUES (?1, '0', ?2, ?3, ?4, 0)",
                    rusqlite::params![id, name, media_type, size],
                )?;
                Ok((thread_id, id, conn.last_insert_rowid()))
            })
            .await
            .unwrap()
    }

    /// Waits until attachment `container` of thread `thread_id` was read,
    /// which a MailUpdated event says.
    async fn read_once(
        core: &Core,
        events: &mut tokio::sync::broadcast::Receiver<CoreEvent>,
        thread_id: i64,
        container: i64,
    ) -> Option<bool> {
        let unpacked = || {
            core.db.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT unpacked FROM attachments WHERE id = ?1",
                    [container],
                    |row| row.get::<_, Option<bool>>(0),
                )?)
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Ok(CoreEvent::MailUpdated { thread_ids }) = events.recv().await
                    && thread_ids.contains(&thread_id)
                    && unpacked().await.unwrap().is_some()
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        unpacked().await.unwrap()
    }

    fn names(files: &[AttachmentMeta]) -> Vec<(Option<&str>, Option<&str>, bool)> {
        files
            .iter()
            .map(|file| {
                (
                    file.filename.as_deref(),
                    file.mime_type.as_deref(),
                    file.holds_files,
                )
            })
            .collect()
    }

    /// Opening mail with a winmail.dat fetches it, and the files inside it
    /// list in its place, each coming out of its copy (#257).
    #[tokio::test]
    async fn a_winmail_dat_opens_as_the_files_inside_it() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let stream = crate::mime::tnef::winmail(&[
            ("report.pdf", b"%PDF-1.7 report"),
            ("notes.txt", b"notes"),
            ("data", b"\x00\x01"),
        ]);
        let (thread_id, message_id, container) =
            kept_with_winmail(&core, temp.path(), &stream).await;
        let mut events = core.bus.subscribe();

        let opened = core.get_body(message_id).await.unwrap();
        assert_eq!(
            names(&opened.attachments),
            [(Some("winmail.dat"), Some("application/ms-tnef"), true)]
        );
        let unpacked = || {
            core.db.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT unpacked FROM attachments WHERE id = ?1",
                    [container],
                    |row| row.get::<_, Option<bool>>(0),
                )?)
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let Ok(CoreEvent::MailUpdated { thread_ids }) = events.recv().await
                    && thread_ids.contains(&thread_id)
                    && unpacked().await.unwrap().is_some()
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(unpacked().await.unwrap(), Some(true));

        let listed = core.get_body(message_id).await.unwrap().attachments;
        assert_eq!(
            names(&listed),
            [
                (Some("report.pdf"), Some("application/pdf"), false),
                (Some("notes.txt"), Some("text/plain"), false),
                (Some("data"), Some("application/octet-stream"), false),
            ]
        );
        assert_eq!(
            names(&core.files_inside(container).await.unwrap()),
            names(&listed)
        );
        for (file, bytes) in
            listed
                .iter()
                .zip([b"%PDF-1.7 report".as_slice(), b"notes", b"\x00\x01"])
        {
            let path = core.get_attachment(file.id).await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            // Its copy, cut out once, is the one opened again.
            assert_eq!(core.get_attachment(file.id).await.unwrap(), path);
        }
        let thread = core.get_thread(thread_id).await.unwrap();
        assert_eq!(names(&thread.messages[0].attachments), names(&listed));
    }

    /// An Outlook message file attached to mail lists as the message it
    /// holds, a .eml file, and that message's files, each coming out of its
    /// copy. The message shows below the text, its pictures drawn, and
    /// search finds it, but only the reader shows it (#257).
    #[tokio::test]
    async fn an_outlook_message_file_opens_as_the_message_it_holds() {
        use crate::mime::msg::fixture::{Object, msg};
        let png = base64::engine::general_purpose::STANDARD
            .decode(
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
            )
            .unwrap();
        let file = msg(
            &Object::new()
                .string(0x001A, "IPM.Note")
                .string(0x0037, "Quarterly numbers")
                .string(0x0042, "Bo Chen")
                .string(0x0064, "SMTP")
                .string(0x0065, "bo@example.com")
                .string(0x1000, "Numbers attached, zebra.")
                .binary(
                    0x1013,
                    b"<p>Numbers attached, zebra.</p><img src=\"cid:chart@example.com\">",
                )
                .long(0x3FDE, 65001)
                .attachment(
                    Object::new()
                        .long(0x3705, 1)
                        .string(0x3707, "chart.png")
                        .string(0x370E, "image/png")
                        .string(0x3712, "chart@example.com")
                        .binary(0x3701, &png),
                )
                .attachment(
                    Object::new()
                        .long(0x3705, 1)
                        .string(0x3707, "numbers.csv")
                        .binary(0x3701, b"q,n\n1,2\n"),
                ),
            &[],
        );
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (thread_id, message_id, container) = kept_with(
            &core,
            temp.path(),
            "Quarterly numbers.msg",
            "application/vnd.ms-outlook",
            &file,
        )
        .await;
        let mut events = core.bus.subscribe();

        let opened = core.get_body(message_id).await.unwrap();
        assert_eq!(
            names(&opened.attachments),
            [(
                Some("Quarterly numbers.msg"),
                Some("application/vnd.ms-outlook"),
                true
            )]
        );
        assert_eq!(opened.text_body.as_deref(), Some("See attached."));
        assert_eq!(
            read_once(&core, &mut events, thread_id, container).await,
            Some(true)
        );

        let read = core.get_body(message_id).await.unwrap();
        assert_eq!(
            names(&read.attachments),
            [
                (Some("Quarterly numbers.eml"), Some("message/rfc822"), false),
                (Some("chart.png"), Some("image/png"), false),
                (Some("numbers.csv"), Some("text/csv"), false),
            ]
        );
        // The picture the message shows is drawn, not listed.
        assert_eq!(
            read.attachments
                .iter()
                .map(|file| file.in_body)
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        // The message's files are listed after it, and a forward carries
        // them inside it.
        assert_eq!(
            read.attachments
                .iter()
                .map(|file| file.inside_message)
                .collect::<Vec<_>>(),
            [false, true, true]
        );
        let text = read.text_body.as_deref().unwrap();
        assert!(
            text.starts_with("See attached.\n\n---------- Forwarded message ----------\n"),
            "{text}"
        );
        assert!(text.contains("Subject: Quarterly numbers"), "{text}");
        assert!(text.ends_with("Numbers attached, zebra."), "{text}");
        let html = read.html_body.as_deref().unwrap();
        assert!(html.contains("flectar-embedded-message"), "{html}");
        assert!(html.contains("<p>Numbers attached, zebra.</p>"), "{html}");
        assert!(html.contains("data:image/png;base64,"), "{html}");

        let eml =
            std::fs::read(core.get_attachment(read.attachments[0].id).await.unwrap()).unwrap();
        let message = mail_parser::MessageParser::default().parse(&eml).unwrap();
        assert_eq!(message.subject(), Some("Quarterly numbers"));
        assert_eq!(
            std::fs::read(core.get_attachment(read.attachments[1].id).await.unwrap()).unwrap(),
            png
        );
        assert_eq!(
            std::fs::read(core.get_attachment(read.attachments[2].id).await.unwrap()).unwrap(),
            b"q,n\n1,2\n"
        );
        // A forward that listed the file before it was read sends the
        // message, its files inside it.
        assert_eq!(
            names(&core.files_inside(container).await.unwrap()),
            names(&read.attachments[..1])
        );

        let thread = core.get_thread(thread_id).await.unwrap();
        assert_eq!(
            names(&thread.messages[0].attachments),
            names(&read.attachments)
        );
        assert_eq!(
            thread.messages[0].text_body.as_deref(),
            read.text_body.as_deref()
        );
        assert!(
            thread.messages[0]
                .html_body
                .as_deref()
                .unwrap()
                .contains("<p>Numbers attached, zebra.</p>")
        );
        let (found, stored) = core
            .db
            .read(move |conn| {
                let found: Vec<i64> = conn
                    .prepare("SELECT rowid FROM messages_fts WHERE messages_fts MATCH 'zebra'")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((found, repo::messages::detail(conn, message_id)?.text_body))
            })
            .await
            .unwrap();
        assert_eq!(found, [message_id]);
        // Sending, saving or quoting it elsewhere takes the body as it came.
        assert_eq!(stored.as_deref(), Some("See attached."));
        // So does a reply, forward or copy edited as new, the message going
        // along as its file.
        let compose = core.get_body_for_compose(message_id).await.unwrap();
        assert_eq!(compose.text_body.as_deref(), Some("See attached."));
        assert_eq!(compose.html_body, None);
        assert_eq!(names(&compose.attachments), names(&read.attachments));
    }

    /// A file named .msg that isn't an Outlook message is a file (#257).
    #[tokio::test]
    async fn a_msg_file_that_is_no_outlook_message_stays_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (_, message_id, container) =
            kept_with(&core, temp.path(), "chat.msg", "text/plain", b"hello").await;
        let files = core.files_inside(container).await.unwrap();
        assert_eq!(
            names(&files),
            [(Some("chat.msg"), Some("text/plain"), false)]
        );
        let read = core.get_body(message_id).await.unwrap();
        assert_eq!(names(&read.attachments), names(&files));
        assert_eq!(read.text_body.as_deref(), Some("See attached."));
    }

    /// A winmail.dat that holds no files, or isn't one, is a file itself,
    /// as other mail apps show it (#257).
    #[tokio::test]
    async fn a_winmail_dat_without_files_stays_a_file() {
        for stream in [crate::mime::tnef::winmail(&[]), b"not a stream".to_vec()] {
            let temp = tempfile::tempdir().unwrap();
            let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
                .await
                .unwrap();
            let (_, message_id, container) = kept_with_winmail(&core, temp.path(), &stream).await;
            let files = core.files_inside(container).await.unwrap();
            assert_eq!(
                names(&files),
                [(Some("winmail.dat"), Some("application/ms-tnef"), false)]
            );
            assert_eq!(
                std::fs::read(core.get_attachment(container).await.unwrap()).unwrap(),
                stream
            );
            assert_eq!(
                names(&core.get_body(message_id).await.unwrap().attachments),
                names(&files)
            );
        }
    }
}

#[cfg(test)]
mod body_read_again_tests {
    use super::*;

    const FORWARD: &str = "From: sender@example.com\r\n\
        To: me@test.dev\r\n\
        Subject: Inline forward\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\
        \r\n\
        --b\r\n\
        Content-Type: text/plain\r\n\
        \r\n\
        Outer body.\r\n\
        --b\r\n\
        Content-Type: message/rfc822\r\n\
        Content-Disposition: inline\r\n\
        \r\n\
        From: original@example.com\r\n\
        Subject: Original message\r\n\
        \r\n\
        Forwarded body.\r\n\
        --b--\r\n";

    /// A message of account 1 kept before #455 with only its own text, and
    /// marked to be read again as migration 69 marks one. `raw_path` is
    /// where its original is kept, if anywhere.
    async fn kept(core: &Core, raw_path: Option<String>) -> i64 {
        core.db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (_, id) = db::testutil::seed_message(conn, "sender@example.com", "Fwd", false);
                conn.execute(
                    "UPDATE messages SET body_state = 'cached', raw_path = ?2,
                         mime_plan_json = '{\"version\":3}'
                     WHERE id = ?1",
                    rusqlite::params![id, raw_path],
                )?;
                conn.execute(
                    "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, 'Outer body.')",
                    [id],
                )?;
                conn.execute(
                    "INSERT INTO attachments (message_id, part_id, mime_type, size, is_inline)
                     VALUES (?1, '0', 'message/rfc822', 80, 1)",
                    [id],
                )?;
                conn.execute(
                    "INSERT INTO bodies_to_read_again (message_id) VALUES (?1)",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap()
    }

    async fn marked(core: &Core, id: i64) -> bool {
        core.db
            .read(move |conn| Ok(repo::messages::body_to_read_again(conn, id)?.is_some()))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_kept_body_is_read_again_from_its_original_when_opened() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let original = temp.path().join("kept.eml");
        std::fs::write(&original, FORWARD).unwrap();
        let id = kept(&core, Some(original.to_string_lossy().into_owned())).await;

        let detail = core.get_body(id).await.unwrap();
        let text = detail.text_body.unwrap();
        assert!(
            text.starts_with("Outer body.\n\n---------- Forwarded message"),
            "{text}"
        );
        assert!(text.ends_with("Forwarded body."), "{text}");
        assert!(detail.html_body.unwrap().contains("Forwarded body."));
        assert_eq!(detail.body_state, "cached");
        let [file] = detail.attachments.as_slice() else {
            panic!("{:?}", detail.attachments);
        };
        assert_eq!(file.filename.as_deref(), Some("Original message.eml"));
        assert!(!marked(&core, id).await);
    }

    /// A reply, a forward and Edit as New take the body as it was written,
    /// and the message it carries goes along as its file (#257).
    #[tokio::test]
    async fn issue_257_compose_takes_the_body_as_it_was_written() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let original = temp.path().join("kept.eml");
        std::fs::write(&original, FORWARD).unwrap();
        let id = kept(&core, Some(original.to_string_lossy().into_owned())).await;

        let source = core.get_body_for_compose(id).await.unwrap();
        assert_eq!(source.text_body.as_deref(), Some("Outer body."));
        assert!(!source.html_body.unwrap().contains("Forwarded body."));
        let names: Vec<_> = source
            .attachments
            .iter()
            .map(|file| file.filename.as_deref())
            .collect();
        assert_eq!(names, [Some("Original message.eml")]);
        // The reader shows the message below it.
        let shown = core.get_body(id).await.unwrap();
        assert!(shown.text_body.unwrap().ends_with("Forwarded body."));
    }

    /// Mail stored before Reply-To was kept is answered at the Reply-To of
    /// its original kept here, which the message keeps from then on (#767).
    #[tokio::test]
    async fn issue_767_a_reply_reads_reply_to_from_the_kept_original() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let original = temp.path().join("kept.eml");
        std::fs::write(
            &original,
            "From: Support Bot <noreply@service.example>\r\n\
             Reply-To: Support Team <support@service.example>\r\n\
             To: me@test.dev\r\n\
             Subject: Ticket\r\n\
             \r\n\
             Please reply.\r\n",
        )
        .unwrap();
        let raw_path = original.to_string_lossy().into_owned();
        let id = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (_, id) =
                    db::testutil::seed_message(conn, "noreply@service.example", "Ticket", false);
                conn.execute(
                    "UPDATE messages SET body_state = 'cached', raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![id, raw_path],
                )?;
                conn.execute(
                    "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, 'Please reply.')",
                    [id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        async fn stored(core: &Core, id: i64) -> Vec<Address> {
            core.db
                .read(move |conn| Ok(repo::messages::detail(conn, id)?.reply_to))
                .await
                .unwrap()
        }
        assert!(stored(&core, id).await.is_empty());

        let source = core.get_body_for_compose(id).await.unwrap();

        let expected = vec![Address {
            name: Some("Support Team".into()),
            email: "support@service.example".into(),
        }];
        assert_eq!(source.reply_to, expected);
        assert_eq!(stored(&core, id).await, expected);
    }

    /// An original that is gone, or none kept, gives no Reply-To, and the
    /// reply goes to From (#767).
    #[tokio::test]
    async fn issue_767_no_kept_original_gives_no_reply_to() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let gone = temp.path().join("gone.eml").to_string_lossy().into_owned();
        let (missing, none) = core
            .db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (_, missing) =
                    db::testutil::seed_message(conn, "noreply@service.example", "Gone", false);
                let (_, none) =
                    db::testutil::seed_message(conn, "noreply@service.example", "None", false);
                conn.execute(
                    "UPDATE messages SET body_state = 'cached', raw_path = ?2 WHERE id = ?1",
                    rusqlite::params![missing, gone],
                )?;
                conn.execute(
                    "UPDATE messages SET body_state = 'cached' WHERE id = ?1",
                    [none],
                )?;
                for id in [missing, none] {
                    conn.execute(
                        "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, 'Hi.')",
                        [id],
                    )?;
                }
                Ok((missing, none))
            })
            .await
            .unwrap();

        for id in [missing, none] {
            assert!(core.kept_reply_to(id).await.unwrap().is_empty());
            let source = core.get_body_for_compose(id).await.unwrap();
            assert!(source.reply_to.is_empty());
            assert_eq!(source.text_body.as_deref(), Some("Hi."));
        }
    }

    #[tokio::test]
    async fn a_kept_body_without_an_original_is_fetched_again() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let id = kept(&core, None).await;

        let detail = core.get_body(id).await.unwrap();
        // The kept body shows while the server sends it again.
        assert_eq!(detail.text_body.as_deref(), Some("Outer body."));
        assert_ne!(detail.body_state, "cached");
        assert!(!marked(&core, id).await);
        let plan = core
            .db
            .read(move |conn| repo::messages::mime_plan(conn, id))
            .await
            .unwrap();
        assert!(plan.is_none());
    }

    #[tokio::test]
    async fn mail_kept_only_here_keeps_its_body_when_the_original_is_gone() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let id = kept(
            &core,
            Some(temp.path().join("gone.eml").to_string_lossy().into_owned()),
        )
        .await;
        core.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'pop3' WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let detail = core.get_body(id).await.unwrap();
        assert_eq!(detail.text_body.as_deref(), Some("Outer body."));
        assert_eq!(detail.body_state, "cached");
        assert!(!marked(&core, id).await);
    }
}

#[cfg(test)]
mod body_image_tests {
    use super::*;

    /// A message of account 1 whose HTML shows a logo by Content-ID, kept
    /// here with three files: the logo, which says it's an attachment as
    /// some senders' logos do, an inline image the HTML never names, and an
    /// inline PDF. Returns the message and the files in that order.
    async fn seeded(core: &Core, dir: &std::path::Path, draft: bool) -> (i64, [i64; 3]) {
        let files = [
            (
                "logo.png",
                "image/png",
                Some("logo@x"),
                false,
                vec![1, 2, 3],
            ),
            ("chart.png", "image/png", Some("chart@x"), true, vec![4]),
            ("notes.pdf", "application/pdf", None, true, b"%PDF".to_vec()),
        ]
        .map(|(name, mime, cid, inline, bytes)| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            (name, mime, cid, inline, path.to_string_lossy().into_owned())
        });
        core.db
            .write(move |conn| {
                db::testutil::seed_account(conn);
                let (_, id) = db::testutil::seed_message(conn, "sender@example.com", "Logo", false);
                conn.execute(
                    "UPDATE messages SET body_state = 'cached', is_draft = ?2 WHERE id = ?1",
                    rusqlite::params![id, draft],
                )?;
                conn.execute(
                    "INSERT INTO message_bodies (message_id, html_body)
                     VALUES (?1, '<p>Hi</p><img src=\"cid:logo@x\">')",
                    [id],
                )?;
                let mut ids = [0; 3];
                for (index, (name, mime, cid, inline, path)) in files.into_iter().enumerate() {
                    conn.execute(
                        "INSERT INTO attachments (message_id, part_id, filename, mime_type,
                                                  size, content_id, is_inline, file_path)
                         VALUES (?1, ?2, ?3, ?4, 4, ?5, ?6, ?7)",
                        rusqlite::params![
                            id,
                            (index + 2).to_string(),
                            name,
                            mime,
                            cid,
                            inline,
                            path
                        ],
                    )?;
                    ids[index] = conn.last_insert_rowid();
                }
                Ok((id, ids))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_reader_knows_the_images_its_body_shows() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (id, [logo, chart, pdf]) = seeded(&core, temp.path(), false).await;

        let detail = core.get_body(id).await.unwrap();
        let html = detail.html_body.unwrap();
        // The logo names its file for the body's menu.
        assert!(
            html.contains(&format!(
                "<img src=\"data:image/png;base64,AQID\" data-attachment=\"{logo}\">"
            )),
            "{html}"
        );
        let mut shown = detail
            .attachments
            .iter()
            .map(|file| (file.id, file.in_body))
            .collect::<Vec<_>>();
        shown.sort();
        assert_eq!(shown, [(logo, true), (chart, false), (pdf, false)]);

        // What a reply or forward carries goes out, so it names nothing of
        // this device's.
        let quoted = core.get_body_for_compose(id).await.unwrap();
        let html = quoted.html_body.unwrap();
        assert!(
            html.contains("<img src=\"data:image/png;base64,AQID\">"),
            "{html}"
        );
        let shown = quoted.attachments.iter().filter(|file| file.in_body);
        assert_eq!(shown.map(|file| file.id).collect::<Vec<_>>(), [logo]);
    }

    #[tokio::test]
    async fn a_synced_draft_carries_each_file_its_html_does_not_show_once() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (id, _) = seeded(&core, temp.path(), true).await;

        let draft = core.get_draft(id).await.unwrap();
        let html = draft.body_html.unwrap();
        assert!(
            html.contains("<img src=\"data:image/png;base64,AQID\">"),
            "{html}"
        );
        // The logo goes in the HTML only, and the files it doesn't show
        // stay the draft's, whatever their disposition says.
        let files = draft
            .attachments
            .iter()
            .map(|file| file.filename.as_str())
            .collect::<Vec<_>>();
        assert_eq!(files, ["chart.png", "notes.pdf"]);
    }

    /// An agent saves a synced draft whose HTML shows an image by Content-ID.
    /// The image stays in the HTML, so the draft that goes back to the server
    /// still shows it. The parts that the HTML does not show stay files, and
    /// no synced part stays to come back as a file.
    #[tokio::test]
    async fn an_agent_save_keeps_the_images_of_a_synced_draft() {
        use mail_parser::MimeHeaders;

        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let (id, _) = seeded(&core, temp.path(), true).await;
        // An agent changes only the drafts that an agent wrote.
        core.db
            .write(move |conn| repo::agent_drafts::record(conn, id, "Claude"))
            .await
            .unwrap();

        let draft = core.get_draft(id).await.unwrap();
        core.save_agent_draft(
            SaveDraftArgs {
                draft_id: Some(id),
                subject: "Logo, again".into(),
                // The seeded message came from someone else.
                from: None,
                ..draft
            },
            "Claude".into(),
        )
        .await
        .unwrap();
        let parts = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM attachments WHERE message_id = ?1",
                    [id],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(parts, 0);

        let draft = core.get_draft(id).await.unwrap();
        let html = draft.body_html.unwrap();
        assert!(html.contains("data:image/png;base64,AQID"), "{html}");
        let files = draft
            .attachments
            .iter()
            .map(|file| file.filename.as_str())
            .collect::<Vec<_>>();
        assert_eq!(files, ["chart.png", "notes.pdf"]);

        // The message shows the logo through a part of its own.
        let raw = core.draft_message(id).await.unwrap();
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let html = message.body_html(0).unwrap();
        let cid = crate::mime::referenced_cids(&html)
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no cid link in {html}"));
        let is_logo = |part: &mail_parser::MessagePart<'_>| {
            part.content_id().map(crate::mime::normalize_cid).as_ref() == Some(&cid)
        };
        assert!(
            message
                .parts
                .iter()
                .any(|part| is_logo(part) && part.contents() == [1, 2, 3]),
            "no part for {cid}"
        );
        let mut files = message
            .attachments()
            .filter(|part| !is_logo(part))
            .filter_map(|part| part.attachment_name())
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(files, ["chart.png", "notes.pdf"]);
    }
}

#[cfg(test)]
mod contact_import_tests {
    use super::*;

    /// Ada, Grace, Ada again with her title, and a card with no name.
    const FILE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada Lovelace\r\nEMAIL:ada@example.com\r\nTEL:+44 20 1234\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:2.1\r\nN:Hopper;Grace;;;\r\nEMAIL;INTERNET:grace@example.com\r\nORG:Navy\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada again\r\nEMAIL:ADA@example.com\r\nTITLE:Countess\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:3.0\r\nNOTE:Nothing to call them by\r\nEND:VCARD\r\n";

    async fn core() -> (tempfile::TempDir, Core) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        (temp, core)
    }

    async fn saved(core: &Core) -> Vec<ContactRecord> {
        core.db
            .read(|conn| {
                let mut statement = conn.prepare("SELECT id FROM contact_entries ORDER BY id")?;
                let ids = statement
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                ids.into_iter()
                    .filter_map(|id| repo::contacts::get_record(conn, id).transpose())
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .unwrap()
    }

    fn file() -> Vec<u8> {
        FILE.as_bytes().to_vec()
    }

    #[tokio::test]
    async fn a_file_tells_what_importing_it_adds_then_imports_it() {
        let (_temp, core) = core().await;
        let preview = core.preview_contact_import(file()).await.unwrap();
        assert_eq!(
            preview,
            ContactImportPreview {
                new: 2,
                duplicates: 1,
                unreadable: 1,
                problem: None
            }
        );
        let outcome = core
            .import_contacts(file(), None, ImportedDuplicates::Skip)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            ContactImportOutcome {
                added: 2,
                merged: 0,
                skipped: 1,
                unreadable: 1
            }
        );
        let names = saved(&core)
            .await
            .into_iter()
            .map(|contact| contact.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["Ada Lovelace", "Grace Hopper"]);
        // Every contact of the file is saved now.
        let again = core.preview_contact_import(file()).await.unwrap();
        assert_eq!((again.new, again.duplicates), (0, 3));
    }

    #[tokio::test]
    async fn saved_contacts_take_what_is_new_or_get_a_copy() {
        let (_temp, core) = core().await;
        core.import_contacts(file(), None, ImportedDuplicates::Skip)
            .await
            .unwrap();
        // Only Ada's second card adds something: her title.
        let outcome = core
            .import_contacts(file(), None, ImportedDuplicates::Merge)
            .await
            .unwrap();
        assert_eq!((outcome.merged, outcome.skipped), (1, 2));
        let contacts = saved(&core).await;
        let ada = contacts
            .iter()
            .find(|contact| contact.name == "Ada Lovelace")
            .unwrap();
        assert_eq!(ada.job_title, "Countess");
        assert_eq!(ada.details.emails.len(), 1, "the same address in capitals");
        assert_eq!(ada.phone, "+44 20 1234");

        let outcome = core
            .import_contacts(file(), None, ImportedDuplicates::Add)
            .await
            .unwrap();
        assert_eq!(outcome.added, 3);
        let uids = core
            .db
            .read(|conn| {
                let mut statement = conn.prepare("SELECT DISTINCT uid FROM contact_entries")?;
                Ok(statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(uids.len(), 5, "each copy has a UID of its own");
    }

    #[tokio::test]
    async fn new_contacts_join_the_address_book_of_the_account_chosen() {
        let (_temp, core) = core().await;
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                repo::carddav::upsert_addressbook(
                    conn,
                    1,
                    "https://dav.example/books/personal/",
                    Some("Personal"),
                    false,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        core.import_contacts(file(), Some(1), ImportedDuplicates::Skip)
            .await
            .unwrap();
        let uploads = core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM carddav_objects WHERE dirty = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(uploads, 2);
    }

    #[tokio::test]
    async fn every_saved_contact_exports_as_one_file_that_imports_again() {
        let (_temp, core) = core().await;
        core.import_contacts(file(), None, ImportedDuplicates::Skip)
            .await
            .unwrap();
        let (text, count) = core.export_contacts().await.unwrap();
        assert_eq!(count, 2);
        let cards = carddav::import::read(text.as_bytes()).unwrap().cards;
        let names = cards
            .iter()
            .map(|card| card.record().name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["Ada Lovelace", "Grace Hopper"]);
    }

    #[tokio::test]
    async fn a_file_too_large_is_refused_before_reading() {
        let (_temp, core) = core().await;
        let preview = core
            .preview_contact_import(vec![b' '; carddav::import::MAX_FILE_BYTES + 1])
            .await
            .unwrap();
        assert_eq!(preview.problem, Some(ContactFileProblem::TooLarge));
    }
}

#[cfg(test)]
mod label_list_visibility_tests {
    use super::*;

    #[tokio::test]
    async fn a_gmail_label_hides_here_at_once_and_in_gmail_with_the_next_pass() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute_batch(
                    "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail' WHERE id = 1;
                     INSERT INTO labels (id, name, keyword, scope, owner_account_id, origin)
                       VALUES (40, 'Work', 'Work', 'account', 1, 'provider'),
                              (41, 'Mine', 'Mine', 'global', NULL, 'user');
                     INSERT INTO gmail_labels
                       (account_id, provider_id, name, kind, local_label_id, list_visibility)
                       VALUES (1, 'Label_1', 'Work', 'user', 40, 'labelShow');",
                )?;
                Ok(())
            })
            .await
            .unwrap();

        core.set_label_list_visibility(40, LabelListVisibility::Hide)
            .await
            .unwrap();
        let work = core
            .list_labels()
            .await
            .unwrap()
            .into_iter()
            .find(|label| label.id == 40)
            .unwrap();
        assert_eq!(work.list_visibility, LabelListVisibility::Hide);
        let queued = core
            .db
            .read(|conn| {
                let mut stmt = conn
                    .prepare("SELECT kind, payload FROM pending_actions WHERE state = 'pending'")?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap()
            .into_iter()
            .map(|(kind, payload)| {
                (
                    kind,
                    serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            queued,
            [(
                "gmail_label_list_visibility".to_owned(),
                serde_json::json!({"providerId": "Label_1", "listVisibility": "labelHide"})
            )]
        );
        // A label of Flectar Mail's own isn't in Gmail's label list.
        assert!(
            core.set_label_list_visibility(41, LabelListVisibility::Hide)
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod settings_update_tests {
    use super::*;

    /// A change that waits for the writer behind another save, such as
    /// preferences from another device, keeps that save (#642).
    #[tokio::test]
    async fn a_change_keeps_what_was_saved_while_it_waited() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let before = core.get_settings().await.unwrap();
        assert_ne!(before.theme, "carbon");

        // Hold the writer, as a long sync does.
        let (release, held) = std::sync::mpsc::channel::<()>();
        let hold = core.db.write(move |_| {
            let _ = held.recv();
            Ok(())
        });
        tokio::pin!(hold);
        assert!(futures::poll!(hold.as_mut()).is_pending());

        // A theme chosen on another device is saved first, then a change
        // made here.
        let synced = core.db.write(|conn| {
            let mut settings = repo::settings::get(conn)?;
            settings.theme = "carbon".into();
            repo::settings::set(conn, &settings)
        });
        tokio::pin!(synced);
        assert!(futures::poll!(synced.as_mut()).is_pending());
        let change = core.update_settings(|settings| settings.show_tabs = !settings.show_tabs);
        tokio::pin!(change);
        assert!(futures::poll!(change.as_mut()).is_pending());

        release.send(()).unwrap();
        hold.await.unwrap();
        synced.await.unwrap();
        change.await.unwrap();

        let saved = core.get_settings().await.unwrap();
        assert_eq!(saved.theme, "carbon");
        assert_eq!(saved.show_tabs, !before.show_tabs);
    }

    /// What the change returns comes back, after the same checks a whole
    /// save gets.
    #[tokio::test]
    async fn a_change_returns_its_value_and_is_checked_like_a_save() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
        let before = core.get_settings().await.unwrap().sync_interval_minutes;
        assert_ne!(before, 15);

        let was = core
            .update_settings(|settings| std::mem::replace(&mut settings.sync_interval_minutes, 15))
            .await
            .unwrap();
        assert_eq!(was, before);
        assert_eq!(core.get_settings().await.unwrap().sync_interval_minutes, 15);

        let invalid = core
            .update_settings(|settings| settings.google_client_id = "not a client id".into())
            .await;
        assert!(invalid.is_err());
        assert_eq!(core.get_settings().await.unwrap().google_client_id, "");
    }
}
