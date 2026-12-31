//! Provider-neutral sender identities.
//!
//! Authentication ownership (`accounts.email`) is intentionally immutable
//! here. This module only controls the RFC 5322 From identity used for drafts
//! and submissions.
//!
//! Identities come from the most authoritative source each provider offers:
//! Gmail SendAs and JMAP Identity/get (RFC 8621 §6) list exactly what the
//! server will accept. Plain SMTP and Microsoft have no such endpoint (Graph
//! cannot report Send As permissions), so the user declares addresses
//! manually and Flectar learns from the server's response to real
//! submissions, as Thunderbird, Apple Mail and K-9 do.

use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{
    AccountConfig, Address, AutomaticCopies, MailProtocol, Provider, SenderDeliveryStatus,
    SenderIdentity, SenderIdentitySource, now_ms,
};
use crate::{Core, http_body};
use reqwest::StatusCode;
use serde::Deserialize;
use std::collections::HashSet;
use std::time::Duration;

const GMAIL_SEND_AS_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/settings/sendAs";
/// Sender identities an account keeps at most (#252): more than providers
/// allow, which is 99 on Gmail, 300 to 400 on Exchange Online, and 600 plus
/// 15 per user for a whole Fastmail account.
pub(crate) const MAX_IDENTITIES: usize = 1000;
pub const MAX_DISPLAY_NAME_CHARS: usize = 256;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GmailSendAsResponse {
    #[serde(default)]
    send_as: Vec<GmailSendAs>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GmailSendAs {
    send_as_email: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    reply_to_address: Option<String>,
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    verification_status: Option<String>,
}

impl Core {
    /// Return cached identities, always including the authenticated primary
    /// address even before the first provider refresh.
    pub async fn list_sender_identities(&self, account_id: i64) -> Result<Vec<SenderIdentity>> {
        self.db
            .write(move |conn| {
                let account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                repo::sender_identities::ensure_primary(conn, &account)?;
                repo::sender_identities::list(conn, account_id)
            })
            .await
    }

    pub async fn default_sender_identity(&self, account_id: i64) -> Result<SenderIdentity> {
        self.resolve_sender_identity(account_id, None).await
    }

    /// Refresh identities using the account provider and return every saved
    /// identity, including manual addresses the provider does not list.
    /// Providers without a discoverable identity endpoint expose their
    /// authenticated address only.
    pub async fn refresh_sender_identities(&self, account_id: i64) -> Result<Vec<SenderIdentity>> {
        let account = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
        let identities = match account.mail_protocol {
            MailProtocol::Gmail => self.gmail_sender_identities(&account).await?,
            MailProtocol::Jmap => {
                let connected =
                    crate::jmap::client::connect_signed_in(&self.db, &self.credentials, &account)
                        .await?;
                jmap_sender_identities(&account, &connected).await?
            }
            // SMTP servers publish no identity list, and Flectar Mail doesn't
            // read one from Exchange yet.
            MailProtocol::Imap
            | MailProtocol::Pop3
            | MailProtocol::Exchange
            | MailProtocol::Graph
            | MailProtocol::Owa => {
                vec![primary_identity(&account)]
            }
            // It has no address to send from.
            MailProtocol::Local => Vec::new(),
        };
        self.db
            .write(move |conn| {
                repo::sender_identities::replace(conn, account_id, &identities)?;
                repo::sender_identities::list(conn, account_id)
            })
            .await
    }

    /// Resolve and validate a requested From address against provider-derived
    /// state. Passing `None` uses the app default, then provider/primary default.
    pub(crate) async fn resolve_sender_identity(
        &self,
        account_id: i64,
        requested_email: Option<&str>,
    ) -> Result<SenderIdentity> {
        let requested = requested_email.map(str::trim).map(str::to_owned);
        self.db
            .write(move |conn| {
                let account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                repo::sender_identities::ensure_primary(conn, &account)?;
                match requested.as_deref().filter(|value| !value.is_empty()) {
                    Some(email) => repo::sender_identities::get_verified(conn, account_id, email)?
                        .ok_or_else(|| {
                            CoreError::Other(format!(
                                "{email} is not a verified sender identity for this account"
                            ))
                        }),
                    None => repo::sender_identities::resolve_default(conn, &account),
                }
            })
            .await
    }

    /// Change Flectar's default for new messages without altering Gmail's own
    /// default or the account's authentication identity.
    pub async fn set_default_sender_identity(&self, account_id: i64, email: String) -> Result<()> {
        let email = email.trim().to_owned();
        self.db
            .write(move |conn| {
                let mut account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                repo::sender_identities::ensure_primary(conn, &account)?;
                repo::sender_identities::get_verified(conn, account_id, &email)?.ok_or_else(
                    || {
                        CoreError::Other(format!(
                            "{email} is not a verified sender identity for this account"
                        ))
                    },
                )?;
                account.settings.default_sender_email = Some(email);
                repo::accounts::set_settings(conn, account_id, &account.settings)
            })
            .await
    }

    /// Choose the name people see next to the account's sign-in address in
    /// mail from it (#1219), or with `None` go back to the name the provider
    /// gives. The address, the account's name in lists and the names of its
    /// other sender addresses stay as they are. The user's other devices get
    /// it with the account's settings.
    pub async fn set_sender_name(&self, account_id: i64, name: Option<String>) -> Result<()> {
        let name = chosen_sender_name(name)?;
        self.db
            .write(move |conn| {
                let mut account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if account.mail_protocol == MailProtocol::Local {
                    return Err(CoreError::Other(
                        "this account has no address to send from".into(),
                    ));
                }
                if name.is_some() && !sender_name_choosable(&account) {
                    return Err(CoreError::Other(
                        "this account's server decides the name its mail goes out with".into(),
                    ));
                }
                account.settings.sender_name = name;
                repo::accounts::set_settings(conn, account_id, &account.settings)
            })
            .await?;
        self.device_sync_now();
        Ok(())
    }

    /// The name the provider gives the account's sign-in address, which mail
    /// from it carries while the user has chosen none (#1219).
    pub async fn provider_sender_name(&self, account_id: i64) -> Result<Option<String>> {
        self.db
            .write(move |conn| {
                let account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                repo::sender_identities::ensure_primary(conn, &account)?;
                repo::sender_identities::provider_name(conn, account_id)
            })
            .await
    }

    /// Add or edit an address the user may send from. Only accounts whose
    /// server cannot enumerate permitted senders accept manual entries; for
    /// Gmail and JMAP the provider is authoritative and would rewrite or
    /// reject an unlisted From, so the address must be added there instead.
    /// JMAP wildcard identities (`*@domain`) are the exception: they already
    /// authorize every address at the domain.
    pub async fn save_sender_identity(
        &self,
        account_id: i64,
        email: String,
        display_name: Option<String>,
        reply_to_email: Option<String>,
    ) -> Result<SenderIdentity> {
        let (email, display_name, reply_to_email) =
            manual_identity_fields(email, display_name, reply_to_email)?;
        self.db
            .write(move |conn| {
                let account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                repo::sender_identities::ensure_primary(conn, &account)?;
                let identities = repo::sender_identities::list(conn, account_id)?;
                let existing = identities
                    .iter()
                    .find(|identity| identity.email.eq_ignore_ascii_case(&email));
                if existing.is_some_and(|identity| identity.source == SenderIdentitySource::Provider)
                {
                    return Err(CoreError::Other(format!(
                        "{email} is already a sender identity provided by this account"
                    )));
                }
                match manual_identity_policy(&account) {
                    ManualIdentityPolicy::Any => {}
                    ManualIdentityPolicy::WithinWildcard => {
                        if !identities.iter().any(|identity| {
                            identity.is_wildcard()
                                && identity.is_verified()
                                && identity.authorizes(&email)
                        }) {
                            return Err(CoreError::Other(format!(
                                "the JMAP server does not allow sending as {email}; add the address on the server, then refresh sender identities"
                            )));
                        }
                    }
                    ManualIdentityPolicy::Never => {
                        return Err(CoreError::Other(format!(
                            "Gmail controls which addresses this account may send from; add {email} in Gmail settings under Accounts › Send mail as, then refresh sender identities"
                        )));
                    }
                }
                if existing.is_none() && identities.len() >= MAX_IDENTITIES {
                    return Err(CoreError::Other(format!(
                        "an account can have at most {MAX_IDENTITIES} sender identities"
                    )));
                }
                let identity = SenderIdentity {
                    account_id,
                    email,
                    display_name,
                    reply_to_email,
                    is_primary: false,
                    is_provider_default: false,
                    verification_status: "accepted".into(),
                    last_synced_at: now_ms(),
                    source: SenderIdentitySource::Manual,
                    delivery_status: existing.map_or_else(Default::default, |identity| {
                        identity.delivery_status
                    }),
                    delivery_error: existing.and_then(|identity| identity.delivery_error.clone()),
                    bcc: Vec::new(),
                };
                repo::sender_identities::save_manual(conn, &identity)?;
                Ok(identity)
            })
            .await
    }

    /// Choose the copies the messages written from an account start with,
    /// or with `identity` the ones those written from that sender identity
    /// start with too (#252). Each address counts once, and one in Cc gets
    /// no copy in Bcc too.
    pub async fn set_automatic_copies(
        &self,
        account_id: i64,
        identity: Option<String>,
        copies: AutomaticCopies,
    ) -> Result<AutomaticCopies> {
        let copies = checked_copies(copies)?;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut account = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                match identity {
                    None => account.settings.copies = copies.clone(),
                    Some(email) => {
                        let key = email.trim().to_lowercase();
                        repo::sender_identities::ensure_primary(&tx, &account)?;
                        let known = repo::sender_identities::list(&tx, account_id)?.iter().any(
                            |identity| {
                                !identity.is_wildcard() && identity.email.to_lowercase() == key
                            },
                        );
                        if !known {
                            return Err(CoreError::Other(format!(
                                "{} isn't a sender identity of this account",
                                email.trim()
                            )));
                        }
                        if copies.is_empty() {
                            account.settings.identity_copies.remove(&key);
                        } else {
                            account.settings.identity_copies.insert(key, copies.clone());
                        }
                    }
                }
                repo::accounts::set_settings(&tx, account_id, &account.settings)?;
                tx.commit()?;
                Ok(copies)
            })
            .await
    }

    /// Remove a manually added address. Provider identities can only change
    /// at the provider. A matching Flectar default falls back to the
    /// provider default, and the address's own copies go with it.
    pub async fn remove_sender_identity(&self, account_id: i64, email: String) -> Result<()> {
        let email = email.trim().to_owned();
        self.db
            .write(move |conn| {
                let mut account = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                if !repo::sender_identities::remove_manual(conn, account_id, &email)? {
                    return Err(CoreError::Other(format!(
                        "{email} is managed by the provider and cannot be removed here"
                    )));
                }
                let mut changed = account
                    .settings
                    .identity_copies
                    .remove(&email.to_lowercase())
                    .is_some();
                if account
                    .settings
                    .default_sender_email
                    .as_deref()
                    .is_some_and(|default| default.eq_ignore_ascii_case(&email))
                {
                    account.settings.default_sender_email = None;
                    changed = true;
                }
                if changed {
                    repo::accounts::set_settings(conn, account_id, &account.settings)?;
                }
                Ok(())
            })
            .await
    }

    async fn gmail_sender_identities(
        &self,
        account: &AccountConfig,
    ) -> Result<Vec<SenderIdentity>> {
        let http = crate::net::proxy::http_builder(account.proxy_owner())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("Flectar-Mail/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| CoreError::Network(error.to_string()))?;
        for attempt in 0..2 {
            let token = self
                .tokens
                .access_token(account.id, Provider::Gmail)
                .await?;
            let response = http
                .get(GMAIL_SEND_AS_URL)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|error| {
                    if error.is_timeout() || error.is_connect() {
                        CoreError::Offline
                    } else {
                        CoreError::Network(error.without_url().to_string())
                    }
                })?;
            let status = response.status();
            let body =
                http_body::text(response, MAX_RESPONSE_BYTES, "Gmail SendAs response").await?;
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                if attempt == 0 {
                    self.tokens.invalidate(account.id).await;
                    continue;
                }
                return Err(CoreError::NeedsReauth);
            }
            if !status.is_success() {
                let message = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|value| {
                        value
                            .pointer("/error/message")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| {
                        status
                            .canonical_reason()
                            .unwrap_or("Gmail SendAs request failed")
                            .to_owned()
                    });
                return Err(
                    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                        CoreError::Network(format!("Gmail {status}: {message}"))
                    } else {
                        CoreError::Other(format!("Gmail {status}: {message}"))
                    },
                );
            }
            let response: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                CoreError::Network(format!("invalid Gmail SendAs JSON: {error}"))
            })?;
            return parse_gmail_identities_value(account, response);
        }
        Err(CoreError::NeedsReauth)
    }
}

fn primary_identity(account: &AccountConfig) -> SenderIdentity {
    SenderIdentity {
        account_id: account.id,
        email: account.email.clone(),
        display_name: account.display_name.clone(),
        reply_to_email: None,
        is_primary: true,
        is_provider_default: true,
        verification_status: "accepted".into(),
        last_synced_at: now_ms(),
        source: SenderIdentitySource::Provider,
        delivery_status: SenderDeliveryStatus::Unknown,
        delivery_error: None,
        bcc: Vec::new(),
    }
}

/// The name mail from the sign-in address goes out with: the one the user
/// chose (#1219) or the provider gave it, as `identities` from
/// [`repo::sender_identities::list`] carry it, else `owner`, the provider's
/// name for the account's owner.
pub(crate) fn sign_in_name(identities: &[SenderIdentity], owner: Option<&str>) -> Option<String> {
    identities
        .iter()
        .find(|identity| identity.is_primary)
        .and_then(|identity| identity.display_name.clone())
        .or_else(|| owner.map(str::to_owned))
}

/// Which manually entered addresses an account may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualIdentityPolicy {
    /// Plain SMTP / Microsoft: the server is the only judge, at send time.
    Any,
    /// JMAP: only addresses covered by a server wildcard identity.
    WithinWildcard,
    /// Gmail: SendAs is authoritative; unlisted addresses are rewritten.
    Never,
}

/// Checks and cleans the fields of a user-declared sender identity. Wildcard
/// addresses are provider grants only; a manual one would claim a domain.
pub(crate) fn manual_identity_fields(
    email: String,
    display_name: Option<String>,
    reply_to_email: Option<String>,
) -> Result<(String, Option<String>, Option<String>)> {
    let email = email.trim().to_owned();
    if !valid_email(&email) || email.starts_with("*@") {
        return Err(CoreError::Other(format!(
            "{email} is not a valid email address"
        )));
    }
    let display_name = chosen_sender_name(display_name)?;
    let reply_to_email = clean_optional(reply_to_email);
    if let Some(reply_to) = reply_to_email.as_deref()
        && (!valid_email(reply_to) || reply_to.starts_with("*@"))
    {
        return Err(CoreError::Other(format!(
            "{reply_to} is not a valid reply-to address"
        )));
    }
    Ok((email, display_name, reply_to_email))
}

/// A sender name as the user typed or pasted it, on one line: each run of
/// white space, line breaks and tabs too, becomes one space, and other
/// control characters go, since a line break would end the From header
/// early. `None` when nothing is left.
pub(crate) fn chosen_sender_name(name: Option<String>) -> Result<Option<String>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let words = name
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    if words.is_empty() {
        return Ok(None);
    }
    let name = words.join(" ");
    if name.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(CoreError::Other("the sender name is too long".into()));
    }
    Ok(Some(name))
}

/// Whether a sender name as typed is short enough to be saved.
pub fn sender_name_fits(name: &str) -> bool {
    chosen_sender_name(Some(name.to_owned())).is_ok()
}

pub fn manual_identity_policy(account: &AccountConfig) -> ManualIdentityPolicy {
    manual_identity_policy_for(account.mail_protocol)
}

/// Whether mail from the account's sign-in address goes out with a name the
/// user chooses (#1219). Exchange gives mail a mailbox sends through
/// Microsoft Graph or Exchange Web Services its owner's name from the
/// Microsoft account or the organization's directory ([MS-OXOMSG] 2.2.1.51),
/// and a Microsoft account's mail goes through Graph whenever Microsoft
/// refuses SMTP.
pub fn sender_name_choosable(account: &AccountConfig) -> bool {
    account.provider != Provider::Microsoft
        && !matches!(
            account.mail_protocol,
            MailProtocol::Graph | MailProtocol::Exchange | MailProtocol::Local | MailProtocol::Owa
        )
}

pub(crate) fn manual_identity_policy_for(protocol: MailProtocol) -> ManualIdentityPolicy {
    match protocol {
        MailProtocol::Gmail | MailProtocol::Graph | MailProtocol::Local | MailProtocol::Owa => {
            ManualIdentityPolicy::Never
        }
        MailProtocol::Jmap => ManualIdentityPolicy::WithinWildcard,
        MailProtocol::Imap | MailProtocol::Pop3 | MailProtocol::Exchange => {
            ManualIdentityPolicy::Any
        }
    }
}

pub(crate) async fn jmap_sender_identities(
    account: &AccountConfig,
    connected: &crate::jmap::client::ConnectedClient,
) -> Result<Vec<SenderIdentity>> {
    let mut request = connected.request();
    request.get_identity().account_id(&connected.account_id);
    let identities = connected
        .send_single::<jmap_client::core::response::IdentityGetResponse>(request)
        .await
        .map_err(identity_list_error)?
        .take_list();
    parse_jmap_identities(
        account,
        identities.iter().map(|identity| JmapIdentity {
            name: identity.name(),
            email: identity.email(),
            reply_to: identity
                .reply_to()
                .and_then(|addresses| addresses.first())
                .map(|address| address.email()),
            bcc: identity
                .bcc()
                .unwrap_or_default()
                .iter()
                .map(|address| (address.name(), address.email()))
                .collect(),
        }),
    )
}

/// Why a JMAP server's identities couldn't be listed. RFC 8621 has no
/// Identity/query, so a server with more of them than it gets at once
/// (maxObjectsInGet, RFC 8620 section 5.1) can't list them at all.
fn identity_list_error(error: jmap_client::Error) -> CoreError {
    match &error {
        jmap_client::Error::Method(method)
            if *method.error() == jmap_client::core::error::MethodErrorType::RequestTooLarge =>
        {
            CoreError::Jmap("the server has more sender addresses than it lists at once".into())
        }
        _ => crate::jmap::client::map_error(error),
    }
}

struct JmapIdentity<'a> {
    name: Option<&'a str>,
    email: Option<&'a str>,
    reply_to: Option<&'a str>,
    /// Names and addresses of the identity's Bcc.
    bcc: Vec<(Option<&'a str>, &'a str)>,
}

/// The usable addresses of a list of copies, each once and at most
/// [`AutomaticCopies::MAX_ADDRESSES`]: real addresses, not `*@domain` ones,
/// with names cleaned as identities' are.
pub(crate) fn copy_addresses<'a>(
    addresses: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
) -> Vec<Address> {
    let mut seen = HashSet::new();
    addresses
        .into_iter()
        .filter_map(|(name, email)| {
            let email = email.trim();
            (valid_email(email) && !email.starts_with("*@") && seen.insert(email.to_lowercase()))
                .then(|| Address {
                    name: clean_optional(name.map(str::to_owned))
                        .map(|name| name.chars().take(MAX_DISPLAY_NAME_CHARS).collect()),
                    email: email.to_owned(),
                })
        })
        .take(AutomaticCopies::MAX_ADDRESSES)
        .collect()
}

/// Project RFC 8621 Identity objects. JMAP permits several identities with
/// the same address and different names; the first one wins locally. The
/// authenticated address stays primary even if the server omits it, matching
/// `ensure_primary`, and is Flectar's provider default because JMAP has no
/// default-identity concept.
fn parse_jmap_identities<'a>(
    account: &AccountConfig,
    identities: impl IntoIterator<Item = JmapIdentity<'a>>,
) -> Result<Vec<SenderIdentity>> {
    let synced_at = now_ms();
    let mut seen = HashSet::new();
    let mut parsed = Vec::new();
    for identity in identities {
        let Some(email) = identity
            .email
            .map(str::trim)
            .filter(|email| valid_email(email))
        else {
            return Err(CoreError::Network(
                "JMAP returned an identity without a valid email address".into(),
            ));
        };
        if !seen.insert(email.to_ascii_lowercase()) {
            continue;
        }
        if parsed.len() == MAX_IDENTITIES {
            return Err(CoreError::Network(format!(
                "JMAP returned more than {MAX_IDENTITIES} sender identities"
            )));
        }
        let is_primary = email.eq_ignore_ascii_case(&account.email);
        parsed.push(SenderIdentity {
            account_id: account.id,
            email: email.to_owned(),
            display_name: clean_optional(identity.name.map(str::to_owned)),
            reply_to_email: identity
                .reply_to
                .map(str::trim)
                .filter(|email| valid_email(email) && !email.starts_with("*@"))
                .map(str::to_owned),
            is_primary,
            is_provider_default: is_primary,
            verification_status: "accepted".into(),
            last_synced_at: synced_at,
            source: SenderIdentitySource::Provider,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            bcc: copy_addresses(identity.bcc),
        });
    }
    if !parsed.iter().any(|identity| identity.is_primary) {
        parsed.push(primary_identity(account));
    }
    Ok(parsed)
}

/// Choose the From address for a reply or forward of a received message.
///
/// Mirrors the consensus of Thunderbird, K-9 and Fastmail: exact matches in
/// To, then Cc, then the original author (replying to your own sent mail);
/// then wildcard identities, using the concrete address the message was sent
/// to; then RFC 5233 subaddresses (`user+tag@`), answered from the base
/// identity because many servers refuse a plus-address in From.
pub fn reply_sender<'a>(
    identities: &[SenderIdentity],
    recipients: impl IntoIterator<Item = &'a Address> + Clone,
) -> Option<String> {
    let selectable = || {
        identities
            .iter()
            .filter(|identity| identity.is_selectable())
    };
    let exact = recipients.clone().into_iter().find_map(|address| {
        selectable()
            .find(|identity| identity.email.eq_ignore_ascii_case(address.email.trim()))
            .map(|identity| identity.email.clone())
    });
    exact
        .or_else(|| {
            recipients.clone().into_iter().find_map(|address| {
                identities
                    .iter()
                    .any(|identity| {
                        identity.is_verified()
                            && identity.is_wildcard()
                            && identity.authorizes(&address.email)
                    })
                    .then(|| address.email.trim().to_owned())
            })
        })
        .or_else(|| {
            recipients.into_iter().find_map(|address| {
                let base = without_subaddress(&address.email)?;
                selectable()
                    .find(|identity| identity.email.eq_ignore_ascii_case(&base))
                    .map(|identity| identity.email.clone())
            })
        })
}

/// Whether `email` is one of the account's own addresses, including wildcard
/// domains and subaddresses of an identity. Used to keep the user out of
/// reply-all recipient lists.
pub fn is_own_address(identities: &[SenderIdentity], email: &str) -> bool {
    let email = email.trim();
    let base = without_subaddress(email);
    identities
        .iter()
        .filter(|identity| identity.is_verified())
        .any(|identity| {
            identity.authorizes(email)
                || base
                    .as_deref()
                    .is_some_and(|base| identity.authorizes(base))
        })
}

fn without_subaddress(email: &str) -> Option<String> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    let (base, detail) = local.split_once('+')?;
    (!base.is_empty() && !detail.is_empty()).then(|| format!("{base}@{domain}"))
}

/// Recognize a submission server refusing the From/envelope sender, as
/// opposed to a recipient or content problem. Codes and phrases come from
/// RFC 6409 §6.1 servers in the wild: Postfix `reject_sender_login_mismatch`
/// (553 5.7.1 … not owned by user), Exchange Online (550 5.7.60, 554 5.2.252
/// SendAsDenied), Dovecot/Exim/Stalwart variants, and Gmail SendAs denial.
pub fn is_sender_rejection(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "sendasdenied",
        "5.7.60",
        "5.2.252",
        "not owned by user",
        "sender address rejected",
        "send as this sender",
        "not allowed to send as",
        "not authorized to send as",
        "not permitted to send as",
        "sender not authorized",
        "sender is not authorized",
        "unauthorized sender",
        "sender address not allowed",
        "invalid sender",
        "forbiddenfrom",
        "forbiddenmailfrom",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn parse_gmail_identities(
    account: &AccountConfig,
    aliases: Vec<GmailSendAs>,
) -> Result<Vec<SenderIdentity>> {
    if aliases.len() > MAX_IDENTITIES {
        return Err(CoreError::Network(format!(
            "Gmail returned more than {MAX_IDENTITIES} sender identities"
        )));
    }
    let synced_at = now_ms();
    let mut seen = HashSet::new();
    let mut identities = Vec::with_capacity(aliases.len());
    for alias in aliases {
        let email = trim_owned(alias.send_as_email);
        if !valid_email(&email) || !seen.insert(email.to_ascii_lowercase()) {
            return Err(CoreError::Network(
                "Gmail returned an invalid or duplicate sender identity".into(),
            ));
        }
        let verification_status = if alias.is_primary {
            "accepted"
        } else {
            match alias.verification_status.as_deref() {
                Some("accepted") => "accepted",
                Some("pending") | None | Some("verificationStatusUnspecified") => "pending",
                Some(_) => {
                    return Err(CoreError::Network(
                        "Gmail returned an unknown sender verification status".into(),
                    ));
                }
            }
        };
        identities.push(SenderIdentity {
            account_id: account.id,
            email,
            display_name: clean_optional(alias.display_name),
            reply_to_email: clean_optional(alias.reply_to_address),
            is_primary: alias.is_primary,
            is_provider_default: alias.is_default,
            verification_status: verification_status.into(),
            last_synced_at: synced_at,
            source: SenderIdentitySource::Provider,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            bcc: Vec::new(),
        });
    }
    let primary = identities
        .iter()
        .find(|identity| identity.is_primary)
        .ok_or_else(|| {
            CoreError::Network("Gmail SendAs response omitted the primary address".into())
        })?;
    if !primary.email.eq_ignore_ascii_case(&account.email) {
        return Err(CoreError::Network(
            "Gmail SendAs primary address does not match the authenticated account".into(),
        ));
    }
    if !identities
        .iter()
        .any(|identity| identity.is_provider_default)
    {
        return Err(CoreError::Network(
            "Gmail SendAs response omitted the default address".into(),
        ));
    }
    Ok(identities)
}

pub(crate) fn parse_gmail_identities_value(
    account: &AccountConfig,
    value: serde_json::Value,
) -> Result<Vec<SenderIdentity>> {
    let response: GmailSendAsResponse = serde_json::from_value(value)
        .map_err(|error| CoreError::Network(format!("invalid Gmail SendAs JSON: {error}")))?;
    parse_gmail_identities(account, response.send_as)
}

/// `copies` as they're kept: real addresses with clean names, each once,
/// and no more than a list takes.
pub(crate) fn checked_copies(copies: AutomaticCopies) -> Result<AutomaticCopies> {
    for address in copies.cc.iter().chain(&copies.bcc) {
        let email = address.email.trim();
        if !valid_email(email) || email.starts_with("*@") {
            return Err(CoreError::Other(format!("{email} isn't an email address")));
        }
    }
    let clean = |list: &[Address]| {
        copy_addresses(
            list.iter()
                .map(|address| (address.name.as_deref(), address.email.as_str())),
        )
    };
    if copies.cc.len().max(copies.bcc.len()) > AutomaticCopies::MAX_ADDRESSES {
        return Err(CoreError::Other(format!(
            "Cc and Bcc take at most {} addresses each",
            AutomaticCopies::MAX_ADDRESSES
        )));
    }
    Ok(AutomaticCopies::default().and(&AutomaticCopies {
        cc: clean(&copies.cc),
        bcc: clean(&copies.bcc),
    }))
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(trim_owned)
        .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
}

fn trim_owned(mut value: String) -> String {
    value.truncate(value.trim_end().len());
    let start = value.len() - value.trim_start().len();
    if start > 0 {
        value.drain(..start);
    }
    // Moving a short retained field must not keep a provider response's large
    // whitespace buffer alive. Ordinary fields keep their existing allocation.
    if value.capacity() > value.len().saturating_mul(2).max(64) {
        value.shrink_to_fit();
    }
    value
}

fn valid_email(value: &str) -> bool {
    value.len() <= 320
        && !value.chars().any(char::is_control)
        && !value.chars().any(char::is_whitespace)
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.is_empty()
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        })
        && value.matches('@').count() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AuthKind, MailProtocol};
    #[test]
    fn retained_optional_fields_reuse_storage_without_whitespace_capacity() {
        let value = "  Display name  ".to_owned();
        let pointer = value.as_ptr();
        let clean = clean_optional(Some(value)).unwrap();
        assert_eq!(clean, "Display name");
        assert_eq!(clean.as_ptr(), pointer);
        let padded = format!("{}é{}", " ".repeat(100_000), " ".repeat(100_000));
        let clean = clean_optional(Some(padded)).unwrap();
        assert_eq!(clean, "é");
        assert_eq!(clean.capacity(), "é".len());
    }

    fn account() -> AccountConfig {
        AccountConfig {
            id: 7,
            email: "primary@example.com".into(),
            display_name: Some("Primary".into()),
            name: None,
            avatar_url: None,
            provider: Provider::Gmail,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Gmail,
            username: "primary@example.com".into(),
            jmap_url: String::new(),
            jmap_account_id: None,
            ews_url: String::new(),
            incoming_host: String::new(),
            incoming_port: 993,
            smtp_host: String::new(),
            smtp_port: 465,
            settings: crate::db::testutil::account_settings(),
        }
    }

    #[test]
    fn gmail_aliases_keep_only_accepted_aliases_selectable() {
        let identities = parse_gmail_identities(
            &account(),
            vec![
                GmailSendAs {
                    send_as_email: "primary@example.com".into(),
                    display_name: Some("Primary".into()),
                    reply_to_address: None,
                    is_primary: true,
                    is_default: false,
                    verification_status: None,
                },
                GmailSendAs {
                    send_as_email: "work@example.net".into(),
                    display_name: Some("Work".into()),
                    reply_to_address: None,
                    is_primary: false,
                    is_default: true,
                    verification_status: Some("accepted".into()),
                },
                GmailSendAs {
                    send_as_email: "waiting@example.net".into(),
                    display_name: None,
                    reply_to_address: None,
                    is_primary: false,
                    is_default: false,
                    verification_status: Some("pending".into()),
                },
            ],
        )
        .unwrap();
        assert_eq!(identities.len(), 3);
        assert!(identities[0].is_verified());
        assert!(identities[1].is_verified());
        assert!(!identities[2].is_verified());
        assert!(identities[1].is_provider_default);
    }

    fn manual(email: &str) -> SenderIdentity {
        SenderIdentity {
            account_id: 7,
            email: email.into(),
            display_name: None,
            reply_to_email: None,
            is_primary: false,
            is_provider_default: false,
            verification_status: "accepted".into(),
            last_synced_at: 0,
            source: SenderIdentitySource::Manual,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            bcc: Vec::new(),
        }
    }

    fn address(email: &str) -> Address {
        Address {
            name: None,
            email: email.into(),
        }
    }

    /// Meeting mail from the sign-in address carries the name its other mail
    /// does, the owner's name from the provider only without one (#1219).
    #[test]
    fn the_sign_in_name_comes_from_the_primary_identity() {
        let mut login = manual("login@example.test");
        login.is_primary = true;
        login.display_name = Some("Alex Rivera".into());
        let mut alias = manual("alias@example.test");
        alias.display_name = Some("Alias".into());
        assert_eq!(
            sign_in_name(&[alias.clone(), login.clone()], Some("Owner")).as_deref(),
            Some("Alex Rivera")
        );
        login.display_name = None;
        assert_eq!(
            sign_in_name(&[alias.clone(), login], Some("Owner")).as_deref(),
            Some("Owner")
        );
        assert_eq!(sign_in_name(&[alias], None), None);
    }

    /// Exchange names mail from a Microsoft mailbox after its owner, so only
    /// other servers send with the name the user chooses (#1219).
    #[test]
    fn microsoft_and_exchange_keep_their_own_sender_names() {
        let with = |provider, mail_protocol| AccountConfig {
            provider,
            mail_protocol,
            ..account()
        };
        for (provider, protocol) in [
            (Provider::Gmail, MailProtocol::Gmail),
            (Provider::Generic, MailProtocol::Imap),
            (Provider::Generic, MailProtocol::Pop3),
            (Provider::Generic, MailProtocol::Jmap),
        ] {
            assert!(
                sender_name_choosable(&with(provider, protocol)),
                "{provider:?} {protocol:?}"
            );
        }
        for (provider, protocol) in [
            (Provider::Microsoft, MailProtocol::Graph),
            (Provider::Microsoft, MailProtocol::Imap),
            (Provider::Microsoft, MailProtocol::Exchange),
            (Provider::Generic, MailProtocol::Exchange),
            (Provider::Generic, MailProtocol::Local),
        ] {
            assert!(
                !sender_name_choosable(&with(provider, protocol)),
                "{provider:?} {protocol:?}"
            );
        }
    }

    #[test]
    fn chosen_sender_names_are_one_trimmed_line() {
        let chosen = |name: &str| chosen_sender_name(Some(name.into())).unwrap();
        assert_eq!(chosen_sender_name(None).unwrap(), None);
        assert_eq!(chosen(" \t\r\n "), None);
        assert_eq!(chosen("\u{7}"), None);
        assert_eq!(
            chosen("  Rivera, Alex \"AR\" ").as_deref(),
            Some("Rivera, Alex \"AR\"")
        );
        // A pasted line break, as Windows writes it, or a tab is a space,
        // so nothing gets into the header after the name.
        assert_eq!(
            chosen("Alex\r\nBcc: x@example.com").as_deref(),
            Some("Alex Bcc: x@example.com")
        );
        assert_eq!(
            chosen("Alex\t \u{2028}Rivera\u{7}").as_deref(),
            Some("Alex Rivera")
        );
        assert_eq!(
            chosen(&"é".repeat(MAX_DISPLAY_NAME_CHARS)).map(|name| name.chars().count()),
            Some(MAX_DISPLAY_NAME_CHARS)
        );
        assert!(chosen_sender_name(Some("x".repeat(MAX_DISPLAY_NAME_CHARS + 1))).is_err());
        // Only what would be saved counts.
        assert!(sender_name_fits(&format!(
            " {} ",
            "x".repeat(MAX_DISPLAY_NAME_CHARS)
        )));
        assert!(!sender_name_fits(&"x".repeat(MAX_DISPLAY_NAME_CHARS + 1)));
    }

    fn copy(email: &str) -> Address {
        Address {
            name: None,
            email: email.into(),
        }
    }

    /// The account's copies and each sender identity's own are kept, each
    /// real address once, and an identity's go when it's removed (#252).
    #[tokio::test]
    async fn accounts_and_identities_keep_their_automatic_copies() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        core.save_sender_identity(1, "Sales@Example.test".into(), None, None)
            .await
            .unwrap();
        let settings = |core: &Core| {
            let core = core.clone();
            async move {
                core.list_account_configs()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|config| config.id == 1)
                    .unwrap()
                    .settings
            }
        };

        let saved = core
            .set_automatic_copies(
                1,
                None,
                AutomaticCopies {
                    cc: vec![copy(" boss@example.test "), copy("BOSS@example.test")],
                    bcc: vec![copy("boss@example.test"), copy("archive@example.test")],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            saved,
            AutomaticCopies {
                cc: vec![copy("boss@example.test")],
                bcc: vec![copy("archive@example.test")],
            }
        );
        assert_eq!(settings(&core).await.copies, saved);

        let own = AutomaticCopies {
            cc: Vec::new(),
            bcc: vec![copy("ledger@example.test")],
        };
        core.set_automatic_copies(1, Some("sales@example.test".into()), own.clone())
            .await
            .unwrap();
        assert_eq!(
            settings(&core)
                .await
                .identity_copies
                .get("sales@example.test"),
            Some(&own)
        );

        // Addresses that aren't real, too many, and addresses that aren't
        // the account's identities are refused.
        for (identity, copies) in [
            (
                None,
                AutomaticCopies {
                    cc: vec![copy("not an address")],
                    bcc: Vec::new(),
                },
            ),
            (
                None,
                AutomaticCopies {
                    cc: Vec::new(),
                    bcc: vec![copy("*@example.test")],
                },
            ),
            (
                None,
                AutomaticCopies {
                    cc: (0..=AutomaticCopies::MAX_ADDRESSES)
                        .map(|n| copy(&format!("person{n}@example.test")))
                        .collect(),
                    bcc: Vec::new(),
                },
            ),
            (Some("stranger@example.test".to_owned()), own.clone()),
        ] {
            assert!(
                core.set_automatic_copies(1, identity, copies)
                    .await
                    .is_err()
            );
        }
        assert_eq!(settings(&core).await.copies, saved);

        // Removing the identity removes its copies.
        core.remove_sender_identity(1, "sales@example.test".into())
            .await
            .unwrap();
        assert!(settings(&core).await.identity_copies.is_empty());
        // So does choosing none for one.
        core.set_automatic_copies(1, Some("me@test.dev".into()), own)
            .await
            .unwrap();
        core.set_automatic_copies(1, Some("me@test.dev".into()), AutomaticCopies::default())
            .await
            .unwrap();
        assert!(settings(&core).await.identity_copies.is_empty());
    }

    /// A server with more identities than it lists at once says so, as
    /// Stalwart does from 1.0 (#252).
    #[test]
    fn too_many_jmap_identities_to_list_are_named() {
        let refused = serde_json::from_value::<jmap_client::core::error::MethodError>(
            serde_json::json!({"type": "requestTooLarge"}),
        )
        .unwrap();
        assert_eq!(
            identity_list_error(jmap_client::Error::Method(refused)).to_string(),
            "jmap error: the server has more sender addresses than it lists at once"
        );
    }

    #[test]
    fn jmap_identities_keep_primary_wildcards_and_first_duplicate() {
        let identities = parse_jmap_identities(
            &account(),
            [
                JmapIdentity {
                    name: Some(" Sales "),
                    email: Some("sales@example.com"),
                    reply_to: Some("desk@example.com"),
                    bcc: vec![
                        (Some(" Archive "), "archive@example.com"),
                        (None, "ARCHIVE@example.com"),
                        (None, "*@example.com"),
                        (None, "not an address"),
                    ],
                },
                JmapIdentity {
                    name: Some("Sales (again)"),
                    email: Some("SALES@example.com"),
                    reply_to: None,
                    bcc: Vec::new(),
                },
                JmapIdentity {
                    name: None,
                    email: Some("*@team.example"),
                    reply_to: None,
                    bcc: Vec::new(),
                },
            ],
        )
        .unwrap();
        assert_eq!(identities.len(), 3);
        assert_eq!(identities[0].display_name.as_deref(), Some("Sales"));
        assert_eq!(
            identities[0].reply_to_email.as_deref(),
            Some("desk@example.com")
        );
        // The provider's Bcc, each real address once (RFC 8621 section 6).
        assert_eq!(
            identities[0].bcc,
            [Address {
                name: Some("Archive".into()),
                email: "archive@example.com".into(),
            }]
        );
        assert!(identities[1].is_wildcard());
        assert!(!identities[1].is_selectable());
        // The authenticated address is always present and primary.
        assert!(identities[2].is_primary && identities[2].is_provider_default);
        assert_eq!(identities[2].email, "primary@example.com");

        assert!(
            parse_jmap_identities(
                &account(),
                [JmapIdentity {
                    name: None,
                    email: Some("not an address"),
                    reply_to: None,
                    bcc: Vec::new(),
                }],
            )
            .is_err()
        );
    }

    #[test]
    fn reply_sender_prefers_exact_then_wildcard_then_subaddress() {
        let mut primary = manual("primary@example.com");
        primary.is_primary = true;
        let mut wildcard = manual("*@team.example");
        wildcard.source = SenderIdentitySource::Provider;
        let mut pending = manual("pending@example.com");
        pending.verification_status = "pending".into();
        let identities = vec![primary, manual("alias@example.com"), wildcard, pending];

        let to = [address("friend@else.example"), address("Alias@Example.com")];
        assert_eq!(
            reply_sender(&identities, to.iter()).as_deref(),
            Some("alias@example.com")
        );
        // An exact match anywhere outranks an earlier wildcard match.
        let to = [
            address("sales@team.example"),
            address("primary@example.com"),
        ];
        assert_eq!(
            reply_sender(&identities, to.iter()).as_deref(),
            Some("primary@example.com")
        );
        let to = [address("sales@TEAM.example")];
        assert_eq!(
            reply_sender(&identities, to.iter()).as_deref(),
            Some("sales@TEAM.example")
        );
        let to = [address("alias+newsletter@example.com")];
        assert_eq!(
            reply_sender(&identities, to.iter()).as_deref(),
            Some("alias@example.com")
        );
        let to = [
            address("pending@example.com"),
            address("other@else.example"),
        ];
        assert_eq!(reply_sender(&identities, to.iter()), None);

        assert!(is_own_address(&identities, "ALIAS+x@example.com"));
        assert!(is_own_address(&identities, "anyone@team.example"));
        assert!(!is_own_address(&identities, "pending@example.com"));
        assert!(!is_own_address(&identities, "friend@else.example"));
    }

    #[test]
    fn sender_rejections_are_distinguished_from_other_failures() {
        for message in [
            "553 5.7.1 <alias@example.com>: Sender address rejected: not owned by user login@example.com",
            "550 5.7.60 SMTP; Client does not have permissions to send as this sender",
            "554 5.2.252 SendAsDenied; login@contoso.com not allowed to send as alias@contoso.com",
            "jmap error: forbiddenFrom",
        ] {
            assert!(is_sender_rejection(message), "{message}");
        }
        for message in [
            "550 5.1.1 <nobody@example.com>: Recipient address rejected: User unknown",
            "552 5.3.4 Message size exceeds fixed limit",
            "451 4.3.0 temporary failure",
        ] {
            assert!(!is_sender_rejection(message), "{message}");
        }
    }
}
