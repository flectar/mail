//! Native Gmail REST provider.
//!
//! Gmail accounts read and change mail only through the Gmail API, never IMAP
//! or SMTP. Metadata backfill uses messages.list plus 50-call multipart
//! batches, live reconciliation uses the History API, reads hydrate complete
//! Gmail threads, mutations use native labels, and drafts/sending use the
//! Gmail API. The existing SQLite cache and pending-action queue remain
//! provider-neutral and fully offline-first. The one IMAP connection, in
//! [`idle`], only waits in IDLE to tell the sync of new mail at once.

use super::body_failures::BodyFailure;
use super::engine::{
    PauseEnd, PriorityFetchCmd, SERVER_SEARCH_PAGES, ServerHits, SyncCmd, SyncCtx, caught_up,
    check_interval, current_settings, note_limit, set_state, set_state_error, wait_for_turn,
    wait_out_pause, while_awaited,
};
use super::{drop_agent_save, pacing};
use crate::db::repo::{self, messages::NewMessage};
use crate::error::{CHANGED_ELSEWHERE, CoreError, LimitKind, Result};
use crate::events::{CoreEvent, SyncProgress};
use crate::http_body;
use crate::models::{
    AccountConfig, AccountSettings, Address, AuthKind, AutoReply, DownloadPolicy,
    LabelListVisibility, MailHistory, Provider, ServerSearchCursor, now_ms, roles,
};
use crate::waiting::large_step;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{StreamExt, stream};
use reqwest::{Client, Method, StatusCode, header::CONTENT_TYPE};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

mod changes;
mod filing;
mod history;
mod idle;
mod prefetch;
#[cfg(test)]
mod stand_in;
mod versions;

use changes::Labels;
use filing::{HiddenLabels, LabelMap};
use history::History;

const GMAIL_API: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const GMAIL_BATCH_API: &str = "https://gmail.googleapis.com/batch/gmail/v1";
const SYNC_PAGE_SIZE: usize = 100;
// Gmail expands every multipart batch into concurrent inner requests. Keep
// this comfortably below the per-user concurrency ceiling, leaving room for
// one interactive reader request and other Gmail clients using the account.
const BATCH_SIZE: usize = 10;
// batchDelete is one Gmail API method call for many IDs, unlike a multipart
// batch of individual requests. Keep request bodies bounded on mobile too.
const DELETE_BATCH_SIZE: usize = 500;
const HISTORY_FETCH_CONCURRENCY: usize = 2;
const HISTORY_PAGE_SIZE: usize = 500;
// A full metadata page costs 5 units for messages.list plus 100 * 20 for
// messages.get. At Google's 6,000 units/user/minute, 22 seconds keeps a large
// backfill under quota with headroom for labels, actions, and interactive body
// reads. Batching reduces HTTP overhead; it does not reduce quota-unit cost.
// https://developers.google.com/workspace/gmail/api/reference/quota
const BACKFILL_INTERVAL: Duration = Duration::from_secs(22);
const HTTP_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_GMAIL_JSON_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_GMAIL_BATCH_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_GMAIL_PAGE_TOKEN_BYTES: usize = 16 * 1024;
const MAX_GMAIL_LABELS: usize = 10_000;
const MAX_GMAIL_HEADERS_BYTES: usize = 256 * 1024;
const MAX_GMAIL_MIME_PARTS: usize = 2_000;
const MAX_HISTORY_THREADS_PER_PAGE: usize = 10_000;
const HISTORY_THREAD_BATCH: usize = 4;
/// How often new mail is read while a pass asks for the mail that a full sync
/// didn't find.
const NEW_MAIL_INTERVAL: Duration = Duration::from_secs(60);
/// What a batch of messages' metadata costs of the quota.
const METADATA_BATCH_COST: u32 = BATCH_SIZE as u32 * cost::MESSAGES_GET;
/// What a page of a full sync costs of the quota.
const FULL_PAGE_COST: u32 = cost::MESSAGES_LIST + SYNC_PAGE_SIZE as u32 * cost::MESSAGES_GET;
/// What reading a batch of the history's conversations costs of the quota.
const HISTORY_BATCH_COST: u32 = HISTORY_THREAD_BATCH as u32 * cost::THREADS_GET;
/// Pages of history a check reads on with at once. Past them it goes on with
/// [`history::PAGES_TOGETHER`] at each [`BACKFILL_INTERVAL`], so a history
/// that never ends can't keep the account asking.
const HISTORY_PAGES_AT_ONCE: usize = 100;
const MAX_HISTORY_MESSAGES_PER_BATCH: usize = 10_000;
const MAX_MESSAGES_PER_THREAD: usize = 10_000;
const MAX_DRAFT_PAGES: usize = 100;
const MAX_DRAFTS: usize = 50_000;
const MAX_GMAIL_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
/// messages.batchModify takes at most 1000 ids a call.
const MODIFY_BATCH_SIZE: usize = 1000;
/// A call costs 50 quota units, and a project made since May 2026 has 6000
/// a minute per user: at most 100 calls a minute leaves room for the rest.
const MARK_READ_PACE: Duration = Duration::from_millis(600);
const METADATA_HEADERS: &[&str] = &[
    "Authentication-Results",
    "Bcc",
    "Cc",
    // With the type, what tells a file from an image the body shows.
    "Content-Disposition",
    "Content-ID",
    "Content-Type",
    "Date",
    "Disposition-Notification-Options",
    "Disposition-Notification-To",
    "From",
    "Importance",
    "In-Reply-To",
    "List-Id",
    "List-Post",
    "List-Unsubscribe",
    "List-Unsubscribe-Post",
    "Message-ID",
    "Precedence",
    "Priority",
    "References",
    "Reply-To",
    "Return-Path",
    "Sender",
    "Subject",
    "To",
    "X-MSMail-Priority",
    "X-Priority",
];

type RemoteDraftAttachment = (Option<String>, Option<String>, String, Option<String>);

/// What each Gmail API method costs of the user's quota, in units, as
/// Google lists them at
/// <https://developers.google.com/workspace/gmail/api/reference/quota>. A
/// request that fails costs as much.
pub(crate) mod cost {
    /// What a user may spend in a minute, in each project.
    pub(super) const USER_MINUTE: u32 = 6_000;
    /// What downloads ahead of time may spend in a minute, together with
    /// everything else the account sent in it: a third of a user's quota, so
    /// opening mail, sync and the app on the user's other devices keep the
    /// rest.
    pub(crate) const BACKGROUND_MINUTE: u32 = USER_MINUTE / 3;
    /// What reading the changes since the last check may spend in a minute,
    /// together with everything else the account sent in it. A tenth of the
    /// user's quota stays for opening mail and for what the user does here,
    /// about what a full sync leaves at its interval.
    pub(super) const CHANGES_MINUTE: u32 = USER_MINUTE / 10 * 9;
    pub(super) const GET_PROFILE: u32 = 1;
    pub(super) const HISTORY_LIST: u32 = 2;
    pub(super) const LABELS_LIST: u32 = 1;
    pub(super) const LABELS_GET: u32 = 1;
    pub(super) const LABELS_CREATE: u32 = 5;
    pub(super) const LABELS_UPDATE: u32 = 5;
    /// Google lists no cost for labels.patch, so it counts as labels.update.
    pub(super) const LABELS_PATCH: u32 = LABELS_UPDATE;
    pub(super) const LABELS_DELETE: u32 = 5;
    pub(super) const MESSAGES_LIST: u32 = 5;
    /// messages.get with the `metadata` or `minimal` format.
    pub(super) const MESSAGES_GET: u32 = 20;
    /// messages.get with the `full`, `raw` or `html` format.
    pub(super) const MESSAGES_GET_CONTENT: u32 = 60;
    pub(crate) const MESSAGES_ATTACHMENTS_GET: u32 = 20;
    pub(super) const MESSAGES_MODIFY: u32 = 5;
    pub(super) const MESSAGES_BATCH_MODIFY: u32 = 50;
    pub(super) const MESSAGES_TRASH: u32 = 20;
    pub(super) const MESSAGES_UNTRASH: u32 = 5;
    pub(super) const MESSAGES_DELETE: u32 = 10;
    pub(super) const MESSAGES_BATCH_DELETE: u32 = 50;
    pub(super) const MESSAGES_SEND: u32 = 100;
    pub(super) const MESSAGES_IMPORT: u32 = 25;
    pub(super) const MESSAGES_INSERT: u32 = 25;
    /// threads.get with the `metadata` or `minimal` format.
    pub(super) const THREADS_GET: u32 = 40;
    /// threads.get with the `full` format.
    pub(super) const THREADS_GET_FULL: u32 = 120;
    pub(super) const THREADS_MODIFY: u32 = 10;
    pub(super) const THREADS_TRASH: u32 = 20;
    pub(super) const THREADS_UNTRASH: u32 = 10;
    pub(super) const DRAFTS_LIST: u32 = 5;
    /// drafts.get with the `metadata` or `minimal` format.
    pub(super) const DRAFTS_GET: u32 = 20;
    pub(super) const DRAFTS_CREATE: u32 = 10;
    pub(super) const DRAFTS_UPDATE: u32 = 15;
    pub(super) const DRAFTS_DELETE: u32 = 10;
    pub(super) const DRAFTS_SEND: u32 = 100;
    pub(super) const SEND_AS_LIST: u32 = 1;
    pub(super) const SEND_AS_GET: u32 = 1;
    pub(super) const GET_VACATION: u32 = 1;
    pub(super) const UPDATE_VACATION: u32 = 5;
    pub(super) const FILTERS_LIST: u32 = 1;
    pub(super) const FILTERS_CREATE: u32 = 5;
    pub(super) const FILTERS_DELETE: u32 = 5;
}

#[derive(Clone)]
struct GmailApi {
    /// The client of its requests, and the network it was made for.
    http: std::sync::Arc<std::sync::Mutex<(u64, Client)>>,
    ctx: SyncCtx,
    account: AccountConfig,
    /// Headers the account's rules test (#238), fetched with new mail's
    /// metadata besides [`METADATA_HEADERS`].
    rule_headers: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

#[derive(Debug, Clone)]
struct GmailLabel {
    id: String,
    name: String,
    kind: String,
    background_color: Option<String>,
    text_color: Option<String>,
    /// How Gmail's label list shows it (#253).
    list_visibility: LabelListVisibility,
}

impl GmailApi {
    fn new(ctx: SyncCtx, account: AccountConfig) -> Result<Self> {
        let made_for = crate::net::proxy::generation();
        let http = Self::client(&account)?;
        Ok(Self {
            http: std::sync::Arc::new(std::sync::Mutex::new((made_for, http))),
            ctx,
            account,
            rule_headers: Default::default(),
        })
    }

    /// The client of a request, made anew once the network came back or its
    /// proxy changed: the connections kept from before may be dead.
    fn http(&self) -> Client {
        let now = crate::net::proxy::generation();
        let mut kept = self
            .http
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.0 != now
            && let Ok(client) = Self::client(&self.account)
        {
            *kept = (now, client);
        }
        kept.1.clone()
    }

    fn client(account: &AccountConfig) -> Result<Client> {
        crate::net::proxy::http_builder(account.proxy_owner())
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            // Google's performance guide asks for gzip, with "gzip" in the
            // user agent too. Every body read here is bounded after
            // decompression.
            .gzip(true)
            .user_agent(concat!(
                "Flectar-Mail/",
                env!("CARGO_PKG_VERSION"),
                " (gzip)"
            ))
            .build()
            .map_err(|error| CoreError::Network(error.to_string()))
    }

    /// Fetch the headers `names` with metadata too, as rules test them.
    fn set_rule_headers(&self, names: Vec<String>) {
        if let Ok(mut rule_headers) = self.rule_headers.lock() {
            *rule_headers = names;
        }
    }

    /// The headers a metadata fetch asks for.
    fn metadata_headers(&self) -> Vec<String> {
        let mut headers = METADATA_HEADERS
            .iter()
            .map(|header| (*header).to_owned())
            .collect::<Vec<_>>();
        if let Ok(rule_headers) = self.rule_headers.lock() {
            for name in rule_headers.iter() {
                if !headers.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                    headers.push(name.clone());
                }
            }
        }
        headers
    }

    /// A request of the account goes out that costs `units` of its quota,
    /// which work in the background leaves room for (see [`cost`]).
    fn spend(&self, units: u32) {
        self.ctx.pace.account(self.account.id).spend(units);
    }

    /// When `units` more keep what the account spent in the last minute
    /// within [`cost::CHANGES_MINUTE`], if that isn't now.
    fn short_of_room(&self, units: u32) -> Option<tokio::time::Instant> {
        let pace = self.ctx.pace.account(self.account.id);
        let room = pace.room_at(units, cost::CHANGES_MINUTE);
        (room > tokio::time::Instant::now()).then_some(room)
    }

    async fn token(&self) -> Result<String> {
        self.ctx
            .tokens
            .access_token(self.account.id, Provider::Gmail)
            .await
    }

    async fn get_json(&self, url: &str, units: u32) -> Result<Value> {
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .get(url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }

    async fn post_json(&self, url: &str, body: &Value, units: u32) -> Result<Value> {
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .post(url)
                .bearer_auth(token)
                .json(body)
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }

    async fn put_json(&self, url: &str, body: &Value, units: u32) -> Result<Value> {
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .put(url)
                .bearer_auth(token)
                .json(body)
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }

    async fn patch_json(&self, url: &str, body: &Value, units: u32) -> Result<Value> {
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .patch(url)
                .bearer_auth(token)
                .json(body)
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }

    async fn delete_json(&self, url: &str, units: u32) -> Result<Value> {
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .delete(url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }

    /// The point in Gmail's history that the mailbox API at `base` is at.
    async fn profile_history_id(&self, base: &str) -> Result<String> {
        let history_id = self
            .get_json(&format!("{base}/profile"), cost::GET_PROFILE)
            .await?
            .get("historyId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| CoreError::Other("Gmail profile omitted historyId".into()))?;
        if history_id.len() > MAX_GMAIL_PAGE_TOKEN_BYTES {
            return Err(CoreError::Network(
                "Gmail returned an oversized history cursor".into(),
            ));
        }
        Ok(history_id)
    }

    async fn labels(&self) -> Result<Vec<GmailLabel>> {
        self.labels_at(GMAIL_API).await
    }

    /// The account's labels, from the mailbox API at `base`.
    async fn labels_at(&self, base: &str) -> Result<Vec<GmailLabel>> {
        let value = self
            .get_json(&format!("{base}/labels"), cost::LABELS_LIST)
            .await?;
        let labels = value
            .get("labels")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if labels.len() > MAX_GMAIL_LABELS {
            return Err(CoreError::Network(format!(
                "Gmail returned more than {MAX_GMAIL_LABELS} labels"
            )));
        }
        Ok(labels
            .iter()
            .filter_map(|label| {
                Some(GmailLabel {
                    id: label.get("id")?.as_str()?.to_owned(),
                    name: label.get("name")?.as_str()?.to_owned(),
                    kind: label
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("system")
                        .to_ascii_lowercase(),
                    background_color: label
                        .pointer("/color/backgroundColor")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    text_color: label
                        .pointer("/color/textColor")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    list_visibility: LabelListVisibility::from_gmail(
                        label.get("labelListVisibility").and_then(Value::as_str),
                    ),
                })
            })
            .collect())
    }

    /// How many unread messages carry a label: only labels.get counts them.
    async fn unread_in_label(&self, label_id: &str) -> Result<i64> {
        let label = self
            .get_json(
                &format!(
                    "{GMAIL_API}/labels/{}?fields=messagesUnread",
                    urlencode(label_id)
                ),
                cost::LABELS_GET,
            )
            .await?;
        Ok(label
            .get("messagesUnread")
            .and_then(Value::as_i64)
            .unwrap_or(0))
    }

    async fn sender_identities(&self) -> Result<Vec<crate::models::SenderIdentity>> {
        let value = self
            .get_json(&format!("{GMAIL_API}/settings/sendAs"), cost::SEND_AS_LIST)
            .await?;
        crate::sender_identities::parse_gmail_identities_value(&self.account, value)
    }

    /// A page of Gmail's list of mail, with the mailbox API and the batch
    /// endpoint at `endpoints`, and where the next one starts.
    async fn list_messages_page(
        &self,
        (base, batch): (&str, &str),
        page_token: Option<&str>,
        cutoff: Option<chrono::NaiveDate>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let url = messages_list_url(base, page_token, cutoff);
        let response = self.get_json(&url, cost::MESSAGES_LIST).await?;
        let remote_messages = response
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if remote_messages.len() > SYNC_PAGE_SIZE {
            return Err(CoreError::Network(format!(
                "Gmail returned more than {SYNC_PAGE_SIZE} messages in one sync page"
            )));
        }
        let ids = remote_messages
            .iter()
            .filter_map(|message| message.get("id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut messages = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(BATCH_SIZE) {
            messages.extend(self.batch_metadata_at(batch, chunk).await?);
        }
        let next = gmail_page_token(&response)?;
        Ok((messages, next))
    }

    /// The ids on a page of up to `size` messages that Gmail finds for
    /// `query`, only those with `label` if one is given, with the mailbox API
    /// at `base`, and where the next page starts.
    async fn search_page(
        &self,
        base: &str,
        query: &str,
        size: usize,
        label: Option<&str>,
        page_token: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>)> {
        let mut url = format!("{base}/messages?maxResults={size}&q={}", urlencode(query));
        if let Some(label) = label {
            // Without this, Gmail can leave out mail in Spam and Trash.
            url.push_str("&includeSpamTrash=true&labelIds=");
            url.push_str(&urlencode(label));
        }
        if let Some(token) = page_token {
            url.push_str("&pageToken=");
            url.push_str(&urlencode(token));
        }
        let response = self.get_json(&url, cost::MESSAGES_LIST).await?;
        let ids = response
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|message| message.get("id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        Ok((ids, gmail_page_token(&response)?))
    }

    /// Find a previously accepted send by its stable RFC 5322 Message-ID. This
    /// closes the ambiguous timeout window around drafts.send: on retry we can
    /// prove Gmail already placed the message in Sent instead of sending a
    /// duplicate.
    async fn find_sent_by_message_id(&self, base: &str, message_id: &str) -> Result<Option<Value>> {
        let message_id = message_id.trim().trim_matches(['<', '>']);
        if message_id.is_empty() {
            return Ok(None);
        }
        let query = format!("rfc822msgid:<{message_id}>");
        let value = self
            .get_json(
                &format!(
                    "{base}/messages?maxResults=10&includeSpamTrash=true&q={}",
                    urlencode(&query)
                ),
                cost::MESSAGES_LIST,
            )
            .await?;
        for id in value
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|message| message.get("id").and_then(Value::as_str))
        {
            let resource = self
                .get_json(
                    &format!("{base}/messages/{}?format=metadata", urlencode(id)),
                    cost::MESSAGES_GET,
                )
                .await?;
            let sent = resource
                .get("labelIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|label| label.as_str() == Some("SENT"));
            if sent {
                return Ok(Some(resource));
            }
        }
        Ok(None)
    }

    /// The messages `ids` as their metadata, through the batch endpoint at
    /// `url`, without those that Gmail doesn't have.
    async fn batch_metadata_at(&self, url: &str, ids: &[String]) -> Result<Vec<Value>> {
        Ok(self.batch_at(url, ids).await?.0)
    }

    /// Whether the mailbox at `base` has a message with this Message-ID
    /// anywhere, Spam and Trash included.
    async fn has_message(&self, base: &str, message_id: &str) -> Result<bool> {
        let query = format!("rfc822msgid:<{}>", message_id.trim_matches(['<', '>']));
        let url = format!(
            "{base}/messages?maxResults=1&includeSpamTrash=true&q={}",
            urlencode(&query)
        );
        let found = self.get_json(&url, cost::MESSAGES_LIST).await?;
        Ok(found["messages"]
            .as_array()
            .is_some_and(|messages| !messages.is_empty()))
    }

    /// The messages of `ids` that Gmail has, as their metadata, and the ids of
    /// those that it says it doesn't have, through the batch endpoint at `url`.
    /// An answer that leaves one of them open is an error.
    async fn there_and_gone_at(
        &self,
        url: &str,
        ids: &[String],
    ) -> Result<(Vec<Value>, Vec<String>)> {
        let (there, missing) = self.batch_at(url, ids).await?;
        let told = there
            .iter()
            .filter_map(|message| message.get("id").and_then(Value::as_str))
            .collect::<HashSet<_>>();
        let gone = ids
            .iter()
            .filter(|id| !told.contains(id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if gone.len() != missing {
            return Err(CoreError::Network(format!(
                "Gmail batch left open whether {} messages are gone and said it of {missing}",
                gone.len()
            )));
        }
        Ok((there, gone))
    }

    /// The metadata of the messages `ids`, and how many of them Gmail doesn't
    /// have, through the batch endpoint at `url`.
    async fn batch_at(&self, url: &str, ids: &[String]) -> Result<(Vec<Value>, usize)> {
        if ids.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let boundary = format!("flectar_{:016x}_{}", rand::random::<u64>(), now_ms());
        let body = build_batch_body(ids, &boundary, &self.metadata_headers());
        // Each request in a batch counts on its own.
        let units = cost::MESSAGES_GET.saturating_mul(u32::try_from(ids.len()).unwrap_or(u32::MAX));
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .post(url)
                .bearer_auth(token)
                .header(
                    CONTENT_TYPE,
                    format!("multipart/mixed; boundary={boundary}"),
                )
                .body(body.clone())
                .send()
                .await
                .map_err(network_error)?;
            let result = if !response.status().is_success() {
                google_json(response).await.map(|_| (Vec::new(), 0))
            } else {
                let response_boundary = response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(multipart_boundary)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        CoreError::Network("Gmail batch response omitted boundary".into())
                    })?;
                let text =
                    http_body::text(response, MAX_GMAIL_BATCH_BODY_BYTES, "Gmail batch response")
                        .await?;
                parse_batch_response(&text, &response_boundary, ids.len())
            };
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }

    /// A message's original bytes from the mailbox API at `base`. `size` is
    /// about how many there are.
    async fn raw_message_at(
        &self,
        base: &str,
        provider_message_id: &str,
        size: u64,
    ) -> Result<Vec<u8>> {
        let url = format!(
            "{base}/messages/{}?format=raw",
            urlencode(provider_message_id)
        );
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(cost::MESSAGES_GET_CONTENT);
            let response = self
                .http()
                .get(&url)
                .bearer_auth(token)
                // A large message gets time to arrive, as base64, at 64 KiB/s.
                .timeout(crate::net::timeouts::for_size(HTTP_TIMEOUT, size * 4 / 3))
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            let value = result?;
            let raw = value
                .get("raw")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::NotFound("the Gmail message's original".into()))?;
            return decode_gmail_data(raw);
        }
        Err(CoreError::NeedsReauth)
    }

    /// A message whole, in Gmail's `full` format, from the mailbox API at
    /// `base`.
    async fn message_full_at(&self, base: &str, message_id: &str) -> Result<Value> {
        self.get_json(
            &format!("{base}/messages/{}?format=full", urlencode(message_id)),
            cost::MESSAGES_GET_CONTENT,
        )
        .await
    }

    async fn thread(&self, thread_id: &str, full: bool) -> Result<Value> {
        self.thread_at(GMAIL_API, thread_id, full).await
    }

    /// [`Self::thread`] with the mailbox API at `base`.
    async fn thread_at(&self, base: &str, thread_id: &str, full: bool) -> Result<Value> {
        let mut url = format!(
            "{base}/threads/{}?format={}",
            urlencode(thread_id),
            if full { "full" } else { "metadata" }
        );
        if !full {
            for header in self.metadata_headers() {
                url.push_str("&metadataHeaders=");
                url.push_str(&urlencode(&header));
            }
        }
        let units = if full {
            cost::THREADS_GET_FULL
        } else {
            cost::THREADS_GET
        };
        self.get_json(&url, units).await
    }

    /// Changes the labels of a message, with the mailbox API at `base`, as
    /// the requests after it are.
    async fn modify_message(&self, base: &str, message_id: &str, labels: &Labels) -> Result<()> {
        ignore_not_found(
            self.post_json(
                &format!("{base}/messages/{}/modify", urlencode(message_id)),
                &labels_to_change(labels),
                cost::MESSAGES_MODIFY,
            )
            .await,
        )
    }

    /// Changes the labels of up to [`MODIFY_BATCH_SIZE`] messages at once.
    async fn modify_messages(
        &self,
        base: &str,
        message_ids: &[&str],
        labels: &Labels,
    ) -> Result<()> {
        let mut body = labels_to_change(labels);
        body["ids"] = json!(message_ids);
        self.post_json(
            &format!("{base}/messages/batchModify"),
            &body,
            cost::MESSAGES_BATCH_MODIFY,
        )
        .await?;
        Ok(())
    }

    async fn modify_thread(&self, base: &str, thread_id: &str, labels: &Labels) -> Result<()> {
        ignore_not_found(
            self.post_json(
                &format!("{base}/threads/{}/modify", urlencode(thread_id)),
                &labels_to_change(labels),
                cost::THREADS_MODIFY,
            )
            .await,
        )
    }

    async fn trash_message(&self, base: &str, message_id: &str) -> Result<()> {
        ignore_not_found(
            self.post_json(
                &format!("{base}/messages/{}/trash", urlencode(message_id)),
                &json!({}),
                cost::MESSAGES_TRASH,
            )
            .await,
        )
    }

    async fn untrash_message(&self, base: &str, message_id: &str) -> Result<()> {
        ignore_not_found(
            self.post_json(
                &format!("{base}/messages/{}/untrash", urlencode(message_id)),
                &json!({}),
                cost::MESSAGES_UNTRASH,
            )
            .await,
        )
    }

    async fn delete_message(&self, base: &str, message_id: &str) -> Result<()> {
        ignore_not_found(
            self.delete_json(
                &format!("{base}/messages/{}", urlencode(message_id)),
                cost::MESSAGES_DELETE,
            )
            .await,
        )
    }

    /// Deletes up to [`DELETE_BATCH_SIZE`] messages for good. Google's
    /// reference says that some may be gone already.
    async fn delete_messages(&self, base: &str, message_ids: &[&str]) -> Result<()> {
        self.post_json(
            &format!("{base}/messages/batchDelete"),
            &json!({ "ids": message_ids }),
            cost::MESSAGES_BATCH_DELETE,
        )
        .await?;
        Ok(())
    }

    /// Mark read every unread message with `label` that arrived before
    /// `before`, in seconds (#234). The ids come first, so taking UNREAD off
    /// doesn't move the pages; then a thousand at a time, paced so a big
    /// label stays inside a minute's quota. A retry finds only what is
    /// still unread. Mail in Spam and Trash keeps its labels, but only the
    /// lists of those two show it.
    async fn mark_label_read(&self, label: &str, before: i64) -> Result<()> {
        let query = format!("is:unread before:{before}");
        let mut ids = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_page_tokens = HashSet::new();
        loop {
            let mut url = format!(
                "{GMAIL_API}/messages?labelIds={}&q={}&includeSpamTrash={}&maxResults=500",
                urlencode(label),
                urlencode(&query),
                lists_spam_or_trash(label)
            );
            if let Some(token) = page_token.as_deref() {
                url.push_str("&pageToken=");
                url.push_str(&urlencode(token));
            }
            let page = self.get_json(&url, cost::MESSAGES_LIST).await?;
            ids.extend(
                page.get("messages")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|message| message.get("id").and_then(Value::as_str))
                    .map(str::to_owned),
            );
            page_token = page
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match page_token.as_deref() {
                None => break,
                Some(token)
                    if token.len() > MAX_GMAIL_PAGE_TOKEN_BYTES
                        || !seen_page_tokens.insert(token.to_owned()) =>
                {
                    return Err(CoreError::Network(
                        "Gmail returned an invalid page cursor".into(),
                    ));
                }
                Some(_) => {}
            }
        }
        for (index, batch) in ids.chunks(MODIFY_BATCH_SIZE).enumerate() {
            if index > 0 {
                tokio::time::sleep(MARK_READ_PACE).await;
            }
            self.post_json(
                &format!("{GMAIL_API}/messages/batchModify"),
                &json!({ "ids": batch, "removeLabelIds": ["UNREAD"] }),
                cost::MESSAGES_BATCH_MODIFY,
            )
            .await?;
        }
        Ok(())
    }

    async fn empty_trash(&self) -> Result<()> {
        let mut ids = std::collections::HashSet::new();
        let mut page_token: Option<String> = None;
        let mut seen_page_tokens = std::collections::HashSet::new();
        loop {
            let mut url =
                format!("{GMAIL_API}/messages?labelIds=TRASH&includeSpamTrash=true&maxResults=500");
            if let Some(token) = page_token.as_deref() {
                url.push_str("&pageToken=");
                url.push_str(&urlencode(token));
            }
            let page = self.get_json(&url, cost::MESSAGES_LIST).await?;
            if let Some(messages) = page.get("messages").and_then(Value::as_array) {
                for message in messages {
                    if let Some(id) = message.get("id").and_then(Value::as_str) {
                        ids.insert(id.to_owned());
                    }
                }
            }
            page_token = page
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match page_token.as_deref() {
                None => break,
                Some(token)
                    if token.len() > MAX_GMAIL_PAGE_TOKEN_BYTES
                        || !seen_page_tokens.insert(token.to_owned()) =>
                {
                    return Err(CoreError::Network(
                        "Gmail returned an invalid Trash page cursor".into(),
                    ));
                }
                Some(_) => {}
            }
        }
        let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
        for batch in ids.chunks(DELETE_BATCH_SIZE) {
            self.delete_messages(GMAIL_API, batch).await?;
        }
        Ok(())
    }

    async fn trash_thread(&self, base: &str, thread_id: &str) -> Result<()> {
        ignore_not_found(
            self.post_json(
                &format!("{base}/threads/{}/trash", urlencode(thread_id)),
                &json!({}),
                cost::THREADS_TRASH,
            )
            .await,
        )
    }

    async fn untrash_thread(&self, base: &str, thread_id: &str) -> Result<()> {
        ignore_not_found(
            self.post_json(
                &format!("{base}/threads/{}/untrash", urlencode(thread_id)),
                &json!({}),
                cost::THREADS_UNTRASH,
            )
            .await,
        )
    }

    async fn attachment(&self, message_id: &str, attachment_id: &str) -> Result<Vec<u8>> {
        self.attachment_at(GMAIL_API, message_id, attachment_id)
            .await
    }

    /// [`Self::attachment`] from the mailbox API at `base`.
    async fn attachment_at(
        &self,
        base: &str,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<Vec<u8>> {
        let value = self
            .get_json(
                &format!(
                    "{base}/messages/{}/attachments/{}",
                    urlencode(message_id),
                    urlencode(attachment_id)
                ),
                cost::MESSAGES_ATTACHMENTS_GET,
            )
            .await?;
        let encoded = value
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Other("Gmail attachment omitted data".into()))?;
        if encoded.len() > MAX_GMAIL_ATTACHMENT_BYTES.saturating_mul(4).div_ceil(3) + 4 {
            return Err(CoreError::Other(format!(
                "Gmail attachment exceeds the {} MiB safety limit",
                MAX_GMAIL_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }
        let bytes = decode_gmail_data(encoded)?;
        if bytes.len() > MAX_GMAIL_ATTACHMENT_BYTES {
            return Err(CoreError::Other(format!(
                "Gmail attachment exceeds the {} MiB safety limit",
                MAX_GMAIL_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }
        Ok(bytes)
    }

    async fn create_label(&self, name: &str, color: Option<&str>) -> Result<GmailLabel> {
        let mut body = json!({
            "name": name,
            "labelListVisibility": "labelShow",
            "messageListVisibility": "show"
        });
        if let Some(background) = color.and_then(gmail_palette_color) {
            body["color"] = json!({
                "backgroundColor": background,
                "textColor": contrasting_text(background),
            });
        }
        let value = self
            .post_json(&format!("{GMAIL_API}/labels"), &body, cost::LABELS_CREATE)
            .await?;
        Ok(GmailLabel {
            id: required_string(&value, "id")?.to_owned(),
            name: value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(name)
                .to_owned(),
            kind: "user".into(),
            background_color: value
                .pointer("/color/backgroundColor")
                .and_then(Value::as_str)
                .map(str::to_owned),
            text_color: value
                .pointer("/color/textColor")
                .and_then(Value::as_str)
                .map(str::to_owned),
            list_visibility: LabelListVisibility::from_gmail(
                value.get("labelListVisibility").and_then(Value::as_str),
            ),
        })
    }

    async fn update_label(&self, provider_id: &str, name: &str, color: Option<&str>) -> Result<()> {
        self.update_label_at(GMAIL_API, provider_id, name, color)
            .await
    }

    /// Renames and recolors a label with labels.patch, which changes only
    /// what it's given: labels.update replaces the whole label, and Gmail
    /// requires its list visibilities too.
    async fn update_label_at(
        &self,
        base: &str,
        provider_id: &str,
        name: &str,
        color: Option<&str>,
    ) -> Result<()> {
        let mut body = json!({ "name": name });
        if let Some(background) = color.and_then(gmail_palette_color) {
            body["color"] = json!({
                "backgroundColor": background,
                "textColor": contrasting_text(background),
            });
        }
        self.patch_json(
            &format!("{base}/labels/{}", urlencode(provider_id)),
            &body,
            cost::LABELS_PATCH,
        )
        .await?;
        Ok(())
    }

    async fn set_label_list_visibility(
        &self,
        provider_id: &str,
        visibility: LabelListVisibility,
    ) -> Result<()> {
        self.set_label_list_visibility_at(GMAIL_API, provider_id, visibility)
            .await
    }

    /// Sets how Gmail's label list shows a label (#253), with labels.patch
    /// as a rename. A label deleted in the meantime has nothing left to show.
    async fn set_label_list_visibility_at(
        &self,
        base: &str,
        provider_id: &str,
        visibility: LabelListVisibility,
    ) -> Result<()> {
        ignore_not_found(
            self.patch_json(
                &format!("{base}/labels/{}", urlencode(provider_id)),
                &json!({ "labelListVisibility": visibility.as_gmail() }),
                cost::LABELS_PATCH,
            )
            .await,
        )
    }

    async fn delete_label(&self, provider_id: &str) -> Result<()> {
        ignore_not_found(
            self.delete_json(
                &format!("{GMAIL_API}/labels/{}", urlencode(provider_id)),
                cost::LABELS_DELETE,
            )
            .await,
        )
    }

    /// The drafts' ids and their messages', with the mailbox API at `base`.
    async fn list_drafts_at(&self, base: &str) -> Result<Vec<(String, String)>> {
        let mut output = Vec::new();
        let mut page: Option<String> = None;
        let mut seen_page_tokens = HashSet::new();
        for _ in 0..MAX_DRAFT_PAGES {
            // Drafts in Spam and Trash too, which Gmail leaves out unless
            // asked. Without its draft id, an edit to a draft in Trash would
            // make a second draft, and discarding it would leave it there.
            let mut url = format!("{base}/drafts?maxResults=500&includeSpamTrash=true");
            if let Some(token) = page.as_deref() {
                url.push_str("&pageToken=");
                url.push_str(&urlencode(token));
            }
            let value = self.get_json(&url, cost::DRAFTS_LIST).await?;
            for draft in value
                .get("drafts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if output.len() == MAX_DRAFTS {
                    return Err(CoreError::Network(format!(
                        "Gmail returned more than {MAX_DRAFTS} drafts"
                    )));
                }
                let (Some(draft_id), Some(message_id)) = (
                    draft.get("id").and_then(Value::as_str),
                    draft.pointer("/message/id").and_then(Value::as_str),
                ) else {
                    continue;
                };
                output.push((draft_id.to_owned(), message_id.to_owned()));
            }
            page = gmail_page_token(&value)?;
            match page.as_ref() {
                Some(token) if !seen_page_tokens.insert(token.clone()) => {
                    return Err(CoreError::Network(
                        "Gmail repeated a draft page token".into(),
                    ));
                }
                Some(_) => {}
                None => return Ok(output),
            }
        }
        Err(CoreError::Network(format!(
            "Gmail exceeded the {MAX_DRAFT_PAGES}-page draft safety limit"
        )))
    }

    async fn upsert_draft(
        &self,
        draft_id: Option<&str>,
        raw: &[u8],
        thread_id: Option<&str>,
    ) -> Result<Value> {
        self.upsert_draft_at(GMAIL_UPLOAD_API, draft_id, raw, thread_id)
            .await
    }

    async fn upsert_draft_at(
        &self,
        base: &str,
        draft_id: Option<&str>,
        raw: &[u8],
        thread_id: Option<&str>,
    ) -> Result<Value> {
        let (method, url, units) = match draft_id.filter(|id| !id.is_empty()) {
            Some(id) => (
                Method::PUT,
                format!("{base}/drafts/{}?uploadType=multipart", urlencode(id)),
                cost::DRAFTS_UPDATE,
            ),
            None => (
                Method::POST,
                format!("{base}/drafts?uploadType=multipart"),
                cost::DRAFTS_CREATE,
            ),
        };
        let mut metadata = json!({"message": {}});
        if let Some(id) = thread_id {
            metadata["message"]["threadId"] = json!(id);
        }
        self.upload_multipart(method, &url, &metadata, raw, units)
            .await
    }

    async fn delete_draft(&self, draft_id: &str) -> Result<()> {
        ignore_not_found(
            self.delete_json(
                &format!("{GMAIL_API}/drafts/{}", urlencode(draft_id)),
                cost::DRAFTS_DELETE,
            )
            .await,
        )
    }

    /// Send a message as it is, in `thread_id`'s Gmail thread.
    async fn send_raw(&self, raw: &[u8], thread_id: Option<&str>) -> Result<Value> {
        self.post_json(
            &format!("{GMAIL_API}/messages/send"),
            &json!({
                "raw": URL_SAFE_NO_PAD.encode(raw),
                "threadId": thread_id,
            }),
            cost::MESSAGES_SEND,
        )
        .await
    }

    async fn send_draft(&self, base: &str, draft_id: &str) -> Result<Value> {
        self.post_json(
            &format!("{base}/drafts/send"),
            &json!({ "id": draft_id }),
            cost::DRAFTS_SEND,
        )
        .await
    }

    /// The draft as Gmail holds it now, with the id of its message, which
    /// changes with every edit.
    async fn get_draft(&self, draft_id: &str) -> Result<Value> {
        self.get_json(
            &format!("{GMAIL_API}/drafts/{}?format=minimal", urlencode(draft_id)),
            cost::DRAFTS_GET,
        )
        .await
    }

    /// Re-check the exact identity at provider I/O time. A cached alias may
    /// have been revoked after the composer opened; Gmail must remain the
    /// authority on whether the From address is still usable.
    /// Confirm `email` is a usable SendAs address right now and return its
    /// configured Reply-To, which Gmail only applies itself in its web UI.
    async fn validate_sender_identity(&self, email: &str) -> Result<Option<Address>> {
        let value = self
            .get_json(
                &format!("{GMAIL_API}/settings/sendAs/{}", urlencode(email)),
                cost::SEND_AS_GET,
            )
            .await
            .map_err(|error| match error {
                CoreError::NotFound(_) => CoreError::Other(format!(
                    "{email} is no longer an authorized Gmail sender identity"
                )),
                other => other,
            })?;
        let returned = required_string(&value, "sendAsEmail")?;
        let primary = value
            .get("isPrimary")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let accepted = value.get("verificationStatus").and_then(Value::as_str) == Some("accepted");
        if !returned.eq_ignore_ascii_case(email) || !(primary || accepted) {
            return Err(CoreError::Other(format!(
                "{email} is not a verified Gmail sender identity"
            )));
        }
        Ok(value
            .get("replyToAddress")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|reply_to| {
                !reply_to.is_empty()
                    && !reply_to.eq_ignore_ascii_case(email)
                    && !reply_to
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                    && reply_to.contains('@')
            })
            .map(|reply_to| Address {
                name: None,
                email: reply_to.to_owned(),
            }))
    }
}

/// Whether a label's list shows mail in Spam and Trash.
pub(crate) fn lists_spam_or_trash(label: &str) -> bool {
    matches!(label, "SPAM" | "TRASH")
}

fn messages_list_url(
    base: &str,
    page_token: Option<&str>,
    cutoff: Option<chrono::NaiveDate>,
) -> String {
    let mut url = format!("{base}/messages?maxResults={SYNC_PAGE_SIZE}&includeSpamTrash=true");
    if let Some(cutoff) = cutoff {
        // Gmail interprets date-only search terms in Pacific Time. Use an
        // epoch one second before our inclusive UTC cleanup boundary because
        // Gmail's `after:` operator itself is exclusive.
        let seconds = cutoff
            .and_time(chrono::NaiveTime::MIN)
            .and_utc()
            .timestamp()
            .saturating_sub(1);
        let query = format!("after:{seconds}");
        url.push_str("&q=");
        url.push_str(&urlencode(&query));
    }
    if let Some(token) = page_token.filter(|value| !value.is_empty()) {
        url.push_str("&pageToken=");
        url.push_str(&urlencode(token));
    }
    url
}

/// Provider mutations are replayed from a durable offline queue. If the
/// resource disappeared independently (another client, or a retried request
/// whose response was lost), the requested end state has already been reached.
fn ignore_not_found(result: Result<Value>) -> Result<()> {
    match result {
        Ok(_) | Err(CoreError::NotFound(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

/// `labels` as Gmail's requests to change them take them.
fn labels_to_change(labels: &Labels) -> Value {
    let turned = |wanted: bool| {
        let labels = labels.iter().filter(|(_, on)| **on == wanted);
        labels.map(|(id, _)| id.as_str()).collect::<Vec<_>>()
    };
    json!({ "addLabelIds": turned(true), "removeLabelIds": turned(false) })
}

/// The address stays out of the error: it may hold the id of a message, or
/// the Message-ID a search looks for.
fn network_error(error: reqwest::Error) -> CoreError {
    // A failed TLS handshake reached the server, so the device isn't
    // offline, though the HTTP client counts it as a failure to connect.
    if crate::net::tls::is_handshake_failure(&error) {
        CoreError::Network(crate::jmap::client::transport_failure(error))
    } else if error.is_timeout() || error.is_connect() {
        CoreError::Offline
    } else {
        CoreError::Network(error.without_url().to_string())
    }
}

/// Why Gmail answers a 403 when the domain's administrator turned the app or
/// Gmail off, which trying again doesn't change.
const DOMAIN_POLICY: &str = "domainPolicy";
const DOMAIN_POLICY_NOTE: &str = " (domainPolicy)";

/// What stands for Gmail's words when neither it nor its status has any.
const NO_WORDS: &str = "Gmail request failed";

/// Gmail's own words in an error made here from one of its answers, or
/// `Some(None)` when the answer had none. `None` for what is no answer.
pub(crate) fn server_words(reason: &str) -> Option<Option<&str>> {
    let answer = reason.strip_prefix("Gmail ")?;
    let answer = answer.strip_prefix("batch ").unwrap_or(answer);
    let (status, words) = answer.split_once(": ")?;
    status.get(..3)?.parse::<u16>().ok()?;
    let words = words
        .strip_suffix(DOMAIN_POLICY_NOTE)
        .unwrap_or(words)
        .trim();
    // Without words the status stands in for them.
    let own =
        words.is_empty() || words == status || status.get(4..) == Some(words) || words == NO_WORDS;
    Some((!own).then_some(words))
}

async fn google_json(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let named_wait = crate::net::retry_after::of(response.headers());
    let body = http_body::text(response, MAX_GMAIL_JSON_BODY_BYTES, "Gmail JSON response").await?;
    if status.is_success() {
        if status == StatusCode::NO_CONTENT || body.trim().is_empty() {
            return Ok(Value::Null);
        }
        return serde_json::from_str(&body)
            .map_err(|error| CoreError::Network(format!("invalid Gmail JSON: {error}")));
    }
    let value = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
    let reason = value
        .pointer("/error/errors/0/reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or_else(|| status.canonical_reason().unwrap_or(NO_WORDS));
    if let Some(limit) = google_limit(status, reason, message, named_wait) {
        return Err(limit);
    }
    if status == StatusCode::UNAUTHORIZED
        || (status == StatusCode::FORBIDDEN
            && matches!(
                reason,
                "authError" | "forbidden" | "insufficientPermissions"
            ))
    {
        return Err(CoreError::NeedsReauth);
    }
    if status == StatusCode::NOT_FOUND {
        return Err(CoreError::NotFound(format!("Gmail resource: {message}")));
    }
    if status.is_server_error() {
        return Err(CoreError::Network(format!("Gmail {status}: {message}")));
    }
    if reason == DOMAIN_POLICY {
        return Err(CoreError::Other(format!(
            "Gmail {status}: {message}{DOMAIN_POLICY_NOTE}"
        )));
    }
    Err(CoreError::Other(format!("Gmail {status}: {message}")))
}

/// Gmail asking to slow down: a 429, or a rate or quota reason, as Google's
/// "Resolve errors" guide lists them. Its backendError is a server error,
/// tried again as one. The wait is the Retry-After field's, else the time
/// some messages name, as in "User-rate limit exceeded.  Retry after
/// 2024-07-16T05:46:20.345Z".
fn google_limit(
    status: StatusCode,
    reason: &str,
    message: &str,
    retry_after: Option<Duration>,
) -> Option<CoreError> {
    if status != StatusCode::TOO_MANY_REQUESTS && !google_quota_reason(reason) {
        return None;
    }
    Some(CoreError::RateLimited {
        service: "Gmail".into(),
        // "Too many concurrent requests for user".
        kind: if message.to_ascii_lowercase().contains("concurrent") {
            LimitKind::Connections
        } else {
            LimitKind::Requests
        },
        retry_after: retry_after.or_else(|| retry_after_in_message(message)),
        detail: message.to_owned(),
    })
}

fn google_quota_reason(reason: &str) -> bool {
    matches!(
        reason,
        "rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded" | "dailyLimitExceeded"
    )
}

/// The wait until the time a Gmail message names after "Retry after".
fn retry_after_in_message(message: &str) -> Option<Duration> {
    const MARKER: &str = "retry after ";
    // Lowercasing ASCII keeps every byte where it was.
    let start = message.to_ascii_lowercase().find(MARKER)? + MARKER.len();
    let stamp = message[start..]
        .split_whitespace()
        .next()?
        .trim_end_matches(['.', ',', ';', ')']);
    let at = chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
    crate::net::retry_after::until(at.with_timezone(&chrono::Utc), chrono::Utc::now())
}

fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CoreError::Other(format!("Gmail response omitted {field}")))
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn build_batch_body(ids: &[String], boundary: &str, headers: &[String]) -> String {
    let mut output = String::new();
    for (index, id) in ids.iter().enumerate() {
        output.push_str("--");
        output.push_str(boundary);
        output.push_str("\r\nContent-Type: application/http\r\nContent-ID: <flectar-");
        output.push_str(&index.to_string());
        output.push_str(">\r\n\r\nGET /gmail/v1/users/me/messages/");
        output.push_str(&urlencode(id));
        output.push_str("?format=metadata");
        for header in headers {
            output.push_str("&metadataHeaders=");
            output.push_str(&urlencode(header));
        }
        output.push_str(" HTTP/1.1\r\nAccept: application/json\r\n\r\n");
    }
    output.push_str("--");
    output.push_str(boundary);
    output.push_str("--\r\n");
    output
}

fn multipart_boundary(content_type: &str) -> Option<&str> {
    content_type.split(';').find_map(|part| {
        part.trim()
            .strip_prefix("boundary=")
            .map(|value| value.trim_matches('"'))
            .filter(|value| !value.is_empty())
    })
}

/// The messages in Gmail's answer to a batch, and how many it doesn't have.
fn parse_batch_response(
    body: &str,
    boundary: &str,
    expected_parts: usize,
) -> Result<(Vec<Value>, usize)> {
    let marker = format!("--{boundary}");
    let mut seen = 0usize;
    let mut missing = 0usize;
    let mut messages = Vec::with_capacity(expected_parts);
    for raw in body.split(&marker).skip(1) {
        let part = raw.trim();
        if part.is_empty() || part == "--" || part.starts_with("--\n") || part.starts_with("--\r\n")
        {
            continue;
        }
        seen += 1;
        let (_, nested) = split_header_block(part)
            .ok_or_else(|| CoreError::Network("malformed Gmail batch part".into()))?;
        let (headers, response_body) = split_header_block(nested)
            .ok_or_else(|| CoreError::Network("malformed Gmail batch response".into()))?;
        let status = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse::<u16>().ok())
            .and_then(|value| StatusCode::from_u16(value).ok())
            .ok_or_else(|| CoreError::Network("invalid Gmail batch status".into()))?;
        if status == StatusCode::NOT_FOUND {
            missing += 1;
            continue;
        }
        if !status.is_success() {
            let error = serde_json::from_str::<Value>(response_body.trim()).unwrap_or(Value::Null);
            let reason = error
                .pointer("/error/errors/0/reason")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let message = error
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| status.to_string());
            let named_wait = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.trim().eq_ignore_ascii_case("retry-after"))
                .and_then(|(_, value)| crate::net::retry_after::parse(value, chrono::Utc::now()));
            return Err(
                if let Some(limit) = google_limit(status, reason, &message, named_wait) {
                    limit
                } else if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                    CoreError::NeedsReauth
                } else if status.is_server_error() {
                    CoreError::Network(format!("Gmail batch {status}: {message}"))
                } else {
                    CoreError::Other(format!("Gmail batch {status}: {message}"))
                },
            );
        }
        messages.push(
            serde_json::from_str(response_body.trim()).map_err(|error| {
                CoreError::Network(format!("invalid Gmail batch JSON: {error}"))
            })?,
        );
    }
    if seen != expected_parts {
        return Err(CoreError::Network(format!(
            "Gmail batch returned {seen} of {expected_parts} parts"
        )));
    }
    Ok((messages, missing))
}

fn split_header_block(value: &str) -> Option<(&str, &str)> {
    value
        .find("\r\n\r\n")
        .map(|position| (&value[..position], &value[position + 4..]))
        .or_else(|| {
            value
                .find("\n\n")
                .map(|position| (&value[..position], &value[position + 2..]))
        })
}

fn gmail_page_token(value: &Value) -> Result<Option<String>> {
    let token = value.get("nextPageToken").and_then(Value::as_str);
    if token.is_some_and(|token| token.len() > MAX_GMAIL_PAGE_TOKEN_BYTES) {
        return Err(CoreError::Network(
            "Gmail returned an oversized page token".into(),
        ));
    }
    Ok(token.filter(|token| !token.is_empty()).map(str::to_owned))
}

fn decode_gmail_data(value: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(value.trim_end_matches('='))
        .map_err(|error| CoreError::Mime(format!("invalid Gmail base64url data: {error}")))
}

fn contrasting_text(background: &str) -> &'static str {
    let value = background.trim_start_matches('#');
    let rgb = u32::from_str_radix(value, 16).unwrap_or(0x6b7280);
    let r = (rgb >> 16) & 0xff;
    let g = (rgb >> 8) & 0xff;
    let b = rgb & 0xff;
    if r * 299 + g * 587 + b * 114 > 150_000 {
        "#000000"
    } else {
        "#ffffff"
    }
}

/// Gmail accepts only its documented label palette, not arbitrary CSS hex.
/// Keep arbitrary local colors local rather than making label creation fail.
fn gmail_palette_color(value: &str) -> Option<&str> {
    const COLORS: &[&str] = &[
        "#000000", "#434343", "#666666", "#999999", "#cccccc", "#efefef", "#f3f3f3", "#ffffff",
        "#fb4c2f", "#ffad46", "#fad165", "#16a765", "#43d692", "#4a86e8", "#a479e2", "#f691b3",
        "#f6c5be", "#ffe6c7", "#fef1d1", "#b9e4d0", "#c6f3de", "#c9daf8", "#e4d7f5", "#fcdee8",
        "#efa093", "#ffd6a2", "#fce8b3", "#89d3b2", "#a0eac9", "#a4c2f4", "#d0bcf1", "#fbc8d9",
        "#e66550", "#ffbc6b", "#fcda83", "#44b984", "#68dfa9", "#6d9eeb", "#b694e8", "#f7a7c0",
        "#cc3a21", "#eaa041", "#f2c960", "#149e60", "#3dc789", "#3c78d8", "#8e63ce", "#e07798",
        "#ac2b16", "#cf8933", "#d5ae49", "#0b804b", "#2a9c68", "#285bac", "#653e9b", "#b65775",
        "#822111", "#a46a21", "#aa8831", "#076239", "#1a764d", "#1c4587", "#41236d", "#83334c",
    ];
    COLORS
        .iter()
        .copied()
        .find(|allowed| allowed.eq_ignore_ascii_case(value))
}

fn system_role(label_id: &str) -> Option<&'static str> {
    match label_id {
        "INBOX" => Some(roles::INBOX),
        "SENT" => Some(roles::SENT),
        "DRAFT" => Some(roles::DRAFTS),
        "TRASH" => Some(roles::TRASH),
        "SPAM" => Some(roles::SPAM),
        _ => None,
    }
}

async fn sync_labels(ctx: &SyncCtx, config: &AccountConfig, api: &GmailApi) -> Result<()> {
    let labels = api.labels().await?;
    store_labels(ctx, config.id, labels).await
}

/// Keeps the account's labels as labels.list gave them.
async fn store_labels(ctx: &SyncCtx, account_id: i64, labels: Vec<GmailLabel>) -> Result<()> {
    let thread_ids = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // An edit made here that hasn't reached Gmail yet wins over what
            // Gmail lists until it has, as labels list on every pass (#253).
            let pending = repo::gmail::pending_label_edits(&tx, account_id)?;
            let favorites = repo::favorite_folders::of_account(&tx, account_id)?;

            // Archive is a Gmail state (absence of INBOX), not a provider
            // label. All Mail is similarly synthetic for the existing folder
            // UI; every Gmail message receives that membership.
            repo::folders::upsert(
                &tx,
                account_id,
                "[Gmail]/Archive",
                Some("/"),
                Some(roles::ARCHIVE),
            )?;
            repo::folders::upsert(
                &tx,
                account_id,
                "[Gmail]/All Mail",
                Some("/"),
                Some(roles::ALL),
            )?;

            for (position, label) in labels.iter().enumerate() {
                let role = system_role(&label.id);
                // Renamed or recolored here, and not in Gmail yet.
                let renamed = pending.renamed.contains(&label.id);
                let folder_id = if role.is_some() || label.kind == "user" {
                    let existing: Option<i64> = tx
                        .query_row(
                            "SELECT folder_id FROM gmail_labels
                             WHERE account_id = ?1 AND provider_id = ?2",
                            params![account_id, label.id],
                            |row| row.get(0),
                        )
                        .optional()?
                        .flatten();
                    let folder_name = if label.kind == "user" {
                        label.name.as_str()
                    } else {
                        label.id.as_str()
                    };
                    Some(match existing {
                        Some(folder_id) => {
                            tx.execute(
                                "UPDATE folders
                                    SET path = CASE WHEN ?4 THEN path ELSE ?2 END,
                                        delimiter = '/', role = ?3
                                  WHERE id = ?1",
                                params![folder_id, folder_name, role, renamed],
                            )?;
                            folder_id
                        }
                        None => {
                            repo::folders::upsert(&tx, account_id, folder_name, Some("/"), role)?
                        }
                    })
                } else {
                    None
                };

                let previous_local_label_id: Option<i64> = tx
                    .query_row(
                        "SELECT local_label_id FROM gmail_labels
                         WHERE account_id = ?1 AND provider_id = ?2",
                        params![account_id, label.id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
                let local_label_id = if label.kind == "user" {
                    let existing = previous_local_label_id.filter(|id| {
                        tx.query_row(
                            "SELECT EXISTS(
                               SELECT 1 FROM labels
                                WHERE id = ?1 AND scope = 'account'
                                  AND owner_account_id = ?2
                             )",
                            params![id, account_id],
                            |row| row.get::<_, bool>(0),
                        )
                        .unwrap_or(false)
                    });
                    Some(match existing {
                        Some(id) => {
                            tx.execute(
                                "UPDATE labels
                                    SET name = CASE WHEN ?4 THEN name ELSE ?2 END,
                                        color = CASE WHEN ?4 THEN color ELSE ?3 END,
                                        origin = 'provider'
                                  WHERE id = ?1",
                                params![
                                    id,
                                    label.name,
                                    label.background_color.as_deref().unwrap_or("#6b7280"),
                                    renamed,
                                ],
                            )?;
                            id
                        }
                        None => {
                            tx.execute(
                                "INSERT INTO labels (
                                   name, color, keyword, position, scope,
                                   owner_account_id, origin
                                 ) VALUES (?1, ?2, ?3, ?4, 'account', ?5, 'provider')",
                                params![
                                    label.name,
                                    label.background_color.as_deref().unwrap_or("#6b7280"),
                                    repo::labels::keyword_for(&label.name),
                                    position as i64,
                                    account_id,
                                ],
                            )?;
                            tx.last_insert_rowid()
                        }
                    })
                } else {
                    None
                };

                if let (Some(previous), Some(current)) = (previous_local_label_id, local_label_id)
                    && previous != current
                {
                    // Repair a stale pre-migration mapping without touching
                    // memberships owned by another account.
                    tx.execute(
                        "INSERT OR IGNORE INTO message_labels (message_id, label_id)
                             SELECT ml.message_id, ?3
                             FROM message_labels ml
                             JOIN messages m ON m.id = ml.message_id
                             WHERE m.account_id = ?1 AND ml.label_id = ?2",
                        params![account_id, previous, current],
                    )?;
                    tx.execute(
                        "DELETE FROM message_labels
                             WHERE label_id = ?2 AND message_id IN (
                               SELECT id FROM messages WHERE account_id = ?1
                             )",
                        params![account_id, previous],
                    )?;
                }

                tx.execute(
                    "INSERT INTO gmail_labels (
                         account_id, provider_id, name, kind, folder_id,
                         local_label_id, background_color, text_color, list_visibility
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(account_id, provider_id) DO UPDATE SET
                         name = CASE WHEN ?10 THEN gmail_labels.name ELSE excluded.name END,
                         kind = excluded.kind,
                         folder_id = excluded.folder_id,
                         local_label_id = excluded.local_label_id,
                         background_color = CASE WHEN ?10 THEN gmail_labels.background_color
                                                 ELSE excluded.background_color END,
                         text_color = CASE WHEN ?10 THEN gmail_labels.text_color
                                           ELSE excluded.text_color END,
                         list_visibility = CASE WHEN ?11 THEN gmail_labels.list_visibility
                                                ELSE excluded.list_visibility END",
                    params![
                        account_id,
                        label.id,
                        label.name,
                        label.kind,
                        folder_id,
                        local_label_id,
                        label.background_color,
                        label.text_color,
                        label.list_visibility.as_gmail(),
                        renamed,
                        pending.list_visibility.contains(&label.id),
                    ],
                )?;
            }

            // labels.list is authoritative. A provider-owned label deleted in
            // another Gmail client disappears locally as well. This must not
            // leave a reusable row that can recreate the remote label during a
            // later drag.
            let seen = labels
                .iter()
                .map(|label| label.id.as_str())
                .collect::<HashSet<_>>();
            let stale = {
                let mut stmt = tx.prepare(
                    "SELECT provider_id, folder_id, local_label_id FROM gmail_labels
                     WHERE account_id = ?1",
                )?;
                stmt.query_map(params![account_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(provider_id, ..)| !seen.contains(provider_id.as_str()))
                .collect::<Vec<_>>()
            };
            let mut threads = Vec::new();
            for (provider_id, folder_id, local_label_id) in stale {
                tx.execute(
                    "DELETE FROM gmail_labels
                     WHERE account_id = ?1 AND provider_id = ?2",
                    params![account_id, provider_id],
                )?;
                if let Some(folder_id) = folder_id {
                    // Only user-label folders are removed here. A missing
                    // system label must never erase a canonical mailbox.
                    if repo::folders::get(&tx, folder_id)?.is_some_and(|f| f.role.is_none()) {
                        threads.extend(remove_label_folder(&tx, account_id, folder_id)?);
                    }
                }
                if let Some(local_label_id) = local_label_id {
                    tx.execute(
                        "DELETE FROM labels
                          WHERE id = ?1 AND scope = 'account' AND origin = 'provider'
                            AND NOT EXISTS (
                              SELECT 1 FROM gmail_labels WHERE local_label_id = ?1
                            )",
                        params![local_label_id],
                    )?;
                }
            }
            repo::favorite_folders::follow(&tx, account_id, &favorites)?;
            tx.commit()?;
            Ok(threads)
        })
        .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(())
}

/// Removes the folder of a label that Gmail no longer has. Only a move that
/// hasn't come back from Gmail yet has mail at home there. That mail goes to
/// All Mail until its conversation is read again, which tells where Gmail has
/// it. The move ends once its turn comes (see [`changes`]). Returns the
/// conversations of the mail.
fn remove_label_folder(
    conn: &rusqlite::Connection,
    account_id: i64,
    folder_id: i64,
) -> Result<Vec<i64>> {
    let mail = conn
        .prepare("SELECT id, thread_id FROM messages WHERE folder_id = ?1")?
        .query_map(params![folder_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, Option<i64>)>>>()?;
    let mut threads = BTreeSet::new();
    if !mail.is_empty() {
        let all_mail = repo::folders::by_role(conn, account_id, roles::ALL)?
            .ok_or_else(|| CoreError::NotFound("Gmail all-mail folder".into()))?;
        for (message_id, thread_id) in mail {
            repo::messages::set_uid_and_folder(conn, message_id, all_mail.id, None)?;
            repo::gmail::read_again(conn, message_id)?;
            threads.extend(thread_id);
        }
    }
    repo::actions::forget_target(conn, folder_id)?;
    conn.execute("DELETE FROM folders WHERE id = ?1", params![folder_id])?;
    for thread_id in &threads {
        repo::threads::recompute(conn, *thread_id)?;
    }
    Ok(Vec::from_iter(threads))
}

/// Gmail's vacation responder, which sends the account's automatic replies
/// (#239), as `users.settings.vacation` has it.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct VacationSettings {
    #[serde(default)]
    enable_auto_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_body_plain_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_body_html: Option<String>,
    #[serde(default)]
    restrict_to_contacts: bool,
    #[serde(default)]
    restrict_to_domain: bool,
    #[serde(
        default,
        with = "google_int64",
        skip_serializing_if = "Option::is_none"
    )]
    start_time: Option<i64>,
    #[serde(
        default,
        with = "google_int64",
        skip_serializing_if = "Option::is_none"
    )]
    end_time: Option<i64>,
}

/// Google's JSON gives 64-bit numbers as strings, and takes them so too.
mod google_int64 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &Option<i64>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_str(&value.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<i64>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Number {
            Text(String),
            Value(i64),
        }
        match Option::<Number>::deserialize(deserializer)? {
            None => Ok(None),
            Some(Number::Value(value)) => Ok(Some(value)),
            Some(Number::Text(text)) => text.parse().map(Some).map_err(serde::de::Error::custom),
        }
    }
}

impl From<VacationSettings> for AutoReply {
    fn from(settings: VacationSettings) -> Self {
        // Webmail saves replies as HTML. The app edits them as text.
        let text = crate::mime::body_text(
            settings.response_body_plain_text.as_deref(),
            settings.response_body_html.as_deref(),
        )
        .map(|text| text.trim().to_owned())
        .unwrap_or_default();
        Self {
            enabled: settings.enable_auto_reply,
            subject: settings.response_subject.unwrap_or_default(),
            text,
            starts_at: settings.start_time,
            ends_at: settings.end_time,
            contacts_only: settings.restrict_to_contacts,
            domain_only: settings.restrict_to_domain,
        }
    }
}

impl From<&AutoReply> for VacationSettings {
    fn from(reply: &AutoReply) -> Self {
        Self {
            enable_auto_reply: reply.enabled,
            response_subject: Some(reply.subject.clone()),
            // Without HTML, Gmail sends the text as it is.
            response_body_plain_text: Some(reply.text.clone()),
            response_body_html: None,
            restrict_to_contacts: reply.contacts_only,
            restrict_to_domain: reply.domain_only,
            start_time: reply.starts_at,
            end_time: reply.ends_at,
        }
    }
}

async fn read_vacation(api: &GmailApi, base: &str) -> Result<AutoReply> {
    let settings: VacationSettings = serde_json::from_value(
        api.get_json(&format!("{base}/settings/vacation"), cost::GET_VACATION)
            .await?,
    )?;
    Ok(settings.into())
}

/// The vacation responder of one Gmail account, outside its sync, so that a
/// missing permission comes back to the caller instead of pausing the sync.
pub(crate) struct VacationResponder {
    api: GmailApi,
    base: String,
}

impl VacationResponder {
    pub(crate) fn new(ctx: SyncCtx, config: AccountConfig) -> Result<Self> {
        Ok(Self {
            api: GmailApi::new(ctx, config)?,
            base: GMAIL_API.to_owned(),
        })
    }

    /// A responder that talks to a test server instead of Gmail.
    #[cfg(test)]
    pub(crate) fn with_base(ctx: SyncCtx, config: AccountConfig, origin: &str) -> Result<Self> {
        Ok(Self {
            api: GmailApi::new(ctx, config)?,
            base: format!("{origin}/gmail/v1/users/me"),
        })
    }

    /// Saves `reply`, which needs Gmail's settings permission, and gives the
    /// replies as Gmail keeps them now.
    pub(crate) async fn save(&self, reply: &AutoReply) -> Result<AutoReply> {
        let body = serde_json::to_value(VacationSettings::from(reply))?;
        let saved: VacationSettings = serde_json::from_value(
            self.api
                .put_json(
                    &format!("{}/settings/vacation", self.base),
                    &body,
                    cost::UPDATE_VACATION,
                )
                .await?,
        )?;
        Ok(saved.into())
    }
}

/// The account's Gmail filters, which run the app's rules as mail arrives,
/// also while Flectar Mail is closed (#238). Listing them needs mail access
/// alone, making and deleting them Gmail's settings permission.
pub(crate) struct Filters {
    api: GmailApi,
    base: String,
}

impl Filters {
    pub(crate) fn new(ctx: SyncCtx, config: AccountConfig) -> Result<Self> {
        Ok(Self {
            api: GmailApi::new(ctx, config)?,
            base: GMAIL_API.to_owned(),
        })
    }

    /// Filters on a test server instead of Gmail.
    #[cfg(test)]
    pub(crate) fn with_base(ctx: SyncCtx, config: AccountConfig, origin: &str) -> Result<Self> {
        Ok(Self {
            api: GmailApi::new(ctx, config)?,
            base: format!("{origin}/gmail/v1/users/me"),
        })
    }

    /// Every filter, as Gmail gives them.
    pub(crate) async fn list(&self) -> Result<Vec<Value>> {
        let listed = self
            .api
            .get_json(
                &format!("{}/settings/filters", self.base),
                cost::FILTERS_LIST,
            )
            .await?;
        Ok(listed
            .get("filter")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Makes `filter`, and gives it as Gmail keeps it.
    pub(crate) async fn create(&self, filter: &Value) -> Result<Value> {
        self.api
            .post_json(
                &format!("{}/settings/filters", self.base),
                filter,
                cost::FILTERS_CREATE,
            )
            .await
    }

    /// Deletes filter `id`, which may be gone already.
    pub(crate) async fn delete(&self, id: &str) -> Result<()> {
        match self
            .api
            .delete_json(
                &format!("{}/settings/filters/{}", self.base, urlencode(id)),
                cost::FILTERS_DELETE,
            )
            .await
        {
            Ok(_) | Err(CoreError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// Reads the account's automatic replies back, so that replies set in
/// webmail show in the app too.
async fn sync_auto_reply(ctx: &SyncCtx, config: &AccountConfig, api: &GmailApi) -> Result<()> {
    let account_id = config.id;
    let saved_at = ctx
        .db
        .read(move |conn| repo::auto_replies::saved_at(conn, account_id))
        .await?;
    let reply = read_vacation(api, GMAIL_API).await?;
    let changed = ctx
        .db
        .write(move |conn| {
            let read = repo::auto_replies::Origin::Read { saved_at };
            repo::auto_replies::store(conn, account_id, &reply, now_ms(), read)
        })
        .await?;
    if changed {
        ctx.bus.emit(CoreEvent::AutoReplyChanged { account_id });
    }
    Ok(())
}

async fn sync_sender_identities(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
) -> Result<()> {
    let identities = api.sender_identities().await?;
    let account_id = config.id;
    ctx.db
        .write(move |conn| {
            repo::sender_identities::replace(conn, account_id, &identities)?;
            Ok(())
        })
        .await
}

const GMAIL_UPLOAD_API: &str = "https://gmail.googleapis.com/upload/gmail/v1/users/me";

/// Imports messages into a Gmail mailbox, as if they had been delivered,
/// for mail brought over from files or another app.
pub(crate) struct Uploader {
    api: GmailApi,
    base: String,
    upload_base: String,
}

impl Uploader {
    pub(crate) fn new(ctx: SyncCtx, config: AccountConfig) -> Result<Self> {
        Ok(Self {
            api: GmailApi::new(ctx, config)?,
            base: GMAIL_API.to_owned(),
            upload_base: GMAIL_UPLOAD_API.to_owned(),
        })
    }

    /// An uploader that talks to a test server instead of Gmail.
    #[cfg(test)]
    pub(crate) fn with_base(ctx: SyncCtx, config: AccountConfig, origin: &str) -> Result<Self> {
        Ok(Self {
            api: GmailApi::new(ctx, config)?,
            base: format!("{origin}/gmail/v1/users/me"),
            upload_base: format!("{origin}/upload/gmail/v1/users/me"),
        })
    }

    /// Bring the account's labels up to date.
    pub(crate) async fn refresh_labels(&self) -> Result<()> {
        sync_labels(&self.api.ctx, &self.api.account, &self.api).await
    }

    /// Whether the mailbox has a message with this Message-ID anywhere,
    /// Spam and Trash included.
    pub(crate) async fn has_message(&self, message_id: &str) -> Result<bool> {
        self.api.has_message(&self.base, message_id).await
    }

    /// Import a raw message with these labels. Its date stays the one in its
    /// Date header, and the spam filter leaves it alone.
    pub(crate) async fn import(&self, raw: &[u8], label_ids: &[&str]) -> Result<()> {
        self.upload(
            "messages/import?uploadType=multipart&internalDateSource=dateHeader\
             &neverMarkSpam=true&processForCalendar=false",
            raw,
            label_ids,
            cost::MESSAGES_IMPORT,
        )
        .await
    }

    /// Insert a raw message with these labels, as IMAP APPEND does: Gmail
    /// keeps it as it is, without the scanning and sorting of mail that
    /// arrives. Its date stays the one in its Date header.
    pub(crate) async fn insert(&self, raw: &[u8], label_ids: &[&str]) -> Result<()> {
        self.upload(
            "messages?uploadType=multipart&internalDateSource=dateHeader",
            raw,
            label_ids,
            cost::MESSAGES_INSERT,
        )
        .await
    }

    /// A message's original bytes. `size` is about how many there are.
    pub(crate) async fn raw_message(
        &self,
        provider_message_id: &str,
        size: u64,
    ) -> Result<Vec<u8>> {
        self.api
            .raw_message_at(&self.base, provider_message_id, size)
            .await
    }

    /// Upload a raw message with these labels to `endpoint`, a path under
    /// the upload API with its query.
    async fn upload(
        &self,
        endpoint: &str,
        raw: &[u8],
        label_ids: &[&str],
        units: u32,
    ) -> Result<()> {
        self.api
            .upload_multipart(
                Method::POST,
                &format!("{}/{endpoint}", self.upload_base),
                &json!({ "labelIds": label_ids }),
                raw,
                units,
            )
            .await
            .map(|_| ())
    }
}

impl GmailApi {
    async fn upload_multipart(
        &self,
        method: Method,
        url: &str,
        metadata: &Value,
        raw: &[u8],
        units: u32,
    ) -> Result<Value> {
        let boundary = format!("flectar-{:032x}", rand::random::<u128>());
        let mut body = Vec::with_capacity(raw.len() + 512);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n\
                 --{boundary}\r\nContent-Type: message/rfc822\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(raw);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let body = hyper::body::Bytes::from(body);
        // A large message gets time to upload at 64 KiB/s.
        let timeout = crate::net::timeouts::for_size(HTTP_TIMEOUT, raw.len() as u64);
        for attempt in 0..2 {
            let token = self.token().await?;
            self.spend(units);
            let response = self
                .http()
                .request(method.clone(), url)
                .bearer_auth(token)
                .timeout(timeout)
                .header(
                    CONTENT_TYPE,
                    format!("multipart/related; boundary={boundary}"),
                )
                .body(body.clone())
                .send()
                .await
                .map_err(network_error)?;
            let result = google_json(response).await;
            if attempt == 0 && matches!(&result, Err(CoreError::NeedsReauth)) {
                self.ctx.tokens.invalidate(self.account.id).await;
                continue;
            }
            return result;
        }
        Err(CoreError::NeedsReauth)
    }
}

pub(crate) async fn create_user_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    name: &str,
) -> Result<()> {
    let api = GmailApi::new(ctx.clone(), config.clone())?;
    api.create_label(name, None).await?;
    sync_labels(ctx, config, &api).await
}

pub(crate) async fn rename_user_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder_id: i64,
    name: &str,
) -> Result<()> {
    let account_id = config.id;
    let provider_id = ctx
        .db
        .read(move |conn| repo::gmail::provider_label_for_folder(conn, account_id, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("Gmail folder {folder_id}")))?;
    let api = GmailApi::new(ctx.clone(), config.clone())?;
    api.update_label(&provider_id, name, None).await?;
    sync_labels(ctx, config, &api).await
}

pub(crate) async fn delete_user_folder(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder_id: i64,
) -> Result<()> {
    let account_id = config.id;
    let provider_id = ctx
        .db
        .read(move |conn| repo::gmail::provider_label_for_folder(conn, account_id, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("Gmail folder {folder_id}")))?;
    let api = GmailApi::new(ctx.clone(), config.clone())?;
    api.delete_label(&provider_id).await?;
    sync_labels(ctx, config, &api).await
}

#[derive(Debug, Clone)]
struct ParsedResource {
    provider_id: String,
    thread_id: String,
    labels: Vec<String>,
    headers: crate::mime::ParsedHeaders,
    internal_date: i64,
    size: Option<i64>,
    snippet: String,
    has_attachments: bool,
    /// The header block, for rules on any header (#238).
    raw_headers: Vec<u8>,
}

/// The ids of the labels that a message has on Gmail.
fn label_ids(value: &Value) -> impl Iterator<Item = String> {
    let labels = value.get("labelIds").and_then(Value::as_array);
    let labels = labels.into_iter().flatten().filter_map(Value::as_str);
    labels.map(str::to_owned)
}

fn parse_resource(value: &Value) -> Result<ParsedResource> {
    let provider_id = required_string(value, "id")?.to_owned();
    let thread_id = required_string(value, "threadId")?.to_owned();
    let payload = value.get("payload").unwrap_or(&Value::Null);
    let mut raw_headers = Vec::new();
    for header in payload
        .get("headers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = header.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(header_value) = header.get("value").and_then(Value::as_str) else {
            continue;
        };
        let additional = name
            .len()
            .saturating_add(header_value.len())
            .saturating_add(4);
        if additional > MAX_GMAIL_HEADERS_BYTES.saturating_sub(raw_headers.len()) {
            return Err(CoreError::Mime(format!(
                "Gmail message headers exceed the {} KiB safety limit",
                MAX_GMAIL_HEADERS_BYTES / 1024
            )));
        }
        raw_headers.extend_from_slice(name.as_bytes());
        raw_headers.extend_from_slice(b": ");
        raw_headers.extend_from_slice(header_value.as_bytes());
        raw_headers.extend_from_slice(b"\r\n");
    }
    raw_headers.extend_from_slice(b"\r\n");
    let headers = crate::mime::parse_header_block(&raw_headers)?;
    let internal_date = value
        .get("internalDate")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or_else(now_ms);
    Ok(ParsedResource {
        provider_id,
        thread_id,
        labels: label_ids(value).collect(),
        headers,
        internal_date,
        size: value.get("sizeEstimate").and_then(Value::as_i64),
        // Gmail returns the snippet HTML-escaped.
        snippet: crate::mime::make_html_snippet(
            value
                .get("snippet")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
        has_attachments: payload_has_file_attachments(payload)?,
        raw_headers,
    })
}

/// A bounded account still accepts an entire Gmail thread when at least one
/// message is recent or the thread is already represented locally. This keeps
/// new replies readable in context and keeps previously downloaded old mail
/// consistent, without importing unrelated old threads after label changes.
async fn retain_history_threads(
    ctx: &SyncCtx,
    account_id: i64,
    resources: Vec<Value>,
    mail_history: MailHistory,
) -> Result<Vec<Value>> {
    let Some(cutoff) = mail_history.cutoff_ms_at(now_ms()) else {
        return Ok(resources);
    };

    let mut accepted_threads = HashSet::<String>::new();
    let mut old_resources = Vec::<(String, String)>::new();
    for resource in &resources {
        let Some(provider_id) = resource.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(thread_id) = resource.get("threadId").and_then(Value::as_str) else {
            continue;
        };
        let internal_date = resource
            .get("internalDate")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_default();
        if internal_date >= cutoff {
            accepted_threads.insert(thread_id.to_owned());
        } else {
            old_resources.push((provider_id.to_owned(), thread_id.to_owned()));
        }
    }

    let existing_threads = ctx
        .db
        .read(move |conn| {
            let mut existing = HashSet::new();
            for (provider_id, thread_id) in &old_resources {
                if repo::messages::by_gm_msgid(conn, account_id, provider_id)?.is_some() {
                    existing.insert(thread_id.clone());
                }
            }
            Ok(existing)
        })
        .await?;
    accepted_threads.extend(existing_threads);

    Ok(resources
        .into_iter()
        .filter(|resource| {
            resource
                .get("threadId")
                .and_then(Value::as_str)
                .is_some_and(|thread_id| accepted_threads.contains(thread_id))
        })
        .collect())
}

/// Whether a message carries a file, from its parts as metadata lists them,
/// by the rule the files read with the body follow
/// ([`crate::mime::is_file_part`]).
fn payload_has_file_attachments(root: &Value) -> Result<bool> {
    let mut stack = vec![root];
    let mut visited = 0_usize;
    while let Some(part) = stack.pop() {
        visited += 1;
        if visited > MAX_GMAIL_MIME_PARTS {
            return Err(CoreError::Mime(format!(
                "Gmail MIME tree exceeds the {MAX_GMAIL_MIME_PARTS}-part safety limit"
            )));
        }
        if let Some(children) = part.get("parts").and_then(Value::as_array) {
            stack.extend(children);
        }
        let Some(mime_type) = part
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .filter(|value| !value.is_empty() && !value.starts_with("multipart/"))
        else {
            continue;
        };
        let filename = part
            .get("filename")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        let headers = part_headers(part);
        let disposition = headers
            .get("content-disposition")
            .map(String::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let content_id = part_content_id(&headers);
        let is_attachment = filename.is_some() || disposition.starts_with("attachment");
        if !is_attachment && is_text_body_type(&mime_type) {
            continue;
        }
        let is_inline = part_is_inline(&disposition, content_id.is_some());
        if crate::mime::is_file_part(is_inline, content_id.as_deref(), Some(&mime_type)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A part's Content-ID, without its angle brackets.
fn part_content_id(headers: &BTreeMap<String, String>) -> Option<String> {
    headers
        .get("content-id")
        .map(|value| value.trim().trim_matches(['<', '>']).to_owned())
        .filter(|value| !value.is_empty())
}

/// Whether a part of this type, if it isn't an attachment, is text the body
/// shows rather than a file.
fn is_text_body_type(mime_type: &str) -> bool {
    matches!(mime_type, "text/plain" | "text/html" | "text/calendar")
}

/// Whether a part shows inside the message, from its lowercased
/// Content-Disposition and whether it has a Content-ID.
fn part_is_inline(disposition: &str, has_content_id: bool) -> bool {
    disposition.starts_with("inline") || (has_content_id && !disposition.starts_with("attachment"))
}

/// Which of the mail `store_resources` stores is new mail that rules sort
/// (#238).
#[derive(Debug, Clone, Default)]
enum Arrivals {
    #[default]
    None,
    /// The messages a page of the history added, and what else the account
    /// received since it was last complete: since a sync caught up or,
    /// before any did, since the first one began. A conversation the page
    /// names is read as it is by then, with the mail that came in after the
    /// page's last record. The page that lists that mail finds it stored,
    /// and only mail stored in the same step is sorted.
    Added(HashSet<String>),
    /// Mail received since the account last caught up, when it ever did: a
    /// full sync after the history expired finds what came in meanwhile, and
    /// a first one only history.
    SinceCaughtUp,
}

#[derive(Default)]
struct StoreOutcome {
    touched_threads: Vec<i64>,
    /// Threads that queued a new-mail notification.
    fresh_threads: Vec<i64>,
    /// New read receipts that came back, by provider id, to read now.
    receipts: Vec<String>,
    /// New mail whose rules wait for its body (#238), by provider id, to
    /// fetch now.
    waiting: Vec<String>,
    /// Messages that weren't stored, by provider id: what is here is newer.
    left_out: HashSet<String>,
}

/// How much of their conversations the messages to store are, and so what of
/// these goes here because Gmail no longer lists it.
enum Extent {
    /// Some of the messages: nothing goes.
    Part,
    /// All of them, read while nothing else changed them here.
    Whole,
    /// All of them, read beside uploads, sends and passes. The ids are those
    /// the conversation had here before Gmail was asked for it.
    WholeSince(HashSet<String>),
}

impl Extent {
    /// Whether the message `id`, whose id on Gmail is `gm_msgid`, stays
    /// though the list doesn't have it: it came or got its id after the list
    /// was asked for, or a save or a send of it waits.
    fn keeps(&self, conn: &rusqlite::Connection, id: i64, gm_msgid: &str) -> Result<bool> {
        Ok(
            matches!(self, Self::WholeSince(before) if !before.contains(gm_msgid))
                || repo::actions::has_pending_remote_creation(conn, id)?,
        )
    }

    /// Whether a list with the messages `ids`, asked for beside other work,
    /// is older than what is here of the conversation `provider_thread_id`.
    fn is_behind(
        &self,
        conn: &rusqlite::Connection,
        account_id: i64,
        provider_thread_id: &str,
        ids: &HashSet<String>,
    ) -> Result<bool> {
        if !matches!(self, Self::WholeSince(_)) {
            return Ok(false);
        }
        for (id, gm_msgid) in messages_of(conn, account_id, provider_thread_id)? {
            let missing = match gm_msgid {
                Some(gm_msgid) => !ids.contains(&gm_msgid) && self.keeps(conn, id, &gm_msgid)?,
                None => repo::actions::has_pending_remote_creation(conn, id)?,
            };
            if missing {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The messages here of Gmail's conversation `provider_thread_id`, with their
/// ids there. A draft that wasn't uploaded yet has none.
fn messages_of(
    conn: &rusqlite::Connection,
    account_id: i64,
    provider_thread_id: &str,
) -> Result<Vec<(i64, Option<String>)>> {
    let Some(thread_id) = repo::threads::by_gm_thrid(conn, account_id, provider_thread_id)? else {
        return Ok(Vec::new());
    };
    let mut stmt =
        conn.prepare("SELECT id, gm_msgid FROM messages WHERE account_id = ?1 AND thread_id = ?2")?;
    let rows = stmt.query_map(params![account_id, thread_id], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[allow(clippy::too_many_arguments)]
async fn store_resources(
    ctx: &SyncCtx,
    config: &AccountConfig,
    resources: &[Value],
    generation: Option<i64>,
    listed: Extent,
    notify_new: bool,
    notification_cutoff: Option<i64>,
    arrivals: Arrivals,
) -> Result<StoreOutcome> {
    let parsed = resources
        .iter()
        .map(parse_resource)
        .collect::<Result<Vec<_>>>()?;
    if parsed.is_empty() {
        return Ok(StoreOutcome::default());
    }
    let account_id = config.id;
    let account_email = config.email.to_ascii_lowercase();
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let settings = repo::settings::get(&tx)?;
            let (outgoing_learning_since, incoming_learning_since) =
                repo::contacts::learning_boundaries(&tx, account_id, now_ms())?;
            let mut account_emails = repo::sender_identities::own_addresses(&tx, account_id)?;
            account_emails.insert(account_email);
            let label_map = LabelMap::load(&tx, account_id)?;
            let sorter = match arrivals {
                Arrivals::None => None,
                _ => Some(crate::rules::Sorter::load(&tx, account_id)?),
            };
            let new_since = match arrivals {
                Arrivals::None => None,
                Arrivals::Added(_) => tx.query_row(
                    "SELECT COALESCE(a.caught_up_at, s.full_started_at)
                     FROM accounts a
                     LEFT JOIN gmail_sync_state s ON s.account_id = a.id
                     WHERE a.id = ?1",
                    params![account_id],
                    |row| row.get::<_, Option<i64>>(0),
                )?,
                Arrivals::SinceCaughtUp => tx.query_row(
                    "SELECT caught_up_at FROM accounts WHERE id = ?1",
                    params![account_id],
                    |row| row.get::<_, Option<i64>>(0),
                )?,
            };
            let mut outcome = StoreOutcome::default();
            let mut complete_by_thread = HashMap::<String, HashSet<String>>::new();
            let mut old_threads = Vec::<i64>::new();
            for resource in &parsed {
                complete_by_thread
                    .entry(resource.thread_id.clone())
                    .or_default()
                    .insert(resource.provider_id.clone());
            }
            let mut behind = HashSet::new();
            for (provider_thread_id, ids) in &complete_by_thread {
                if listed.is_behind(&tx, account_id, provider_thread_id, ids)? {
                    behind.insert(provider_thread_id.clone());
                }
            }

            for resource in parsed {
                let mut existing =
                    repo::messages::by_gm_msgid(&tx, account_id, &resource.provider_id)?;
                // It was here before Gmail was asked and isn't any more: it
                // was replaced, sent or deleted meanwhile. An unknown draft in
                // a list that is behind can be a version of one that is here.
                // Only a draft discarded during its upload can come back this
                // way, until the next pass.
                if existing.is_none()
                    && matches!(&listed, Extent::WholeSince(before)
                        if before.contains(&resource.provider_id)
                            || (behind.contains(&resource.thread_id)
                                && resource.labels.iter().any(|label| label == "DRAFT")))
                {
                    outcome.left_out.insert(resource.provider_id);
                    continue;
                }
                // A queued save or send owns the whole draft, as on JMAP. This
                // message may be its previous upload, whose subject and
                // recipients would otherwise go out with the newest text.
                // Sync after the upload brings what Gmail has. The text of one
                // that failed for good is only here too.
                let is_a_draft = resource.labels.iter().any(|label| label == "DRAFT");
                if let Some(existing) = &existing
                    && (repo::actions::has_pending_remote_creation(&tx, existing.id)?
                        || (is_a_draft && repo::actions::text_is_only_here(&tx, existing.id)?))
                {
                    tx.prepare_cached(
                        "UPDATE messages
                         SET gmail_sync_generation = COALESCE(?2, gmail_sync_generation)
                         WHERE id = ?1",
                    )?
                    .execute(params![existing.id, generation])?;
                    continue;
                }
                // Another device sent the draft as Gmail had it.
                if let Some(draft) = &existing
                    && !is_a_draft
                    && repo::messages::part_unsaved(&tx, draft.id)?
                {
                    old_threads.extend(draft.thread_id);
                    existing = None;
                }
                let thread_id =
                    match repo::threads::by_gm_thrid(&tx, account_id, &resource.thread_id)? {
                        Some(id) => id,
                        None => repo::threads::create(
                            &tx,
                            account_id,
                            Some(&resource.thread_id),
                            &crate::mime::base_subject(&resource.headers.subject),
                        )?,
                    };

                let mut label_set = BTreeSet::from_iter(resource.labels.iter().cloned());
                // What the user did here and Gmail hasn't heard of yet counts.
                if let Some(existing) = &existing {
                    let waiting = changes::waiting_on(&tx, account_id, existing.id)?;
                    changes::change_labels(&mut label_set, &waiting);
                }
                let mut home = label_map.home(&label_set);

                let date = resource.headers.date_ms.unwrap_or(resource.internal_date);
                let from_email = resource
                    .headers
                    .from
                    .as_ref()
                    .map(|address| address.email.to_ascii_lowercase())
                    .unwrap_or_default();
                let mut is_outgoing =
                    label_set.contains("SENT") || account_emails.contains(&from_email);
                let mut is_read = !label_set.contains("UNREAD");
                let mut is_starred = label_set.contains("STARRED");
                let mut is_draft = label_set.contains("DRAFT");
                // A pass can have read newer labels since this list was asked
                // for, and wouldn't read them again. So it stays where it is.
                let stays = matches!(listed, Extent::WholeSince(_));
                if stays && let Some(existing) = &existing {
                    home = existing.folder_id.unwrap_or(home);
                    is_read = existing.is_read;
                    is_starred = existing.is_starred;
                    (is_draft, is_outgoing) = tx
                        .prepare_cached("SELECT is_draft, is_outgoing FROM messages WHERE id = ?1")?
                        .query_row(params![existing.id], |row| Ok((row.get(0)?, row.get(1)?)))?;
                }

                let sender_verification = repo::messages::vouched(
                    &tx,
                    account_id,
                    resource.headers.authentication_stamp.as_ref(),
                    resource.headers.sender_verification,
                )?;
                let inserted = existing.is_none();
                let local_message_id = if let Some(existing) = existing {
                    if let Some(old_thread) = existing.thread_id.filter(|id| *id != thread_id) {
                        old_threads.push(old_thread);
                    }
                    // The files read with a body say exactly whether it
                    // carries any, and a Gmail message never changes. What
                    // was read from the message itself stays.
                    let own_header = repo::text_readings::has_own_header(&tx, existing.id)?;
                    tx.prepare_cached(
                        "UPDATE messages SET
                             thread_id = ?2, folder_id = ?3, uid = NULL,
                             gm_thrid = ?4,
                             subject = CASE WHEN ?29 THEN subject ELSE ?5 END,
                             from_name = CASE WHEN ?29 THEN from_name ELSE ?6 END,
                             from_addr = ?7,
                             to_json = CASE WHEN ?29 THEN to_json ELSE ?8 END,
                             cc_json = CASE WHEN ?29 THEN cc_json ELSE ?9 END,
                             bcc_json = ?10, date = ?11, internal_date = ?12,
                             is_read = ?13, is_starred = ?14, is_draft = ?15,
                             is_outgoing = ?16, is_automated = ?17,
                             has_attachments = CASE WHEN body_state = 'cached'
                                 THEN has_attachments ELSE ?18 END,
                             size = ?19, snippet = ?20,
                             list_unsubscribe = ?21, list_unsubscribe_post = ?22,
                             sender_addr = ?23, sender_verification = ?24,
                             gmail_sync_generation = COALESCE(?25, gmail_sync_generation),
                             list_id = ?26, reply_to = ?27,
                             list_post = ?28
                         WHERE id = ?1",
                    )?
                    .execute(params![
                        existing.id,
                        thread_id,
                        home,
                        resource.thread_id,
                        resource.headers.subject,
                        resource
                            .headers
                            .from
                            .as_ref()
                            .and_then(|a| a.name.as_deref()),
                        resource.headers.from.as_ref().map(|a| a.email.as_str()),
                        serde_json::to_string(&resource.headers.to)?,
                        serde_json::to_string(&resource.headers.cc)?,
                        serde_json::to_string(&resource.headers.bcc)?,
                        date,
                        resource.internal_date,
                        is_read as i64,
                        is_starred as i64,
                        is_draft as i64,
                        is_outgoing as i64,
                        resource.headers.is_automated as i64,
                        resource.has_attachments as i64,
                        resource.size,
                        resource.snippet,
                        resource.headers.list_unsubscribe,
                        resource.headers.list_unsubscribe_post,
                        resource.headers.via,
                        sender_verification.as_str(),
                        generation,
                        resource.headers.list_id,
                        repo::messages::addresses_or_null(&resource.headers.reply_to)?,
                        resource.headers.list_post,
                        own_header,
                    ])?;
                    // A draft changed in another app has a new Gmail message
                    // id, thus this is still the draft as it was uploaded.
                    if is_draft {
                        repo::agent_drafts::redate(&tx, existing.id)?;
                    }
                    existing.id
                } else {
                    let message = NewMessage {
                        account_id,
                        folder_id: home,
                        uid: None,
                        message_id: resource.headers.message_id.clone(),
                        gm_msgid: Some(resource.provider_id.clone()),
                        gm_thrid: Some(resource.thread_id.clone()),
                        subject: resource.headers.subject.clone(),
                        from: resource.headers.from.clone(),
                        to: resource.headers.to.clone(),
                        cc: resource.headers.cc.clone(),
                        bcc: resource.headers.bcc.clone(),
                        reply_to: resource.headers.reply_to.clone(),
                        date,
                        internal_date: Some(resource.internal_date),
                        is_read,
                        is_starred,
                        is_draft,
                        is_outgoing,
                        is_automated: resource.headers.is_automated,
                        has_attachments: resource.has_attachments,
                        size: resource.size,
                        snippet: resource.snippet.clone(),
                        references: resource.headers.reference_chain.clone(),
                        list_unsubscribe: resource.headers.list_unsubscribe.clone(),
                        list_unsubscribe_post: resource.headers.list_unsubscribe_post.clone(),
                        list_id: resource.headers.list_id.clone(),
                        list_post: resource.headers.list_post.clone(),
                        sender_addr: resource.headers.via.clone(),
                        sender_verification,
                        receipt_to: resource.headers.receipt_to.clone(),
                        receipt_confirm: resource.headers.receipt_confirm,
                        // Gmail keeps no keywords for it; this device
                        // records the answer.
                        receipt_handled: false,
                        importance: resource.headers.importance,
                    };
                    let id = repo::messages::insert(&tx, &message, thread_id)?;
                    tx.prepare_cached(
                        "UPDATE messages SET gmail_sync_generation = ?2 WHERE id = ?1",
                    )?
                    .execute(params![id, generation])?;
                    id
                };

                if inserted || !stays {
                    label_map.file(&tx, local_message_id, &label_set)?;
                }
                repo::search::index_message(&tx, local_message_id)?;
                // Mail from a blocked sender goes to Spam as it arrives.
                let turned_away = inserted && crate::turn_away(&tx, local_message_id)?;
                // Then rules sort new mail. What they file away or mark read
                // stays silent.
                let came_since = new_since.is_some_and(|at| resource.internal_date >= at);
                let arrived = match &arrivals {
                    Arrivals::None => false,
                    Arrivals::Added(ids) => ids.contains(&resource.provider_id) || came_since,
                    Arrivals::SinceCaughtUp => came_since,
                };
                let sorted = match &sorter {
                    Some(sorter) if inserted && !turned_away && arrived => sorter.arrived(
                        &tx,
                        local_message_id,
                        crate::rules::Arrival {
                            headers: Some(sorter.header_fields(&resource.raw_headers)),
                            text: None,
                            // Metadata lists no parts; the body tells.
                            attachments_known: false,
                            keywords: Vec::new(),
                        },
                    )?,
                    _ => {
                        if inserted {
                            crate::ignored_mail::found(&tx, local_message_id)?;
                        }
                        Default::default()
                    }
                };

                // Only mail Gmail labels as sent says whom the user wrote to.
                // A From with the user's own address is easy to forge.
                if inserted
                    && is_outgoing
                    && label_set.contains("SENT")
                    && settings.collect_outgoing_contacts
                    && resource.internal_date >= outgoing_learning_since
                {
                    let mut harvested_addresses = HashSet::new();
                    for address in resource
                        .headers
                        .to
                        .iter()
                        .chain(resource.headers.cc.iter())
                        .chain(resource.headers.bcc.iter())
                    {
                        let email = address.email.to_ascii_lowercase();
                        if !account_emails.contains(&email) && harvested_addresses.insert(email) {
                            repo::contacts::harvest(&tx, account_id, address, true, date)?;
                        }
                    }
                } else if inserted
                    && !is_outgoing
                    && !turned_away
                    && !sorted.unwanted
                    && settings.collect_incoming_contacts
                    && resource.internal_date >= incoming_learning_since
                    && !resource.headers.is_automated
                    && !label_set.contains("SPAM")
                    && !label_set.contains("TRASH")
                    && let Some(from) = &resource.headers.from
                    && !crate::mime::robot_sender(&from.email)
                {
                    repo::contacts::harvest(&tx, account_id, from, false, date)?;
                }

                if !outcome.touched_threads.contains(&thread_id) {
                    outcome.touched_threads.push(thread_id);
                }
                // A read receipt that came back is read now, so what it
                // reports shows on the sent message (RFC 8098).
                if inserted && !is_outgoing && resource.headers.disposition_report {
                    outcome.receipts.push(resource.provider_id.clone());
                }
                // One notification per conversation in this batch, for mail
                // that reached the Inbox after the cutoff. Rules that wait
                // for the body hold it back until they are done.
                let eligible = notify_new
                    && inserted
                    && !turned_away
                    && label_set.contains("INBOX")
                    && crate::sync::ingest::arrival_eligible(
                        notification_cutoff.is_none_or(|cutoff| resource.internal_date >= cutoff),
                        is_read,
                        is_outgoing,
                        resource.internal_date,
                        now_ms(),
                    );
                let audible = || {
                    crate::sync::ingest::chime_worthy(resource.headers.is_automated, &from_email)
                };
                if sorted.waiting {
                    if eligible && !sorted.ignored {
                        crate::rules::hold(&tx, local_message_id, audible())?;
                    }
                    outcome.waiting.push(resource.provider_id.clone());
                } else if eligible
                    && !sorted.silent()
                    && !outcome.fresh_threads.contains(&thread_id)
                {
                    repo::notifications::enqueue(&tx, local_message_id, audible())?;
                    outcome.fresh_threads.push(thread_id);
                }
            }

            if !matches!(listed, Extent::Part) {
                for (provider_thread_id, ids) in &complete_by_thread {
                    for (id, gm_msgid) in messages_of(&tx, account_id, provider_thread_id)? {
                        if let Some(gm_msgid) = gm_msgid
                            && !ids.contains(&gm_msgid)
                            && !listed.keeps(&tx, id, &gm_msgid)?
                            && !repo::messages::keep_unsaved(&tx, id)?
                        {
                            repo::messages::delete(&tx, id)?;
                        }
                    }
                }
            }

            outcome.touched_threads.extend(old_threads);
            outcome.touched_threads.sort_unstable();
            outcome.touched_threads.dedup();
            refresh_threads(&tx, &settings, &outcome.touched_threads)?;
            tx.commit()?;
            Ok(outcome)
        })
        .await
}

/// Brings what the lists show of conversations in line with their mail.
fn refresh_threads(
    conn: &rusqlite::Connection,
    settings: &crate::models::Settings,
    thread_ids: &[i64],
) -> Result<()> {
    for &thread_id in thread_ids {
        repo::threads::recompute(conn, thread_id)?;
    }
    if settings.auto_labels_enabled {
        for &thread_id in thread_ids {
            if repo::threads::get_summary(conn, thread_id)?.is_some() {
                crate::route::route_thread_deterministic(conn, settings.ai_categorize, thread_id)?;
            }
        }
    }
    Ok(())
}

async fn remove_provider_thread(
    ctx: &SyncCtx,
    account_id: i64,
    provider_thread_id: String,
) -> Result<Vec<i64>> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let Some(thread_id) = repo::threads::by_gm_thrid(&tx, account_id, &provider_thread_id)?
            else {
                tx.commit()?;
                return Ok(Vec::new());
            };
            let mut kept = false;
            for (id, gm_msgid) in messages_of(&tx, account_id, &provider_thread_id)? {
                let Some(gm_msgid) = gm_msgid else {
                    continue;
                };
                if Extent::Whole.keeps(&tx, id, &gm_msgid)? {
                    continue;
                }
                if repo::messages::keep_unsaved(&tx, id)? {
                    kept = true;
                } else {
                    repo::messages::delete(&tx, id)?;
                }
            }
            if kept {
                repo::gmail::forget_conversation(&tx, thread_id)?;
            }
            repo::threads::recompute(&tx, thread_id)?;
            tx.commit()?;
            Ok(vec![thread_id])
        })
        .await
}

/// Takes away the mail that a full sync didn't find on Gmail, once it is
/// through Gmail's list, with the mailbox API and the batch endpoint at
/// `endpoints`. The list alone doesn't say that mail is gone, as it can leave
/// some out, such as mail that moves between its pages while they are read. So
/// Gmail is asked for each of these messages, and only those that it no longer
/// has go. The others are stored like those of the list.
///
/// Each batch is settled before the next, within the minute's quota, so a pass
/// that stops partway takes nothing away that Gmail didn't answer for, and the
/// next one goes on with the rest. A lot of mail takes longer than a minute.
/// What the user does here and new mail don't wait for that, nor for the end of
/// a removal over a slow connection.
///
/// Returns whether the full sync is through. It isn't when its history expired
/// meanwhile or the user changed how much mail to keep, as it then starts
/// again.
#[allow(clippy::too_many_arguments)]
async fn remove_unlisted(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    (base, batch): (&str, &str),
    send_rx: &mut mpsc::Receiver<()>,
    mail_history: MailHistory,
    live_since: i64,
    state: &repo::gmail::SyncState,
    started_at: i64,
) -> Result<bool> {
    let account_id = config.id;
    let generation = state.generation;
    let cutoff = mail_history.cutoff_ms_at(started_at);
    let unlisted = ctx
        .db
        .read(move |conn| repo::gmail::unlisted(conn, account_id, generation, started_at, cutoff))
        .await?;
    let mut touched = Vec::<i64>::new();
    let mut caught_up_at = tokio::time::Instant::now();
    let removed = async {
        for ids in unlisted.chunks(BATCH_SIZE) {
            loop {
                execute_actions_at(api, base, send_rx).await?;
                if caught_up_at.elapsed() >= NEW_MAIL_INTERVAL {
                    show_changed(ctx, &mut touched);
                    // Gmail's list is read to its end, so its history since
                    // the full sync began has all that is missing.
                    let state = ctx
                        .db
                        .read(move |conn| repo::gmail::state(conn, account_id))
                        .await?;
                    // The user changed how much mail to keep.
                    if state.generation != generation {
                        return Ok(false);
                    }
                    let reached = catch_up_at(
                        ctx,
                        config,
                        api,
                        base,
                        send_rx,
                        mail_history,
                        live_since,
                        &state,
                        now_ms(),
                    )
                    .await?;
                    match reached {
                        Reached::End => caught_up_at = tokio::time::Instant::now(),
                        // The next batch or wait reads on.
                        Reached::MoreChanges => {}
                        // The history expired.
                        Reached::OlderMail => return Ok(false),
                    }
                }
                let Some(room) = api.short_of_room(METADATA_BATCH_COST) else {
                    break;
                };
                show_changed(ctx, &mut touched);
                tokio::time::sleep_until(room).await;
            }
            let (kept, gone) = there_and_gone(api, base, batch, ids).await?;
            let outcome = store_resources(
                ctx,
                config,
                &kept,
                Some(generation),
                Extent::Part,
                false,
                None,
                Arrivals::None,
            )
            .await?;
            touched.extend(outcome.touched_threads);
            touched.extend(
                ctx.db
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        let threads = repo::gmail::remove_gone(&tx, account_id, &gone)?;
                        tx.commit()?;
                        Ok(threads)
                    })
                    .await?,
            );
            // Gmail answered: should it ask to wait later in the pass, the
            // wait starts over rather than growing as for a pass that got
            // nowhere.
            ctx.pace.account(account_id).answered();
        }
        Ok(true)
    }
    .await;
    show_changed(ctx, &mut touched);
    removed
}

/// The messages of `ids` that Gmail has, and the ids of those that it says it
/// doesn't have, with the mailbox API at `base` and the endpoint `batch`.
///
/// Gmail can refuse one with a client error that is no limit and no sign-in,
/// and would again. Then each is asked for alone, and the ones refused are in
/// neither. That is only once Gmail still answers for the account, as its
/// profile (a unit) shows, and not when it refuses the whole account.
async fn there_and_gone(
    api: &GmailApi,
    base: &str,
    batch: &str,
    ids: &[String],
) -> Result<(Vec<Value>, Vec<String>)> {
    match api.there_and_gone_at(batch, ids).await {
        Err(CoreError::Other(_)) => {}
        answer => return answer,
    }
    api.get_json(&format!("{base}/profile"), cost::GET_PROFILE)
        .await?;
    let (mut there, mut gone) = (Vec::new(), Vec::new());
    for id in ids {
        match api.there_and_gone_at(batch, std::slice::from_ref(id)).await {
            Ok((one_there, one_gone)) => {
                there.extend(one_there);
                gone.extend(one_gone);
            }
            Err(error @ CoreError::Other(_)) => {
                tracing::warn!(
                    account_id = api.account.id,
                    %error,
                    "Gmail refused to tell whether a message is gone"
                );
            }
            Err(error) => return Err(error),
        }
    }
    Ok((there, gone))
}

/// Tells of the conversations in `touched`, and empties it.
fn show_changed(ctx: &SyncCtx, touched: &mut Vec<i64>) {
    touched.sort_unstable();
    touched.dedup();
    if !touched.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: std::mem::take(touched),
        });
    }
}

/// Reads which Gmail draft each message is, with the mailbox API at `base`.
async fn sync_draft_map_at(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
) -> Result<()> {
    let drafts = api.list_drafts_at(base).await?;
    let account_id = config.id;
    let changed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let waiting = drafts_waiting(&tx, account_id)?;
            tx.execute(
                "UPDATE messages SET gmail_draft_id = NULL
                 WHERE account_id = ?1 AND is_draft = 1 AND gm_msgid IS NOT NULL",
                params![account_id],
            )?;
            let mut changed = BTreeSet::new();
            for (draft_id, message_id) in drafts {
                // Another app can have changed the draft since. What waits
                // here goes into the same draft, not into a second one.
                if let Some(id) = waiting.get(&draft_id) {
                    changed.extend(take_doubles(&tx, *id, &message_id)?);
                    tx.execute(
                        "UPDATE messages SET gmail_draft_id = ?2 WHERE id = ?1",
                        params![id, draft_id],
                    )?;
                } else {
                    repo::gmail::set_draft_ids(&tx, account_id, &message_id, &draft_id)?;
                }
            }
            tx.commit()?;
            Ok(Vec::from_iter(changed))
        })
        .await?;
    if !changed.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: changed,
        });
    }
    Ok(())
}

/// The account's drafts with a save or a send waiting, by their draft ids.
fn drafts_waiting(conn: &rusqlite::Connection, account_id: i64) -> Result<HashMap<String, i64>> {
    let drafts = conn
        .prepare(
            "SELECT gmail_draft_id, id FROM messages
             WHERE is_draft = 1 AND gmail_draft_id IS NOT NULL AND id IN (
               SELECT message_id FROM pending_actions
               WHERE account_id = ?1 AND state IN ('pending','inflight'))",
        )?
        .query_map(params![account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, i64)>>>()?;
    let mut waiting = HashMap::new();
    for (draft_id, id) in drafts {
        if repo::actions::has_pending_remote_creation(conn, id)? {
            waiting.insert(draft_id, id);
        }
    }
    Ok(waiting)
}

fn part_headers(part: &Value) -> BTreeMap<String, String> {
    part.get("headers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|header| {
            Some((
                header.get("name")?.as_str()?.to_ascii_lowercase(),
                header.get("value")?.as_str()?.to_owned(),
            ))
        })
        .collect()
}

#[derive(Debug, Clone)]
struct PartSpec {
    part_id: String,
    mime_type: String,
    filename: Option<String>,
    content_id: Option<String>,
    is_inline: bool,
    is_attachment: bool,
    charset: Option<String>,
    /// Whether a text/plain part is format=flowed (RFC 3676).
    format: crate::mime::flowed::Format,
    provider_attachment_id: Option<String>,
    encoded_data: Option<String>,
    size: i64,
    /// The part is inside a message this one carries, as an attached
    /// message's parts come from Gmail.
    in_message: bool,
}

fn collect_part_specs(part: &Value, output: &mut Vec<PartSpec>) -> Result<()> {
    let mut visited = 0_usize;
    collect_part_specs_inner(part, output, &mut visited, false)
}

fn collect_part_specs_inner(
    part: &Value,
    output: &mut Vec<PartSpec>,
    visited: &mut usize,
    in_message: bool,
) -> Result<()> {
    *visited += 1;
    if *visited > MAX_GMAIL_MIME_PARTS {
        return Err(CoreError::Mime(format!(
            "Gmail MIME tree exceeds the {MAX_GMAIL_MIME_PARTS}-part safety limit"
        )));
    }
    let mime_type = part
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream")
        .to_ascii_lowercase();
    let filename = part
        .get("filename")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let headers = part_headers(part);
    let disposition = headers
        .get("content-disposition")
        .map(String::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let charset = headers.get("content-type").and_then(|value| {
        value.split(';').skip(1).find_map(|parameter| {
            let (name, value) = parameter.trim().split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches(['\'', '"']).to_owned())
        })
    });
    let format = headers
        .get("content-type")
        .map_or(crate::mime::flowed::Format::Fixed, |value| {
            crate::mime::flowed::Format::of_header(value)
        });
    let content_id = part_content_id(&headers);
    let body = part.get("body").unwrap_or(&Value::Null);
    let has_body = body.get("data").and_then(Value::as_str).is_some()
        || body.get("attachmentId").and_then(Value::as_str).is_some();
    let children_in_message = in_message || crate::mime::is_message_type(&mime_type);
    if has_body {
        let is_attachment = filename.is_some() || disposition.starts_with("attachment");
        output.push(PartSpec {
            part_id: part
                .get("partId")
                .and_then(Value::as_str)
                .unwrap_or("0")
                .to_owned(),
            mime_type,
            filename,
            is_inline: part_is_inline(&disposition, content_id.is_some()),
            content_id,
            is_attachment,
            charset,
            format,
            provider_attachment_id: body
                .get("attachmentId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            encoded_data: body.get("data").and_then(Value::as_str).map(str::to_owned),
            size: body.get("size").and_then(Value::as_i64).unwrap_or(0),
            in_message,
        });
    }
    for child in part
        .get("parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        collect_part_specs_inner(child, output, visited, children_in_message)?;
    }
    Ok(())
}

#[derive(Debug)]
struct HydratedAttachment {
    part_id: String,
    provider_attachment_id: Option<String>,
    filename: Option<String>,
    mime_type: String,
    size: i64,
    content_id: Option<String>,
    is_inline: bool,
    /// See [`crate::mime::ParsedAttachment::inside_message`].
    inside_message: bool,
    inline_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct HydratedBody {
    text: Option<String>,
    html: Option<String>,
    /// See [`crate::mime::ParsedBody::written`].
    written: Option<crate::mime::WrittenBody>,
    calendar_parts: Vec<String>,
    attachments: Vec<HydratedAttachment>,
    /// The message is a read receipt that came back.
    disposition_report: Option<crate::mime::DispositionReport>,
    /// The original the body was read from, kept on this device, when it was
    /// read whole.
    raw_path: Option<String>,
    /// The subject and the names, when the original says them better than
    /// Gmail's list of them.
    headers: Option<crate::mime::ParsedHeaders>,
    /// A repair of its text encoding may show it another way.
    repairable: bool,
    /// It's as a repair reads it.
    repaired: bool,
    /// Gmail lost letters of its text in converting it.
    broken: bool,
    /// Its original says what Gmail lost. It's read once the message is
    /// opened.
    read_again: bool,
}

/// A message's body: from its parts as Gmail gives them, or from its
/// original when it carries a message its body shows (#455). Gmail's parts
/// don't say which message a part belongs to, so such a message is read the
/// way mail of every other kind of account is, and its files come from the
/// original kept here. The mailbox API is at `base`.
///
/// `asked` is whether someone waits for the message. Gmail converts text to
/// UTF-8 by the encoding it names, so what names a wrong one, or none, can
/// come with letters lost. Then the original says them, for a message that is
/// opened or new, up to the size that downloads ahead of time. Other mail
/// keeps Gmail's text until it's opened, so a first sync doesn't read each
/// message twice.
async fn hydrate_at(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    resource: &Value,
    asked: bool,
) -> Result<HydratedBody> {
    let provider_message_id = required_string(resource, "id")?;
    let size = resource
        .get("sizeEstimate")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let (account_id, id) = (config.id, provider_message_id.to_owned());
    let known = ctx
        .db
        .read(move |conn| {
            let local = conn
                .query_row(
                    "SELECT id FROM messages WHERE account_id = ?1 AND gm_msgid = ?2",
                    params![account_id, id],
                    |row| row.get(0),
                )
                .optional()?;
            let since = now_ms() - crate::sync::ingest::CHIME_RECENT_MS;
            local.map_or(Ok(Default::default()), |local| {
                repo::text_readings::server_text(conn, local, since)
            })
        })
        .await?;
    let mut from_parts = None;
    if !known.repaired && !shows_messages(resource.get("payload").unwrap_or(&Value::Null)) {
        let mut body = hydrate_parts(api, base, resource).await?;
        let lost = body.broken || known.broken_header;
        if !lost || size > DownloadPolicy::LARGEST_ATTACHMENT as u64 {
            return Ok(body);
        }
        body.read_again = true;
        if !asked && !known.new {
            return Ok(body);
        }
        from_parts = Some(body);
    }
    let raw = match (
        api.raw_message_at(base, provider_message_id, size).await,
        from_parts,
    ) {
        (Ok(raw), _) => raw,
        (Err(error), Some(body)) => {
            tracing::debug!(account_id, %error, "a message Gmail lost letters of stays as it gave it");
            return Ok(body);
        }
        (Err(error), None) => return Err(error),
    };
    let parsed = crate::sync::ingest::parse_or_text(&raw);
    let repairable = parsed.repaired.is_some();
    let parsed = match parsed.repaired {
        Some(other) if known.repaired => *other,
        repaired => crate::mime::ParsedBody { repaired, ..parsed },
    };
    let name: String = provider_message_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let path = crate::mail_files::write(
        &ctx.paths,
        config.id,
        &format!("gmail-{name}.eml"),
        &raw,
        "Gmail message cache",
    )
    .await?;
    Ok(HydratedBody {
        text: parsed.text,
        html: parsed.html,
        written: parsed.written,
        calendar_parts: parsed.calendar_parts,
        attachments: parsed
            .attachments
            .into_iter()
            .map(|attachment| HydratedAttachment {
                part_id: attachment.part_id,
                provider_attachment_id: None,
                filename: attachment.filename,
                mime_type: attachment
                    .mime_type
                    .unwrap_or_else(|| "application/octet-stream".into()),
                size: attachment.size,
                content_id: attachment.content_id,
                is_inline: attachment.is_inline,
                inside_message: attachment.inside_message,
                inline_bytes: None,
            })
            .collect(),
        disposition_report: parsed.disposition_report,
        raw_path: Some(path.to_string_lossy().into_owned()),
        headers: (known.repaired || parsed.headers.reread).then_some(parsed.headers),
        repairable,
        repaired: known.repaired,
        broken: false,
        read_again: false,
    })
}

/// Whether `part`, or a part inside it, is a message the body shows: any
/// message, sent as an attachment or not (#257).
fn shows_messages(part: &Value) -> bool {
    let media_type = part
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or_default();
    crate::mime::is_message_type(media_type)
        || part
            .get("parts")
            .and_then(Value::as_array)
            .is_some_and(|parts| parts.iter().any(shows_messages))
}

/// A message's body from its parts as Gmail gives them, with the mailbox API
/// at `base` for the parts that download on their own.
async fn hydrate_parts(api: &GmailApi, base: &str, resource: &Value) -> Result<HydratedBody> {
    let message_id = required_string(resource, "id")?;
    let mut specs = Vec::new();
    collect_part_specs(resource.get("payload").unwrap_or(&Value::Null), &mut specs)?;
    let mut hydrated = HydratedBody::default();
    let mut calendars = crate::mime::Calendars::default();
    let country = part_headers(resource.get("payload").unwrap_or(&Value::Null))
        .remove("from")
        .and_then(|from| crate::mime::country_of(from.trim_end_matches(['>', ' '])));
    for spec in specs {
        let is_text_body = !spec.is_attachment && is_text_body_type(&spec.mime_type);
        let is_report = hydrated.disposition_report.is_none()
            && crate::mime::is_disposition_report_part(&spec.mime_type);
        // A calendar inside a message this one carries is that message's,
        // not an invitation to the user.
        let calendar = crate::mime::calendar_part(&spec.mime_type, spec.filename.as_deref())
            .filter(|calendar| {
                !spec.in_message && calendar.reads(u64::try_from(spec.size).unwrap_or(0))
            });
        // Gmail hands text over inline converted to UTF-8, while a part too
        // large to come inline downloads on its own as the sender wrote it.
        // Files download when they're opened, so only the text, calendars
        // and a read receipt's report do here.
        let (bytes, inline) = match (&spec.encoded_data, &spec.provider_attachment_id) {
            (Some(data), _) => (decode_gmail_data(data)?, true),
            (None, Some(attachment_id)) if is_text_body || is_report || calendar.is_some() => (
                api.attachment_at(base, message_id, attachment_id).await?,
                false,
            ),
            (None, _) => (Vec::new(), true),
        };
        let charset = spec.charset.as_deref();
        let text = || {
            // Gmail converts inline text to UTF-8, whatever its header names.
            if inline && let Ok(text) = std::str::from_utf8(&bytes) {
                return text.to_owned();
            }
            let html = spec.mime_type == "text/html";
            let found = crate::mime::encoding_of(&bytes, charset, html, country.as_deref());
            decode_text_part(&bytes, found.as_deref().or(charset))
        };
        if is_text_body {
            let decoded = text();
            hydrated.repairable |= crate::mime::may_be_misread(&decoded, charset);
            hydrated.broken |= inline && decoded.contains(char::REPLACEMENT_CHARACTER);
            match spec.mime_type.as_str() {
                "text/plain" if hydrated.text.is_none() => {
                    hydrated.text = Some(spec.format.read(&decoded).into_owned())
                }
                "text/html" if hydrated.html.is_none() => {
                    hydrated.html = Some(crate::mime::sanitize_html(&decoded))
                }
                _ => {}
            }
            if let Some(calendar) = calendar {
                calendars.add(calendar, decoded);
            }
            continue;
        }
        if let Some(calendar) = calendar {
            calendars.add(calendar, text());
        }
        if is_report {
            hydrated.disposition_report = returned_receipt(resource, &bytes);
        }
        let has_provider_attachment = spec.provider_attachment_id.is_some();
        hydrated.attachments.push(HydratedAttachment {
            part_id: spec.part_id,
            provider_attachment_id: spec.provider_attachment_id,
            filename: spec.filename,
            mime_type: spec.mime_type,
            size: if spec.size > 0 {
                spec.size
            } else {
                bytes.len() as i64
            },
            content_id: spec.content_id,
            is_inline: spec.is_inline,
            inside_message: spec.in_message,
            // Attachment endpoints can always be fetched again. Preserve bytes
            // only when Gmail embedded them directly and supplied no opaque id.
            inline_bytes: (!has_provider_attachment).then_some(bytes),
        });
    }
    hydrated.calendar_parts = calendars.into_vec();
    if hydrated.text.is_none() {
        // Mail without a plain part reads as every other provider's HTML
        // does, leaving out the text of its style sheets and scripts.
        hydrated.text = crate::mime::body_text(None, hydrated.html.as_deref())
            .map(std::borrow::Cow::into_owned);
    }
    if hydrated.html.is_none() {
        hydrated.html = hydrated
            .text
            .as_deref()
            .map(|text| format!("<pre>{}</pre>", escape_html(text)));
    }
    Ok(hydrated)
}

/// The read receipt a message is, from its report part: when the message is
/// a multipart/report (RFC 6522), and not one forwarded inside another.
fn returned_receipt(resource: &Value, report: &[u8]) -> Option<crate::mime::DispositionReport> {
    let payload = resource.get("payload")?;
    if !payload
        .get("mimeType")
        .and_then(Value::as_str)
        .is_some_and(|mime_type| mime_type.eq_ignore_ascii_case("multipart/report"))
    {
        return None;
    }
    let headers = parse_resource(resource).ok()?.headers;
    let in_reply_to = part_headers(payload).remove("in-reply-to");
    crate::mime::disposition_report(
        report,
        in_reply_to.as_deref(),
        headers.from.as_ref(),
        headers.date_ms,
    )
}

/// Text in the charset its part names, as a part downloaded on its own
/// (`messages.attachments.get`) comes: the sender's own bytes. Those of
/// ISO-2022-JP, Japanese mail's charset, are all ASCII, so they would pass
/// for UTF-8.
fn decode_text_part(bytes: &[u8], charset: Option<&str>) -> String {
    let encoding = charset
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let (decoded, _, _) = encoding.decode(bytes);
    decoded.into_owned()
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Store a hydrated message, and return the threads that changed: its own,
/// and those holding the message a read receipt it is reports on.
async fn store_hydrated_body(
    ctx: &SyncCtx,
    config: &AccountConfig,
    provider_message_id: String,
    body: HydratedBody,
) -> Result<Vec<i64>> {
    let account_id = config.id;
    let text = body.text.clone();
    let html = body.html.clone();
    let written = body.written;
    let snippet = crate::mime::make_body_snippet(text.as_deref(), html.as_deref());
    let has_files = body.attachments.iter().any(|attachment| {
        crate::mime::is_file_part(
            attachment.is_inline,
            attachment.content_id.as_deref(),
            Some(&attachment.mime_type),
        )
    });
    let attachments = body.attachments;
    let calendar_parts = body.calendar_parts;
    let disposition_report = body.disposition_report;
    let raw_path = body.raw_path;
    let headers = body.headers;
    let (repairable, repaired) = (body.repairable, body.repaired);
    let read_again = body.read_again;
    let stored = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let local_message_id: i64 = tx
                .query_row(
                    "SELECT id FROM messages WHERE account_id = ?1 AND gm_msgid = ?2",
                    params![account_id, provider_message_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| CoreError::NotFound("Gmail message".into()))?;
            // A draft whose save or send waits has its newest text and files
            // here, and these are of its previous upload. So has one whose
            // save or send failed for good. One that another device scheduled
            // can wait without its text.
            let has_text = tx.query_row(
                "SELECT body_state = 'cached' FROM messages WHERE id = ?1",
                params![local_message_id],
                |row| row.get::<_, bool>(0),
            )?;
            if has_text
                && (repo::actions::has_pending_remote_creation(&tx, local_message_id)?
                    || repo::actions::text_is_only_here(&tx, local_message_id)?)
            {
                return Ok(None);
            }
            // Files read from an original are numbered as the original's
            // parts, not as Gmail's: the first time a message is read whole,
            // the files it had are those of another numbering.
            let read_whole_before = tx.query_row(
                "SELECT raw_path IS NOT NULL FROM messages WHERE id = ?1",
                params![local_message_id],
                |row| row.get::<_, bool>(0),
            )?;
            if raw_path.is_some() && !read_whole_before {
                tx.execute(
                    "DELETE FROM attachments WHERE message_id = ?1",
                    params![local_message_id],
                )?;
            }
            if let Some(headers) = &headers {
                repo::text_readings::store_header(&tx, local_message_id, headers)?;
            }
            let own_header =
                headers.is_some() || repo::text_readings::has_own_header(&tx, local_message_id)?;
            repo::text_readings::note(
                &tx,
                local_message_id,
                repo::text_readings::TextReading {
                    repairable,
                    repaired,
                    own_header,
                },
            )?;
            repo::messages::store_body(
                &tx,
                local_message_id,
                text.as_deref(),
                html.as_deref(),
                raw_path.as_deref(),
                has_files,
                Some(&snippet),
            )?;
            if let Some(written) = &written {
                repo::messages::store_written_body(&tx, local_message_id, written)?;
            }
            if read_again {
                repo::messages::read_body_again_later(&tx, local_message_id)?;
            }

            let mut seen_ids = Vec::<i64>::new();
            let mut cached_inline = Vec::<(i64, Vec<u8>)>::new();
            for attachment in attachments {
                let existing: Option<i64> =
                    if let Some(provider_id) = attachment.provider_attachment_id.as_deref() {
                        // Gmail names a part anew each time it's read, and
                        // the old name still works: a message's file is the
                        // same while its part's number, name, type and size
                        // are, and keeps what was downloaded of it. A draft's
                        // files can change under the same numbers.
                        tx.query_row(
                            "SELECT a.id FROM attachments a JOIN messages m ON m.id = a.message_id
                             WHERE a.message_id = ?1
                               AND (a.provider_attachment_id = ?2
                                    OR (m.is_draft = 0 AND a.provider_attachment_id IS NOT NULL
                                        AND a.part_id = ?3 AND a.filename IS ?4
                                        AND a.mime_type IS ?5 AND a.size = ?6))
                             ORDER BY a.provider_attachment_id = ?2 DESC
                             LIMIT 1",
                            params![
                                local_message_id,
                                provider_id,
                                attachment.part_id,
                                attachment.filename,
                                attachment.mime_type,
                                attachment.size,
                            ],
                            |row| row.get(0),
                        )
                        .optional()?
                    } else {
                        tx.query_row(
                            "SELECT id FROM attachments
                         WHERE message_id = ?1 AND part_id = ?2
                           AND provider_attachment_id IS NULL AND parent_id IS NULL",
                            params![local_message_id, attachment.part_id],
                            |row| row.get(0),
                        )
                        .optional()?
                    };
                let id = match existing {
                    Some(id) => {
                        tx.execute(
                            "UPDATE attachments SET
                                 part_id = ?2, provider_attachment_id = ?3,
                                 filename = ?4, mime_type = ?5, size = ?6,
                                 content_id = ?7, is_inline = ?8, inside_message = ?9
                             WHERE id = ?1",
                            params![
                                id,
                                attachment.part_id,
                                attachment.provider_attachment_id,
                                attachment.filename,
                                attachment.mime_type,
                                attachment.size,
                                attachment.content_id,
                                attachment.is_inline as i64,
                                attachment.inside_message,
                            ],
                        )?;
                        id
                    }
                    None => {
                        tx.execute(
                            "INSERT INTO attachments (
                                 message_id, part_id, provider_attachment_id,
                                 filename, mime_type, size, content_id, is_inline,
                                 inside_message
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                            params![
                                local_message_id,
                                attachment.part_id,
                                attachment.provider_attachment_id,
                                attachment.filename,
                                attachment.mime_type,
                                attachment.size,
                                attachment.content_id,
                                attachment.is_inline as i64,
                                attachment.inside_message,
                            ],
                        )?;
                        tx.last_insert_rowid()
                    }
                };
                seen_ids.push(id);
                if let Some(bytes) = attachment.inline_bytes {
                    cached_inline.push((id, bytes));
                }
            }

            // The full Gmail payload is authoritative. A changed draft can
            // replace an attachment id while the older part is cached; keeping
            // that descriptor would show a removed file and could add it back
            // on the next save.
            let stale = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM attachments
                     WHERE message_id = ?1 AND imap_section IS NULL
                       AND parent_id IS NULL",
                )?;
                stmt.query_map(params![local_message_id], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for id in stale {
                if !seen_ids.contains(&id) {
                    tx.execute("DELETE FROM attachments WHERE id = ?1", params![id])?;
                }
            }

            repo::search::index_message(&tx, local_message_id)?;
            // A body that failed to download before has it now.
            repo::sync_failures::clear_content(&tx, local_message_id)?;
            // Rules that waited for this body go on (#238).
            let fresh = crate::rules::resume(&tx, local_message_id)?
                .filter(|resumed| resumed.announced)
                .map(|resumed| resumed.thread_id);
            let mut thread_ids = match &disposition_report {
                Some(report) => {
                    crate::sync::ingest::record_returned_receipt(&tx, local_message_id, report)?
                }
                None => Vec::new(),
            };
            if let Some(thread_id) =
                repo::messages::get_row(&tx, local_message_id)?.and_then(|row| row.thread_id)
            {
                repo::threads::recompute(&tx, thread_id)?;
                if !thread_ids.contains(&thread_id) {
                    thread_ids.push(thread_id);
                }
            }
            tx.commit()?;
            Ok(Some((local_message_id, thread_ids, cached_inline, fresh)))
        })
        .await?;
    let Some((local_message_id, thread_ids, cached_inline, fresh)) = stored else {
        return Ok(Vec::new());
    };
    if let Some(thread_id) = fresh {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: vec![thread_id],
        });
    }

    crate::sync::ingest::store_calendar_events(
        ctx,
        account_id,
        vec![(local_message_id, calendar_parts)],
        crate::sync::ingest::Arrival::Received,
    )
    .await?;

    for (attachment_id, bytes) in cached_inline {
        let dir = crate::attachment_cache_dir(
            &ctx.db,
            &ctx.paths,
            config.id,
            local_message_id,
            attachment_id,
        )
        .await?;
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join("gmail-inline-part");
        crate::file_io::write_atomic(&path, &bytes, "Gmail inline attachment cache").await?;
        let path = path.to_string_lossy().to_string();
        ctx.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE attachments SET file_path = ?2 WHERE id = ?1",
                    params![attachment_id, path],
                )?;
                Ok(())
            })
            .await?;
    }
    Ok(thread_ids)
}

/// Read new read receipts whole, so what they report shows on the sent
/// message without anyone opening them. Gmail sends bodies only on request.
/// Fetch and store whole, now, messages sync needs read at once: read
/// receipts that came back, and new mail whose rules wait for its body, with
/// the mailbox API at `base`. Each message waits for room in the minute's
/// quota, as the conversations sync reads do: a batch of them can bring more
/// new mail than a minute's quota reads whole. What the user did here
/// meanwhile goes out. Only that fails it.
async fn hydrate_now_at(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    send_rx: &mut mpsc::Receiver<()>,
    ids: Vec<String>,
) -> Result<()> {
    let mut touched = Vec::<i64>::new();
    let mut result = Ok(());
    'messages: for provider_message_id in ids {
        while let Some(room) = api.short_of_room(cost::MESSAGES_GET_CONTENT) {
            tokio::time::sleep_until(room).await;
            if let Err(error) = execute_actions(api, send_rx).await {
                result = Err(error);
                break 'messages;
            }
        }
        let stored = async {
            let resource = api.message_full_at(base, &provider_message_id).await?;
            let body = hydrate_at(ctx, config, api, base, &resource, true).await?;
            store_hydrated_body(ctx, config, provider_message_id.clone(), body).await
        }
        .await;
        match stored {
            Ok(thread_ids) => {
                for thread_id in thread_ids {
                    if !touched.contains(&thread_id) {
                        touched.push(thread_id);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(account_id = config.id, %error, "could not fetch a whole message");
            }
        }
    }
    if !touched.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: touched,
        });
    }
    result
}

async fn hydrate_thread(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    provider_thread_id: &str,
) -> Result<Vec<i64>> {
    hydrate_thread_at(ctx, config, api, GMAIL_API, provider_thread_id).await
}

/// [`hydrate_thread`] with the mailbox API at `base`.
async fn hydrate_thread_at(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    provider_thread_id: &str,
) -> Result<Vec<i64>> {
    // Uploads, sends and passes go on beside this and never wait for it, so
    // the list can be older than what is here once it comes.
    let account_id = config.id;
    let thread_id = provider_thread_id.to_owned();
    let before = ctx
        .db
        .read(move |conn| messages_of(conn, account_id, &thread_id))
        .await?
        .into_iter()
        .filter_map(|(_, gm_msgid)| gm_msgid)
        .collect();
    let mut thread = api.thread_at(base, provider_thread_id, true).await?;
    let resources = thread
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default();
    if resources.len() > MAX_MESSAGES_PER_THREAD {
        return Err(CoreError::Network(format!(
            "Gmail thread returned more than {MAX_MESSAGES_PER_THREAD} messages"
        )));
    }
    let stored = store_resources(
        ctx,
        config,
        &resources,
        None,
        Extent::WholeSince(before),
        false,
        None,
        Arrivals::None,
    )
    .await?;
    let mut touched = stored.touched_threads;
    for resource in resources {
        let provider_message_id = required_string(&resource, "id")?.to_owned();
        if stored.left_out.contains(&provider_message_id) {
            continue;
        }
        let body = async {
            let body = hydrate_at(ctx, config, api, base, &resource, true).await?;
            store_hydrated_body(ctx, config, provider_message_id, body).await
        };
        let thread_ids = match body.await {
            Ok(thread_ids) => thread_ids,
            // Gone meanwhile, here or on Gmail. The others still come.
            Err(CoreError::NotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        for thread_id in thread_ids {
            if !touched.contains(&thread_id) {
                touched.push(thread_id);
            }
        }
    }
    if !touched.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: touched.clone(),
        });
    }
    Ok(touched)
}

/// Where a pass of [`sync_once`] left the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// The end of what Gmail has to tell: the next pass is the next check.
    End,
    /// Older mail is still to download, a page at each [`BACKFILL_INTERVAL`].
    OlderMail,
    /// More changed since the last check than a pass reads of Gmail's
    /// history: the next one reads on at once.
    MoreChanges,
}

/// `live_since` is the receipt time from which new mail counts as arriving
/// live (see [`crate::sync::ingest::live_since`]); only that notifies. The
/// mailbox API and the batch endpoint are at `endpoints`. `started` is from
/// before the pass read the account's settings.
#[allow(clippy::too_many_arguments)]
async fn sync_once(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    endpoints: (&str, &str),
    send_rx: &mut mpsc::Receiver<()>,
    mail_history: MailHistory,
    live_since: i64,
    started: i64,
) -> Result<Reached> {
    let account_id = config.id;
    let (base, _) = endpoints;
    let mut state = ctx
        .db
        .read(move |conn| repo::gmail::state(conn, account_id))
        .await?;

    // New mail goes before the next page of the old, which can take hours to
    // download. The page then waits for its room in the minute's quota.
    if !state.backfill_done && state.history_id.is_some() && state.generation != 0 {
        let reached = catch_up_at(
            ctx,
            config,
            api,
            base,
            send_rx,
            mail_history,
            live_since,
            &state,
            started,
        )
        .await?;
        if reached == Reached::MoreChanges {
            return Ok(reached);
        }
        let history_before = state.history_id;
        state = ctx
            .db
            .read(move |conn| repo::gmail::state(conn, account_id))
            .await?;
        if state.history_id != history_before {
            while let Some(room) = api.short_of_room(FULL_PAGE_COST) {
                // What the user does here goes out at once. The wait can
                // take most of a minute.
                tokio::select! {
                    () = tokio::time::sleep_until(room) => {}
                    Some(()) = send_rx.recv() => {}
                }
                execute_actions_at(api, base, send_rx).await?;
            }
        }
    }
    if !state.backfill_done {
        if state.history_id.is_none() || state.generation == 0 {
            let history_id = api.profile_history_id(base).await?;
            let generation = ctx
                .db
                .write(move |conn| repo::gmail::begin_full_sync(conn, account_id, &history_id))
                .await?;
            state = ctx
                .db
                .read(move |conn| repo::gmail::state(conn, account_id))
                .await?;
            debug_assert_eq!(state.generation, generation);
        }
        let cutoff_date = state
            .full_started_at
            .and_then(|started_at| mail_history.cutoff_date_at(started_at));
        let (resources, next_cursor) = api
            .list_messages_page(endpoints, state.sync_cursor.as_deref(), cutoff_date)
            .await?;
        if next_cursor.is_some() && next_cursor == state.sync_cursor {
            return Err(CoreError::Network(
                "Gmail full-sync pagination cursor did not advance".into(),
            ));
        }
        let total = resources.len() as u64;
        // Mail that arrives while a full sync runs is new; what it finds
        // from before is history, even when the sync resumes after a restart.
        let cutoff = state.full_started_at.unwrap_or(live_since).max(live_since);
        let outcome = store_resources(
            ctx,
            config,
            &resources,
            Some(state.generation),
            Extent::Part,
            true,
            Some(cutoff),
            Arrivals::SinceCaughtUp,
        )
        .await?;
        if !outcome.touched_threads.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated {
                thread_ids: outcome.touched_threads,
            });
        }
        if !outcome.fresh_threads.is_empty() {
            ctx.bus.emit(CoreEvent::MailNew {
                account_id,
                thread_ids: outcome.fresh_threads,
            });
        }
        // What the user did meanwhile failing ends the pass once the page
        // is checkpointed.
        let hydrated = hydrate_now_at(
            ctx,
            config,
            api,
            base,
            send_rx,
            outcome
                .receipts
                .into_iter()
                .chain(outcome.waiting)
                .collect(),
        )
        .await;
        ctx.bus.emit(CoreEvent::SyncProgress(SyncProgress {
            account_id,
            folder: "Gmail".into(),
            phase: if next_cursor.is_some() {
                "headers".into()
            } else {
                "history".into()
            },
            done: total,
            total,
        }));
        if next_cursor.is_none()
            && let Some(started_at) = state.full_started_at
        {
            let through = remove_unlisted(
                ctx,
                config,
                api,
                endpoints,
                send_rx,
                mail_history,
                live_since,
                &state,
                started_at,
            )
            .await?;
            if !through {
                hydrated?;
                return Ok(Reached::OlderMail);
            }
        }
        let last_page = next_cursor.is_none();
        let generation = state.generation;
        let counts = ctx
            .db
            .write(move |conn| {
                let next_cursor = next_cursor.as_deref();
                repo::gmail::checkpoint_full_page(conn, account_id, generation, next_cursor)
            })
            .await?;
        hydrated?;
        if !(counts && last_page) {
            return Ok(Reached::OlderMail);
        }
        sync_draft_map_at(ctx, config, api, base).await?;
        // Gmail's history since the download began has what changed
        // meanwhile, which doesn't wait for the next check.
        state = ctx
            .db
            .read(move |conn| repo::gmail::state(conn, account_id))
            .await?;
    }

    catch_up_at(
        ctx,
        config,
        api,
        base,
        send_rx,
        mail_history,
        live_since,
        &state,
        started,
    )
    .await
}

/// A pass through Gmail's history, from where the last one left it, with
/// the mailbox API at `base`: its next pages, then the conversations earlier
/// ones named that are still to read, then those of these. They are listed
/// as the cursor moves past the pages, and each leaves once it is stored, so
/// a pass that stops partway, as when Gmail asks to wait, never reads again
/// what it stored (#897).
///
/// The pages come first, so Gmail answers for the account before any
/// conversation listed leaves the list unread, and a list that can't be
/// read still reaches the history: once its start ages out, the rescan
/// that follows clears the list.
#[allow(clippy::too_many_arguments)]
async fn catch_up_at(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    send_rx: &mut mpsc::Receiver<()>,
    mail_history: MailHistory,
    live_since: i64,
    state: &repo::gmail::SyncState,
    started: i64,
) -> Result<Reached> {
    let account_id = config.id;
    let Some(history_id) = state.history_id.as_deref() else {
        ctx.db
            .write(move |conn| repo::gmail::expire_history(conn, account_id))
            .await?;
        return Ok(Reached::OlderMail);
    };
    let page_token = state.history_page_token.as_deref();
    let mut history = match History::read(api, base, history_id, page_token).await {
        Ok(history) => history,
        Err(CoreError::NotFound(_)) => {
            tracing::info!(
                account_id,
                "Gmail history cursor expired; starting authoritative rescan"
            );
            ctx.db
                .write(move |conn| repo::gmail::expire_history(conn, account_id))
                .await?;
            return Ok(Reached::OlderMail);
        }
        Err(error) => return Err(error),
    };
    // At once, before more of what the user does here goes out, as the pages
    // don't tell of that.
    let bounded = mail_history.cutoff_ms_at(now_ms()).is_some();
    let filed = history.file(ctx, account_id, bounded).await?;
    if !filed.changed.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: filed.changed,
        });
    }
    // Should the rest of the list stop the pass, the pages are read again.
    let resumed =
        read_history_threads_at(ctx, config, api, base, send_rx, mail_history, live_since).await?;
    let any_to_read = !filed.to_read.is_empty();
    let more = history.next_page_token.is_some();
    ctx.db
        .write(move |conn| {
            repo::gmail::queue_history_page(
                conn,
                account_id,
                &filed.to_read,
                history.next_page_token.as_deref(),
                history.completed_history_id.as_deref(),
            )
        })
        .await?;
    read_history_threads_at(ctx, config, api, base, send_rx, mail_history, live_since).await?;
    if more {
        return Ok(Reached::MoreChanges);
    }
    // Drafts change on these pages or on the ones the check read before.
    if any_to_read || state.history_page_token.is_some() || resumed {
        sync_draft_map_at(ctx, config, api, base).await?;
    }
    // The history ran out: everything up to this pass is stored, once a full
    // sync is through. Until then its pages can still bring mail from while
    // the app was away, which rules sort by when the account last caught up.
    if state.backfill_done {
        caught_up(ctx, account_id, started).await;
    }
    Ok(Reached::End)
}

/// Reads and stores the conversations the history's pages named that are
/// still to read, a batch at a time within the minute's quota, with the
/// mailbox API at `base`. Each batch leaves the list once stored. Returns
/// whether any were listed.
async fn read_history_threads_at(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    send_rx: &mut mpsc::Receiver<()>,
    mail_history: MailHistory,
    live_since: i64,
) -> Result<bool> {
    let account_id = config.id;
    let listed = ctx
        .db
        .read(move |conn| repo::gmail::history_threads(conn, account_id))
        .await?;
    if listed.is_empty() {
        return Ok(false);
    }
    // What the history added is new mail in whichever conversation it is.
    let added = listed
        .iter()
        .flat_map(|(_, added)| added.iter().cloned())
        .collect::<HashSet<_>>();
    let affected_ids = listed
        .into_iter()
        .map(|(thread_id, _)| thread_id)
        .collect::<Vec<_>>();
    let mut touched = Vec::<i64>::new();
    let mut fresh_threads = Vec::new();
    let read = async {
        for batch in affected_ids.chunks(HISTORY_THREAD_BATCH) {
            // A page can name more conversations than a minute's quota
            // reads. While the next ones wait for room, the ones stored
            // show, and what the user did here meanwhile goes out.
            while let Some(room) = api.short_of_room(HISTORY_BATCH_COST) {
                touched.sort_unstable();
                touched.dedup();
                if !touched.is_empty() {
                    ctx.bus.emit(CoreEvent::MailUpdated {
                        thread_ids: std::mem::take(&mut touched),
                    });
                }
                tokio::time::sleep_until(room).await;
                execute_actions(api, send_rx).await?;
            }
            let api_for_fetch = api.clone();
            let results = stream::iter(batch.iter().cloned().map(|thread_id| {
                let api = api_for_fetch.clone();
                async move {
                    let result = api.thread_at(base, &thread_id, false).await;
                    (thread_id, result)
                }
            }))
            .buffer_unordered(HISTORY_FETCH_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
            let mut resources = Vec::new();
            let mut removed = Vec::new();
            let mut refused = Vec::new();
            for (thread_id, result) in results {
                match result {
                    Ok(mut thread) => {
                        let messages = thread
                            .get_mut("messages")
                            .and_then(Value::as_array_mut)
                            .map(std::mem::take)
                            .unwrap_or_default();
                        if messages.len() > MAX_MESSAGES_PER_THREAD
                            || messages.len()
                                > MAX_HISTORY_MESSAGES_PER_BATCH.saturating_sub(resources.len())
                        {
                            return Err(CoreError::Network(
                                "Gmail history batch exceeded its message safety limit".into(),
                            ));
                        }
                        resources.extend(messages);
                    }
                    Err(CoreError::NotFound(_)) => removed.push(thread_id),
                    Err(error @ CoreError::Other(_)) => refused.push((thread_id, error)),
                    Err(error) => return Err(error),
                }
            }
            // Gmail refused conversations with a client error that is no
            // limit and no sign-in. Asked again unchanged it answers the
            // same, and the rest of the history would wait on them, so they
            // leave the list as read. That is only once Gmail still answers
            // for the account, as its profile (a unit) shows: a refusal of
            // the whole account that began while the list was read, as when
            // its domain's policy turns the app away, keeps them listed.
            if !refused.is_empty() {
                api.get_json(&format!("{base}/profile"), cost::GET_PROFILE)
                    .await?;
                for (thread_id, error) in refused {
                    tracing::warn!(
                        account_id,
                        %thread_id,
                        %error,
                        "Gmail refused a conversation of the history"
                    );
                }
            }
            let resources =
                retain_history_threads(ctx, account_id, resources, mail_history).await?;
            let outcome = store_resources(
                ctx,
                config,
                &resources,
                None,
                Extent::Whole,
                true,
                Some(live_since),
                Arrivals::Added(added.clone()),
            )
            .await?;
            touched.extend(outcome.touched_threads);
            fresh_threads.extend(outcome.fresh_threads);
            for thread_id in removed {
                touched.extend(remove_provider_thread(ctx, account_id, thread_id).await?);
            }
            let done = batch.to_vec();
            ctx.db
                .write(move |conn| repo::gmail::history_threads_read(conn, account_id, &done))
                .await?;
            // Gmail answered: should it ask to wait later in the pass, the
            // wait starts over rather than growing as for a pass that got
            // nowhere.
            ctx.pace.account(account_id).answered();
            // Only once the batch has left the list: what the user did goes
            // out meanwhile, and Gmail refusing it lists its conversation
            // again.
            hydrate_now_at(
                ctx,
                config,
                api,
                base,
                send_rx,
                outcome
                    .receipts
                    .into_iter()
                    .chain(outcome.waiting)
                    .collect(),
            )
            .await?;
        }
        Ok(())
    }
    .await;
    // What was stored shows, and new mail notifies, even when the pass
    // stops partway: the next one doesn't store it again.
    touched.sort_unstable();
    touched.dedup();
    if !touched.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: touched,
        });
    }
    fresh_threads.sort_unstable();
    fresh_threads.dedup();
    if !fresh_threads.is_empty() {
        ctx.bus.emit(CoreEvent::MailNew {
            account_id,
            thread_ids: fresh_threads,
        });
    }
    read.map(|()| true)
}

/// Reads the Inbox's unread count from Gmail when `inbox_count_due` says
/// so. It is read after the history it is compared with, so mail arriving
/// in between changes the history id and is counted again next time.
async fn sync_inbox_count(ctx: &SyncCtx, account_id: i64, api: &GmailApi) -> Result<()> {
    let Some((inbox, history_id)) = ctx
        .db
        .read(move |conn| repo::gmail::inbox_count_due(conn, account_id))
        .await?
    else {
        return Ok(());
    };
    let unread = api.unread_in_label("INBOX").await?;
    let changed = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let changed =
                repo::gmail::set_inbox_count(&tx, account_id, inbox, &history_id, unread)?;
            tx.commit()?;
            Ok(changed)
        })
        .await?;
    if changed {
        ctx.bus
            .emit(CoreEvent::ServerOnlyUnreadChanged { account_id });
    }
    Ok(())
}

struct PreparedDraft {
    raw: Vec<u8>,
    /// Mail security signed or encrypted `raw`.
    protected: bool,
    message_id: String,
    provider_thread_id: Option<String>,
    provider_draft_id: Option<String>,
    /// The message of its last upload.
    provider_message_id: Option<String>,
}

async fn prepare_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    draft_id: i64,
) -> Result<PreparedDraft> {
    let (
        detail,
        bcc,
        refs,
        in_reply_to,
        provider_thread_id,
        provider_draft_id,
        gm_msgid,
        stored_message_id,
    ) = ctx
        .db
        .read(move |conn| {
            let detail = repo::messages::detail(conn, draft_id)?;
            if !detail.is_draft {
                return Err(CoreError::NotFound(format!("draft {draft_id}")));
            }
            let bcc_json: String = conn.query_row(
                "SELECT bcc_json FROM messages WHERE id = ?1",
                params![draft_id],
                |row| row.get(0),
            )?;
            let bcc = serde_json::from_str::<Vec<Address>>(&bcc_json)?;
            let (refs, in_reply_to) = repo::messages::draft_reply_headers(conn, draft_id)?;
            let provider: (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ) = conn.query_row(
                "SELECT t.gm_thrid, m.gmail_draft_id, m.gm_msgid, m.message_id
                 FROM messages m LEFT JOIN threads t ON t.id = m.thread_id
                 WHERE m.id = ?1",
                params![draft_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            Ok((
                detail,
                bcc,
                refs,
                in_reply_to,
                provider.0,
                provider.1,
                provider.2,
                provider.3,
            ))
        })
        .await?;

    let reply_to = api.validate_sender_identity(&detail.from.email).await?;

    let staged: Vec<(String, String, Option<String>)> = ctx
        .db
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT file_path, filename, mime_type
                 FROM draft_attachments WHERE draft_id = ?1 ORDER BY id",
            )?;
            Ok(stmt
                .query_map(params![draft_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    let staging_root = tokio::fs::canonicalize(ctx.paths.draft_attachments_dir())
        .await
        .ok();
    let mut attachments = Vec::new();
    let mut attachment_bytes = 0usize;
    for (path, filename, mime_type) in staged {
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .map_err(|error| CoreError::Other(format!("attachment {filename}: {error}")))?;
        if !staging_root
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root))
        {
            return Err(CoreError::Other(format!(
                "attachment {filename}: path is outside the staging area"
            )));
        }
        let remaining = crate::MAX_DRAFT_ATTACHMENT_BYTES.saturating_sub(attachment_bytes);
        let bytes = crate::file_io::read(canonical, remaining, "draft attachment").await?;
        attachment_bytes += bytes.len();
        attachments.push(crate::mime::OutgoingAttachment {
            filename: filename.clone(),
            mime_type: mime_type.unwrap_or_else(|| crate::queue::mime_guess_from_name(&filename)),
            bytes,
        });
    }

    // A draft created in another Gmail client has descriptors rather than
    // staged composer files. Preserve those attachments when it is edited or
    // sent from Flectar Mail.
    if attachments.is_empty()
        && let Some(gm_msgid) = gm_msgid.as_deref()
    {
        let remote: Vec<RemoteDraftAttachment> = ctx
            .db
            .read(move |conn| {
                let mut stmt = conn.prepare(concat!(
                    "SELECT provider_attachment_id, file_path,
                                COALESCE(filename, 'attachment'), mime_type
                         FROM attachments WHERE message_id = ?1 AND ",
                    repo::is_a_file!("attachments"),
                ))?;
                Ok(stmt
                    .query_map(params![draft_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        for (provider_id, file_path, filename, mime_type) in remote {
            let remaining = crate::MAX_DRAFT_ATTACHMENT_BYTES.saturating_sub(attachment_bytes);
            let bytes = if let Some(path) = file_path {
                crate::file_io::read(path, remaining, "draft attachment").await?
            } else if let Some(provider_id) = provider_id {
                let bytes = api.attachment(gm_msgid, &provider_id).await?;
                if bytes.len() > remaining {
                    return Err(CoreError::Other(format!(
                        "draft attachments exceed the {} MiB safety limit",
                        crate::MAX_DRAFT_ATTACHMENT_BYTES / (1024 * 1024)
                    )));
                }
                bytes
            } else {
                continue;
            };
            attachment_bytes += bytes.len();
            attachments.push(crate::mime::OutgoingAttachment {
                filename: filename.clone(),
                mime_type: mime_type
                    .unwrap_or_else(|| crate::queue::mime_guess_from_name(&filename)),
                bytes,
            });
        }
    }

    let from = detail.from.clone();
    let domain = from
        .email
        .split('@')
        .nth(1)
        .unwrap_or("localhost")
        .to_owned();
    let (receipt_to, importance) = ctx
        .db
        .read(move |conn| {
            Ok((
                repo::messages::receipt_to(conn, draft_id)?,
                repo::messages::importance(conn, draft_id)?,
            ))
        })
        .await?;
    let outgoing = crate::mime::OutgoingMessage {
        from,
        reply_to,
        to: &detail.to,
        cc: &detail.cc,
        bcc: &bcc,
        subject: &detail.subject,
        body_text: detail.text_body.as_deref().unwrap_or(""),
        body_html: detail.html_body.as_deref(),
        in_reply_to: in_reply_to.as_deref(),
        references: &refs,
        message_id: stored_message_id.as_deref(),
        message_id_domain: &domain,
        attachments,
        receipt_to: &receipt_to,
        importance,
    };
    let security_recipients = outgoing
        .to
        .iter()
        .chain(outgoing.cc)
        .chain(outgoing.bcc)
        .cloned()
        .collect();
    let (message_id, raw) = crate::mime::build_message_owned(outgoing)?;
    let raw =
        crate::mail_security::protect_draft(&ctx.db, config.id, draft_id, raw, security_recipients)
            .await?;
    let protected = crate::mail_security::is_protected(&raw);
    let bare_message_id = message_id.trim_matches(['<', '>']).to_owned();
    if stored_message_id.as_deref() != Some(bare_message_id.as_str()) {
        let stable_id = bare_message_id.clone();
        ctx.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET message_id = ?2 WHERE id = ?1",
                    params![draft_id, stable_id],
                )?;
                Ok(())
            })
            .await?;
    }
    Ok(PreparedDraft {
        raw,
        protected,
        message_id,
        provider_thread_id,
        provider_draft_id,
        provider_message_id: gm_msgid,
    })
}

/// Upload a draft. `beside` tells that another app's version of it stays (see
/// [`versions`]).
async fn save_remote_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    draft_id: i64,
    beside: bool,
) -> Result<()> {
    if agent_draft_replaced(ctx, api, GMAIL_API, draft_id).await? {
        return take_users_draft(ctx, config, api, draft_id).await;
    }
    // A pass may have read already that it went out from elsewhere.
    let ended = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let ended = repo::sent_drafts::end_if_sent(&tx, draft_id)?;
            tx.commit()?;
            Ok(ended)
        })
        .await?;
    if let Some(send) = ended {
        crate::queue::tell_uncertain(ctx, send);
    }
    let mut prepared = prepare_draft(ctx, config, api, draft_id).await?;
    if beside && versions::before_save(ctx, api, draft_id, &prepared).await? {
        prepared = prepare_draft(ctx, config, api, draft_id).await?;
    }
    let uploaded = api
        .upsert_draft(
            prepared.provider_draft_id.as_deref(),
            &prepared.raw,
            prepared.provider_thread_id.as_deref(),
        )
        .await;
    let value = match uploaded {
        Ok(value) => value,
        // A draft deleted in another client no longer has a resource to update;
        // the local edit is authoritative user intent, so recreate it. An
        // agent's edit isn't: the user sent or discarded its draft there.
        Err(CoreError::NotFound(_)) if prepared.provider_draft_id.is_some() => {
            if drop_agent_save(ctx, draft_id).await? {
                return Ok(());
            }
            // If it went out from there, this one would count as sent too with
            // the same Message-ID. Gmail's search may not know that yet.
            let sent = api
                .find_sent_by_message_id(GMAIL_API, &prepared.message_id)
                .await?;
            if versions::leave_gone(ctx, draft_id, sent.is_some()).await? {
                prepared = prepare_draft(ctx, config, api, draft_id).await?;
            }
            api.upsert_draft(None, &prepared.raw, prepared.provider_thread_id.as_deref())
                .await?
        }
        Err(error) => return Err(error),
    };
    let provider_draft_id = required_string(&value, "id")?.to_owned();
    let provider_message_id = value
        .pointer("/message/id")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Other("Gmail draft omitted message id".into()))?
        .to_owned();
    let provider_thread_id = value
        .pointer("/message/threadId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(prepared.provider_thread_id);
    let cleanup_draft_id = provider_draft_id.clone();
    let saved_message_id = provider_message_id.clone();
    let persisted = persist_remote_draft_identity(
        ctx,
        draft_id,
        provider_message_id,
        provider_thread_id,
        provider_draft_id,
        prepared.message_id,
        false,
    )
    .await?;
    if !persisted {
        // The user deleted the local draft while the provider request was in
        // flight. Compensate immediately so the completed autosave cannot
        // resurrect an orphan draft in Gmail.
        api.delete_draft(&cleanup_draft_id).await?;
    } else if draft_has_label(&value, "TRASH") && in_drafts(ctx, draft_id).await? {
        // Google doesn't say whether the message that replaces a draft in
        // Trash stays there. An edit takes such a draft back to Drafts, so it
        // leaves Trash on Gmail too, unless the user has put it back since.
        api.untrash_message(GMAIL_API, &saved_message_id).await?;
    }
    Ok(())
}

/// Drop the save of an agent whose draft `draft_id` was changed or thrown
/// away in another app, and store the draft's conversation as Gmail has it.
/// The history may have told of that change while the save waited, and sync
/// leaves a draft with a queued save as it is, so no later sync would read it
/// (#1024). The conversation is read before anything changes here, so a
/// failure to read it leaves the save for its next try.
async fn take_users_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    draft_id: i64,
) -> Result<()> {
    let account_id = config.id;
    let provider_thread_id = ctx
        .db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT gm_thrid FROM messages WHERE id = ?1",
                    params![draft_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })
        .await?;
    let Some(provider_thread_id) = provider_thread_id else {
        drop_agent_save(ctx, draft_id).await?;
        return Ok(());
    };
    let resources = match api.thread(&provider_thread_id, false).await {
        Ok(mut thread) => Some(
            thread
                .get_mut("messages")
                .and_then(Value::as_array_mut)
                .map(std::mem::take)
                .unwrap_or_default(),
        ),
        Err(CoreError::NotFound(_)) => None,
        Err(error) => return Err(error),
    };
    if resources
        .as_ref()
        .is_some_and(|resources| resources.len() > MAX_MESSAGES_PER_THREAD)
    {
        return Err(CoreError::Network(format!(
            "Gmail thread returned more than {MAX_MESSAGES_PER_THREAD} messages"
        )));
    }
    if !drop_agent_save(ctx, draft_id).await? {
        return Ok(());
    }
    // The save is dropped now: an error must not bring it back for another
    // try, which would upload what is left of the agent's draft here.
    let stored = match resources {
        Some(resources) => store_resources(
            ctx,
            config,
            &resources,
            None,
            Extent::Whole,
            false,
            None,
            Arrivals::None,
        )
        .await
        .map(|outcome| outcome.touched_threads),
        None => remove_provider_thread(ctx, account_id, provider_thread_id).await,
    };
    match stored {
        Ok(thread_ids) if !thread_ids.is_empty() => {
            ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(account_id, draft_id, %error, "could not store a draft as Gmail has it");
        }
    }
    Ok(())
}

/// Whether Gmail's answer to drafts.create, drafts.update or drafts.get has
/// the draft's message in `label`.
fn draft_has_label(draft: &Value, label: &str) -> bool {
    draft
        .pointer("/message/labelIds")
        .and_then(Value::as_array)
        .is_some_and(|labels| labels.iter().any(|id| id.as_str() == Some(label)))
}

/// Send `draft`, as Gmail gave it, whose Message-ID is `message_id`. A draft
/// in Trash leaves it first: Google doesn't say whether the sent copy of a
/// draft in Trash stays there, and a message that went out belongs in Sent.
/// An answer lost on the way may hide a send that went through, which the
/// Message-ID finds. The send `action_id` keeps a note of such an answer, as
/// Gmail's search can find the message later than it went out.
async fn send_out(
    api: &GmailApi,
    base: &str,
    action_id: i64,
    draft: &Value,
    provider_draft_id: &str,
    message_id: &str,
) -> Result<Value> {
    let message = draft.pointer("/message/id").and_then(Value::as_str);
    if let Some(message) = message
        && draft_has_label(draft, "TRASH")
    {
        api.untrash_message(base, message).await?;
    }
    match api.send_draft(base, provider_draft_id).await {
        Ok(sent) => Ok(sent),
        Err(error) => {
            let ambiguous = matches!(
                &error,
                CoreError::Offline
                    | CoreError::Network(_)
                    | CoreError::ResponseTooLarge { .. }
                    | CoreError::NotFound(_)
            );
            if !ambiguous {
                return Err(error);
            }
            if !matches!(error, CoreError::NotFound(_)) {
                note_unanswered(&api.ctx, action_id).await?;
            }
            match api.find_sent_by_message_id(base, message_id).await? {
                Some(sent) => Ok(sent),
                None => Err(error),
            }
        }
    }
}

/// Note that Gmail may have sent the message of the send `action_id`.
async fn note_unanswered(ctx: &SyncCtx, action_id: i64) -> Result<()> {
    ctx.db
        .write(move |conn| repo::actions::note_send_unanswered(conn, action_id))
        .await
}

/// Whether the local draft `draft_id` is in Drafts.
async fn in_drafts(ctx: &SyncCtx, draft_id: i64) -> Result<bool> {
    ctx.db
        .read(move |conn| {
            let role: Option<String> = conn
                .query_row(
                    "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.id = ?1",
                    params![draft_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            Ok(role.as_deref() == Some(roles::DRAFTS))
        })
        .await
}

/// Whether someone changed or threw away an agent's draft in another app, and
/// sync did not get that yet. Each edit of a draft gives it a new message, so
/// the draft then holds another message, or none once sent or discarded. An
/// earlier save whose answer from Gmail was lost looks the same. Its edit is
/// on Gmail then, and the draft stays as it is there.
async fn agent_draft_replaced(
    ctx: &SyncCtx,
    api: &GmailApi,
    base: &str,
    draft_id: i64,
) -> Result<bool> {
    let known: Option<(String, Option<String>)> = ctx
        .db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT m.gm_msgid, m.gmail_draft_id
                     FROM agent_drafts d JOIN messages m ON m.id = d.draft_id
                     WHERE d.draft_id = ?1 AND m.gm_msgid IS NOT NULL",
                    params![draft_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        })
        .await?;
    let Some((message_id, gmail_draft_id)) = known else {
        return Ok(false);
    };
    let current = match gmail_draft_id {
        Some(gmail_draft_id) => {
            let url = format!(
                "{base}/drafts/{}?format=minimal",
                urlencode(&gmail_draft_id)
            );
            let draft = api.get_json(&url, cost::DRAFTS_GET).await;
            draft.map(|mut draft| draft["message"].take())
        }
        None => {
            let url = format!("{base}/messages/{}?format=minimal", urlencode(&message_id));
            api.get_json(&url, cost::MESSAGES_GET).await
        }
    };
    match current {
        Ok(message) => Ok(message["id"].as_str() != Some(message_id.as_str())
            || message["labelIds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|label| matches!(label.as_str(), Some("TRASH" | "SPAM")))),
        Err(CoreError::NotFound(_)) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Take away the other messages with the id `gm_msgid` on Gmail, which the
/// message `message_id` stands for: the reader can store a draft or a sent
/// message from Gmail before the answer to its own upload comes, and a pass
/// the version another app made of a draft. Returns their conversations.
fn take_doubles(
    conn: &rusqlite::Connection,
    message_id: i64,
    gm_msgid: &str,
) -> Result<BTreeSet<i64>> {
    let doubles = conn
        .prepare(
            "SELECT id, thread_id FROM messages
             WHERE account_id = (SELECT account_id FROM messages WHERE id = ?1)
               AND gm_msgid = ?2 AND id <> ?1",
        )?
        .query_map(params![message_id, gm_msgid], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, Option<i64>)>>>()?;
    let mut threads = BTreeSet::new();
    for (id, thread_id) in doubles {
        repo::messages::delete(conn, id)?;
        threads.extend(thread_id);
    }
    for thread_id in &threads {
        repo::threads::recompute(conn, *thread_id)?;
    }
    Ok(threads)
}

async fn persist_remote_draft_identity(
    ctx: &SyncCtx,
    draft_id: i64,
    provider_message_id: String,
    provider_thread_id: Option<String>,
    provider_draft_id: String,
    message_id: String,
    sending: bool,
) -> Result<bool> {
    let (thread_ids, persisted) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let updated = tx.execute(
                "UPDATE messages SET gm_msgid = ?2, gm_thrid = ?3,
                        gmail_draft_id = ?4, message_id = ?5
                 WHERE id = ?1",
                params![
                    draft_id,
                    provider_message_id,
                    provider_thread_id,
                    provider_draft_id,
                    message_id.trim_matches(['<', '>']),
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok((Vec::new(), false));
            }
            // A save knows itself whether a newer one waits.
            if sending {
                repo::actions::saves_are_up(&tx, draft_id)?;
            }
            let mut changed = take_doubles(&tx, draft_id, &provider_message_id)?;
            if let Some(provider_thread_id) = provider_thread_id.as_deref()
                && let Some(local_thread_id) =
                    repo::messages::get_row(&tx, draft_id)?.and_then(|row| row.thread_id)
            {
                tx.execute(
                    "UPDATE threads SET gm_thrid = COALESCE(gm_thrid, ?2)
                         WHERE id = ?1",
                    params![local_thread_id, provider_thread_id],
                )?;
            }
            changed.extend(repo::messages::get_row(&tx, draft_id)?.and_then(|row| row.thread_id));
            tx.commit()?;
            Ok((Vec::from_iter(changed), true))
        })
        .await?;
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(persisted)
}

async fn send_remote_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    action_id: i64,
    draft_id: i64,
    (scheduled, check_first): (bool, bool),
) -> Result<()> {
    let prepared = prepare_draft(ctx, config, api, draft_id).await?;
    let other = if check_first {
        versions::Other::EndsTheSend
    } else if scheduled
        || ctx
            .db
            .read(move |conn| repo::actions::sends_beside(conn, draft_id))
            .await?
    {
        versions::Other::GoesAside
    } else {
        versions::Other::GivesWay
    };
    send_prepared_draft(
        api,
        (GMAIL_API, GMAIL_UPLOAD_API),
        action_id,
        draft_id,
        prepared,
        other,
    )
    .await
}

async fn send_prepared_draft(
    api: &GmailApi,
    (base, upload_base): (&str, &str),
    action_id: i64,
    draft_id: i64,
    prepared: PreparedDraft,
    other: versions::Other,
) -> Result<()> {
    let ctx = &api.ctx;
    let file = async |sent| {
        // Another app may have sent the draft as Gmail had it.
        let id = &prepared.message_id;
        if let Some(question) = versions::sent_without(ctx, action_id, draft_id, id).await? {
            return Err(question);
        }
        file_sent_draft(
            api,
            action_id,
            draft_id,
            sent,
            &prepared.message_id,
            prepared.protected,
        )
        .await
    };
    if let Some(sent) = api
        .find_sent_by_message_id(base, &prepared.message_id)
        .await?
    {
        return file(sent).await;
    }

    let message_id = prepared.message_id.clone();
    let handed = ctx
        .db
        .read(move |conn| repo::sent_drafts::was_handed(conn, action_id, &message_id))
        .await?;
    // Once Gmail was asked to send the draft, it can be gone for that.
    let checks = other == versions::Other::EndsTheSend && !handed;
    if (checks || other == versions::Other::GoesAside)
        && let Some(sent) =
            versions::before_send(api, action_id, draft_id, &prepared, other).await?
    {
        return file(sent).await;
    }

    // Always update/create the Gmail draft immediately before sending so a
    // delayed-send action dispatches exactly the local snapshot visible to the
    // user, even if an earlier background draft-save was interrupted.
    let upload = async |id: Option<&str>| {
        api.upsert_draft_at(
            upload_base,
            id,
            &prepared.raw,
            prepared.provider_thread_id.as_deref(),
        )
        .await
    };
    let draft = match upload(prepared.provider_draft_id.as_deref()).await {
        Ok(draft) => draft,
        Err(CoreError::NotFound(_)) if prepared.provider_draft_id.is_some() => {
            // drafts.send removes the draft resource. A missing id on retry is
            // therefore ambiguous: reconcile by Message-ID and wait for Gmail's
            // search index rather than creating a second outgoing message.
            if let Some(sent) = api
                .find_sent_by_message_id(base, &prepared.message_id)
                .await?
            {
                return file(sent).await;
            }
            if handed {
                note_unanswered(ctx, action_id).await?;
                return Err(CoreError::Network(
                    "Gmail draft disappeared; waiting to reconcile the send".into(),
                ));
            }
            if checks {
                return Err(versions::changed_elsewhere(ctx, action_id, draft_id).await?);
            }
            // Gmail never got a message with this Message-ID: the draft went
            // with a version before, or in another app. It is made anew.
            upload(None).await?
        }
        Err(error) => return Err(error),
    };
    let provider_draft_id = required_string(&draft, "id")?.to_owned();
    let provider_message_id = draft
        .pointer("/message/id")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Other("Gmail draft omitted message id".into()))?
        .to_owned();
    let provider_thread_id = draft
        .pointer("/message/threadId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(prepared.provider_thread_id.clone());
    let persisted = persist_remote_draft_identity(
        ctx,
        draft_id,
        provider_message_id,
        provider_thread_id,
        provider_draft_id.clone(),
        prepared.message_id.clone(),
        true,
    )
    .await?;
    if !persisted {
        api.delete_draft(&provider_draft_id).await?;
        return Err(CoreError::NotFound("local Gmail draft was deleted".into()));
    }
    let message_id = prepared.message_id.clone();
    ctx.db
        .write_durable(move |tx| repo::sent_drafts::note_handed(tx, action_id, &message_id))
        .await?;
    let sent = send_out(
        api,
        base,
        action_id,
        &draft,
        &provider_draft_id,
        &prepared.message_id,
    )
    .await?;
    file(sent).await
}

/// [`finalize_sent_draft`] for the send `action_id`. Gmail has the message, so
/// a failure to keep that here is noted: the send can't end as not sent.
async fn file_sent_draft(
    api: &GmailApi,
    action_id: i64,
    draft_id: i64,
    sent: Value,
    message_id: &str,
    protected: bool,
) -> Result<()> {
    let (ctx, config) = (&api.ctx, &api.account);
    let filed = finalize_sent_draft(ctx, config, draft_id, sent, message_id, protected).await;
    if filed.is_err() {
        note_unanswered(ctx, action_id).await?;
    }
    filed
}

/// Send a draft another of the user's devices scheduled, as Gmail keeps it:
/// this device may hold neither its whole body nor its attachments.
async fn send_draft_as_is(
    ctx: &SyncCtx,
    api: &GmailApi,
    action_id: i64,
    draft_id: i64,
    check_first: bool,
) -> Result<()> {
    let (provider_draft_id, message_id) = ctx
        .db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT gmail_draft_id, message_id FROM messages WHERE id = ?1 AND is_draft = 1",
                    params![draft_id],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .optional()?)
        })
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("draft {draft_id}")))?;
    let message_id = message_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| CoreError::NotFound("the draft's Message-ID".into()))?;
    if let Some(sent) = api.find_sent_by_message_id(GMAIL_API, &message_id).await? {
        return file_sent_draft(api, action_id, draft_id, sent, &message_id, false).await;
    }
    let provider_draft_id =
        provider_draft_id.ok_or_else(|| CoreError::NotFound("Gmail draft".into()))?;
    // Gmail sends the draft as it is when asked, which may be a version the
    // device that scheduled it is still editing: it goes out only as the
    // version the schedule shares.
    let shared = ctx
        .db
        .read(move |conn| {
            Ok(repo::synced_sends::by_action(conn, action_id)?.and_then(|send| send.draft_ref))
        })
        .await?;
    let draft = match api.get_draft(&provider_draft_id).await {
        Ok(draft) => draft,
        // Gone: sent meanwhile, as its Message-ID shows, or deleted.
        Err(error @ CoreError::NotFound(_)) => {
            return match api.find_sent_by_message_id(GMAIL_API, &message_id).await? {
                Some(sent) => {
                    file_sent_draft(api, action_id, draft_id, sent, &message_id, false).await
                }
                None if check_first => Err(CoreError::NotSent(CHANGED_ELSEWHERE)),
                None => Err(error),
            };
        }
        Err(error) => return Err(error),
    };
    // The user may have thrown it away (see [`versions::Other::EndsTheSend`]).
    if check_first && draft_has_label(&draft, "TRASH") {
        return Err(CoreError::NotSent(CHANGED_ELSEWHERE));
    }
    shared_version(&draft, shared.as_deref())?;
    let sent = send_out(
        api,
        GMAIL_API,
        action_id,
        &draft,
        &provider_draft_id,
        &message_id,
    )
    .await?;
    file_sent_draft(api, action_id, draft_id, sent, &message_id, false).await
}

/// Whether Gmail's `draft` holds the version its shared schedule names,
/// `shared`: its message, which changes with every edit. One that changed
/// since waits for its new version to be shared, and one no longer shared
/// stays with the device that scheduled it.
fn shared_version(draft: &Value, shared: Option<&str>) -> Result<()> {
    let current = draft
        .get("message")
        .and_then(|message| message.get("id"))
        .and_then(Value::as_str);
    match shared {
        Some(shared) if current == Some(shared) => Ok(()),
        Some(_) => Err(CoreError::Other(crate::error::NEWER_VERSION.into())),
        None => Err(CoreError::Other(
            "the scheduled draft is no longer shared with this device".into(),
        )),
    }
}

/// Record draft `draft_id` as the message `sent` that went out. `protected`
/// tells that the send signed or encrypted it.
async fn finalize_sent_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    draft_id: i64,
    sent: Value,
    message_id: &str,
    protected: bool,
) -> Result<()> {
    let provider_message_id = required_string(&sent, "id")?.to_owned();
    let provider_thread_id = sent
        .get("threadId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let account_id = config.id;
    let message_id = message_id.trim_matches(['<', '>']).to_owned();
    let sent_at = now_ms();
    let (thread_ids, staged_paths, draft_copies) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let sent_folder = match repo::folders::by_role(&tx, account_id, roles::SENT)? {
                Some(folder) => folder.id,
                None => {
                    repo::folders::upsert(&tx, account_id, "SENT", Some("/"), Some(roles::SENT))?
                }
            };
            let all_folder = match repo::folders::by_role(&tx, account_id, roles::ALL)? {
                Some(folder) => folder.id,
                None => repo::folders::upsert(
                    &tx,
                    account_id,
                    "[Gmail]/All Mail",
                    Some("/"),
                    Some(roles::ALL),
                )?,
            };
            tx.execute(
                "UPDATE messages SET
                     is_draft = 0, is_outgoing = 1, is_read = 1,
                     folder_id = ?2, uid = NULL, gm_msgid = ?3,
                     gm_thrid = COALESCE(?4, gm_thrid),
                     gmail_draft_id = NULL, message_id = ?5, date = ?6
                 WHERE id = ?1",
                params![
                    draft_id,
                    sent_folder,
                    provider_message_id,
                    provider_thread_id,
                    message_id,
                    sent_at,
                ],
            )?;
            let mut changed = take_doubles(&tx, draft_id, &provider_message_id)?;
            repo::gmail::set_message_folders(&tx, draft_id, &[sent_folder, all_folder])?;
            tx.execute(
                "DELETE FROM drafts_meta WHERE message_id = ?1",
                params![draft_id],
            )?;
            repo::messages::read_sent_draft_again(&tx, draft_id)?;
            let staged_paths = repo::messages::take_draft_attachment_paths(&tx, draft_id)?;
            // The body of the draft has no parts for its staged files, and the
            // parts it has are those of the draft on Gmail. Gmail's copy has
            // the files that went out, as they went out, thus the body is
            // read again from it, by the body walk or an open. A protected
            // message always is: only Gmail's copy opens through OpenPGP.
            let has_files = !staged_paths.is_empty()
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM attachments WHERE message_id = ?1)",
                    params![draft_id],
                    |row| row.get::<_, bool>(0),
                )?;
            let draft_copies = if protected {
                take_draft_copies(&tx, draft_id)?
            } else {
                Vec::new()
            };
            if protected || has_files {
                repo::messages::fetch_body_again(&tx, draft_id)?;
            }
            let thread_id = repo::messages::get_row(&tx, draft_id)?.and_then(|row| row.thread_id);
            if let Some(thread_id) = thread_id {
                if let Some(provider_thread_id) = provider_thread_id.as_deref() {
                    tx.execute(
                        "UPDATE threads SET gm_thrid = COALESCE(gm_thrid, ?2)
                         WHERE id = ?1",
                        params![thread_id, provider_thread_id],
                    )?;
                }
                repo::threads::recompute(&tx, thread_id)?;
            }
            repo::search::index_message(&tx, draft_id)?;
            repo::contacts::record_sent_recipients(&tx, account_id, draft_id, sent_at)?;
            tx.commit()?;
            changed.extend(thread_id);
            Ok((Vec::from_iter(changed), staged_paths, draft_copies))
        })
        .await?;
    for path in staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }
    for path in draft_copies {
        for root in [
            ctx.paths.mail_dir(account_id),
            ctx.paths.attachments_dir(account_id),
        ] {
            crate::remove_staged_attachment(&root, &path).await;
        }
    }
    if protected {
        for dir in crate::draft_file_dirs(&ctx.paths, draft_id).await {
            if let Err(error) = tokio::fs::remove_dir_all(&dir).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error, draft_id, "could not remove the files of a protected draft");
            }
        }
    }
    if !thread_ids.is_empty() {
        ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
    Ok(())
}

/// Forget the original and the files kept of draft `draft_id` as Gmail had
/// it, and return their paths, to remove. They are from before mail security
/// signed or encrypted the message. An earlier version of the app did not
/// keep the files in [`Paths::draft_cache_dir`](crate::config::Paths).
fn take_draft_copies(conn: &rusqlite::Connection, draft_id: i64) -> Result<Vec<String>> {
    let paths = conn
        .prepare(
            "SELECT raw_path FROM messages WHERE id = ?1 AND raw_path IS NOT NULL
             UNION ALL
             SELECT file_path FROM attachments
             WHERE message_id = ?1 AND file_path IS NOT NULL",
        )?
        .query_map(params![draft_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    conn.execute(
        "UPDATE messages SET raw_path = NULL WHERE id = ?1",
        params![draft_id],
    )?;
    conn.execute(
        "DELETE FROM attachments WHERE message_id = ?1",
        params![draft_id],
    )?;
    Ok(paths)
}

async fn apply_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    match action.kind.as_str() {
        "empty_trash" => {
            let snapshot_ids = super::snapshot_trash_ids(ctx, config.id).await?;
            api.empty_trash().await?;
            return super::finish_empty_trash(ctx, config.id, snapshot_ids).await;
        }
        "mark_folder_read" => {
            let Some(label) = action.payload["labelId"].as_str() else {
                return Ok(());
            };
            let before = action.payload["before"].as_i64().unwrap_or_else(now_ms);
            return api.mark_label_read(label, before / 1000).await;
        }
        "delete_permanently" => {
            let Some(message_id) = action.message_id else {
                return Ok(());
            };
            if super::is_local_only_draft(ctx, message_id).await? {
                return super::finish_permanent_delete(ctx, Some(message_id)).await;
            }
            let provider_ids: Option<(Option<String>, Option<String>)> = ctx
                .db
                .read(move |conn| {
                    Ok(conn
                        .query_row(
                            "SELECT gm_msgid, gmail_draft_id FROM messages WHERE id = ?1",
                            params![message_id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?)
                })
                .await?;
            let Some((provider_id, draft_id)) = provider_ids else {
                return Ok(());
            };
            if let Some(provider_id) = provider_id {
                api.delete_message(GMAIL_API, &provider_id).await?;
            } else if let Some(draft_id) = draft_id {
                api.delete_draft(&draft_id).await?;
            } else {
                return Err(CoreError::Other(
                    "message is waiting for its Gmail remote id".into(),
                ));
            }
            return super::finish_permanent_delete(ctx, action.message_id).await;
        }
        "snooze" | "unsnooze" | "show_in" => return Ok(()),
        // Gmail keeps no mark for an answered request; this device recorded
        // it. Gmail files what it sends in Sent, as it does every message.
        "read_receipt" => {
            let (Some(message_id), true) = (
                action.message_id,
                action.payload["send"].as_bool() == Some(true),
            ) else {
                return Ok(());
            };
            let user_agreed = action.payload["userAgreed"].as_bool().unwrap_or(false);
            if let Some(receipt) =
                crate::read_receipts::prepare(ctx, config.id, message_id, user_agreed).await?
            {
                api.send_raw(&receipt.raw, receipt.gm_thread.as_deref())
                    .await?;
            }
            return Ok(());
        }
        "save_draft" => {
            let draft_id = action.payload["draftId"]
                .as_i64()
                .or(action.message_id)
                .ok_or_else(|| CoreError::Other("draft save omitted draftId".into()))?;
            let beside = action.payload["beside"].as_bool() == Some(true);
            return save_remote_draft(ctx, config, api, draft_id, beside).await;
        }
        "delete_draft" => {
            if let Some(draft_id) = action.payload["gmailDraftId"].as_str() {
                return api.delete_draft(draft_id).await;
            }
            if let Some(message_id) = action.payload["gmailMessageId"].as_str() {
                return api.trash_message(GMAIL_API, message_id).await;
            }
            return Ok(());
        }
        "send" => {
            let draft_id = action.payload["draftId"]
                .as_i64()
                .ok_or_else(|| CoreError::Other("send omitted draftId".into()))?;
            let says = |what: &str| action.payload[what].as_bool() == Some(true);
            if says("asIs") {
                let check_first = says("checkFirst");
                return send_draft_as_is(ctx, api, action.id, draft_id, check_first).await;
            }
            let how = (says("scheduled"), says("checkFirst"));
            return send_remote_draft(ctx, config, api, action.id, draft_id, how).await;
        }
        "gmail_label_create" => {
            let local_label_id = action.payload["labelId"]
                .as_i64()
                .ok_or_else(|| CoreError::Other("label creation omitted labelId".into()))?;
            let Some(label) = ctx
                .db
                .read(move |conn| repo::labels::get(conn, local_label_id))
                .await?
            else {
                // A claimed create can race with an immediate user deletion.
                // No remote request was made, so the desired final state is
                // already satisfied and the action can complete normally.
                return Ok(());
            };
            if label.owner_account_id != Some(config.id) || label.is_auto {
                return Err(CoreError::Other(
                    "only an account-owned label can be created in Gmail".into(),
                ));
            }
            let remote = api.create_label(&label.name, Some(&label.color)).await?;
            let account_id = config.id;
            let remote_for_store = remote.clone();
            let latest = ctx
                .db
                .write(move |conn| {
                    let Some(latest) = repo::labels::get(conn, local_label_id)? else {
                        return Ok(None);
                    };
                    if latest.owner_account_id != Some(account_id) || latest.is_auto {
                        return Ok(None);
                    }
                    let folder_id = repo::folders::upsert(
                        conn,
                        account_id,
                        &remote_for_store.name,
                        Some("/"),
                        None,
                    )?;
                    conn.execute(
                        "INSERT INTO gmail_labels (
                           account_id, provider_id, name, kind, folder_id,
                           local_label_id, background_color, text_color
                         ) VALUES (?1, ?2, ?3, 'user', ?4, ?5, ?6, ?7)
                         ON CONFLICT(account_id, provider_id) DO UPDATE SET
                           name = excluded.name,
                           folder_id = excluded.folder_id,
                           local_label_id = excluded.local_label_id,
                           background_color = excluded.background_color,
                           text_color = excluded.text_color",
                        params![
                            account_id,
                            remote_for_store.id,
                            remote_for_store.name,
                            folder_id,
                            local_label_id,
                            remote_for_store.background_color,
                            remote_for_store.text_color,
                        ],
                    )?;
                    conn.execute(
                        "UPDATE labels SET origin = 'provider' WHERE id = ?1",
                        params![local_label_id],
                    )?;
                    Ok(Some(latest))
                })
                .await?;
            let Some(latest) = latest else {
                // The user deleted the local label while its CREATE request
                // was in flight. Compensate immediately so no orphan is left
                // behind in the Gmail account.
                api.delete_label(&remote.id).await?;
                return Ok(());
            };
            if latest.name != remote.name || latest.color != label.color {
                api.update_label(&remote.id, &latest.name, Some(&latest.color))
                    .await?;
                let provider_id = remote.id;
                let latest_name = latest.name;
                let background = gmail_palette_color(&latest.color).map(str::to_owned);
                let text = background
                    .as_deref()
                    .map(contrasting_text)
                    .map(str::to_owned);
                ctx.db
                    .write(move |conn| {
                        conn.execute(
                            "UPDATE gmail_labels
                             SET name=?3, background_color=?4, text_color=?5
                             WHERE account_id=?1 AND provider_id=?2",
                            params![account_id, provider_id, latest_name, background, text],
                        )?;
                        conn.execute(
                            "UPDATE folders SET path=?3
                             WHERE account_id=?1 AND id=(
                               SELECT folder_id FROM gmail_labels
                               WHERE account_id=?1 AND provider_id=?2
                             )",
                            params![account_id, provider_id, latest_name],
                        )?;
                        Ok(())
                    })
                    .await?;
            }
            return Ok(());
        }
        "gmail_label_list_visibility" => {
            let provider_id = action.payload["providerId"].as_str().ok_or_else(|| {
                CoreError::Other("label list visibility omitted providerId".into())
            })?;
            let visibility = action.payload["listVisibility"].as_str().ok_or_else(|| {
                CoreError::Other("label list visibility omitted its value".into())
            })?;
            // Stored here when it was chosen; Gmail takes it now.
            api.set_label_list_visibility(
                provider_id,
                LabelListVisibility::from_gmail(Some(visibility)),
            )
            .await?;
            return Ok(());
        }
        "gmail_label_update" => {
            let provider_id = action.payload["providerId"]
                .as_str()
                .ok_or_else(|| CoreError::Other("label update omitted providerId".into()))?;
            let name = action.payload["name"]
                .as_str()
                .ok_or_else(|| CoreError::Other("label update omitted name".into()))?;
            let color = action.payload["color"].as_str();
            api.update_label(provider_id, name, color).await?;
            let account_id = config.id;
            let provider_id = provider_id.to_owned();
            let name = name.to_owned();
            ctx.db
                .write(move |conn| {
                    conn.execute(
                        "UPDATE gmail_labels SET name = ?3
                         WHERE account_id = ?1 AND provider_id = ?2",
                        params![account_id, provider_id, name],
                    )?;
                    conn.execute(
                        "UPDATE folders SET path = ?3
                         WHERE account_id = ?1 AND id = (
                           SELECT folder_id FROM gmail_labels
                           WHERE account_id = ?1 AND provider_id = ?2
                         )",
                        params![account_id, provider_id, name],
                    )?;
                    Ok(())
                })
                .await?;
            return Ok(());
        }
        "gmail_label_delete" => {
            let provider_id = action.payload["providerId"]
                .as_str()
                .ok_or_else(|| CoreError::Other("label delete omitted providerId".into()))?;
            api.delete_label(provider_id).await?;
            let account_id = config.id;
            let provider_id = provider_id.to_owned();
            let thread_ids = ctx
                .db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let folder_id: Option<i64> = tx
                        .query_row(
                            "SELECT folder_id FROM gmail_labels
                             WHERE account_id = ?1 AND provider_id = ?2",
                            params![account_id, provider_id],
                            |row| row.get(0),
                        )
                        .optional()?
                        .flatten();
                    tx.execute(
                        "DELETE FROM gmail_labels WHERE account_id = ?1 AND provider_id = ?2",
                        params![account_id, provider_id],
                    )?;
                    let threads = match folder_id {
                        Some(folder_id) => remove_label_folder(&tx, account_id, folder_id)?,
                        None => Vec::new(),
                    };
                    tx.commit()?;
                    Ok(threads)
                })
                .await?;
            if !thread_ids.is_empty() {
                ctx.bus.emit(CoreEvent::MailUpdated { thread_ids });
            }
            return Ok(());
        }
        // Those that change labels go out together (see [`changes`]).
        other => tracing::warn!(kind = other, "unknown Gmail action"),
    }
    Ok(())
}

async fn execute_actions(api: &GmailApi, send_rx: &mut mpsc::Receiver<()>) -> Result<bool> {
    execute_actions_at(api, GMAIL_API, send_rx).await
}

/// [`execute_actions`], with changes of labels made of the mailbox API at
/// `base`.
async fn execute_actions_at(
    api: &GmailApi,
    base: &str,
    send_rx: &mut mpsc::Receiver<()>,
) -> Result<bool> {
    // Requests in a row before sync gets a turn.
    const LIMIT: usize = 20;
    let account_id = api.account.id;
    let db = &api.ctx.db;
    let due = db
        .read(move |conn| repo::actions::due(conn, account_id, now_ms(), MODIFY_BATCH_SIZE as i64))
        .await?;
    let mut waiting = VecDeque::from(due);
    let mut left = LIMIT;
    // Even the last action in a full batch can be a long upload. Bound
    // the sends that run alongside the batch separately so sync gets a turn.
    let mut extra_sends = LIMIT as i64;
    while left > 0 && extra_sends > 0 {
        // Planned only now, as an action before can give a label or a draft
        // its id on Gmail.
        let requests;
        (requests, waiting) = db
            .read(move |conn| {
                let requests = changes::plan(conn, account_id, &mut waiting)?;
                Ok((requests, waiting))
            })
            .await?;
        if !requests.is_empty() {
            for request in requests {
                if left == 0 {
                    break;
                }
                changes::send(api, base, request, &mut left).await?;
            }
            continue;
        }
        let Some(action) = waiting.pop_front() else {
            break;
        };
        left -= 1;
        let claim = db.write(move |conn| claim_action(conn, action)).await?;
        let Some((action, ended)) = claim else {
            continue;
        };
        crate::queue::tell_ended(&api.ctx.bus, ended);
        if matches!(action.kind.as_str(), "save_draft" | "send") {
            execute_uploads(api, action, send_rx, &mut extra_sends).await?;
        } else {
            execute_claimed(api, action).await?;
        }
    }
    db.read(move |conn| repo::actions::has_due(conn, account_id, now_ms()))
        .await
}

fn claim_action(
    conn: &rusqlite::Connection,
    mut action: repo::actions::PendingAction,
) -> Result<Option<(repo::actions::PendingAction, Vec<i64>)>> {
    if action.kind == "send" {
        // An earlier upload may already have run this send. It could also
        // have been rescheduled while the rest of the batch ran.
        let Some(current) = repo::actions::get(conn, action.id)? else {
            return Ok(None);
        };
        if current.state != "pending" || current.not_before.is_some_and(|at| at > now_ms()) {
            return Ok(None);
        }
        action = current;
    }
    if action.kind == "save_draft"
        && let Some(draft_id) = action.payload["draftId"].as_i64().or(action.message_id)
    {
        let newer = conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM pending_actions
                 WHERE account_id = ?1 AND kind = 'save_draft'
                   AND state = 'pending' AND id > ?2
                   AND json_extract(payload, '$.draftId') = ?3
             )",
            params![action.account_id, action.id, draft_id],
            |row| row.get::<_, bool>(0),
        )?;
        if newer {
            repo::actions::set_state(conn, action.id, "done", None)?;
            return Ok(None);
        }
    }
    Ok(repo::actions::claim(conn, action.id)?.map(|ended| (action, ended)))
}

/// A large draft can take longer to upload than a send may wait to start.
/// Allow one other send at a time. Finish every claimed action, even after
/// an error, before the account backs off or reads Gmail's history.
async fn execute_uploads(
    api: &GmailApi,
    first: repo::actions::PendingAction,
    send_rx: &mut mpsc::Receiver<()>,
    extra_sends: &mut i64,
) -> Result<()> {
    let account_id = api.account.id;
    let mut uploads = stream::FuturesUnordered::new();
    uploads.push(execute_claimed(api, first));
    let mut result = Ok(());
    while !uploads.is_empty() {
        let mut wait_for_send = false;
        if uploads.len() == 1 && *extra_sends > 0 && result.is_ok() {
            // The query covers every notification that came in so far.
            let _ = send_rx.try_recv();
            let send = api
                .ctx
                .db
                .write(move |conn| {
                    repo::actions::claim_independent_send(conn, account_id, now_ms())
                })
                .await;
            match send {
                Ok(Some(action)) => {
                    *extra_sends -= 1;
                    uploads.push(execute_claimed(api, action));
                }
                Ok(None) => wait_for_send = true,
                Err(error) => result = Err(error),
            }
        }
        tokio::select! {
            biased;
            Some(done) = uploads.next() => {
                if result.is_ok() || matches!(done, Err(CoreError::RateLimited { .. })) {
                    result = done;
                }
            }
            Some(()) = send_rx.recv(), if wait_for_send => {}
        }
    }
    result
}

/// Whether an action of this kind changes a message's labels, which on Gmail
/// also say what folder it is in, and whether it is starred or unread.
fn changes_labels(kind: &str) -> bool {
    repo::actions::files_mail(kind) || repo::actions::marks_mail(kind)
}

async fn execute_claimed(api: &GmailApi, action: repo::actions::PendingAction) -> Result<()> {
    let action_id = action.id;
    let result = apply_action(&api.ctx, &api.account, api, &action).await;
    let done = result.is_ok();
    settle(api, vec![action], result).await?;
    if done {
        api.ctx.bus.emit(CoreEvent::ActionState {
            action_id,
            state: "done".into(),
            error: None,
        });
    }
    Ok(())
}

/// Notes how a request went on the claimed `actions` it was for. It returns
/// an error that ends the pass, as the next request would meet it too.
async fn settle(
    api: &GmailApi,
    actions: Vec<repo::actions::PendingAction>,
    result: Result<()>,
) -> Result<()> {
    const MAX_ATTEMPTS: i64 = 8;
    let ctx = &api.ctx;
    let ids = actions.iter().map(|action| action.id).collect::<Vec<_>>();
    let error = match result {
        Ok(()) => {
            return crate::queue::note_each(ctx, &ids, |conn, id| {
                repo::actions::set_state(conn, id, "done", None)
            })
            .await;
        }
        Err(error) => error,
    };
    let message = error.to_string();
    if matches!(error, CoreError::NeedsReauth | CoreError::Auth(_)) {
        let retry_at = now_ms() + 60_000;
        let saved = message.clone();
        crate::queue::note_each(ctx, &ids, move |conn, id| {
            repo::actions::bump_attempt(conn, id, retry_at, &saved)
        })
        .await?;
        for action in actions.iter().filter(|action| action.kind == "send") {
            ctx.bus.emit(CoreEvent::ActionState {
                action_id: action.id,
                state: "paused".into(),
                error: Some(message.clone()),
            });
        }
        return Err(CoreError::NeedsReauth);
    }
    if matches!(error, CoreError::RateLimited { .. }) {
        // The pass stops, so the account waits as a whole.
        crate::queue::defer_limited(ctx, &ids, &error).await?;
        return Err(error);
    }
    let attempts = |action: &repo::actions::PendingAction| action.attempts + 1;
    let (failed, again): (Vec<_>, Vec<_>) = actions
        .iter()
        .partition(|action| attempts(action) >= MAX_ATTEMPTS || refused(&error));
    for action in failed {
        // What it changed here isn't so on Gmail. A move is put back
        // at once, though only Gmail knows whether the message had
        // the new folder's label before, or went there with another
        // message of its conversation. So the conversation is read
        // again, which puts a star or a read mark back too. While a
        // draft waited, the passes left out what another app wrote
        // in it.
        if let Some(message_id) = action.message_id
            && (changes_labels(&action.kind)
                || matches!(action.kind.as_str(), "save_draft" | "send"))
        {
            ctx.db
                .write(move |conn| repo::gmail::read_again(conn, message_id))
                .await?;
        }
        let (id, saved) = (action.id, message.clone());
        let asks = matches!(error, CoreError::SendUncertain(_));
        let unsure = action.kind == "send"
            && ctx
                .db
                .write(move |conn| {
                    if asks {
                        repo::actions::fail_uncertain(conn, id, &saved)?;
                        return Ok(true);
                    }
                    repo::actions::fail_if_unanswered(conn, id, &saved)
                })
                .await?;
        if unsure {
            ctx.bus.emit(CoreEvent::ActionState {
                action_id: id,
                state: "uncertain".into(),
                error: Some(message.clone()),
            });
            continue;
        }
        crate::queue::fail_action(ctx, action, &error).await?;
    }
    if let Some(first) = again.first() {
        // At one time, to go out together again.
        let tries = again.iter().map(|action| attempts(action)).max();
        let retry_at = now_ms()
            + (1_i64 << tries.unwrap_or_default().min(8)) * 1_000
            + first.id.rem_euclid(997);
        let ids = again.iter().map(|action| action.id).collect::<Vec<_>>();
        let unsure = crate::queue::may_have_run(&error);
        crate::queue::note_each(ctx, &ids, move |conn, id| {
            if unsure {
                repo::actions::note_may_have_run(conn, id)?;
            }
            repo::actions::bump_attempt(conn, id, retry_at, &message)
        })
        .await?;
        if matches!(
            error,
            CoreError::Offline | CoreError::Network(_) | CoreError::ResponseTooLarge { .. }
        ) {
            return Err(error);
        }
    }
    Ok(())
}

/// Whether Gmail refused a request for what it asks, so it would again, or the
/// change ended for another reason that stays.
fn refused(error: &CoreError) -> bool {
    let message = error.to_string();
    matches!(
        error,
        CoreError::NotFound(_) | CoreError::NotSent(_) | CoreError::SendUncertain(_)
    ) || message.contains("400 Bad Request")
        || message.contains("invalidArgument")
        || message.contains(DOMAIN_POLICY)
}

pub(super) fn spawn(
    ctx: SyncCtx,
    config: AccountConfig,
    rx: mpsc::Receiver<SyncCmd>,
    body_rx: mpsc::Receiver<PriorityFetchCmd>,
    settings_rx: watch::Receiver<AccountSettings>,
    send_rx: mpsc::Receiver<()>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let actor_ctx = ctx.clone();
    let actor_config = config.clone();
    // One waiting wake-up stands for every newer one.
    let (prefetch_tx, prefetch_rx) = mpsc::channel(1);
    let (signed_in_tx, signed_in_rx) = watch::channel(false);
    // One waiting signal stands for every newer one.
    let (signal_tx, signal_rx) = mpsc::channel(1);
    vec![
        // Bodies downloaded ahead of time, so opening mail doesn't wait.
        crate::net::timeouts::spawn(prefetch::run(
            ctx.clone(),
            config.clone(),
            settings_rx.clone(),
            prefetch_rx,
        )),
        // New mail in seconds: Gmail's IMAP IDLE wakes the sync (#677).
        crate::net::timeouts::spawn(idle::run(
            ctx.clone(),
            config.clone(),
            settings_rx.clone(),
            signed_in_rx,
            signal_tx,
        )),
        crate::net::timeouts::spawn(async move {
            let wakes = Wakes {
                prefetch: prefetch_tx,
                signed_in: signed_in_tx,
                signal: signal_rx,
                send: send_rx,
            };
            run_actor(actor_ctx, actor_config, rx, settings_rx, wakes).await
        }),
        crate::net::timeouts::spawn(async move { run_reader(ctx, config, body_rx).await }),
    ]
}

/// How the sync and the account's other tasks wake each other.
struct Wakes {
    /// Wakes the walk of bodies to download ahead of time once a pass
    /// reached Gmail.
    prefetch: mpsc::Sender<()>,
    /// Tells the IDLE signal, which needs a token that works, that a pass
    /// reached Gmail (true) or that the account needs a new sign-in (false).
    signed_in: watch::Sender<bool>,
    /// The IDLE signal: Gmail told of a change to the Inbox. Starts the pass
    /// that the timer starts, which a wait Gmail asked for still holds back.
    signal: mpsc::Receiver<()>,
    /// Mail waits to go out: a pass with a long upload sends it meanwhile.
    send: mpsc::Receiver<()>,
}

/// How a wait between passes ended.
enum Woke {
    Command(Option<SyncCmd>),
    Signal,
}

/// After a pass that the IDLE signal started and that found nothing new,
/// the next pass starts this soon: Gmail's History API can tell of a change
/// a moment after its IMAP server does (#677).
const SIGNAL_RETRY: Duration = Duration::from_secs(5);

/// The point in the account's Gmail history that the sync reached.
async fn history_point(ctx: &SyncCtx, account_id: i64) -> Option<String> {
    ctx.db
        .read(move |conn| repo::gmail::state(conn, account_id))
        .await
        .ok()
        .and_then(|state| state.history_id)
}

async fn run_actor(
    ctx: SyncCtx,
    config: AccountConfig,
    mut rx: mpsc::Receiver<SyncCmd>,
    mut settings_rx: watch::Receiver<AccountSettings>,
    mut wakes: Wakes,
) {
    let account_id = config.id;
    debug_assert_eq!(config.provider, Provider::Gmail);
    debug_assert_eq!(config.auth_kind, AuthKind::Oauth2);
    let api = match GmailApi::new(ctx.clone(), config.clone()) {
        Ok(api) => api,
        Err(error) => {
            tracing::error!(account_id, %error, "could not create Gmail provider");
            set_state_error(&ctx, account_id, "offline", &error.to_string()).await;
            return;
        }
    };
    let mut waiters = Vec::<oneshot::Sender<std::result::Result<(), String>>>::new();
    let mut refresh_settings = true;
    // Waits after failures other than Gmail asking to wait. Those the
    // account's pace keeps.
    let mut retry = pacing::Retry::default();
    // Mail that came in before this worker started is caught up on silently.
    let live_since = crate::sync::ingest::live_since(now_ms());
    // Pages of history read on with at once, since the last wait.
    let mut pages_read_on = 0;
    // The IDLE signal woke the coming pass.
    let mut signal_woke = false;

    // Accounts that start together take turns.
    if !wait_for_turn(&ctx, account_id, &mut rx, &mut waiters).await {
        return;
    }

    loop {
        // Keep a wait Gmail asked for.
        match wait_out_pause(&ctx, account_id, &mut rx, &mut waiters).await {
            PauseEnd::Shutdown => return,
            PauseEnd::Asked => refresh_settings = true,
            PauseEnd::Over => {}
        }
        while let Ok(command) = rx.try_recv() {
            match command {
                SyncCmd::SyncNow { complete } => {
                    refresh_settings = true;
                    if let Some(complete) = complete {
                        waiters.push(complete);
                    }
                }
                SyncCmd::Shutdown => return,
                SyncCmd::RunActions | SyncCmd::NetworkBack | SyncCmd::FetchBody { .. } => {}
            }
        }
        // A signal that came before this pass reads Gmail's history is
        // answered by it.
        while wakes.signal.try_recv().is_ok() {
            signal_woke = true;
        }
        let signalled = std::mem::take(&mut signal_woke);
        let history_before = if signalled {
            history_point(&ctx, account_id).await
        } else {
            None
        };

        set_state(&ctx, account_id, "syncing").await;
        // Before the settings are read, so a change that comes later needs
        // another sync for agents.
        let started = now_ms();
        let settings = current_settings(&ctx, account_id, &mut settings_rx).await;
        let mail_history = settings.mail_history;
        let result = large_step(async {
            // Provider definitions must exist before replaying actions. This is
            // important on a new account where the user can compose before the
            // first metadata page creates Sent, Drafts and All Mail locally.
            if refresh_settings {
                sync_sender_identities(&ctx, &config, &api).await?;
                // Replies set in webmail show too. Reading them never fails a sync.
                if let Err(error) = sync_auto_reply(&ctx, &config, &api).await {
                    tracing::warn!(account_id, %error, "Gmail automatic replies failed");
                }
            }
            // Labels list again on every pass, for a quota unit: Gmail's
            // history tells of no change to a label itself, such as a rename
            // or how its label list shows it (#253).
            sync_labels(&ctx, &config, &api).await?;
            let mut actions_remaining = execute_actions(&api, &mut wakes.send).await?;
            // New mail's metadata brings the headers rules test.
            api.set_rule_headers(
                ctx.db
                    .read(move |conn| crate::rules::header_names(conn, account_id))
                    .await?,
            );
            let reached = sync_once(
                &ctx,
                &config,
                &api,
                (GMAIL_API, GMAIL_BATCH_API),
                &mut wakes.send,
                mail_history,
                live_since,
                started,
            )
            .await?;
            super::engine::settle_waiting_rules(&ctx, account_id).await;
            // Rules and blocked senders file away mail that just arrived.
            // Change it on Gmail in this pass, not after the next wait.
            if !actions_remaining {
                actions_remaining = execute_actions(&api, &mut wakes.send).await?;
            }
            // The count only explains the Inbox's end, so it never fails a sync.
            if let Err(error) = sync_inbox_count(&ctx, account_id, &api).await {
                tracing::warn!(account_id, %error, "Gmail Inbox count failed");
            }
            Ok::<_, CoreError>((actions_remaining, reached))
        })
        .await;
        // Sender identities and automatic replies refresh on the first pass
        // and on each explicit sync. A pass that could not reach Google, or
        // that Google asked to wait, leaves that refresh to its retry, so
        // starting offline does not skip it.
        if !matches!(
            result,
            Err(CoreError::Offline | CoreError::RateLimited { .. })
        ) {
            refresh_settings = false;
        }

        let (delay, rerun) = match result {
            Ok((actions_remaining, reached)) => {
                retry.reset();
                ctx.pace.account(account_id).reached();
                wakes
                    .signed_in
                    .send_if_modified(|signed_in| !std::mem::replace(signed_in, true));
                if reached == Reached::MoreChanges && pages_read_on < HISTORY_PAGES_AT_ONCE {
                    // The check reached Gmail, which answers whoever waits
                    // for it. It reads on at once: the rest of what changed
                    // isn't left for the next check.
                    pages_read_on += history::PAGES_TOGETHER;
                    ctx.bus.emit(CoreEvent::NetworkState { online: true });
                    for waiter in waiters.drain(..) {
                        let _ = waiter.send(Ok(()));
                    }
                    continue;
                }
                pages_read_on = 0;
                set_state(&ctx, account_id, "idle").await;
                // New mail's bodies follow it in.
                let _ = wakes.prefetch.try_send(());
                ctx.bus.emit(CoreEvent::NetworkState { online: true });
                for waiter in waiters.drain(..) {
                    let _ = waiter.send(Ok(()));
                }
                // Older mail keeps downloading at its own pace; then the
                // account checks as its settings say, varied a little so
                // accounts don't check together.
                let delay = if reached != Reached::End {
                    Some(BACKFILL_INTERVAL)
                } else if signalled && history_point(&ctx, account_id).await == history_before {
                    tracing::debug!(account_id, "Gmail IDLE: nothing new yet, trying again");
                    Some(SIGNAL_RETRY)
                } else {
                    check_interval(&ctx.db, &settings).await.map(pacing::varied)
                };
                (delay, actions_remaining)
            }
            Err(CoreError::NeedsReauth) | Err(CoreError::Auth(_)) => {
                set_state(&ctx, account_id, "needs_reauth").await;
                // The IDLE connection closes until the account signs in again.
                wakes
                    .signed_in
                    .send_if_modified(|signed_in| std::mem::replace(signed_in, false));
                for waiter in waiters.drain(..) {
                    let _ = waiter.send(Err("authentication required".into()));
                }
                // A reauth nudge invalidates the old access-token state and
                // immediately retries. There is no pointless timed auth loop.
                match super::engine::recv_while_refused(&mut rx).await {
                    None | Some(SyncCmd::Shutdown) => return,
                    Some(SyncCmd::SyncNow { complete }) => {
                        refresh_settings = true;
                        if let Some(complete) = complete {
                            waiters.push(complete);
                        }
                    }
                    Some(_) => {}
                }
                continue;
            }
            Err(error @ CoreError::RateLimited { .. }) => {
                // The wait at the top answers the checks waiting for this one.
                tracing::warn!(account_id, %error, "Gmail asked to wait");
                crate::events::sync_diagnostic("gmail_cycle", Some(account_id), error.code());
                note_limit(&ctx, account_id, &error);
                continue;
            }
            Err(error) => {
                tracing::warn!(account_id, %error, "Gmail sync cycle failed");
                crate::events::sync_diagnostic("gmail_cycle", Some(account_id), error.code());
                ctx.bus.emit(CoreEvent::NetworkState { online: false });
                let message = error.to_string();
                set_state_error(&ctx, account_id, "offline", &message).await;
                for waiter in waiters.drain(..) {
                    let _ = waiter.send(Err(message.clone()));
                }
                // Never later than the next check would be.
                let due = retry.failed(&error);
                let wait = due.saturating_duration_since(tokio::time::Instant::now());
                let delay = check_interval(&ctx.db, &settings)
                    .await
                    .map_or(wait, |interval| interval.min(wait));
                (Some(delay), false)
            }
        };

        if rerun {
            continue;
        }
        // None checks only when asked.
        let mut due = delay.map(|delay| tokio::time::Instant::now() + delay);
        loop {
            let next = async {
                let woke = async {
                    tokio::select! {
                        command = rx.recv() => Woke::Command(command),
                        Some(()) = wakes.signal.recv() => Woke::Signal,
                    }
                };
                match due {
                    Some(due) => tokio::time::timeout_at(due, woke).await,
                    None => Ok(woke.await),
                }
            };
            match next.await {
                Err(_) => break,
                Ok(Woke::Command(None | Some(SyncCmd::Shutdown))) => return,
                Ok(Woke::Command(Some(SyncCmd::SyncNow { complete }))) => {
                    refresh_settings = true;
                    waiters.extend(complete);
                }
                Ok(Woke::Signal) => signal_woke = true,
                // An account that checks only when asked goes on waiting.
                Ok(Woke::Command(Some(SyncCmd::NetworkBack))) if due.is_none() => continue,
                Ok(Woke::Command(Some(SyncCmd::NetworkBack))) => {}
                Ok(Woke::Command(Some(SyncCmd::RunActions | SyncCmd::FetchBody { .. }))) => {}
            }
            // After a pass that failed, what wants the next one waits a moment.
            due = due.map(|due| retry.sooner(due));
            if due.is_none_or(|due| due <= tokio::time::Instant::now()) {
                break;
            }
        }
    }
}

/// Asks Gmail for something the user waits for, unless the account is
/// paused: the answer then is why. Being told to wait pauses it.
async fn while_not_paused<T, F, Fut>(
    ctx: &SyncCtx,
    account_id: i64,
    request: F,
) -> std::result::Result<T, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    if let Some(pause) = ctx.pace.account(account_id).paused() {
        return Err(pause.reason);
    }
    request().await.map_err(|error| {
        note_limit(ctx, account_id, &error);
        error.to_string()
    })
}

/// Fetches an attachment or searches the server. Bodies are read in batches
/// (see [`read_bodies`]).
async fn answer_reader_command(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    command: PriorityFetchCmd,
) {
    match command {
        PriorityFetchCmd::Attachment {
            attachment_id,
            complete,
        } => {
            let result =
                while_not_paused(ctx, config.id, || fetch_attachment(ctx, api, attachment_id))
                    .await;
            let _ = complete.send(result);
        }
        PriorityFetchCmd::Search {
            tree,
            cursor,
            limit,
            mut complete,
        } => {
            let search = while_not_paused(ctx, config.id, || {
                search_server(
                    ctx,
                    config,
                    api,
                    (GMAIL_API, GMAIL_BATCH_API),
                    &tree,
                    &cursor,
                    limit,
                )
            });
            if let Some(result) = while_awaited(&mut complete, search).await {
                let _ = complete.send(result);
            }
        }
        PriorityFetchCmd::Body(_) => {}
    }
}

async fn run_reader(ctx: SyncCtx, config: AccountConfig, mut rx: mpsc::Receiver<PriorityFetchCmd>) {
    let account_id = config.id;
    let api = match GmailApi::new(ctx.clone(), config.clone()) {
        Ok(api) => api,
        Err(error) => {
            tracing::error!(account_id, %error, "could not create Gmail reader");
            return;
        }
    };
    while let Some(command) = rx.recv().await {
        match command {
            PriorityFetchCmd::Attachment { .. } | PriorityFetchCmd::Search { .. } => {
                large_step(answer_reader_command(&ctx, &config, &api, command)).await;
            }
            PriorityFetchCmd::Body(first_message_id) => {
                let mut message_ids = vec![first_message_id];
                tokio::time::sleep(Duration::from_millis(40)).await;
                let mut deferred = Vec::new();
                while let Ok(next) = rx.try_recv() {
                    match next {
                        PriorityFetchCmd::Body(message_id) => message_ids.push(message_id),
                        other => deferred.push(other),
                    }
                }
                // Attachment and search responses must never be stranded
                // behind hydration.
                for command in deferred {
                    large_step(answer_reader_command(&ctx, &config, &api, command)).await;
                }
                let (ctx, config, api) = (&ctx, &config, &api);
                large_step(read_bodies(
                    ctx,
                    account_id,
                    message_ids,
                    |thread_id| async move { hydrate_thread(ctx, config, api, &thread_id).await },
                ))
                .await;
            }
        }
    }
}

/// Downloads and stores the bodies of `message_ids`, which the reader
/// claimed, with `hydrate` a Gmail thread at a time. When Gmail asks to
/// wait, the account pauses, and nothing more is asked for while it is.
/// Then it releases the claim on each body it couldn't store, as IMAP does,
/// and tells the reader it failed (#1116): one without a Gmail thread and
/// one whose thread failed to download or wasn't asked for. A message the
/// thread came without is usually gone by then, since storing a whole
/// thread drops what Gmail no longer lists in it, and the release covers
/// one that stays. Opening a message that failed doesn't ask again until
/// the user does, so an open reader can't retry in a loop while offline.
async fn read_bodies<F, Fut>(
    ctx: &SyncCtx,
    account_id: i64,
    mut message_ids: Vec<i64>,
    mut hydrate: F,
) where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<i64>>>,
{
    message_ids.sort_unstable();
    message_ids.dedup();
    // Each message's Gmail thread, if it has one.
    let threads = ctx
        .db
        .read({
            let message_ids = message_ids.clone();
            move |conn| {
                let mut output = Vec::new();
                for message_id in message_ids {
                    let thread_id = conn
                        .query_row(
                            "SELECT gm_thrid FROM messages WHERE id = ?1",
                            params![message_id],
                            |row| row.get::<_, Option<String>>(0),
                        )
                        .optional()?
                        .flatten();
                    output.push((message_id, thread_id));
                }
                Ok(output)
            }
        })
        .await;
    // Why each Gmail thread asked for failed.
    let mut failed_threads = HashMap::new();
    match &threads {
        Ok(threads) => {
            let mut thread_ids = threads
                .iter()
                .filter_map(|(_, thread_id)| thread_id.clone())
                .collect::<Vec<_>>();
            thread_ids.sort();
            thread_ids.dedup();
            for thread_id in thread_ids {
                // The account's sync may have been told to wait, before this
                // batch or since.
                if ctx.pace.account(account_id).paused().is_some() {
                    break;
                }
                match hydrate(thread_id.clone()).await {
                    Ok(_) => {}
                    // Asking for the rest now would only make Gmail's wait
                    // longer. Their claims are released below.
                    Err(error @ CoreError::RateLimited { .. }) => {
                        tracing::warn!(account_id, %thread_id, %error, "Gmail asked the reader to wait");
                        note_limit(ctx, account_id, &error);
                        break;
                    }
                    Err(error) => {
                        tracing::warn!(account_id, %thread_id, %error, "Gmail hydration failed");
                        // Gmail says `Offline` when no connection was made
                        // or nothing came in time. Its other network errors
                        // are answers, such as a 5xx, which Google's error
                        // guide calls the server's own (#1116).
                        let failure = if matches!(error, CoreError::Offline) {
                            BodyFailure::Unreachable
                        } else {
                            BodyFailure::Failed
                        };
                        failed_threads.insert(thread_id, failure);
                    }
                }
            }
        }
        Err(error) => tracing::warn!(account_id, %error, "Gmail body lookup failed"),
    }
    // Only claims still open: a body stored meanwhile stays.
    let failed = message_ids
        .into_iter()
        .map(|message_id| {
            let failure = threads
                .as_ref()
                .ok()
                .and_then(|threads| threads.iter().find(|(id, _)| *id == message_id))
                .and_then(|(_, thread_id)| thread_id.as_ref())
                .and_then(|thread_id| failed_threads.get(thread_id).copied())
                .unwrap_or(BodyFailure::Failed);
            (message_id, failure)
        })
        .collect();
    crate::sync::body_failures::release(ctx, account_id, failed).await;
}

/// Searches the account's mail on Gmail for `tree` from `cursor`, in its own
/// search syntax, through the API at `endpoints` (its base and its batch
/// endpoint): the newest `limit` messages it finds that aren't kept here,
/// which are fetched as their headers and kept, and the ones kept here
/// already that it passes. Gmail's pages are taken whole. Bodies come when
/// opened. Mail in a folder that `cursor` leaves out isn't kept.
async fn search_server(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    endpoints: (&str, &str),
    tree: &crate::search::Expr,
    cursor: &ServerSearchCursor,
    limit: usize,
) -> Result<ServerHits> {
    let (base, batch) = endpoints;
    let account_id = config.id;
    let left_out = cursor.left_out.clone();
    let hidden = ctx
        .db
        .read(move |conn| HiddenLabels::load(conn, account_id, &left_out))
        .await?;
    let query = crate::search::server::gmail(tree) + &hidden.query;
    // Gmail's results a page at a time, until a page of them isn't kept here
    // or they end.
    let mut token = cursor.page_token.clone().filter(|token| !token.is_empty());
    let mut ids = Vec::new();
    let mut missing = Vec::new();
    let mut resources = Vec::new();
    // The mail to leave out that Gmail finds all the same.
    let mut passed: Option<HashSet<String>> = None;
    for turn in 1..=SERVER_SEARCH_PAGES {
        let (mut page, next) = api
            .search_page(base, &query, limit, None, token.as_deref())
            .await?;
        token = next;
        if let Some(passed) = &passed {
            page.retain(|id| !passed.contains(id));
        }
        let wanted = page.clone();
        missing.extend(
            ctx.db
                .read(move |conn| {
                    let mut missing = Vec::new();
                    for id in wanted {
                        if repo::messages::by_gm_msgid(conn, account_id, &id)?.is_none() {
                            missing.push(id);
                        }
                    }
                    Ok(missing)
                })
                .await?,
        );
        ids.extend(page);
        let last = token.is_none() || turn == SERVER_SEARCH_PAGES;
        if !last && resources.len() + missing.len() < limit {
            continue;
        }
        let mut fetched = Vec::with_capacity(missing.len());
        for chunk in missing.chunks(BATCH_SIZE) {
            fetched.extend(api.batch_metadata_at(batch, chunk).await?);
        }
        missing.clear();
        let before = fetched.len();
        fetched.retain(|resource| !hidden.hide(&label_ids(resource).collect()));
        let none_hidden = fetched.len() == before;
        resources.extend(fetched);
        if last || none_hidden || resources.len() >= limit || passed.is_some() {
            break;
        }
        // Mail to leave out must not use up the page. Its labels tell which
        // it is for much less of the quota than each message's metadata.
        passed = Some(hidden.passed(api, base, &query).await?);
    }
    if !resources.is_empty() {
        // Found mail notifies of nothing, isn't new mail for rules, and
        // leaves the rest of its conversation as it is.
        let outcome = store_resources(
            ctx,
            config,
            &resources,
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await?;
        if !outcome.touched_threads.is_empty() {
            ctx.bus.emit(CoreEvent::MailUpdated {
                thread_ids: outcome.touched_threads,
            });
        }
    }
    let message_ids = ctx
        .db
        .read(move |conn| {
            let mut message_ids = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(row) = repo::messages::by_gm_msgid(conn, account_id, id)? {
                    message_ids.push(row.id);
                }
            }
            Ok(message_ids)
        })
        .await?;
    Ok(ServerHits {
        message_ids,
        next: token.map(|token| ServerSearchCursor {
            page_token: Some(token),
            ..ServerSearchCursor::default()
        }),
    })
}

async fn fetch_attachment(ctx: &SyncCtx, api: &GmailApi, attachment_id: i64) -> Result<Vec<u8>> {
    let (message_id, provider_attachment_id): (String, Option<String>) = ctx
        .db
        .read(move |conn| {
            conn.query_row(
                "SELECT m.gm_msgid, a.provider_attachment_id
                 FROM attachments a JOIN messages m ON m.id = a.message_id
                 WHERE a.id = ?1",
                params![attachment_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(Into::into)
        })
        .await?;
    let provider_attachment_id = provider_attachment_id
        .ok_or_else(|| CoreError::NotFound("Gmail attachment resource".into()))?;
    api.attachment(&message_id, &provider_attachment_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gmail's `format=full` converts text to UTF-8 but leaves the part's
    /// header naming the charset the sender used.
    #[tokio::test]
    async fn text_part_gmail_already_converted_is_not_decoded_twice() {
        let (_dir, ctx, config) = gmail_account().await;
        let api = GmailApi::new(ctx, config).unwrap();
        for (charset, bytes, text) in [
            (
                "iso-8859-1",
                "Atualizações está 🤩".as_bytes(),
                "Atualizações está 🤩",
            ),
            ("iso-2022-jp", "こんにちは".as_bytes(), "こんにちは"),
            // Bytes that are not UTF-8 still use the declared charset.
            (
                "iso-8859-1",
                b"Atualiza\xe7\xf5es".as_slice(),
                "Atualizações",
            ),
        ] {
            let resource = json!({
                "id": "converted",
                "payload": {
                    "partId": "", "mimeType": "text/plain", "filename": "",
                    "headers": [{
                        "name": "Content-Type",
                        "value": format!("text/plain; charset={charset}"),
                    }],
                    "body": {"size": bytes.len(), "data": URL_SAFE_NO_PAD.encode(bytes)},
                }
            });
            let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
            assert_eq!(body.text.as_deref(), Some(text), "{charset}");
        }
    }

    #[tokio::test]
    async fn an_html_only_message_leaves_its_style_sheet_out_of_the_text() {
        let (_dir, ctx, config) = gmail_account().await;
        // As Google Scholar alerts come: no plain part, styles in the head.
        let html = "<html><head><style>body{background-color:#fff}\
            .gse_alrt_title{text-decoration:none}</style></head>\
            <body><div>New articles &amp; citations</div>\
            <script>track()</script></body></html>";
        let resource = json!({
            "id": "alert", "threadId": "t-alert",
            "payload": {
                "partId": "", "mimeType": "text/html", "filename": "",
                "headers": [{"name": "Content-Type", "value": "text/html; charset=UTF-8"}],
                "body": {"size": html.len(), "data": URL_SAFE_NO_PAD.encode(html)},
            },
        });
        let api = GmailApi::new(ctx, config).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
        let text = body.text.as_deref().unwrap();
        assert_eq!(text.trim(), "New articles & citations");
        assert_eq!(
            crate::mime::make_body_snippet(Some(text), body.html.as_deref()),
            "New articles & citations"
        );
    }

    #[test]
    fn text_downloaded_on_its_own_keeps_its_charset() {
        // ISO-2022-JP's bytes are all ASCII, so they pass for UTF-8.
        let (bytes, _, _) = encoding_rs::ISO_2022_JP.encode("こんにちは");
        assert!(std::str::from_utf8(&bytes).is_ok());
        assert_eq!(decode_text_part(&bytes, Some("iso-2022-jp")), "こんにちは");
        assert_eq!(
            decode_text_part(b"Atualiza\xe7\xf5es", Some("iso-8859-1")),
            "Atualizações"
        );
    }

    #[tokio::test]
    async fn inline_text_named_in_another_charset_reads_as_sent() {
        let (_dir, ctx, config) = gmail_account().await;
        let data = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let resource = json!({
            "id": "latin", "threadId": "t-latin",
            "payload": {
                "mimeType": "multipart/alternative",
                "headers": [],
                "parts": [
                    {
                        "partId": "0", "mimeType": "text/plain", "filename": "",
                        "headers": [{"name": "Content-Type",
                                     "value": "text/plain; charset=\"ISO-8859-1\""}],
                        "body": {"size": 13, "data": data("Atualizações")},
                    },
                    {
                        "partId": "1", "mimeType": "text/html", "filename": "",
                        "headers": [{"name": "Content-Type",
                                     "value": "text/html; charset=windows-1251"}],
                        "body": {"size": 18, "data": data("<p>Спасибо</p>")},
                    },
                ],
            },
        });
        let api = GmailApi::new(ctx, config).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
        assert_eq!(body.text.as_deref(), Some("Atualizações"));
        assert!(body.html.unwrap().contains("Спасибо"));
    }

    #[tokio::test]
    async fn calendar_files_are_read_and_a_forwarded_invitation_is_not() {
        let (_dir, ctx, config) = gmail_account().await;
        let data = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let calendar = |uid: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
                 DTSTART:20270115T190000Z\r\nSUMMARY:{uid}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let (invitation, ticket, forwarded) = (
            calendar("invite@example.com"),
            calendar("ticket@example.com"),
            calendar("forwarded@example.com"),
        );
        let attachment = json!([{"name": "Content-Disposition", "value": "attachment"}]);
        let resource = json!({
            "id": "order", "threadId": "t-order",
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [],
                "parts": [
                    {
                        "partId": "0", "mimeType": "text/plain", "filename": "",
                        "body": {"size": 11, "data": data("Your order.")},
                    },
                    {
                        "partId": "1", "mimeType": "text/calendar", "filename": "invite.ics",
                        "headers": attachment.clone(),
                        "body": {"size": invitation.len(), "data": data(&invitation)},
                    },
                    {
                        "partId": "2", "mimeType": "application/octet-stream",
                        "filename": "Ticket.ics", "headers": attachment.clone(),
                        "body": {"size": ticket.len(), "data": data(&ticket)},
                    },
                    {
                        "partId": "3", "mimeType": "message/rfc822", "filename": "fwd.eml",
                        "headers": attachment.clone(),
                        "body": {"size": 900, "attachmentId": "fwd"},
                        "parts": [{
                            "partId": "3.0", "mimeType": "multipart/alternative",
                            "filename": "", "body": {"size": 0},
                            "parts": [
                                {
                                    "partId": "3.0.0", "mimeType": "text/plain",
                                    "filename": "", "body": {"size": 4, "data": data("Fwd.")},
                                },
                                {
                                    "partId": "3.0.1", "mimeType": "text/calendar",
                                    "filename": "",
                                    "body": {"size": forwarded.len(), "data": data(&forwarded)},
                                },
                            ],
                        }],
                    },
                ],
            },
        });
        let api = GmailApi::new(ctx, config).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
        assert_eq!(body.calendar_parts, [invitation, ticket]);
        assert_eq!(body.text.as_deref(), Some("Your order."));
        assert_eq!(
            body.attachments
                .iter()
                .map(|file| file.filename.as_deref().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["invite.ics", "Ticket.ics", "fwd.eml"]
        );
    }

    #[tokio::test]
    async fn flowed_text_reads_back_into_paragraphs() {
        let (_dir, ctx, config) = gmail_account().await;
        let data = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let resource = json!({
            "id": "flowed", "threadId": "t-flowed",
            "payload": {
                "partId": "", "mimeType": "text/plain", "filename": "",
                "headers": [{"name": "Content-Type",
                             "value": "text/plain; charset=utf-8; format=flowed"}],
                "body": {"size": 40, "data": data("A paragraph that \r\ngoes on.\r\n")},
            },
        });
        let api = GmailApi::new(ctx, config).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
        assert_eq!(body.text.as_deref(), Some("A paragraph that goes on.\r\n"));
        // The text a message without HTML shows is the same.
        assert_eq!(
            body.html.as_deref(),
            Some("<pre>A paragraph that goes on.\r\n</pre>")
        );
    }

    /// A Gmail message whose file part is named `attachment_id` this time.
    fn with_file(attachment_id: &str, draft: bool) -> Value {
        let labels = if draft {
            json!(["DRAFT"])
        } else {
            json!(["INBOX"])
        };
        json!({
            "id": "files", "threadId": "t-files", "labelIds": labels,
            "internalDate": "1763434800000", "sizeEstimate": 2_000_400,
            "payload": {
                "partId": "", "mimeType": "multipart/mixed", "filename": "",
                "headers": [
                    {"name": "From", "value": "sender@example.com"},
                    {"name": "To", "value": "me@test.dev"},
                    {"name": "Subject", "value": "The report"},
                    {"name": "Date", "value": "Wed, 18 Nov 2026 12:00:00 +0900"},
                    {"name": "Message-ID", "value": "<files@example.com>"},
                ],
                "body": {"size": 0},
                "parts": [
                    {
                        "partId": "0", "mimeType": "text/plain", "filename": "",
                        "headers": [{"name": "Content-Type", "value": "text/plain"}],
                        "body": {"size": 11, "data": URL_SAFE_NO_PAD.encode("The report.")},
                    },
                    {
                        "partId": "1", "mimeType": "application/pdf", "filename": "report.pdf",
                        "headers": [{"name": "Content-Disposition",
                                     "value": "attachment; filename=\"report.pdf\""}],
                        "body": {"size": 2_000_000, "attachmentId": attachment_id},
                    },
                ],
            },
        })
    }

    /// Reads `resource` whole as an open does, and returns its files as
    /// (id, Gmail's name for it, where it's kept).
    async fn read_files(
        ctx: &SyncCtx,
        config: &AccountConfig,
        resource: &Value,
    ) -> Vec<(i64, Option<String>, Option<String>)> {
        store_resources(
            ctx,
            config,
            std::slice::from_ref(resource),
            None,
            Extent::Whole,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, resource).await.unwrap();
        store_hydrated_body(ctx, config, "files".into(), body)
            .await
            .unwrap();
        ctx.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT a.id, a.provider_attachment_id, a.file_path
                     FROM attachments a JOIN messages m ON m.id = a.message_id
                     WHERE m.gm_msgid = 'files' ORDER BY a.id",
                )?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_file_keeps_what_was_downloaded_when_gmail_renames_it() {
        let (_dir, ctx, config) = gmail_account().await;
        let first = read_files(&ctx, &config, &with_file("first-name", false)).await;
        let [(id, Some(name), None)] = first.as_slice() else {
            panic!("{first:?}");
        };
        assert_eq!(name, "first-name");
        let id = *id;
        ctx.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE attachments SET file_path = '/kept/report.pdf' WHERE id = ?1",
                    [id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        // Gmail names the part anew when the message is read again.
        let again = read_files(&ctx, &config, &with_file("second-name", false)).await;
        assert_eq!(
            again,
            [(
                id,
                Some("second-name".to_owned()),
                Some("/kept/report.pdf".to_owned())
            )]
        );
    }

    #[tokio::test]
    async fn a_drafts_files_follow_gmails_names() {
        let (_dir, ctx, config) = gmail_account().await;
        let first = read_files(&ctx, &config, &with_file("first-name", true)).await;
        let again = read_files(&ctx, &config, &with_file("second-name", true)).await;
        assert_eq!(again.len(), 1);
        assert_ne!(again[0].0, first[0].0);
        assert_eq!(again[0].1.as_deref(), Some("second-name"));
    }

    #[tokio::test]
    async fn reading_a_body_leaves_its_files_for_when_they_open() {
        let (_dir, ctx, config) = gmail_account().await;
        let resource = json!({
            "id": "files", "threadId": "t-files",
            "payload": {
                "mimeType": "multipart/mixed",
                "headers": [],
                "parts": [
                    {
                        "partId": "0", "mimeType": "text/plain", "filename": "",
                        "headers": [{"name": "Content-Type",
                                     "value": "text/plain; charset=UTF-8"}],
                        "body": {"size": 11, "data": URL_SAFE_NO_PAD.encode("The report.")},
                    },
                    {
                        "partId": "1", "mimeType": "application/pdf", "filename": "report.pdf",
                        "headers": [{"name": "Content-Disposition",
                                     "value": "attachment; filename=\"report.pdf\""}],
                        "body": {"size": 2_000_000, "attachmentId": "pdf-1"},
                    },
                    {
                        "partId": "2", "mimeType": "image/png", "filename": "logo.png",
                        "headers": [{"name": "Content-ID", "value": "<logo>"},
                                    {"name": "Content-Disposition", "value": "inline"}],
                        "body": {"size": 40_000, "attachmentId": "png-1"},
                    },
                ],
            },
        });
        // No sign-in is kept here, so downloading a file would fail the read.
        let api = GmailApi::new(ctx, config).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
        assert_eq!(body.text.as_deref(), Some("The report."));
        let files: Vec<_> = body
            .attachments
            .iter()
            .map(|file| {
                (
                    file.provider_attachment_id.as_deref(),
                    file.size,
                    file.inline_bytes.is_none(),
                )
            })
            .collect();
        assert_eq!(
            files,
            [
                (Some("pdf-1"), 2_000_000, true),
                (Some("png-1"), 40_000, true)
            ]
        );
    }

    /// Before its body is read, a message's parts as metadata lists them
    /// give its paperclip by the rule the files read with the body follow.
    #[test]
    fn the_paperclip_leaves_out_only_the_images_a_body_shows() {
        let part = |mime_type: &str, filename: &str, headers: Value| {
            json!({"mimeType": mime_type, "filename": filename, "headers": headers,
                   "body": {"size": 10}})
        };
        let message = |parts: Vec<Value>| {
            json!({"mimeType": "multipart/mixed", "headers": [], "parts": [
                {"mimeType": "multipart/related", "headers": [], "parts": parts},
            ]})
        };
        let html = part("text/html", "", json!([]));
        // A signature's logo, named as Outlook names them.
        let logo = part(
            "image/png",
            "image001.png",
            json!([{"name": "Content-ID", "value": "<image001.png@01DA>"},
                   {"name": "Content-Disposition",
                    "value": "inline; filename=\"image001.png\""}]),
        );
        let has_files = |parts| payload_has_file_attachments(&message(parts)).unwrap();
        assert!(!has_files(vec![html.clone(), logo.clone()]));
        // A file no body shows counts, whatever its disposition says.
        let notes = part(
            "application/pdf",
            "notes.pdf",
            json!([{"name": "Content-Disposition",
                    "value": "inline; filename=\"notes.pdf\""}]),
        );
        assert!(has_files(vec![html.clone(), logo, notes]));
        // An invitation's calendar is the body's text.
        assert!(!has_files(vec![html, part("text/calendar", "", json!([]))]));
    }

    /// A Gmail account 1 with Inbox, Sent, Spam, Archive and All Mail.
    pub(super) async fn gmail_account() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
        let dir = tempfile::tempdir().unwrap();
        let credentials: crate::accounts::credentials::CredentialStoreHandle = std::sync::Arc::new(
            crate::accounts::credentials::DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            ),
        );
        let ctx = SyncCtx::for_tests(
            crate::db::Db::open(&dir.path().join("mail.db")).unwrap(),
            crate::db::Db::deferred_calendar(dir.path().join("calendar.db")),
            std::sync::Arc::new(crate::config::Paths::for_tests(dir.path())),
            credentials,
        );
        let config = add_gmail_account(&ctx).await;
        (dir, ctx, config)
    }

    /// Adds the account of [`gmail_account`] to an empty store.
    pub(super) async fn add_gmail_account(ctx: &SyncCtx) -> AccountConfig {
        ctx.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute_batch(
                    "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail' WHERE id = 1;
                     INSERT INTO folders (id, account_id, path, role) VALUES
                       (2, 1, '[Gmail]/Spam', 'spam'),
                       (3, 1, 'Archive', 'archive'),
                       (4, 1, '[Gmail]/All Mail', 'all'),
                       (5, 1, '[Gmail]/Sent Mail', 'sent');
                     INSERT INTO gmail_labels (account_id, provider_id, name, folder_id) VALUES
                       (1, 'INBOX', 'INBOX', 1),
                       (1, 'SPAM', 'SPAM', 2),
                       (1, 'SENT', 'SENT', 5);",
                )?;
                Ok(repo::accounts::get_config(conn, 1)?.unwrap())
            })
            .await
            .unwrap()
    }

    /// The mailing list's address is asked for and kept, for mail already
    /// here too once it is read again.
    #[tokio::test]
    async fn the_lists_address_is_kept() {
        assert!(METADATA_HEADERS.contains(&"List-Post"));
        let (_dir, ctx, config) = gmail_account().await;
        let message = |headers: Value| {
            json!({
                "id": "listed", "threadId": "thread-1",
                "labelIds": ["INBOX"], "internalDate": "1788265800000",
                "sizeEstimate": 100, "snippet": "Hi",
                "payload": {"headers": headers}
            })
        };
        let from = json!({"name": "From", "value": "ana@example.org"});
        let list = json!({"name": "List-Post", "value": "<mailto:users@lists.example>"});
        for (headers, address) in [
            (json!([from]), None),
            (json!([from, list]), Some("users@lists.example")),
        ] {
            let resource = message(headers);
            store_resources(
                &ctx,
                &config,
                std::slice::from_ref(&resource),
                None,
                Extent::Part,
                false,
                None,
                Arrivals::None,
            )
            .await
            .unwrap();
            let detail = ctx
                .db
                .read(|conn| {
                    let row = repo::messages::by_gm_msgid(conn, 1, "listed")?.unwrap();
                    repo::messages::detail(conn, row.id)
                })
                .await
                .unwrap();
            assert_eq!(detail.list_post.as_deref(), address);
        }
    }

    /// A draft whose save waits keeps its newest subject and recipients
    /// through a sync of its previous upload, so they go out with its newest
    /// text. Once no save waits, sync takes what Gmail has.
    #[tokio::test]
    async fn a_draft_keeps_its_edits_while_its_save_waits() {
        let (_dir, ctx, config) = gmail_account().await;
        let save = ctx
            .db
            .write(|conn| {
                conn.execute_batch(
                    r#"INSERT INTO folders (id, account_id, path, role)
                         VALUES (6, 1, 'DRAFT', 'drafts');
                       INSERT INTO gmail_labels (account_id, provider_id, name, folder_id)
                         VALUES (1, 'DRAFT', 'DRAFT', 6);
                       INSERT INTO threads (id, account_id, gm_thrid, subject_norm)
                         VALUES (70, 1, 'thread-1', 'plans');
                       INSERT INTO messages (id, thread_id, account_id, folder_id, gm_msgid,
                           subject, to_json, date, is_draft, is_outgoing)
                         VALUES (700, 70, 1, 6, 'uploaded', 'New plans',
                           '[{"email":"bob@test.dev"}]', 1788265799532, 1, 1);"#,
                )?;
                let payload = json!({ "draftId": 700 });
                repo::actions::enqueue(conn, 1, "save_draft", Some(700), Some(70), &payload, None)
            })
            .await
            .unwrap();
        let uploaded = json!({
            "id": "uploaded", "threadId": "thread-1",
            "labelIds": ["DRAFT"], "internalDate": "1788265800000",
            "sizeEstimate": 100, "snippet": "Hi",
            "payload": {"headers": [
                {"name": "From", "value": "me@test.dev"},
                {"name": "To", "value": "alice@test.dev"},
                {"name": "Subject", "value": "Plans"},
                {"name": "Date", "value": "Tue, 01 Sep 2026 12:30:00 +0000"},
            ]}
        });
        let store = |generation: i64| {
            store_resources(
                &ctx,
                &config,
                std::slice::from_ref(&uploaded),
                Some(generation),
                Extent::Part,
                false,
                None,
                Arrivals::None,
            )
        };
        let draft = || {
            ctx.db.read(|conn| {
                Ok(conn.query_row(
                    "SELECT subject, to_json, gmail_sync_generation
                     FROM messages WHERE id = 700",
                    [],
                    |row| {
                        let subject: String = row.get(0)?;
                        let to: String = row.get(1)?;
                        Ok((subject, to, row.get::<_, Option<i64>>(2)?))
                    },
                )?)
            })
        };
        store(4).await.unwrap();
        let (subject, to, generation) = draft().await.unwrap();
        assert_eq!(subject, "New plans");
        assert!(to.contains("bob@test.dev"), "{to}");
        // A full sync still finds it on Gmail.
        assert_eq!(generation, Some(4));

        ctx.db
            .write(move |conn| repo::actions::set_state(conn, save, "done", None))
            .await
            .unwrap();
        store(5).await.unwrap();
        let (subject, to, generation) = draft().await.unwrap();
        assert_eq!(subject, "Plans");
        assert!(to.contains("alice@test.dev"), "{to}");
        assert_eq!(generation, Some(5));
    }

    /// Gmail has no such conversation any more. A draft in it whose save waits
    /// stays, as the save makes it anew.
    #[tokio::test]
    async fn a_waiting_draft_outlives_its_conversation() {
        let (_dir, ctx, _config) = gmail_account().await;
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO threads (id, account_id, gm_thrid, subject_norm)
                       VALUES (70, 1, 'thread-1', 'plans');
                     INSERT INTO messages (id, thread_id, account_id, folder_id, gm_msgid,
                         subject, date, is_draft)
                       VALUES (699, 70, 1, 1, 'question', 'Plans', 1, 0),
                              (700, 70, 1, 1, 'uploaded', 'Plans', 2, 1),
                              (701, 70, 1, 1, 'saved', 'Plans', 3, 1);",
                )?;
                let payload = json!({ "draftId": 700 });
                repo::actions::enqueue(conn, 1, "save_draft", Some(700), Some(70), &payload, None)
            })
            .await
            .unwrap();
        remove_provider_thread(&ctx, 1, "thread-1".into())
            .await
            .unwrap();
        let left = ctx.db.read(|conn| messages_of(conn, 1, "thread-1")).await;
        assert_eq!(left.unwrap(), [(700, Some("uploaded".to_owned()))]);
    }

    /// Drafts 1 and 2 in Gmail's conversation `thread-1`. The save of the
    /// first failed for good, and that of the second is done.
    async fn failed_and_saved(ctx: &SyncCtx) {
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO threads (id, account_id, gm_thrid, subject_norm)
                       VALUES (70, 1, 'thread-1', 'plans');
                     INSERT INTO messages (id, thread_id, account_id, folder_id, gm_msgid,
                         gm_thrid, message_id, subject, date, is_draft, body_state)
                       VALUES (1, 70, 1, 1, 'first', 'thread-1', 'first@test.dev', 'Plans',
                               2, 1, 'cached'),
                              (2, 70, 1, 1, 'second', 'thread-1', 'second@test.dev', 'Plans',
                               3, 1, 'cached');",
                )?;
                for (draft, state) in [(1, "failed"), (2, "done")] {
                    let save = repo::actions::queue_save(conn, 1, draft, Some(70), None)?;
                    repo::actions::set_state(conn, save, state, None)?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// The drafts here, with their ids and conversations on Gmail.
    async fn drafts_here(ctx: &SyncCtx) -> Vec<(i64, Option<String>, Option<String>)> {
        ctx.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT m.id, m.gm_msgid, COALESCE(m.gm_thrid, t.gm_thrid)
                     FROM messages m JOIN threads t ON t.id = m.thread_id ORDER BY m.id",
                )?;
                let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_text_that_is_only_here_outlives_its_conversation() {
        let (_dir, ctx, _config) = gmail_account().await;
        failed_and_saved(&ctx).await;
        remove_provider_thread(&ctx, 1, "thread-1".into())
            .await
            .unwrap();
        assert_eq!(drafts_here(&ctx).await, [(1, None, None)]);
    }

    /// It names its conversation only while that is on Gmail, as Gmail takes no
    /// draft for one that is gone.
    #[tokio::test]
    async fn a_text_that_is_only_here_outlives_a_full_sync() {
        let thread = || Some("thread-1".to_owned());
        for (gone, left) in [
            (
                &["first"][..],
                vec![(1, None, thread()), (2, Some("second".into()), thread())],
            ),
            (&["first", "second"], vec![(1, None, None)]),
        ] {
            let (_dir, ctx, _config) = gmail_account().await;
            failed_and_saved(&ctx).await;
            let ids = gone.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
            ctx.db
                .write(move |conn| repo::gmail::remove_gone(conn, 1, &ids))
                .await
                .unwrap();
            assert_eq!(drafts_here(&ctx).await, left, "{gone:?}");
        }
    }

    /// A sent draft is read again from Gmail's copy when its send signed or
    /// encrypted it, and when it has files. Then nothing stays of the copies
    /// a protected one had as a draft. Plain text keeps its body.
    #[tokio::test]
    async fn a_sent_draft_is_read_again_when_protected_or_with_files() {
        let (_dir, ctx, config) = gmail_account().await;
        let original = ctx.paths.mail_dir(1).join("gmail-draft.eml");
        let file = ctx.paths.attachments_dir(1).join("5").join("plan.pdf");
        // A save deleted the row of this one.
        let opened = ctx.paths.draft_cache_dir(1, 700).join("4").join("plan.pdf");
        for path in [&original, &file, &opened] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "The plan.").unwrap();
        }
        let paths = [&original, &file].map(|path| path.to_str().unwrap().to_owned());
        ctx.db
            .write(move |conn| {
                conn.execute_batch(
                    "INSERT INTO messages (id, account_id, folder_id, subject, date,
                         is_draft, is_outgoing, body_state, message_id)
                       VALUES (700, 1, 1, 'a', 1, 1, 1, 'cached', 'a@test.example'),
                              (701, 1, 1, 'b', 1, 1, 1, 'cached', 'b@test.example'),
                              (702, 1, 1, 'c', 1, 1, 1, 'cached', 'c@test.example'),
                              (703, 1, 1, 'd', 1, 1, 1, 'cached', 'd@test.example');
                     INSERT INTO attachments (message_id, filename, size)
                       VALUES (702, 'plan.pdf', 10);",
                )?;
                let [original, file] = paths;
                conn.execute(
                    "UPDATE messages SET raw_path = ?1 WHERE id = 700",
                    [original],
                )?;
                conn.execute(
                    "INSERT INTO attachments (id, message_id, filename, size, file_path)
                     VALUES (5, 700, 'plan.pdf', 9, ?1)",
                    [file],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for (id, name, protected) in [
            (700, "a", true),
            (701, "b", true),
            (702, "c", false),
            (703, "d", false),
        ] {
            let sent = json!({"id": name, "threadId": name});
            let message_id = format!("<{name}@test.example>");
            finalize_sent_draft(&ctx, &config, id, sent, &message_id, protected)
                .await
                .unwrap();
        }
        let stored = ctx
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT body_state, raw_path IS NULL,
                            (SELECT COUNT(*) FROM attachments a WHERE a.message_id = m.id)
                     FROM messages m WHERE id BETWEEN 700 AND 703 ORDER BY id",
                )?;
                let rows = statement.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            stored,
            [
                ("none".into(), true, 0),
                ("none".into(), true, 0),
                ("none".into(), true, 1),
                ("cached".into(), true, 0),
            ]
        );
        assert!(!original.exists());
        assert!(!file.exists());
        assert!(!opened.exists());
    }

    /// Gmail dates a draft by its upload, some time after the local save.
    #[tokio::test]
    async fn an_agents_draft_stays_its_own_after_a_sync() {
        let (_dir, ctx, config) = gmail_account().await;
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path, role)
                       VALUES (6, 1, 'DRAFT', 'drafts');
                     INSERT INTO gmail_labels (account_id, provider_id, name, folder_id)
                       VALUES (1, 'DRAFT', 'DRAFT', 6);
                     INSERT INTO threads (id, account_id, gm_thrid, subject_norm)
                       VALUES (70, 1, 'thread-1', 'plans');
                     INSERT INTO messages (id, thread_id, account_id, folder_id, gm_msgid,
                         subject, date, is_draft, is_outgoing)
                       VALUES (700, 70, 1, 6, 'uploaded', 'Plans', 1788265799532, 1, 1);",
                )?;
                repo::agent_drafts::record(conn, 700, "Test agent")
            })
            .await
            .unwrap();
        let uploaded = json!({
            "id": "uploaded", "threadId": "thread-1",
            "labelIds": ["DRAFT"], "internalDate": "1788265800000",
            "sizeEstimate": 100, "snippet": "Hi",
            "payload": {"headers": [
                {"name": "From", "value": "me@test.dev"},
                {"name": "Subject", "value": "Plans"},
                {"name": "Date", "value": "Tue, 01 Sep 2026 12:30:00 +0000"},
            ]}
        });
        store_resources(
            &ctx,
            &config,
            &[uploaded],
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        let (date, unchanged) = ctx
            .db
            .read(|conn| {
                let date: i64 =
                    conn.query_row("SELECT date FROM messages WHERE id = 700", [], |row| {
                        row.get(0)
                    })?;
                Ok((date, repo::agent_drafts::unchanged(conn, 700)?))
            })
            .await
            .unwrap();
        assert_eq!(date, 1_788_265_800_000);
        assert!(unchanged);
    }

    #[tokio::test]
    async fn draft_uploads_keep_the_original_mime_without_another_base64_layer() {
        let (_dir, ctx, config) = super::label_list_tests::signed_in().await;
        let api = GmailApi::new(ctx, config).unwrap();
        let (origin, requests) = super::search_tests::stand_in(|(method, _, _)| {
            let message = if method == "POST" { "M1" } else { "M2" };
            let draft = json!({"id": "draft/1", "message": {"id": message}});
            ("application/json".into(), draft.to_string())
        })
        .await;
        let base = format!("{origin}/upload/gmail/v1/users/me");
        let mut raw = mail_builder::MessageBuilder::new()
            .from("me@example.org")
            .to("you@example.org")
            .subject("Attachment")
            .text_body("See attached.")
            .attachment(
                "application/octet-stream",
                "file.bin",
                vec![0xab; 16 * 1024],
            )
            .write_to_vec()
            .unwrap();
        raw.extend_from_slice(b"\r\n");

        for (id, thread, method, target, message) in [
            (None, None, "POST", "/drafts?uploadType=multipart", "M1"),
            (Some(""), None, "POST", "/drafts?uploadType=multipart", "M1"),
            (
                Some("draft/1"),
                Some("T1"),
                "PUT",
                "/drafts/draft%2F1?uploadType=multipart",
                "M2",
            ),
        ] {
            let draft = api.upsert_draft_at(&base, id, &raw, thread).await.unwrap();
            assert_eq!(draft["id"], "draft/1");
            assert_eq!(draft["message"]["id"], message);

            let (sent_method, sent_target, body) = requests.lock().unwrap().pop().unwrap();
            assert_eq!(sent_method, method);
            assert_eq!(sent_target, format!("/upload/gmail/v1/users/me{target}"));
            assert!((raw.len() + 1..raw.len() + 1024).contains(&body.len()));
            let (marker, parts) = body.split_once("\r\n").unwrap();
            assert!(marker.starts_with("--"));
            let parts = parts
                .strip_prefix("Content-Type: application/json; charset=UTF-8\r\n\r\n")
                .unwrap();
            let (metadata, mime) = parts
                .split_once(&format!(
                    "\r\n{marker}\r\nContent-Type: message/rfc822\r\n\r\n"
                ))
                .unwrap();
            let metadata: Value = serde_json::from_str(metadata).unwrap();
            let expected = match thread {
                Some(id) => json!({"message": {"threadId": id}}),
                None => json!({"message": {}}),
            };
            assert_eq!(metadata, expected);
            let mime = mime.strip_suffix(&format!("\r\n{marker}--\r\n")).unwrap();
            assert_eq!(mime.as_bytes(), raw);
        }
    }

    /// The save of an agent does not replace an edit that the user made in
    /// another app, or bring back a draft that the user threw away there.
    #[tokio::test]
    async fn an_agents_save_keeps_a_change_made_in_another_app() {
        let (_dir, ctx, config) = super::label_list_tests::signed_in().await;
        let api = GmailApi::new(ctx.clone(), config).unwrap();
        let (base, _) = super::search_tests::stand_in_answering(|(_, target, _)| {
            // The draft holds message M1, unless another app changed it.
            let (status, id, labels) = match target.as_str() {
                "/drafts/kept?format=minimal" => (200, "M1", vec!["DRAFT"]),
                "/drafts/edited?format=minimal" => (200, "M2", vec!["DRAFT"]),
                "/drafts/trashed?format=minimal" => (200, "M1", vec!["DRAFT", "TRASH"]),
                "/drafts/busy?format=minimal" => (500, "", vec![]),
                "/messages/M1?format=minimal" => (200, "M1", vec!["DRAFT"]),
                _ => (404, "", vec![]),
            };
            let message = json!({ "id": id, "labelIds": labels });
            let body = if target.starts_with("/drafts/") {
                json!({ "message": message })
            } else {
                message
            };
            (status, "application/json".into(), body.to_string())
        })
        .await;
        let replaced = async |draft: Option<&'static str>, message: &'static str| {
            ctx.db
                .write(move |conn| {
                    conn.execute(
                        "UPDATE messages SET gmail_draft_id = ?1, gm_msgid = ?2",
                        params![draft, message],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            agent_draft_replaced(&ctx, &api, &base, 1).await
        };
        ctx.db
            .write(|conn| {
                let (_, draft) =
                    crate::db::testutil::seed_message(conn, "me@test.dev", "Plans", false);
                assert_eq!(draft, 1);
                conn.execute("UPDATE messages SET is_draft = 1", [])?;
                Ok(())
            })
            .await
            .unwrap();
        // The draft of the user is uploaded as it is.
        assert!(!replaced(Some("edited"), "M1").await.unwrap());
        ctx.db
            .write(|conn| repo::agent_drafts::record(conn, 1, "Test agent"))
            .await
            .unwrap();
        assert!(!replaced(Some("kept"), "M1").await.unwrap());
        assert!(replaced(Some("edited"), "M1").await.unwrap());
        assert!(replaced(Some("trashed"), "M1").await.unwrap());
        assert!(replaced(Some("discarded"), "M1").await.unwrap());
        // Without the id of its draft, the check asks for its message.
        assert!(!replaced(None, "M1").await.unwrap());
        assert!(replaced(None, "M2").await.unwrap());
        // Without an answer from Gmail, the save tries again later.
        assert!(replaced(Some("busy"), "M1").await.is_err());
    }

    /// A dropped save of an agent leaves the draft to Gmail. The text of the
    /// agent goes, and so do its saves not uploaded yet, the upload that drops
    /// it included, but a save of the user here since stays.
    #[tokio::test]
    async fn a_dropped_agent_save_leaves_the_draft_to_gmail() {
        let (_dir, ctx, _config) = gmail_account().await;
        let save = |conn: &rusqlite::Connection, draft: i64, text: &str| -> Result<i64> {
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, ?2)
                 ON CONFLICT(message_id) DO UPDATE SET text_body = excluded.text_body",
                params![draft, text],
            )?;
            conn.execute(
                "UPDATE messages SET body_state = 'cached' WHERE id = ?1",
                [draft],
            )?;
            let payload = json!({ "draftId": draft });
            repo::actions::enqueue(conn, 1, "save_draft", Some(draft), None, &payload, None)
        };
        let (agents, others) = ctx
            .db
            .write(move |conn| {
                for subject in ["Plans", "Other"] {
                    crate::db::testutil::seed_message(conn, "me@test.dev", subject, false);
                }
                conn.execute("UPDATE messages SET is_draft = 1", [])?;
                repo::agent_drafts::record(conn, 1, "Test agent")?;
                let uploading = save(conn, 1, "Second")?;
                repo::actions::set_state(conn, uploading, "inflight", None)?;
                let agents = (uploading, save(conn, 1, "Third")?);
                Ok((agents, save(conn, 2, "Mine")?))
            })
            .await
            .unwrap();
        let state = |action: i64| {
            ctx.db.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT a.state, m.body_state, b.text_body
                     FROM pending_actions a JOIN messages m ON m.id = a.message_id
                     LEFT JOIN message_bodies b ON b.message_id = m.id
                     WHERE a.id = ?1",
                    [action],
                    |row| {
                        let state: String = row.get(0)?;
                        let body: String = row.get(1)?;
                        Ok((state, body, row.get::<_, Option<String>>(2)?))
                    },
                )?)
            })
        };
        let kept = (
            "pending".to_owned(),
            "cached".to_owned(),
            Some("Mine".into()),
        );
        assert!(drop_agent_save(&ctx, 1).await.unwrap());
        let dropped = ("done".to_owned(), "none".to_owned(), None);
        assert_eq!(state(agents.0).await.unwrap(), dropped);
        assert_eq!(state(agents.1).await.unwrap(), dropped);
        assert_eq!(state(others).await.unwrap(), kept);
        let theirs = ctx
            .db
            .read(|conn| repo::agent_drafts::unchanged(conn, 1))
            .await
            .unwrap();
        assert!(!theirs);

        // The user saved the draft here before Gmail answered.
        let users = ctx
            .db
            .write(move |conn| save(conn, 1, "Mine"))
            .await
            .unwrap();
        assert!(!drop_agent_save(&ctx, 1).await.unwrap());
        assert_eq!(state(users).await.unwrap(), kept);
    }

    #[tokio::test]
    async fn a_blocked_senders_new_mail_goes_to_spam_unannounced() {
        let (_dir, ctx, config) = gmail_account().await;
        ctx.db
            .write(|conn| repo::blocked::block(conn, "ads@shop.test", 0))
            .await
            .unwrap();
        let now = now_ms();
        let resource = |id: &str, from: &str| {
            json!({
                "id": id, "threadId": format!("thread-{id}"),
                "labelIds": ["INBOX", "UNREAD"], "internalDate": now.to_string(),
                "sizeEstimate": 100, "snippet": "Hello",
                "payload": {"headers": [
                    {"name": "From", "value": from},
                    {"name": "To", "value": "me@test.dev"},
                    {"name": "Subject", "value": "Hello"},
                    {"name": "Message-ID", "value": format!("<{id}@shop.test>")},
                ]}
            })
        };
        let resources = [
            resource("sale", "Shop <Ads@Shop.test>"),
            resource("note", "Friend <friend@test.dev>"),
        ];
        store_resources(
            &ctx,
            &config,
            &resources,
            None,
            Extent::Part,
            true,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();

        ctx.db
            .read(|conn| {
                let placed = |gm_msgid: &str| -> rusqlite::Result<(i64, Vec<i64>)> {
                    let (id, folder_id): (i64, i64) = conn.query_row(
                        "SELECT id, folder_id FROM messages WHERE gm_msgid = ?1",
                        [gm_msgid],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let mut stmt = conn.prepare(
                        "SELECT folder_id FROM message_folders WHERE message_id = ?1
                         ORDER BY folder_id",
                    )?;
                    let labels = stmt
                        .query_map([id], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<i64>>>()?;
                    Ok((folder_id, labels))
                };
                // It left the inbox for Spam. All Mail keeps it until the
                // server's labels come back, as after Move to spam.
                assert_eq!(placed("sale")?, (2, vec![2, 4]));
                assert_eq!(placed("note")?, (1, vec![1, 4]));
                let pending: Vec<String> = conn
                    .prepare("SELECT kind FROM pending_actions")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(pending, ["spam"]);
                let notified: Vec<String> = conn
                    .prepare(
                        "SELECT m.gm_msgid FROM notification_outbox o
                         JOIN messages m ON m.id = o.message_id",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(notified, ["note"]);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_draft_in_trash_leaves_drafts_though_gmail_keeps_its_label() {
        use crate::models::MailGrouping;
        let (_dir, ctx, config) = gmail_account().await;
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path, role) VALUES
                       (6, 1, '[Gmail]/Drafts', 'drafts'),
                       (7, 1, '[Gmail]/Trash', 'trash');
                     INSERT INTO gmail_labels (account_id, provider_id, name, folder_id) VALUES
                       (1, 'DRAFT', 'DRAFT', 6),
                       (1, 'TRASH', 'TRASH', 7);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        // users.messages.trash adds TRASH to a draft, and DRAFT stays.
        let resources = [
            ("kept", json!(["DRAFT"])),
            ("trashed", json!(["DRAFT", "TRASH"])),
        ]
        .map(|(id, labels)| {
            json!({
                "id": id, "threadId": id, "labelIds": labels,
                "internalDate": "1000",
                "payload": {"headers": [{"name": "Subject", "value": id}]}
            })
        });
        store_resources(
            &ctx,
            &config,
            &resources,
            None,
            Extent::Part,
            true,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();

        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let badges = ctx
                .db
                .read(move |conn| repo::counts::mailbox_badge_counts(conn, grouping))
                .await
                .unwrap();
            assert_eq!(badges[0].drafts, 1, "{grouping:?}");
        }
    }

    #[tokio::test]
    async fn rules_sort_only_the_mail_the_history_added() {
        use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
        let (_dir, ctx, config) = gmail_account().await;
        ctx.db
            .write(|conn| {
                repo::rules::save(
                    conn,
                    &MailRule {
                        id: 0,
                        account_id: None,
                        name: "Shop".into(),
                        enabled: true,
                        match_all: true,
                        conditions: vec![RuleCondition {
                            field: RuleField::From,
                            header: String::new(),
                            op: RuleOp::EndsWith,
                            value: "@shop.test".into(),
                            negate: false,
                        }],
                        actions: vec![RuleAction::MarkRead, RuleAction::Archive],
                        stop: false,
                    },
                    0,
                )
            })
            .await
            .unwrap();
        let now = now_ms();
        let resource = |id: &str| {
            json!({
                "id": id, "threadId": format!("thread-{id}"),
                "labelIds": ["INBOX", "UNREAD"], "internalDate": now.to_string(),
                "sizeEstimate": 100, "snippet": "Hello",
                "payload": {"headers": [
                    {"name": "From", "value": "Shop <ads@shop.test>"},
                    {"name": "Subject", "value": "Sale"},
                    {"name": "Message-ID", "value": format!("<{id}@shop.test>")},
                ]}
            })
        };
        // An older message of a conversation the history touched isn't new.
        let resources = [resource("new"), resource("older")];
        store_resources(
            &ctx,
            &config,
            &resources,
            None,
            Extent::Whole,
            true,
            None,
            Arrivals::Added(["new".to_owned()].into()),
        )
        .await
        .unwrap();
        ctx.db
            .read(|conn| {
                let state = |gm_msgid: &str| -> rusqlite::Result<(i64, bool)> {
                    conn.query_row(
                        "SELECT folder_id, is_read FROM messages WHERE gm_msgid = ?1",
                        [gm_msgid],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                };
                assert_eq!(state("new")?, (3, true));
                assert_eq!(state("older")?, (1, false));
                let pending: Vec<String> = conn
                    .prepare("SELECT kind FROM pending_actions ORDER BY id")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(pending, ["mark_read", "archive"]);
                let notified: Vec<String> = conn
                    .prepare(
                        "SELECT m.gm_msgid FROM notification_outbox o
                         JOIN messages m ON m.id = o.message_id",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(notified, ["older"]);
                Ok(())
            })
            .await
            .unwrap();
    }

    /// A page of the history names a conversation, which is read as it is by
    /// then: with a reply that came in after the page's records, which a
    /// later page lists. Rules sort the reply when it is stored, and once.
    #[tokio::test]
    async fn rules_sort_mail_a_conversation_holds_before_the_history_lists_it() {
        use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
        let (_dir, ctx, config) = gmail_account().await;
        let now = now_ms();
        let hour = 60 * 60 * 1000;
        ctx.db
            .write(move |conn| {
                repo::rules::save(
                    conn,
                    &MailRule {
                        id: 0,
                        account_id: None,
                        name: "Shop".into(),
                        enabled: true,
                        match_all: true,
                        conditions: vec![RuleCondition {
                            field: RuleField::From,
                            header: String::new(),
                            op: RuleOp::EndsWith,
                            value: "@shop.test".into(),
                            negate: false,
                        }],
                        actions: vec![RuleAction::MarkRead, RuleAction::Archive],
                        stop: false,
                    },
                    0,
                )?;
                repo::accounts::set_caught_up(conn, 1, now - hour)
            })
            .await
            .unwrap();
        let resource = |id: &str, received: i64| {
            json!({
                "id": id, "threadId": "thread",
                "labelIds": ["INBOX", "UNREAD"], "internalDate": received.to_string(),
                "sizeEstimate": 100, "snippet": "Hello",
                "payload": {"headers": [
                    {"name": "From", "value": "Shop <ads@shop.test>"},
                    {"name": "Subject", "value": "Sale"},
                    {"name": "Message-ID", "value": format!("<{id}@shop.test>")},
                ]}
            })
        };
        // The page lists "first". The conversation also holds a message from
        // before the account caught up, which wasn't stored, and the reply.
        let resources = [
            resource("before", now - 2 * hour),
            resource("first", now - 60_000),
            resource("reply", now),
        ];
        let store = |added: &str| {
            store_resources(
                &ctx,
                &config,
                &resources,
                None,
                Extent::Whole,
                true,
                None,
                Arrivals::Added([added.to_owned()].into()),
            )
        };
        let queued = || async {
            ctx.db
                .read(|conn| {
                    let kinds: Vec<String> = conn
                        .prepare("SELECT kind FROM pending_actions ORDER BY id")?
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(kinds)
                })
                .await
                .unwrap()
        };
        store("first").await.unwrap();
        ctx.db
            .read(|conn| {
                let state = |gm_msgid: &str| -> rusqlite::Result<(i64, bool)> {
                    conn.query_row(
                        "SELECT folder_id, is_read FROM messages WHERE gm_msgid = ?1",
                        [gm_msgid],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                };
                assert_eq!(state("before")?, (1, false));
                assert_eq!(state("first")?, (3, true));
                assert_eq!(state("reply")?, (3, true));
                Ok(())
            })
            .await
            .unwrap();
        let sorted_twice = ["mark_read", "archive", "mark_read", "archive"];
        assert_eq!(queued().await, sorted_twice);

        // The page that lists the reply finds it stored.
        store("reply").await.unwrap();
        assert_eq!(queued().await, sorted_twice);
    }

    /// Reply-To is kept with a new message, and with one stored before it
    /// was kept when it is stored again (#767).
    #[tokio::test]
    async fn reply_to_is_kept_with_the_message() {
        let (_dir, ctx, config) = gmail_account().await;
        let resources = [json!({
            "id": "ticket", "threadId": "thread-ticket",
            "labelIds": ["INBOX", "UNREAD"], "internalDate": "1763434800000",
            "sizeEstimate": 100, "snippet": "Ticket",
            "payload": {"headers": [
                {"name": "From", "value": "Support Bot <noreply@service.example>"},
                {"name": "Reply-To", "value": "Support Team <support@service.example>"},
                {"name": "To", "value": "me@test.dev"},
                {"name": "Subject", "value": "Ticket"},
                {"name": "Message-ID", "value": "<ticket@service.example>"},
            ]}
        })];
        let store = || {
            store_resources(
                &ctx,
                &config,
                &resources,
                None,
                Extent::Part,
                false,
                None,
                Arrivals::None,
            )
        };
        let stored = || async {
            ctx.db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT reply_to FROM messages WHERE gm_msgid = 'ticket'",
                        [],
                        |row| row.get::<_, Option<String>>(0),
                    )?)
                })
                .await
                .unwrap()
        };
        let kept =
            Some(r#"[{"name":"Support Team","email":"support@service.example"}]"#.to_owned());

        store().await.unwrap();
        assert_eq!(stored().await, kept);

        ctx.db
            .write(|conn| {
                conn.execute("UPDATE messages SET reply_to = NULL", [])?;
                Ok(())
            })
            .await
            .unwrap();
        store().await.unwrap();
        assert_eq!(stored().await, kept);
    }

    #[tokio::test]
    async fn rules_on_the_body_wait_for_the_whole_message() {
        use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
        let (_dir, ctx, config) = gmail_account().await;
        ctx.db
            .write(|conn| {
                repo::rules::save(
                    conn,
                    &MailRule {
                        id: 0,
                        account_id: None,
                        name: "Lists".into(),
                        enabled: true,
                        match_all: true,
                        conditions: vec![RuleCondition {
                            field: RuleField::Body,
                            header: String::new(),
                            op: RuleOp::Contains,
                            value: "unsubscribe".into(),
                            negate: false,
                        }],
                        actions: vec![RuleAction::Archive],
                        stop: false,
                    },
                    0,
                )
            })
            .await
            .unwrap();
        let now = now_ms();
        let resource = |id: &str| {
            json!({
                "id": id, "threadId": format!("thread-{id}"),
                "labelIds": ["INBOX", "UNREAD"], "internalDate": now.to_string(),
                "sizeEstimate": 100, "snippet": "Hello",
                "payload": {"headers": [
                    {"name": "From", "value": "Shop <ads@shop.test>"},
                    {"name": "Subject", "value": "News"},
                    {"name": "Message-ID", "value": format!("<{id}@shop.test>")},
                ]}
            })
        };
        let outcome = store_resources(
            &ctx,
            &config,
            &[resource("list"), resource("note")],
            None,
            Extent::Whole,
            true,
            None,
            Arrivals::Added(["list".to_owned(), "note".to_owned()].into()),
        )
        .await
        .unwrap();
        // Both wait for their bodies, and nothing notifies yet.
        assert_eq!(outcome.waiting, ["list", "note"]);
        assert!(outcome.fresh_threads.is_empty());
        for (id, text) in [("list", "Unsubscribe here"), ("note", "Hello")] {
            let body = HydratedBody {
                text: Some(text.into()),
                ..HydratedBody::default()
            };
            store_hydrated_body(&ctx, &config, id.into(), body)
                .await
                .unwrap();
        }
        ctx.db
            .read(|conn| {
                let folder = |gm_msgid: &str| -> rusqlite::Result<i64> {
                    conn.query_row(
                        "SELECT folder_id FROM messages WHERE gm_msgid = ?1",
                        [gm_msgid],
                        |row| row.get(0),
                    )
                };
                assert_eq!(folder("list")?, 3);
                assert_eq!(folder("note")?, 1);
                let notified: Vec<String> = conn
                    .prepare(
                        "SELECT m.gm_msgid FROM notification_outbox o
                         JOIN messages m ON m.id = o.message_id",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(notified, ["note"]);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[test]
    fn another_devices_draft_goes_out_only_as_the_version_its_schedule_shares() {
        let draft = json!({"id": "r-1", "message": {"id": "G1", "threadId": "T1"}});
        assert!(shared_version(&draft, Some("G1")).is_ok());
        // Edited since, perhaps still being edited where it was scheduled.
        assert!(shared_version(&draft, Some("G0")).is_err());
        // No longer shared with this device.
        assert!(shared_version(&draft, None).is_err());
    }

    #[test]
    fn gmail_asking_to_slow_down_names_its_wait() {
        // Gmail's own words, with the time it names.
        let at = chrono::Utc::now() + chrono::Duration::seconds(90);
        let message = format!(
            "User-rate limit exceeded.  Retry after {}",
            at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        match google_limit(StatusCode::TOO_MANY_REQUESTS, "", &message, None) {
            Some(CoreError::RateLimited {
                service,
                kind: LimitKind::Requests,
                retry_after: Some(wait),
                detail,
            }) => {
                assert_eq!(service, "Gmail");
                assert!((88..=90).contains(&wait.as_secs()), "{wait:?}");
                assert_eq!(detail, message);
            }
            other => panic!("{other:?}"),
        }
        // A Retry-After field wins over the message.
        assert!(matches!(
            google_limit(
                StatusCode::TOO_MANY_REQUESTS,
                "",
                &message,
                Some(Duration::from_secs(5))
            ),
            Some(CoreError::RateLimited {
                retry_after: Some(wait),
                ..
            }) if wait == Duration::from_secs(5)
        ));
        assert!(matches!(
            google_limit(
                StatusCode::TOO_MANY_REQUESTS,
                "rateLimitExceeded",
                "Too many concurrent requests for user",
                None
            ),
            Some(CoreError::RateLimited {
                kind: LimitKind::Connections,
                retry_after: None,
                ..
            })
        ));
        // Quota reasons come with 403 too.
        assert!(
            google_limit(
                StatusCode::FORBIDDEN,
                "userRateLimitExceeded",
                "User Rate Limit Exceeded",
                None
            )
            .is_some()
        );
        // A backend error is a server error, and a forbidden one is not a limit.
        assert!(
            google_limit(
                StatusCode::INTERNAL_SERVER_ERROR,
                "backendError",
                "Backend Error",
                None
            )
            .is_none()
        );
        assert!(google_limit(StatusCode::FORBIDDEN, "forbidden", "Forbidden", None).is_none());
        // A time that passed is no wait, and nonsense none.
        assert_eq!(
            retry_after_in_message("Retry after 2020-01-01T00:00:00Z."),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_after_in_message("Retry after a while"), None);
        assert_eq!(retry_after_in_message("User-rate limit exceeded"), None);
    }

    #[test]
    fn metadata_batch_is_bounded_and_uses_requested_headers() {
        let headers = METADATA_HEADERS
            .iter()
            .map(|header| (*header).to_owned())
            .collect::<Vec<_>>();
        let body = build_batch_body(&["a/b".into(), "two".into()], "boundary", &headers);
        assert!(body.contains("messages/a%2Fb?format=metadata"));
        assert!(body.contains("metadataHeaders=List-Unsubscribe-Post"));
        assert!(body.contains("Content-ID: <flectar-1>"));
        assert!(body.ends_with("--boundary--\r\n"));
    }

    #[test]
    fn bounded_message_list_keeps_query_stable_across_pages() {
        let cutoff = chrono::NaiveDate::from_ymd_opt(2026, 2, 28).unwrap();
        let first = messages_list_url(GMAIL_API, None, Some(cutoff));
        let next = messages_list_url(GMAIL_API, Some("opaque/page"), Some(cutoff));
        let expected = cutoff
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
            .saturating_sub(1);
        assert!(first.contains(&format!("q=after%3A{expected}")));
        assert!(next.contains(&format!("q=after%3A{expected}")));
        assert!(next.contains("pageToken=opaque%2Fpage"));
        assert!(!messages_list_url(GMAIL_API, None, None).contains("&q="));
    }

    #[test]
    fn per_user_request_fanout_leaves_concurrency_headroom() {
        // The independent interactive reader can contribute one request while
        // the actor is synchronizing. Keep both actor paths conservative so
        // the account remains below Gmail's shared per-user limit.
        const {
            assert!(BATCH_SIZE < 11);
            assert!(HISTORY_FETCH_CONCURRENCY < 3);
        }
    }

    /// A page of history can name more conversations than a minute's quota
    /// reads. A batch of them waits for room, which everything the account
    /// sends takes up.
    #[tokio::test]
    async fn the_historys_conversations_wait_for_room_in_the_minutes_quota() {
        let (_dir, ctx, config) = gmail_account().await;
        let api = GmailApi::new(ctx, config).unwrap();
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        api.spend(cost::CHANGES_MINUTE - HISTORY_BATCH_COST);
        assert_eq!(api.short_of_room(HISTORY_BATCH_COST), None);
        // A message the user opens meanwhile.
        api.spend(cost::MESSAGES_GET_CONTENT);
        let minute = Duration::from_secs(60);
        assert_eq!(api.short_of_room(HISTORY_BATCH_COST), Some(start + minute));
        tokio::time::advance(minute).await;
        assert_eq!(api.short_of_room(HISTORY_BATCH_COST), None);
    }

    #[test]
    fn batch_parser_accepts_a_raced_remote_deletion() {
        let body = concat!(
            "--response\r\nContent-Type: application/http\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n",
            "{\"id\":\"one\",\"threadId\":\"thread\"}\r\n",
            "--response\r\nContent-Type: application/http\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\n\r\n",
            "{\"error\":{\"message\":\"gone\"}}\r\n",
            "--response--\r\n"
        );
        let (resources, missing) = parse_batch_response(body, "response", 2).unwrap();
        assert_eq!((resources.len(), missing), (1, 1));
        assert_eq!(resources[0]["id"], "one");
    }

    #[test]
    fn the_vacation_responder_reads_as_the_app_s_automatic_replies() {
        // Times as strings, and a reply written in webmail, as HTML only.
        let settings: VacationSettings = serde_json::from_value(json!({
            "enableAutoReply": true,
            "responseSubject": "Away",
            "responseBodyHtml": "<div>Back on <b>Monday</b>.</div><div>Alex</div>",
            "restrictToContacts": false,
            "restrictToDomain": true,
            "startTime": "1763251200000",
            "endTime": 1763683199999_i64,
        }))
        .unwrap();
        let reply = AutoReply::from(settings);
        assert!(reply.enabled && reply.domain_only && !reply.contacts_only);
        assert_eq!(reply.subject, "Away");
        assert!(reply.text.contains("Back on Monday."), "{:?}", reply.text);
        assert!(reply.text.contains("Alex") && !reply.text.contains('<'));
        assert_eq!(reply.starts_at, Some(1_763_251_200_000));
        assert_eq!(reply.ends_at, Some(1_763_683_199_999));

        // A responder that was never set reads as off.
        let unset: VacationSettings = serde_json::from_value(json!({})).unwrap();
        assert_eq!(AutoReply::from(unset), AutoReply::default());

        // Saved, the text goes as plain text, and times as strings.
        let saved = serde_json::to_value(VacationSettings::from(&reply)).unwrap();
        assert_eq!(saved["startTime"], "1763251200000");
        assert!(saved.get("responseBodyHtml").is_none());
        let open_ended =
            serde_json::to_value(VacationSettings::from(&AutoReply::default())).unwrap();
        assert!(open_ended.get("startTime").is_none() && open_ended.get("endTime").is_none());
    }

    #[test]
    fn batch_quota_rejection_is_retryable_not_reauth() {
        let body = concat!(
            "--response\r\nContent-Type: application/http\r\n\r\n",
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\n\r\n",
            "{\"error\":{\"message\":\"slow down\",\"errors\":[{\"reason\":\"userRateLimitExceeded\"}]}}\r\n",
            "--response--\r\n"
        );
        assert!(matches!(
            parse_batch_response(body, "response", 1),
            Err(CoreError::RateLimited {
                kind: LimitKind::Requests,
                retry_after: None,
                ..
            })
        ));
        // A part that names its wait.
        let body = concat!(
            "--response\r\nContent-Type: application/http\r\n\r\n",
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Type: application/json\r\n\r\n",
            "{\"error\":{\"message\":\"slow down\",\"errors\":[{\"reason\":\"rateLimitExceeded\"}]}}\r\n",
            "--response--\r\n"
        );
        assert!(matches!(
            parse_batch_response(body, "response", 1),
            Err(CoreError::RateLimited {
                retry_after: Some(wait),
                ..
            }) if wait == Duration::from_secs(30)
        ));
    }

    #[test]
    fn replayed_delete_treats_missing_resource_as_success() {
        assert!(ignore_not_found(Err(CoreError::NotFound("gone".into()))).is_ok());
        assert!(matches!(
            ignore_not_found(Err(CoreError::Network("offline".into()))),
            Err(CoreError::Network(_))
        ));
    }

    #[test]
    fn metadata_parser_keeps_native_ids_labels_and_rfc_headers() {
        let resource = json!({
            "id": "msg-1",
            "threadId": "thread-1",
            "historyId": "7",
            "internalDate": "1700000000000",
            "sizeEstimate": 42,
            "labelIds": ["INBOX", "UNREAD", "Label_1"],
            "snippet": "Alice&#39;s\n  report &amp; notes",
            "payload": {
                "headers": [
                    { "name": "From", "value": "Alice <alice@example.com>" },
                    { "name": "To", "value": "Me <me@example.com>" },
                    { "name": "Subject", "value": "Native Gmail" },
                    { "name": "Message-ID", "value": "<m@example.com>" }
                ],
                "parts": [{
                    "partId": "1",
                    "mimeType": "application/pdf",
                    "filename": "report.pdf",
                    "body": { "attachmentId": "opaque", "size": 10 }
                }]
            }
        });
        let parsed = parse_resource(&resource).unwrap();
        assert_eq!(parsed.provider_id, "msg-1");
        assert_eq!(parsed.thread_id, "thread-1");
        assert_eq!(parsed.headers.subject, "Native Gmail");
        assert_eq!(parsed.headers.from.unwrap().email, "alice@example.com");
        assert!(parsed.labels.contains(&"UNREAD".into()));
        assert!(parsed.has_attachments);
        assert_eq!(parsed.snippet, "Alice's report & notes");
    }

    #[test]
    fn part_plan_distinguishes_external_text_from_file_attachments() {
        let payload = json!({
            "mimeType": "multipart/mixed",
            "parts": [
                {
                    "partId": "1",
                    "mimeType": "text/plain",
                    "filename": "",
                    "body": { "attachmentId": "large-text", "size": 100 }
                },
                {
                    "partId": "2",
                    "mimeType": "image/png",
                    "filename": "pixel.png",
                    "headers": [{ "name": "Content-Disposition", "value": "attachment" }],
                    "body": { "attachmentId": "image", "size": 200 }
                }
            ]
        });
        let mut parts = Vec::new();
        collect_part_specs(&payload, &mut parts).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0].provider_attachment_id.as_deref(),
            Some("large-text")
        );
        assert_eq!(parts[1].filename.as_deref(), Some("pixel.png"));
        assert!(!parts[1].is_inline);
    }

    #[test]
    fn arbitrary_local_colors_are_not_sent_to_gmail() {
        assert_eq!(gmail_palette_color("#4a86e8"), Some("#4a86e8"));
        assert_eq!(gmail_palette_color("#123456"), None);
    }
}

#[cfg(test)]
mod returned_receipt_tests {
    use super::tests::gmail_account;
    use super::*;

    fn receipt_resource(id: &str, labels: &[&str], full: bool) -> Value {
        let data = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let mut payload = json!({
            "mimeType": "multipart/report",
            "headers": [
                {"name": "From", "value": "Ana Ruiz <ana@example.com>"},
                {"name": "To", "value": "me@test.dev"},
                {"name": "Subject", "value": "Read: Plan"},
                {"name": "Date", "value": "Tue, 01 Sep 2026 12:30:00 +0000"},
                {"name": "Message-ID", "value": format!("<{id}@example.com>")},
                {"name": "Content-Type",
                 "value": "multipart/report; report-type=disposition-notification; boundary=b"},
            ]
        });
        if full {
            payload["parts"] = json!([
                {"partId": "0", "mimeType": "text/plain", "filename": "",
                 "body": {"size": 9, "data": data("Displayed")}},
                {"partId": "1", "mimeType": "message/disposition-notification", "filename": "",
                 "body": {"size": 120, "data": data(
                    "Final-Recipient: rfc822; ana@example.com\r\n\
                     Original-Message-ID: <plan@example.org>\r\n\
                     Disposition: manual-action/MDN-sent-manually; displayed\r\n")}},
            ]);
        }
        json!({
            "id": id, "threadId": format!("thread-{id}"),
            "labelIds": labels, "internalDate": "1788265800000",
            "sizeEstimate": 400, "snippet": "Displayed",
            "payload": payload,
        })
    }

    #[tokio::test]
    async fn new_receipts_are_read_as_they_arrive() {
        let (_dir, ctx, config) = gmail_account().await;
        let mut ordinary = receipt_resource("note", &["INBOX"], false);
        ordinary["payload"]["headers"][5]["value"] = json!("text/plain");
        let resources = [
            receipt_resource("receipt", &["INBOX", "UNREAD"], false),
            ordinary,
            // The receipt this account sent, in Sent.
            receipt_resource("answer", &["SENT"], false),
        ];
        let outcome = store_resources(
            &ctx,
            &config,
            &resources,
            None,
            Extent::Part,
            true,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        assert_eq!(outcome.receipts, vec!["receipt".to_owned()]);
        // Only once.
        let outcome = store_resources(
            &ctx,
            &config,
            &resources,
            None,
            Extent::Part,
            true,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        assert!(outcome.receipts.is_empty());
    }

    #[tokio::test]
    async fn a_hydrated_receipt_shows_on_the_sent_message() {
        let (_dir, ctx, config) = gmail_account().await;
        let sent_thread = ctx
            .db
            .write(|conn| {
                conn.execute_batch(
                    r#"INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
                           VALUES (70, 1, 'plan', 0, 1000);
                       INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                           to_json, date, is_outgoing)
                           VALUES (70, 1, 5, 'plan@example.org', 'Plan',
                                   '[{"name":"Ana Ruiz","email":"ana@example.com"}]', 1000, 1);"#,
                )?;
                Ok(70_i64)
            })
            .await
            .unwrap();
        let resource = receipt_resource("receipt", &["INBOX"], true);
        store_resources(
            &ctx,
            &config,
            std::slice::from_ref(&resource),
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let body = hydrate_parts(&api, GMAIL_API, &resource).await.unwrap();
        assert!(body.disposition_report.is_some());
        let threads = store_hydrated_body(&ctx, &config, "receipt".into(), body)
            .await
            .unwrap();
        assert!(threads.contains(&sent_thread), "{threads:?}");
        let receipts = ctx
            .db
            .read(|conn| {
                let id: i64 = conn.query_row(
                    "SELECT id FROM messages WHERE message_id = 'plan@example.org'",
                    [],
                    |row| row.get(0),
                )?;
                Ok(repo::messages::detail(conn, id)?.returned_receipts)
            })
            .await
            .unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].recipient.name.as_deref(), Some("Ana Ruiz"));
        assert_eq!(
            receipts[0].disposition,
            crate::models::Disposition::Displayed
        );
        assert_eq!(receipts[0].reported_at, 1_788_265_800_000);
    }
}

#[cfg(test)]
mod compression_tests {
    use super::tests::gmail_account;
    use super::*;
    use reqwest::header::CONTENT_ENCODING;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// `{"historyId":"7"}`, gzip-compressed.
    const GZIPPED: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 171, 86, 202, 200, 44, 46, 201, 47, 170, 244, 76, 81,
        178, 82, 50, 87, 170, 5, 0, 248, 14, 87, 32, 17, 0, 0, 0,
    ];

    /// A server that answers one request with [`GZIPPED`] as gzip-encoded
    /// JSON, keeping the request's head.
    async fn compressing_server() -> (String, Arc<Mutex<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let head = Arc::new(Mutex::new(String::new()));
        let kept = Arc::clone(&head);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                request.push_str(&line);
            }
            *kept.lock().unwrap() = request.to_ascii_lowercase();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                GZIPPED.len()
            );
            let stream = stream.get_mut();
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(GZIPPED).await.unwrap();
        });
        (origin, head)
    }

    #[tokio::test]
    async fn gmail_asks_for_compressed_responses_as_google_advises() {
        let (_dir, ctx, config) = gmail_account().await;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        let (origin, head) = compressing_server().await;
        let api = GmailApi::new(ctx, config).unwrap();
        let profile = api
            .get_json(
                &format!("{origin}/gmail/v1/users/me/profile"),
                cost::GET_PROFILE,
            )
            .await
            .unwrap();
        assert_eq!(profile["historyId"], "7");
        let head = head.lock().unwrap().clone();
        assert!(head.contains("accept-encoding: gzip"), "{head}");
        assert!(head.contains(" (gzip)\r\n"), "{head}");
    }

    /// Other clients take responses as the server sends them.
    #[tokio::test]
    async fn other_clients_leave_responses_as_sent() {
        let (origin, head) = compressing_server().await;
        let response = crate::net::tls::client_builder()
            .build()
            .unwrap()
            .get(format!("{origin}/file"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.bytes().await.unwrap().as_ref(), GZIPPED);
        assert!(!head.lock().unwrap().contains("accept-encoding"));
    }
}

#[cfg(test)]
mod search_tests {
    use super::tests::gmail_account;
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    /// A request the stand-in answered: method, target and body.
    pub(in crate::sync::gmail) type Request = (String, String, String);

    /// A stand-in for Gmail's API and batch endpoint that answers each
    /// request with `answer`'s content type and body, and keeps the requests.
    pub(super) async fn stand_in(
        answer: impl Fn(&Request) -> (String, String) + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<Request>>>) {
        stand_in_answering(move |request| {
            let (content_type, body) = answer(request);
            (200, content_type, body)
        })
        .await
    }

    /// [`stand_in`] answering with `answer`'s status too.
    pub(in crate::sync::gmail) async fn stand_in_answering(
        answer: impl Fn(&Request) -> (u16, String, String) + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<Request>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&requests);
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (requests, answer) = (Arc::clone(&kept), Arc::clone(&answer));
                tokio::spawn(async move {
                    let mut stream = BufReader::new(stream);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    let mut words = line.split_whitespace();
                    let method = words.next().unwrap_or_default().to_owned();
                    let target = words.next().unwrap_or_default().to_owned();
                    let mut length = 0;
                    loop {
                        let mut header = String::new();
                        stream.read_line(&mut header).await.unwrap();
                        if header.trim().is_empty() {
                            break;
                        }
                        if let Some((name, value)) = header.split_once(':')
                            && name.eq_ignore_ascii_case("content-length")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.unwrap();
                    let request = (method, target, String::from_utf8(body).unwrap());
                    let (status, content_type, body) = answer(&request);
                    requests.lock().unwrap().push(request);
                    let reason = StatusCode::from_u16(status)
                        .ok()
                        .and_then(|status| status.canonical_reason())
                        .unwrap_or("Status");
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream
                        .get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .unwrap();
                });
            }
        });
        (origin, requests)
    }

    /// Message `m<day>` in Gmail's metadata format, from Ana on that day in
    /// March 2020.
    fn found(id: &str) -> Value {
        let day = id.trim_start_matches('m').parse::<u32>().unwrap();
        json!({
            "id": id, "threadId": format!("thread-{id}"),
            "labelIds": ["INBOX"],
            "internalDate": (1_583_056_800_000_i64 + i64::from(day - 1) * 86_400_000).to_string(),
            "sizeEstimate": 400, "snippet": "The invoice",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Ana <ana@example.com>"},
                    {"name": "To", "value": "me@test.dev"},
                    {"name": "Subject", "value": format!("Invoice {id}")},
                    {"name": "Date", "value": format!("{day} Mar 2020 10:00:00 +0000")},
                    {"name": "Message-ID", "value": format!("<{id}@example.com>")},
                ]
            }
        })
    }

    /// Gmail's answer to a batch: each message it asked for.
    fn batch_answer(body: &str) -> (String, String) {
        let mut answer = String::new();
        for line in body.lines() {
            let Some(asked) = line.strip_prefix("GET /gmail/v1/users/me/messages/") else {
                continue;
            };
            let id = asked.split('?').next().unwrap();
            answer.push_str(&format!(
                "--answer\r\nContent-Type: application/http\r\n\r\n\
                 HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}\r\n",
                found(id)
            ));
        }
        answer.push_str("--answer--\r\n");
        ("multipart/mixed; boundary=answer".into(), answer)
    }

    /// Gmail's search goes a page at a time with its page tokens, until a
    /// page of mail not kept here is found. Only those messages are fetched,
    /// as their metadata, and kept, and the ones kept here come along.
    #[tokio::test]
    async fn a_server_search_keeps_what_gmail_finds_a_page_at_a_time() {
        let (_dir, ctx, config) = gmail_account().await;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        // m2 is kept here already.
        store_resources(
            &ctx,
            &config,
            &[found("m2")],
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        let (origin, requests) = stand_in(|(_, target, body)| {
            if target.starts_with("/batch/") {
                return batch_answer(body);
            }
            assert!(
                target.starts_with("/gmail/v1/users/me/messages?maxResults=1&q=invoice+from%3Aana"),
                "{target}"
            );
            // A message a page, newest first.
            let page = if target.ends_with("&pageToken=page-2") {
                json!({"messages": [{"id": "m2", "threadId": "thread-m2"}], "nextPageToken": "page-3"})
            } else if target.ends_with("&pageToken=page-3") {
                json!({"messages": [{"id": "m1", "threadId": "thread-m1"}]})
            } else {
                json!({"messages": [{"id": "m3", "threadId": "thread-m3"}], "nextPageToken": "page-2"})
            };
            ("application/json".into(), page.to_string())
        })
        .await;
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let (base, batch) = (
            format!("{origin}/gmail/v1/users/me"),
            format!("{origin}/batch/gmail/v1"),
        );
        let endpoints = (base.as_str(), batch.as_str());
        let tree = crate::search::parse("invoice from:ana").tree.unwrap();

        let first = search_server(
            &ctx,
            &config,
            &api,
            endpoints,
            &tree,
            &ServerSearchCursor::default(),
            1,
        )
        .await
        .unwrap();
        let next = first.next.clone().expect("Gmail had another page");
        assert_eq!(next.page_token.as_deref(), Some("page-2"));
        // m2 is kept here, so the page goes on to m1.
        let second = search_server(&ctx, &config, &api, endpoints, &tree, &next, 1)
            .await
            .unwrap();
        assert_eq!(second.next, None);

        // Only m3 and m1 were fetched, each once.
        let requests = requests.lock().unwrap().clone();
        let fetched = requests
            .iter()
            .filter(|(_, target, _)| target.starts_with("/batch/"))
            .flat_map(|(_, _, body)| {
                body.lines()
                    .filter_map(|line| line.strip_prefix("GET /gmail/v1/users/me/messages/"))
                    .map(|asked| asked.split('?').next().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(fetched, ["m3", "m1"]);

        // Each page's in Gmail's order, kept in the Inbox.
        let (first_found, second_found) = ctx
            .db
            .read(move |conn| {
                let found = |ids: &[i64]| -> Result<Vec<(String, Option<i64>)>> {
                    ids.iter()
                        .map(|id| {
                            let row = repo::messages::get_row(conn, *id)?.unwrap();
                            Ok((row.subject, row.folder_id))
                        })
                        .collect()
                };
                Ok((found(&first.message_ids)?, found(&second.message_ids)?))
            })
            .await
            .unwrap();
        let inbox = |subject: &str| (subject.to_owned(), Some(1));
        assert_eq!(first_found, [inbox("Invoice m3")]);
        assert_eq!(second_found, [inbox("Invoice m2"), inbox("Invoice m1")]);
    }

    #[tokio::test]
    async fn a_search_leaves_out_the_labels_of_hidden_folders() {
        let (_dir, ctx, _config) = gmail_account().await;
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path) VALUES
                       (6, 1, 'Health/Ana (old)'), (7, 1, 'To do'), (8, 1, 'To-do');
                     INSERT INTO gmail_labels (account_id, provider_id, name, folder_id) VALUES
                       (1, 'Label_1', 'Health/Ana (old)', 6), (1, 'Label_2', 'To do', 7),
                       (1, 'Label_3', 'To-do', 8);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let hidden = async |left_out: &'static [i64]| {
            let hidden = ctx.db.read(|conn| HiddenLabels::load(conn, 1, left_out));
            hidden.await.unwrap()
        };
        let labels = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();

        // A search of the user leaves out nothing.
        let none = hidden(&[]).await;
        assert_eq!(none.query, "");
        assert!(!none.hide(&labels(&["SPAM", "Label_1"])) && !none.hide(&labels(&[])));

        let some = hidden(&[2, 6]).await;
        assert_eq!(some.query, " -in:spam -label:health-ana--old-");
        assert!(some.hide(&labels(&["INBOX", "Label_1"])));
        assert!(!some.hide(&labels(&["INBOX", "Label_2"])) && !some.hide(&labels(&[])));

        // A search can't tell these two names apart, and agents can read one.
        let alike = hidden(&[7]).await;
        assert_eq!(alike.query, "");
        assert!(alike.hide(&labels(&["Label_2"])) && !alike.hide(&labels(&["Label_3"])));

        // Archive has no label, and every message is in All Mail (4).
        let archive = hidden(&[3, 4]).await;
        assert_eq!(
            archive.query,
            " (in:inbox OR in:sent OR in:drafts OR in:trash OR in:spam)"
        );
        assert!(archive.hide(&labels(&["Label_1"])) && !archive.hide(&labels(&["INBOX"])));
    }

    /// Gmail can't be asked by name to leave out a label without a letter. Its
    /// matches use up no page, so an agent can't tell that there are any.
    #[tokio::test]
    async fn hidden_mail_that_gmail_finds_uses_up_no_page() {
        let (_dir, ctx, config) = gmail_account().await;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path) VALUES (6, 1, '🔒');
                     INSERT INTO gmail_labels (account_id, provider_id, name, folder_id)
                       VALUES (1, 'Label_1', '🔒', 6);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        // m30 to m3 have the label. Only "invoice" finds m2 and m1 too.
        let (origin, requests) = stand_in(|(_, target, body)| {
            if target.starts_with("/batch/") {
                let (content_type, mut answer) = batch_answer(body);
                for day in 3..=30 {
                    let plain = found(&format!("m{day}"));
                    let mut labeled = plain.clone();
                    labeled["labelIds"] = json!(["INBOX", "Label_1"]);
                    answer = answer.replace(&plain.to_string(), &labeled.to_string());
                }
                return (content_type, answer);
            }
            let url = url::Url::parse(&format!("http://gmail.example{target}")).unwrap();
            let asked = |name: &str| {
                let mut pairs = url.query_pairs();
                pairs.find_map(|(key, value)| (key == name).then(|| value.into_owned()))
            };
            let oldest = match asked("q").unwrap().as_str() {
                "invoice -in:spam" => 1,
                "secret -in:spam" => 3,
                query => panic!("{query}"),
            };
            let matches = match asked("labelIds").as_deref() {
                None => (oldest..=30).rev().collect::<Vec<_>>(),
                Some("Label_1") => (3..=30).rev().collect(),
                Some("SPAM") => Vec::new(),
                Some(label) => panic!("{label}"),
            };
            // Gmail can give fewer ids than asked for.
            let size = asked("maxResults")
                .unwrap()
                .parse::<usize>()
                .unwrap()
                .min(20);
            let start = asked("pageToken").map_or(0, |token| token.parse::<usize>().unwrap());
            let end = matches.len().min(start + size);
            let ids = matches[start..end]
                .iter()
                .map(|day| json!({"id": format!("m{day}")}));
            let mut page = json!({"messages": ids.collect::<Vec<_>>()});
            if end < matches.len() {
                page["nextPageToken"] = json!(end.to_string());
            }
            ("application/json".into(), page.to_string())
        })
        .await;
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let (base, batch) = (
            format!("{origin}/gmail/v1/users/me"),
            format!("{origin}/batch/gmail/v1"),
        );
        let cursor = ServerSearchCursor {
            left_out: vec![2, 6],
            ..ServerSearchCursor::default()
        };
        let search = async |query: &str| {
            let tree = crate::search::parse(query).tree.unwrap();
            let endpoints = (base.as_str(), batch.as_str());
            search_server(&ctx, &config, &api, endpoints, &tree, &cursor, 2)
                .await
                .unwrap()
        };

        // As for words that nothing has.
        let secret = search("secret").await;
        assert!(secret.message_ids.is_empty() && secret.next.is_none());
        let invoices = search("invoice").await;
        assert_eq!(invoices.message_ids.len(), 2);
        assert_eq!(invoices.next, None);
        let stored = ctx.db.read(|conn| {
            let mut stored = conn.prepare("SELECT gm_msgid FROM messages ORDER BY gm_msgid")?;
            let stored = stored.query_map([], |row| row.get(0))?;
            Ok(stored.collect::<rusqlite::Result<Vec<String>>>()?)
        });
        assert_eq!(stored.await.unwrap(), ["m1", "m2"]);
        // The metadata of one page told of the label, once for each search.
        let requests = requests.lock().unwrap();
        let fetched = requests
            .iter()
            .flat_map(|(_, _, body)| body.lines())
            .filter(|line| line.starts_with("GET /gmail/v1/users/me/messages/"))
            .count();
        assert_eq!(fetched, 2 + 2 + 2);
    }

    /// Does the commands of the account's reader with Gmail at `origin`. The
    /// reader itself asks only Google's own addresses.
    async fn read_from(
        origin: String,
        ctx: SyncCtx,
        config: AccountConfig,
        mut commands: mpsc::Receiver<PriorityFetchCmd>,
    ) {
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let base = format!("{origin}/gmail/v1/users/me");
        let batch = format!("{origin}/batch/gmail/v1");
        let (ctx, config, api, base) = (&ctx, &config, &api, base.as_str());
        while let Some(command) = commands.recv().await {
            match command {
                PriorityFetchCmd::Search {
                    tree,
                    cursor,
                    limit,
                    complete,
                } => {
                    let endpoints = (base, batch.as_str());
                    let found =
                        search_server(ctx, config, api, endpoints, &tree, &cursor, limit).await;
                    let _ = complete.send(found.map_err(|error| error.to_string()));
                }
                PriorityFetchCmd::Body(message_id) => {
                    read_bodies(ctx, config.id, vec![message_id], |thread_id| async move {
                        hydrate_thread_at(ctx, config, api, base, &thread_id).await
                    })
                    .await;
                }
                PriorityFetchCmd::Attachment { .. } => panic!("no file was asked for"),
            }
        }
    }

    /// What an agent does for mail that is only in the Gmail account: it
    /// searches here, searches Gmail page by page, and reads what that found.
    /// Mail with a label that the user hides from agents stays out, also when
    /// the user hides it between two pages.
    #[tokio::test]
    async fn an_agent_finds_and_reads_mail_that_is_only_in_the_gmail_account() {
        use crate::accounts::credentials::DevelopmentFileCredentialStore;
        use crate::agent_server_search::{AccountProgress, AgentServerPage};

        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            dir.path().join("credentials.json"),
        ));
        let core = crate::Core::start_mail_ui_with_credentials(
            crate::config::Paths::for_tests(dir.path()),
            credentials,
        )
        .await
        .unwrap();
        let ctx = core.sync_ctx();
        let config = super::tests::add_gmail_account(&ctx).await;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        ctx.db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path) VALUES (6, 1, 'Private');
                     INSERT INTO gmail_labels (account_id, provider_id, name, folder_id)
                       VALUES (1, 'Label_1', 'Private', 6);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        // m2 has the label Private too, and m1 is in the archive.
        let labeled = |id: &str| {
            let mut message = found(id);
            message["labelIds"] = match id {
                "m1" => json!([]),
                "m2" => json!(["INBOX", "Label_1"]),
                _ => json!(["INBOX"]),
            };
            message
        };
        let (origin, requests) = stand_in(move |(_, target, body)| {
            if target.starts_with("/batch/") {
                let (content_type, mut answer) = batch_answer(body);
                for id in ["m1", "m2", "m3"] {
                    answer = answer.replace(&found(id).to_string(), &labeled(id).to_string());
                }
                return (content_type, answer);
            }
            let answer =
                if let Some(thread) = target.strip_prefix("/gmail/v1/users/me/threads/thread-") {
                    let id = thread.strip_suffix("?format=full").unwrap();
                    let mut message = labeled(id);
                    message["payload"]["body"] = json!({
                        "size": 14, "data": URL_SAFE_NO_PAD.encode("Pay by Friday."),
                    });
                    json!({"id": format!("thread-{id}"), "messages": [message]})
                } else {
                    assert!(
                        target.starts_with("/gmail/v1/users/me/messages?"),
                        "{target}"
                    );
                    let ids = ["m3", "m2", "m1"]
                        .map(|id| json!({"id": id, "threadId": format!("thread-{id}")}));
                    json!({ "messages": ids })
                };
            ("application/json".into(), answer.to_string())
        })
        .await;
        let (tx, _told) = mpsc::channel(8);
        let (body_tx, commands) = mpsc::channel(4);
        let reader = tokio::spawn(read_from(origin, ctx.clone(), config.clone(), commands));
        core.handles.write().await.insert(
            config.id,
            crate::sync::engine::AccountHandle::for_test_workers(config.id, tx, body_tx, reader),
        );

        // The user hides Spam (2) and Private (6) from agents.
        let readable = vec![1, 3, 4, 5];
        let here = async || {
            let page = core
                .search_messages_in_folders(
                    "invoice".into(),
                    readable.clone(),
                    readable.clone(),
                    None,
                    20,
                )
                .await
                .unwrap();
            let messages = page.messages.into_iter();
            messages.map(|message| message.subject).collect::<Vec<_>>()
        };
        let search = async |last: Option<AgentServerPage>, readable: &[i64]| {
            let accounts = match last {
                Some(page) => page.next.unwrap(),
                None => vec![(config.id, AccountProgress::default())],
            };
            let page = core
                .agent_search_servers("invoice", accounts, readable.to_vec(), 1)
                .await
                .unwrap();
            assert!(page.problems.is_empty(), "{:?}", page.problems);
            page
        };
        let subjects = |page: &AgentServerPage| {
            let messages = page.messages.iter();
            messages
                .map(|message| message.subject.clone())
                .collect::<Vec<_>>()
        };

        assert!(here().await.is_empty());
        let first = search(None, &readable).await;
        assert_eq!(subjects(&first), ["Invoice m3"]);
        let message_id = first.messages[0].id;
        let second = search(Some(first), &readable).await;
        assert_eq!(subjects(&second), ["Invoice m1"]);
        assert!(second.next.is_none());
        assert_eq!(here().await, ["Invoice m3", "Invoice m1"]);
        let asked = requests.lock().unwrap()[0].1.clone();
        assert!(
            asked.ends_with("&q=in%3Aanywhere+invoice+-in%3Aspam+-label%3Aprivate"),
            "{asked}"
        );
        // This Gmail gave m2 for all that. It isn't kept here either.
        let kept = async |id: &'static str| {
            let row = ctx.db.read(|conn| repo::messages::by_gm_msgid(conn, 1, id));
            row.await.unwrap().is_some()
        };
        assert!(kept("m1").await && kept("m3").await);
        assert!(!kept("m2").await);

        // The first read starts the download of the text, and a later one has
        // it.
        let opened = core.stored_message(message_id).await.unwrap();
        assert!(opened.text_body.is_none());
        let text = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let read = core.stored_message(message_id).await.unwrap();
                assert!(read.body_failure.is_none(), "{:?}", read.body_failure);
                if read.body_state == "cached" {
                    break read.text_body.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the text never came");
        assert_eq!(text.trim(), "Pay by Friday.");

        // Agents can read Private until the user hides it after a page.
        let first = search(None, &[1, 3, 4, 5, 6]).await;
        assert_eq!(subjects(&first), ["Invoice m3"]);
        assert!(first.next.is_some());
        assert!(kept("m2").await);
        let second = search(Some(first), &readable).await;
        assert_eq!(subjects(&second), ["Invoice m1"]);
        assert!(second.next.is_none());
    }
}

#[cfg(test)]
mod catch_up_tests {
    use super::search_tests::stand_in_answering;
    use super::tests::gmail_account;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// Gmail account 1, signed in, caught up to history 100.
    async fn caught_up_account() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
        let (dir, ctx, mut config) = gmail_account().await;
        config.settings.mail_history = MailHistory::All;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        ctx.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO gmail_sync_state
                       (account_id, history_id, generation, backfill_done, updated_at)
                     VALUES (1, '100', 1, 1, 0)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        (dir, ctx, config)
    }

    /// Conversation `thread` in Gmail's metadata format: one message,
    /// `m-<thread>`.
    fn conversation(thread: &str) -> Value {
        json!({
            "id": thread,
            "messages": [{
                "id": format!("m-{thread}"), "threadId": thread,
                "labelIds": ["INBOX"], "internalDate": "1583056800000",
                "sizeEstimate": 400, "snippet": "Hello",
                "payload": {
                    "mimeType": "text/plain",
                    "headers": [
                        {"name": "From", "value": "Ana <ana@example.com>"},
                        {"name": "Subject", "value": format!("About {thread}")},
                        {"name": "Message-ID", "value": format!("<{thread}@example.com>")},
                    ]
                }
            }]
        })
    }

    /// A mailbox on Gmail, as a full sync reads it.
    #[derive(Default)]
    struct Remote {
        /// The conversations its list gives, by page.
        pages: Vec<Vec<String>>,
        /// Those that it has, whether they are in its list or not.
        has: HashSet<String>,
        /// The answer to a batch that asks for one of them, once.
        fails: Option<(String, u16)>,
        /// Refused each time a batch asks for it.
        refuses: Option<String>,
        /// From a batch that asks for this one on, the whole account is.
        turns_away: Option<String>,
        turned_away: bool,
        /// A batch gets its first message twice, and its last one not at all.
        repeats: bool,
        /// Came in since the history was last asked for.
        arrived: Vec<String>,
        history_expired: bool,
        /// The user changes how much mail to keep, through this connection,
        /// while the history is asked for.
        resets: Option<rusqlite::Connection>,
        /// What each batch and each conversation read asked for, and the
        /// messages changed.
        asked: Vec<Vec<String>>,
    }

    impl Remote {
        /// A mailbox that has `threads`, all on one page of its list.
        fn with(threads: &[&str]) -> Self {
            Self {
                pages: vec![threads.iter().map(|thread| thread.to_string()).collect()],
                has: threads.iter().map(|thread| thread.to_string()).collect(),
                ..Self::default()
            }
        }

        fn answer(&mut self, target: &str, body: &str) -> (u16, String, String) {
            let coded =
                |code: u16, body: Value| (code, "application/json".into(), body.to_string());
            let answer = |body: Value| coded(200, body);
            let threads = body
                .lines()
                .filter_map(|line| line.strip_prefix("GET /gmail/v1/users/me/messages/m-"))
                .map(|asked| asked.split('?').next().unwrap().to_owned())
                .collect::<Vec<_>>();
            if self
                .turns_away
                .as_ref()
                .is_some_and(|thread| threads.contains(thread))
            {
                self.turned_away = true;
            }
            if self.turned_away {
                let message = "The domain administrators have disabled Gmail apps.";
                let error = json!({"code": 403, "message": message,
                    "errors": [{"reason": DOMAIN_POLICY}]});
                return coded(403, json!({"error": error}));
            }
            if target.ends_with("/profile") {
                return answer(json!({"historyId": "200"}));
            }
            if target.contains("/drafts?") {
                return answer(json!({}));
            }
            if target.contains("/history?") {
                if let Some(conn) = self.resets.take() {
                    repo::gmail::expire_history(&conn, 1).unwrap();
                }
                if self.history_expired {
                    return coded(404, json!({"error": {"code": 404, "message": "Not Found"}}));
                }
                self.has.extend(self.arrived.iter().cloned());
                let history = self.arrived.drain(..).map(|thread| {
                    let message = json!({"id": format!("m-{thread}"), "threadId": thread});
                    json!({"messagesAdded": [{"message": message}]})
                });
                let history = history.collect::<Vec<_>>();
                return answer(json!({"historyId": "300", "history": history}));
            }
            if let Some(message) = target.strip_suffix("/modify") {
                let message = message.rsplit('/').next().unwrap();
                self.asked.push(vec![format!("modify {message}")]);
                return answer(json!({}));
            }
            if let Some((_, thread)) = target.split_once("/threads/") {
                let thread = thread.split('?').next().unwrap().to_owned();
                let read = conversation(&thread);
                self.asked.push(vec![thread]);
                return answer(read);
            }
            if target.contains("/messages?") {
                let page = target
                    .split_once("&pageToken=")
                    .map_or(0, |(_, page)| page.parse::<usize>().unwrap());
                let mut listed = json!({});
                if !self.pages[page].is_empty() {
                    listed["messages"] = self.pages[page]
                        .iter()
                        .map(|thread| json!({"id": format!("m-{thread}"), "threadId": thread}))
                        .collect();
                }
                if page + 1 < self.pages.len() {
                    listed["nextPageToken"] = (page + 1).to_string().into();
                }
                return answer(listed);
            }
            assert!(target.starts_with("/batch/"), "{target}");
            self.asked.push(threads.clone());
            if let Some((_, status)) = self.fails.take_if(|(thread, _)| threads.contains(thread)) {
                let error = json!({"code": status, "message": "Backend Error"});
                return coded(status, json!({"error": error}));
            }
            let mut parts = String::new();
            for (at, thread) in threads.iter().enumerate() {
                let last = at > 0 && at + 1 == threads.len();
                let thread = if self.repeats && last {
                    &threads[0]
                } else {
                    thread
                };
                let (status, body) = if self.refuses.as_ref() == Some(thread) {
                    let error = json!({"code": 400, "message": "Invalid id value"});
                    ("400 Bad Request", json!({"error": error}).to_string())
                } else if self.has.contains(thread) {
                    ("200 OK", conversation(thread)["messages"][0].to_string())
                } else {
                    ("404 Not Found", json!({"error": {"code": 404}}).to_string())
                };
                parts.push_str(&format!(
                    "--answer\r\nContent-Type: application/http\r\n\r\n\
                     HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\r\n{body}\r\n"
                ));
            }
            parts.push_str("--answer--\r\n");
            (200, "multipart/mixed; boundary=answer".into(), parts)
        }
    }

    /// An account that syncs with a mailbox on Gmail.
    struct FullSync {
        _dir: tempfile::TempDir,
        ctx: SyncCtx,
        config: AccountConfig,
        origin: String,
        remote: Arc<Mutex<Remote>>,
    }

    impl FullSync {
        /// An account that has `threads` from a full sync before.
        async fn after(threads: &[&str]) -> Self {
            let (dir, ctx, config) = caught_up_account().await;
            let remote = Arc::new(Mutex::new(Remote::with(threads)));
            let gmail = remote.clone();
            let (origin, _requests) = stand_in_answering(move |(_, target, body)| {
                gmail.lock().unwrap().answer(target, body)
            })
            .await;
            let sync = Self {
                _dir: dir,
                ctx,
                config,
                origin,
                remote,
            };
            sync.expire().await;
            assert_eq!(sync.pass().await.unwrap(), Reached::End);
            assert_eq!(sync.here().await, threads);
            sync
        }

        /// The device was away for longer than Gmail's history reaches.
        async fn expire(&self) {
            self.ctx
                .db
                .write(|conn| repo::gmail::expire_history(conn, 1))
                .await
                .unwrap();
        }

        async fn pass(&self) -> Result<Reached> {
            let (_send_tx, mut send_rx) = mpsc::channel(1);
            self.pass_woken(&mut send_rx).await
        }

        /// A pass that `send_rx` tells of what the user does here.
        async fn pass_woken(&self, send_rx: &mut mpsc::Receiver<()>) -> Result<Reached> {
            let base = format!("{}/gmail/v1/users/me", self.origin);
            let batch = format!("{}/batch/gmail/v1", self.origin);
            let api = GmailApi::new(self.ctx.clone(), self.config.clone()).unwrap();
            sync_once(
                &self.ctx,
                &self.config,
                &api,
                (&base, &batch),
                send_rx,
                MailHistory::All,
                0,
                now_ms(),
            )
            .await
        }

        /// The conversations that are here.
        async fn here(&self) -> Vec<String> {
            let ids = self.ctx.db.read(|conn| {
                Ok(conn
                    .prepare("SELECT substr(gm_msgid, 3) FROM messages ORDER BY gm_msgid")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            });
            ids.await.unwrap()
        }

        fn remote(&self) -> std::sync::MutexGuard<'_, Remote> {
            self.remote.lock().unwrap()
        }
    }

    /// Mail deleted on Gmail while this device was away for longer than
    /// Gmail's history reaches goes here too, with the full sync that follows
    /// (#1648).
    #[tokio::test]
    async fn a_full_sync_after_a_long_break_takes_away_what_gmail_no_longer_has() {
        let sync = FullSync::after(&["deleted", "kept"]).await;
        // More than once, as each time its number starts over.
        for threads in [["kept", "new"].as_slice(), &["new"]] {
            sync.expire().await;
            *sync.remote() = Remote::with(threads);
            assert_eq!(sync.pass().await.unwrap(), Reached::End);
            assert_eq!(sync.here().await, threads);
        }
    }

    /// Gmail's list can leave out mail that is still there. The mail stays,
    /// and the next full sync counts it as found (#1648).
    #[tokio::test]
    async fn mail_that_gmails_list_leaves_out_stays() {
        let sync = FullSync::after(&["deleted", "kept", "left-out"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["kept", "left-out"]);
        sync.remote().pages = vec![vec!["kept".into()]];
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["kept", "left-out"]);
        assert_eq!(
            sync.remote().asked,
            [vec!["kept"], vec!["deleted", "left-out"]]
        );
        let numbers = sync.ctx.db.read(|conn| {
            let sql = "SELECT COUNT(DISTINCT gmail_sync_generation) FROM messages";
            Ok(conn.query_row(sql, [], |row| row.get::<_, i64>(0))?)
        });
        assert_eq!(numbers.await.unwrap(), 1);

        // Nor does an empty list say that the mailbox is empty.
        sync.expire().await;
        sync.remote().pages = vec![Vec::new()];
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["kept", "left-out"]);
    }

    /// A full sync that is cut off takes nothing away, whether it reads on or
    /// starts again, until it is through the list (#1648).
    #[tokio::test]
    async fn a_full_sync_that_is_cut_off_and_starts_again_loses_nothing() {
        let sync = FullSync::after(&["a", "b", "deleted"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["a", "b"]);
        sync.remote().pages = vec![vec!["a".into()], vec!["b".into()]];
        sync.remote().fails = Some(("b".into(), 500));
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        sync.pass().await.expect_err("Gmail failed");
        assert_eq!(sync.here().await, ["a", "b", "deleted"]);

        // It starts again with another number, from the first page.
        sync.expire().await;
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        assert_eq!(sync.here().await, ["a", "b", "deleted"]);
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["a", "b"]);
    }

    /// Gmail is asked for the mail its list lacks a batch at a time. When it
    /// fails or asks to wait partway, the mail it didn't answer for stays, and
    /// the next pass asks only for that (#1648).
    #[tokio::test]
    async fn mail_goes_only_once_gmail_answered_for_it() {
        let threads = (10..35).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        for status in [500, 429] {
            let sync = FullSync::after(&threads).await;
            sync.expire().await;
            *sync.remote() = Remote::with(&["t10"]);
            sync.remote().fails = Some((threads[15].into(), status));
            let error = sync.pass().await.expect_err("Gmail didn't answer");
            assert_eq!(
                matches!(error, CoreError::RateLimited { .. }),
                status == 429,
                "{error}"
            );
            let mut left = vec!["t10"];
            left.extend(&threads[11..]);
            assert_eq!(sync.here().await, left, "{status}");

            sync.remote().asked.clear();
            assert_eq!(sync.pass().await.unwrap(), Reached::End);
            assert_eq!(sync.here().await, ["t10"]);
            assert_eq!(
                sync.remote().asked,
                [&["t10"][..], &threads[11..21], &threads[21..]]
            );
        }
    }

    /// A message that Gmail refuses to tell of stays, and the full sync ends
    /// without it. Those asked for together with it go all the same (#1648).
    #[tokio::test]
    async fn a_message_gmail_refuses_to_tell_of_keeps_no_other_here() {
        let sync = FullSync::after(&["a", "b", "c", "d"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["d"]);
        sync.remote().refuses = Some("b".into());
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["b", "d"]);
        assert_eq!(
            sync.remote().asked,
            [
                vec!["d"],
                vec!["a", "b", "c"],
                vec!["a"],
                vec!["b"],
                vec!["c"]
            ]
        );
    }

    /// When Gmail refuses the whole account partway, as when its domain's
    /// policy turns the app away, the full sync isn't through (#1648).
    #[tokio::test]
    async fn a_refusal_of_the_whole_account_does_not_end_the_full_sync() {
        let threads = (10..35).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        let sync = FullSync::after(&threads).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["t10"]);
        sync.remote().turns_away = Some(threads[15].into());
        let error = sync.pass().await.expect_err("Gmail refused the account");
        assert!(matches!(error, CoreError::Other(_)), "{error}");
        let mut left = vec!["t10"];
        left.extend(&threads[11..]);
        assert_eq!(sync.here().await, left);

        *sync.remote() = Remote::with(&["t10"]);
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["t10"]);
    }

    /// Only a message that Gmail says it doesn't have goes, not one that its
    /// answer leaves out (#1648).
    #[tokio::test]
    async fn an_answer_that_leaves_a_message_out_takes_nothing_away() {
        let sync = FullSync::after(&["a", "b", "deleted"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["a", "b"]);
        sync.remote().pages = vec![Vec::new()];
        sync.remote().repeats = true;
        let error = sync.pass().await.expect_err("the answer isn't whole");
        assert!(matches!(error, CoreError::Network(_)), "{error}");
        assert_eq!(sync.here().await, ["a", "b", "deleted"]);

        sync.remote().repeats = false;
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["a", "b"]);
    }

    impl FullSync {
        /// A pass that asks for more mail than what is left of the minute's
        /// quota allows. Its wait for room is skipped, once it has asked for
        /// the first ten.
        async fn pass_with_a_wait(&self) -> Result<Reached> {
            let api = GmailApi::new(self.ctx.clone(), self.config.clone()).unwrap();
            // Room for a page with one message and ten others.
            let list = cost::GET_PROFILE + cost::MESSAGES_LIST + cost::MESSAGES_GET;
            let room = list + METADATA_BATCH_COST * 3 / 2;
            while api.short_of_room(room).is_none() {
                api.spend(1);
            }
            self.remote().asked.clear();
            let mut events = self.ctx.bus.subscribe();
            let skip = async {
                // The pass shows what it changed right before it waits.
                loop {
                    let event = events.recv().await.unwrap();
                    let first_ten_asked = self.remote().asked.len() == 2;
                    if first_ten_asked && matches!(event, CoreEvent::MailUpdated { .. }) {
                        break;
                    }
                }
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(61)).await;
                tokio::time::resume();
            };
            tokio::join!(self.pass(), skip).0
        }

        /// A pass in which each answer of those noted takes 25 seconds.
        async fn slow_pass(&self) -> Result<Reached> {
            let slow = async {
                let mut answered = 0;
                loop {
                    let asked = self.remote().asked.len();
                    if asked > answered {
                        answered = asked;
                        tokio::time::pause();
                        tokio::time::advance(Duration::from_secs(25)).await;
                        tokio::time::resume();
                    }
                    tokio::task::yield_now().await;
                }
            };
            tokio::select! {
                reached = self.pass() => reached,
                () = slow => unreachable!("it goes on for as long as the pass"),
            }
        }
    }

    /// New mail doesn't wait until Gmail was asked for a lot of old mail, which
    /// takes longer than a minute (#1648).
    #[tokio::test]
    async fn new_mail_comes_in_while_gmail_is_asked_for_the_old() {
        let threads = (10..35).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        let sync = FullSync::after(&threads).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["t10"]);
        sync.remote().arrived = vec!["new".into()];
        assert_eq!(sync.pass_with_a_wait().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["new", "t10"]);
        assert_eq!(
            sync.remote().asked,
            [
                &["t10"][..],
                &threads[1..11],
                &["new"],
                &threads[11..21],
                &threads[21..]
            ]
        );
    }

    /// New mail that came in while the full sync read its pages is here at its
    /// end, not at the next check. The account has all of its mail then.
    #[tokio::test]
    async fn a_full_sync_ends_with_the_mail_that_came_in_meanwhile() {
        let sync = FullSync::after(&["a", "b"]).await;
        sync.expire().await;
        let noted = sync.ctx.db.write(|conn| {
            conn.execute("UPDATE accounts SET caught_up_at = NULL", [])?;
            Ok(())
        });
        noted.await.unwrap();
        *sync.remote() = Remote::with(&["a", "b"]);
        sync.remote().pages = vec![vec!["a".into()], vec!["b".into()]];
        sync.remote().arrived = vec!["new".into()];
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        let caught_up = || sync.ctx.db.read(|conn| repo::accounts::caught_up(conn));
        assert!(caught_up().await.unwrap().is_empty());
        assert_eq!(sync.here().await, ["a", "b"]);

        let before = now_ms();
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["a", "b", "new"]);
        assert!(caught_up().await.unwrap()[&1] >= before);
    }

    /// A full sync of a large mailbox takes hours, and is cut short whenever
    /// the app closes. New mail doesn't wait for its last page. The account
    /// hasn't caught up before that, or rules would take mail that a later
    /// page finds for history.
    #[tokio::test]
    async fn new_mail_comes_in_between_the_pages_of_a_full_sync() {
        let sync = FullSync::after(&["a", "b", "c"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["a", "b", "c"]);
        sync.remote().pages = ["a", "b", "c"].map(|thread| vec![thread.into()]).into();
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        let caught_up = || sync.ctx.db.read(|conn| repo::accounts::caught_up(conn));
        let before = caught_up().await.unwrap();

        sync.remote().arrived = vec!["new".into()];
        sync.remote().asked.clear();
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        assert_eq!(sync.here().await, ["a", "b", "c", "new"]);
        assert_eq!(sync.remote().asked, [["new"], ["b"]]);
        assert_eq!(caught_up().await.unwrap(), before);

        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["a", "b", "c", "new"]);
        assert!(caught_up().await.unwrap()[&1] > before[&1]);
    }

    /// The next page waits for its room in the minute's quota after new mail.
    /// What the user does here meanwhile doesn't.
    #[tokio::test]
    async fn what_the_user_does_goes_out_while_a_page_waits_for_room() {
        let sync = FullSync::after(&["a", "b"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["a", "b"]);
        sync.remote().pages = vec![vec!["a".into()], vec!["b".into()]];
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);

        // Room for the new conversation, not for a page.
        let api = GmailApi::new(sync.ctx.clone(), sync.config.clone()).unwrap();
        api.spend(cost::CHANGES_MINUTE - FULL_PAGE_COST);
        sync.remote().arrived = vec!["new".into()];
        sync.remote().asked.clear();
        let asked = async |count: usize| {
            while sync.remote().asked.len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let (send_tx, mut send_rx) = mpsc::channel(1);
        let user = async {
            asked(1).await;
            // The pass gets to its wait.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let star = sync.ctx.db.write(|conn| {
                let thread = repo::threads::by_gm_thrid(conn, 1, "a")?.unwrap();
                crate::apply_thread_action(
                    conn,
                    thread,
                    None,
                    crate::models::ActionKind::Star,
                    None,
                )
            });
            star.await.unwrap();
            send_tx.try_send(()).unwrap();
            let went_out = tokio::time::timeout(Duration::from_secs(20), asked(2)).await;
            assert!(went_out.is_ok(), "it waited for the page's room");
            assert_eq!(sync.remote().asked, [["new"], ["modify m-a"]]);
            // Its answer is in too, or the minute would run out on it.
            let waiting = async || {
                let left = sync.ctx.db.read(|conn| {
                    let left = "SELECT COUNT(*) FROM pending_actions WHERE state != 'done'";
                    Ok(conn.query_row(left, [], |row| row.get::<_, i64>(0))?)
                });
                left.await.unwrap()
            };
            let answered = async {
                while waiting().await > 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let answered = tokio::time::timeout(Duration::from_secs(20), answered).await;
            assert!(answered.is_ok(), "the answer didn't come");
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(61)).await;
            tokio::time::resume();
        };
        let (reached, ()) = tokio::join!(sync.pass_woken(&mut send_rx), user);
        assert_eq!(reached.unwrap(), Reached::End);
        assert_eq!(sync.remote().asked[2], ["b"]);
    }

    /// A label is deleted between two pages of a full sync, while a move to it
    /// waits. Its mail is back in the Inbox before the next page, and doesn't
    /// wait for the page that lists it.
    #[tokio::test]
    async fn mail_of_a_deleted_label_is_read_between_the_pages_of_a_full_sync() {
        let sync = FullSync::after(&["a", "b", "moved"]).await;
        let list = async |labels: &[(&str, &str)]| {
            let labels = labels.iter().map(|(id, name)| GmailLabel {
                id: (*id).into(),
                name: (*name).into(),
                kind: if id == name { "system" } else { "user" }.into(),
                background_color: None,
                text_color: None,
                list_visibility: LabelListVisibility::Show,
            });
            store_labels(&sync.ctx, 1, labels.collect()).await.unwrap();
        };
        let system = [("INBOX", "INBOX"), ("SENT", "SENT"), ("SPAM", "SPAM")];
        list(&[&system[..], &[("Label_1", "Work")]].concat()).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["a", "b", "moved"]);
        sync.remote().pages = ["a", "b", "moved"].map(|thread| vec![thread.into()]).into();
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);

        let moved = sync.ctx.db.write(|conn| {
            let work = "SELECT folder_id FROM gmail_labels WHERE provider_id = 'Label_1'";
            let params = crate::models::ActionParams {
                target_folder_id: Some(conn.query_row(work, [], |row| row.get(0))?),
                ..Default::default()
            };
            let thread = repo::threads::by_gm_thrid(conn, 1, "moved")?.unwrap();
            let kind = crate::models::ActionKind::Move;
            crate::apply_thread_action(conn, thread, None, kind, Some(&params))
        });
        moved.await.unwrap();
        list(&system).await;
        let home = || {
            sync.ctx.db.read(|conn| {
                let home = "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                            WHERE m.gm_msgid = 'm-moved'";
                Ok(conn.query_row(home, [], |row| row.get::<_, String>(0))?)
            })
        };
        assert_eq!(home().await.unwrap(), roles::ALL);
        sync.remote().asked.clear();
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        assert_eq!(sync.remote().asked, [["moved"], ["b"]]);
        assert_eq!(home().await.unwrap(), roles::INBOX);
    }

    /// When the history expires between two pages, the full sync starts again
    /// from the first one.
    #[tokio::test]
    async fn a_history_that_expires_between_pages_starts_the_full_sync_again() {
        let sync = FullSync::after(&["a", "b"]).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["a", "b"]);
        sync.remote().pages = vec![vec!["a".into()], vec!["b".into()]];
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);

        sync.remote().history_expired = true;
        sync.remote().asked.clear();
        assert_eq!(sync.pass().await.unwrap(), Reached::OlderMail);
        assert_eq!(sync.remote().asked, [["a"]]);

        sync.remote().history_expired = false;
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["a", "b"]);
    }

    /// When the history expires while Gmail is asked for old mail, the full
    /// sync starts again and loses nothing (#1648).
    #[tokio::test]
    async fn a_history_that_expires_meanwhile_starts_the_full_sync_again() {
        let threads = (10..35).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        let sync = FullSync::after(&threads).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["t10"]);
        sync.remote().history_expired = true;
        assert_eq!(sync.pass_with_a_wait().await.unwrap(), Reached::OlderMail);
        let mut left = vec!["t10"];
        left.extend(&threads[11..]);
        assert_eq!(sync.here().await, left);
        let state = sync.ctx.db.read(|conn| repo::gmail::state(conn, 1));
        let state = state.await.unwrap();
        assert_eq!((state.backfill_done, state.history_id), (false, None));

        sync.remote().history_expired = false;
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["t10"]);
    }

    /// The user changes how much mail to keep while Gmail is asked for old
    /// mail and the history is read. The full sync for it still comes (#1648).
    #[tokio::test]
    async fn a_change_of_how_much_mail_to_keep_starts_the_full_sync_again() {
        let threads = (10..35).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        let sync = FullSync::after(&threads).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["t10"]);
        let path = sync._dir.path().join("mail.db");
        sync.remote().resets = Some(rusqlite::Connection::open(path).unwrap());
        assert_eq!(sync.pass_with_a_wait().await.unwrap(), Reached::OlderMail);
        assert!(sync.remote().resets.is_none(), "the user changed it");

        *sync.remote() = Remote::with(&["older", "t10"]);
        assert_eq!(sync.pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["older", "t10"]);
    }

    /// The full sync before doesn't ask for all of the old mail first, which
    /// can take an hour (#1648).
    #[tokio::test]
    async fn a_change_of_how_much_mail_to_keep_ends_the_full_sync_before() {
        let threads = (10..85).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        let sync = FullSync::after(&threads).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["t10"]);
        let path = sync._dir.path().join("mail.db");
        sync.remote().resets = Some(rusqlite::Connection::open(path).unwrap());
        assert_eq!(sync.slow_pass().await.unwrap(), Reached::OlderMail);
        // The history is read after three batches, and three more take until
        // it is due again.
        let mut left = vec!["t10"];
        left.extend(&threads[61..]);
        assert_eq!(sync.here().await, left);
    }

    /// Over a slow connection there is always room for the next ten. New mail
    /// and what the user does here don't wait for the last of them (#1648).
    #[tokio::test]
    async fn new_mail_comes_in_over_a_slow_connection_too() {
        let threads = (10..45).map(|n| format!("t{n}")).collect::<Vec<_>>();
        let threads = threads.iter().map(String::as_str).collect::<Vec<_>>();
        let sync = FullSync::after(&threads).await;
        sync.expire().await;
        *sync.remote() = Remote::with(&["t10"]);
        sync.remote().arrived = vec!["new".into()];
        let star = sync.ctx.db.write(|conn| {
            let thread = repo::threads::by_gm_thrid(conn, 1, "t10")?.unwrap();
            crate::apply_thread_action(conn, thread, None, crate::models::ActionKind::Star, None)
        });
        star.await.unwrap();
        assert_eq!(sync.slow_pass().await.unwrap(), Reached::End);
        assert_eq!(sync.here().await, ["new", "t10"]);
        assert_eq!(
            sync.remote().asked,
            [
                &["t10"][..],
                &["modify m-t10"],
                &threads[1..11],
                &threads[11..21],
                &["new"],
                &threads[21..31],
                &threads[31..]
            ]
        );
    }

    const QUOTA_EXCEEDED: &str = "Quota exceeded for quota metric 'Total Query Cost' and \
        limit 'Units per minute per user' of service 'gmail.googleapis.com'.";

    /// The answer Gmail gives once the minute's quota is spent.
    fn quota_exceeded() -> (u16, String, String) {
        (
            429,
            "application/json".into(),
            json!({"error": {
                "code": 429,
                "message": QUOTA_EXCEEDED,
                "errors": [{"reason": "rateLimitExceeded"}],
            }})
            .to_string(),
        )
    }

    /// After a bulk change, a page of history names ten conversations, and
    /// Gmail's quota runs out at the sixth. The first four stay stored and
    /// leave the list; the next pass reads only the rest, then the history
    /// goes on and the account is caught up. Gmail answered in between, so
    /// its wait is the first one again, not one grown over the passes that
    /// got nowhere before (#897).
    #[tokio::test]
    async fn a_quota_error_partway_through_a_history_page_loses_nothing() {
        let (_dir, ctx, config) = caught_up_account().await;
        let threads = (1..=10).map(|n| format!("t{n:02}")).collect::<Vec<_>>();
        let refused = Arc::new(AtomicBool::new(false));
        let (origin, requests) = stand_in_answering({
            let (threads, refused) = (threads.clone(), refused.clone());
            move |(_, target, _)| {
                let answer = |body: Value| (200, "application/json".into(), body.to_string());
                if target.contains("/history?startHistoryId=100&") {
                    let history = threads
                        .iter()
                        .map(|thread| {
                            json!({"messagesAdded": [
                                {"message": {"id": format!("m-{thread}"), "threadId": thread}}
                            ]})
                        })
                        .collect::<Vec<_>>();
                    return answer(json!({"historyId": "200", "history": history}));
                }
                if target.contains("/history?") {
                    return answer(json!({"historyId": "200"}));
                }
                if target.contains("/drafts?") {
                    return answer(json!({}));
                }
                let thread = target
                    .split("/threads/")
                    .nth(1)
                    .and_then(|rest| rest.split('?').next())
                    .unwrap_or_default();
                if thread == "t06" && !refused.swap(true, Ordering::SeqCst) {
                    return quota_exceeded();
                }
                answer(conversation(thread))
            }
        })
        .await;
        let base = format!("{origin}/gmail/v1/users/me");
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let (_send_tx, mut send_rx) = mpsc::channel(1);
        let state = || async {
            ctx.db
                .read(|conn| repo::gmail::state(conn, 1))
                .await
                .unwrap()
        };
        // Passes before kept running into the quota.
        let limited = google_limit(
            StatusCode::TOO_MANY_REQUESTS,
            "rateLimitExceeded",
            QUOTA_EXCEEDED,
            None,
        )
        .unwrap();
        for _ in 0..5 {
            note_limit(&ctx, 1, &limited);
        }
        // The pass starts once the wait is over.
        ctx.pace.account(1).asked();

        let first = catch_up_at(
            &ctx,
            &config,
            &api,
            &base,
            &mut send_rx,
            MailHistory::All,
            0,
            &state().await,
            now_ms(),
        )
        .await;
        let error = first.expect_err("the quota ran out");
        assert!(matches!(error, CoreError::RateLimited { .. }), "{error}");
        let listed = || async {
            ctx.db
                .read(|conn| repo::gmail::history_threads(conn, 1))
                .await
                .unwrap()
                .into_iter()
                .map(|(thread, _)| thread)
                .collect::<Vec<_>>()
        };
        assert_eq!(listed().await, threads[4..]);
        let stored = || async {
            ctx.db
                .read(|conn| {
                    let mut stmt = conn.prepare(
                        "SELECT gm_msgid FROM messages WHERE account_id = 1 ORDER BY gm_msgid",
                    )?;
                    let ids = stmt
                        .query_map([], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(ids)
                })
                .await
                .unwrap()
        };
        assert_eq!(stored().await, ["m-t01", "m-t02", "m-t03", "m-t04"]);
        // Gmail asks to wait a minute, as after its first refusal.
        let pause = note_limit(&ctx, 1, &error).unwrap();
        let wait = pause.until - tokio::time::Instant::now();
        assert!(wait <= Duration::from_secs(76), "{wait:?}");

        let state = state().await;
        assert_eq!(state.history_id.as_deref(), Some("200"));
        let second = catch_up_at(
            &ctx,
            &config,
            &api,
            &base,
            &mut send_rx,
            MailHistory::All,
            0,
            &state,
            now_ms(),
        )
        .await
        .unwrap();
        assert_eq!(second, Reached::End);
        assert!(listed().await.is_empty());
        let all = threads
            .iter()
            .map(|thread| format!("m-{thread}"))
            .collect::<Vec<_>>();
        assert_eq!(stored().await, all);
        // The page was read once, and the conversations stored before the
        // refusal once. Those of the batch Gmail refused are read again.
        let targets = requests
            .lock()
            .unwrap()
            .iter()
            .map(|(_, target, _)| target.clone())
            .collect::<Vec<_>>();
        let asked = |part: &str| targets.iter().filter(|t| t.contains(part)).count();
        assert_eq!(asked("/history?startHistoryId=100&"), 1);
        assert_eq!(asked("/history?startHistoryId=200&"), 1);
        for thread in &threads {
            let times = if threads[4..8].contains(thread) { 2 } else { 1 };
            assert_eq!(asked(&format!("/threads/{thread}?")), times, "{thread}");
        }
    }

    /// A pass with the account's conversations, of a page before, still to
    /// read, and its next page from history 100.
    async fn catch_up_once(ctx: &SyncCtx, config: &AccountConfig, origin: &str) -> Result<Reached> {
        let base = format!("{origin}/gmail/v1/users/me");
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let (_send_tx, mut send_rx) = mpsc::channel(1);
        let state = ctx
            .db
            .read(|conn| repo::gmail::state(conn, 1))
            .await
            .unwrap();
        catch_up_at(
            ctx,
            config,
            &api,
            &base,
            &mut send_rx,
            MailHistory::All,
            0,
            &state,
            now_ms(),
        )
        .await
    }

    /// The account's conversations still to read.
    async fn listed(ctx: &SyncCtx) -> Vec<String> {
        ctx.db
            .read(|conn| repo::gmail::history_threads(conn, 1))
            .await
            .unwrap()
            .into_iter()
            .map(|(thread, _)| thread)
            .collect()
    }

    /// A conversation Gmail refuses for good leaves the list, and the
    /// history goes on past it (#897).
    #[tokio::test]
    async fn a_conversation_gmail_refuses_for_good_does_not_hold_up_the_history() {
        let (_dir, ctx, config) = caught_up_account().await;
        let (origin, _requests) = stand_in_answering(|(_, target, _)| {
            let answer = |body: Value| (200, "application/json".into(), body.to_string());
            if target.contains("/history?startHistoryId=100&") {
                return answer(json!({"historyId": "200", "history": [
                    {"messagesAdded": [{"message": {"id": "m-t01", "threadId": "t01"}}]},
                    {"messagesAdded": [{"message": {"id": "m-t02", "threadId": "t02"}}]},
                ]}));
            }
            if target.contains("/drafts?") {
                return answer(json!({}));
            }
            if target.ends_with("/profile") {
                return answer(json!({"historyId": "200"}));
            }
            if target.contains("/threads/t01?") {
                return (
                    400,
                    "application/json".into(),
                    json!({"error": {"code": 400, "message": "Invalid id value",
                        "errors": [{"reason": "invalidArgument"}]}})
                    .to_string(),
                );
            }
            answer(conversation("t02"))
        })
        .await;
        let reached = catch_up_once(&ctx, &config, &origin).await.unwrap();
        assert_eq!(reached, Reached::End);
        assert!(listed(&ctx).await.is_empty());
    }

    /// While the new mail of a conversation is fetched, what the user did
    /// goes out, and Gmail refusing it lists the conversation again. It is
    /// read once more then, though the pass has just stored it (#1337).
    #[tokio::test]
    async fn a_conversation_listed_again_while_its_new_mail_is_fetched_is_read_again() {
        let (dir, ctx, config) = caught_up_account().await;
        let mail_db = dir.path().join("mail.db");
        let refused = AtomicBool::new(false);
        let (origin, requests) = stand_in_answering(move |(_, target, _)| {
            let answer = |body: Value| (200, "application/json".into(), body.to_string());
            if target.contains("/history?startHistoryId=100&") {
                return answer(json!({"historyId": "200", "history": [
                    {"messagesAdded": [{"message": {"id": "m-t01", "threadId": "t01"}}]},
                ]}));
            }
            if target.contains("/history?") {
                return answer(json!({"historyId": "200"}));
            }
            if target.contains("/drafts?") {
                return answer(json!({}));
            }
            // A read receipt, which is fetched whole as it arrives.
            let mut thread = conversation("t01");
            thread["messages"][0]["payload"]["headers"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "name": "Content-Type",
                    "value": "multipart/report; report-type=disposition-notification; boundary=b",
                }));
            if target.contains("/messages/m-t01?") {
                if !refused.swap(true, Ordering::SeqCst) {
                    let conn = rusqlite::Connection::open(&mail_db).unwrap();
                    let receipt = repo::messages::by_gm_msgid(&conn, 1, "m-t01").unwrap();
                    repo::gmail::read_again(&conn, receipt.unwrap().id).unwrap();
                }
                return answer(thread["messages"][0].clone());
            }
            answer(thread)
        })
        .await;
        catch_up_once(&ctx, &config, &origin).await.unwrap();
        assert_eq!(listed(&ctx).await, ["t01"]);
        catch_up_once(&ctx, &config, &origin).await.unwrap();
        assert!(listed(&ctx).await.is_empty());
        let requests = requests.lock().unwrap();
        let read = requests
            .iter()
            .filter(|(_, target, _)| target.contains("/threads/t01?"));
        assert_eq!(read.count(), 2);
    }

    /// Gmail refusing the whole account, as when the domain's policy turns
    /// the app away, leaves every conversation listed: the pass asks for
    /// the history before it reads any of them (#897).
    #[tokio::test]
    async fn a_refusal_of_the_whole_account_keeps_the_conversations_listed() {
        let (_dir, ctx, config) = caught_up_account().await;
        let threads = ["t01".to_owned(), "t02".to_owned(), "t03".to_owned()];
        ctx.db
            .write({
                let threads = threads.clone();
                move |conn| {
                    let none = Vec::new();
                    repo::gmail::queue_history_page(
                        conn,
                        1,
                        threads.iter().map(|thread| (thread, &none)),
                        Some("next"),
                        None,
                    )
                }
            })
            .await
            .unwrap();
        // Google's answer, from its guide to the Gmail API's errors.
        let (origin, _requests) = stand_in_answering(|_| {
            (
                403,
                "application/json".into(),
                json!({"error": {
                    "errors": [{
                        "domain": "global",
                        "reason": "domainPolicy",
                        "message": "The domain administrators have disabled Gmail apps."
                    }],
                    "code": 403,
                    "message": "The domain administrators have disabled Gmail apps."
                }})
                .to_string(),
            )
        })
        .await;
        let error = catch_up_once(&ctx, &config, &origin)
            .await
            .expect_err("Gmail refused the account");
        assert!(matches!(error, CoreError::Other(_)), "{error}");
        // Nor does it take a change to mail.
        assert!(refused(&error), "{error}");
        assert_eq!(listed(&ctx).await, threads);
    }

    /// Gmail refusing the whole account while the list is read, after it
    /// answered for the history, keeps the conversations it refused listed
    /// (#897).
    #[tokio::test]
    async fn a_refusal_of_the_whole_account_while_the_list_is_read_keeps_it() {
        let (_dir, ctx, config) = caught_up_account().await;
        let (origin, _requests) = stand_in_answering(|(_, target, _)| {
            let answer = |body: Value| (200, "application/json".into(), body.to_string());
            if target.contains("/history?startHistoryId=100&") {
                return answer(json!({"historyId": "200", "history": [
                    {"messagesAdded": [{"message": {"id": "m-t01", "threadId": "t01"}}]},
                    {"messagesAdded": [{"message": {"id": "m-t02", "threadId": "t02"}}]},
                ]}));
            }
            if target.contains("/threads/t02?") {
                return answer(conversation("t02"));
            }
            // From here on, the domain's policy turns the app away.
            (
                403,
                "application/json".into(),
                json!({"error": {
                    "errors": [{
                        "domain": "global",
                        "reason": "domainPolicy",
                        "message": "The domain administrators have disabled Gmail apps."
                    }],
                    "code": 403,
                    "message": "The domain administrators have disabled Gmail apps."
                }})
                .to_string(),
            )
        })
        .await;
        let error = catch_up_once(&ctx, &config, &origin)
            .await
            .expect_err("Gmail refused the account");
        assert!(matches!(error, CoreError::Other(_)), "{error}");
        assert!(listed(&ctx).await.contains(&"t01".to_owned()));
    }

    /// Gmail never answered a send, and its search doesn't find the message.
    /// The send is tried again, and when it ends, at its last try or at one
    /// Gmail refuses, the message may have gone out. A send Gmail only refused
    /// didn't (#1621).
    #[tokio::test]
    async fn a_send_gmail_never_answered_ends_as_one_that_may_be_out() {
        for (tried, answers, uncertain) in [
            (7, &[503_u16][..], true),
            (0, &[503, 400][..], true),
            (0, &[400][..], false),
        ] {
            let (_dir, ctx, config) = caught_up_account().await;
            let send = ctx
                .db
                .write(move |conn| {
                    conn.execute(
                        "INSERT INTO messages (id, account_id, subject, from_addr, date, is_draft)
                         VALUES (9, 1, 'Plans', 'me@example.com', 1, 1)",
                        [],
                    )?;
                    let payload = json!({"draftId": 9});
                    let send =
                        repo::actions::enqueue(conn, 1, "send", Some(9), None, &payload, None)?;
                    conn.execute(
                        "UPDATE pending_actions SET attempts = ?2 WHERE id = ?1",
                        params![send, tried],
                    )?;
                    Ok(send)
                })
                .await
                .unwrap();
            let left = Mutex::new(answers.iter().copied());
            let (origin, _requests) = stand_in_answering(move |(_, target, _)| {
                let status = if target.ends_with("/drafts/send") {
                    left.lock().unwrap().next().unwrap()
                } else {
                    200
                };
                (status, "application/json".into(), "{}".into())
            })
            .await;
            let base = format!("{origin}/gmail/v1/users/me");
            let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
            let mut events = ctx.bus.subscribe();
            for _ in answers {
                let result = send_out(&api, &base, send, &json!({}), "d1", "<m@example.com>").await;
                let action = ctx
                    .db
                    .read(move |conn| repo::actions::get(conn, send))
                    .await
                    .unwrap()
                    .unwrap();
                // A server that doesn't answer ends the pass.
                let _ = settle(&api, vec![action], result.map(drop)).await;
            }
            let (state, untold) = ctx
                .db
                .read(move |conn| {
                    let state = repo::actions::get(conn, send)?.unwrap().state;
                    Ok((state, repo::actions::untold_uncertain_sends(conn)?.len()))
                })
                .await
                .unwrap();
            assert_eq!(state, "failed", "{answers:?}");
            assert_eq!(untold, usize::from(uncertain), "{answers:?}");
            let mut told = None;
            while let Ok(event) = events.try_recv() {
                if let CoreEvent::ActionState { state, .. } = event {
                    told = Some(state);
                }
            }
            let expected = if uncertain { "uncertain" } else { "failed" };
            assert_eq!(told.as_deref(), Some(expected), "{answers:?}");
        }
    }

    /// The first version of a draft may have gone out. Changed, it goes out as
    /// a message of its own, also when Gmail's draft went with the first one.
    /// Unchanged, it is the copy in Sent, or waits for that to show up. A
    /// message Gmail has never ends as one that wasn't sent (#1621).
    #[tokio::test]
    async fn a_draft_changed_after_it_may_have_gone_out_is_sent_as_a_new_message() {
        for (changed, copy, fails) in [
            (true, true, false),
            (false, true, false),
            (false, true, true),
            (false, false, false),
        ] {
            let (_dir, ctx, config) = caught_up_account().await;
            let send = ctx
                .db
                .write(move |conn| {
                    conn.execute(
                        "INSERT INTO messages (id, account_id, subject, from_addr, date, is_draft,
                                               message_id, gmail_draft_id)
                         VALUES (9, 1, 'Plans', 'me@example.com', 1, 1, 'first@example.com', 'd1')",
                        [],
                    )?;
                    let payload = json!({"draftId": 9});
                    let send =
                        repo::actions::enqueue(conn, 1, "send", Some(9), None, &payload, None)?;
                    assert!(repo::actions::try_claim(conn, send)?);
                    repo::sent_drafts::note_handed(conn, send, "<first@example.com>")?;
                    repo::actions::fail_uncertain(conn, send, "no reply")?;
                    if changed {
                        conn.execute("UPDATE messages SET subject = 'New' WHERE id = 9", [])?;
                    }
                    repo::sent_drafts::renew_if_changed(conn, 9)?;
                    // As `prepare_draft` names it.
                    conn.execute(
                        "UPDATE messages SET message_id = 'second@example.com'
                         WHERE id = 9 AND message_id IS NULL",
                        [],
                    )?;
                    repo::actions::queue_send_again(conn, send, 0, &payload)?;
                    conn.execute(
                        "UPDATE pending_actions SET attempts = 7 WHERE id = ?1",
                        [send],
                    )?;
                    assert!(repo::actions::try_claim(conn, send)?);
                    if fails {
                        conn.execute_batch(
                            "CREATE TRIGGER full BEFORE UPDATE OF is_draft ON messages
                             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                        )?;
                    }
                    Ok(send)
                })
                .await
                .unwrap();
            let (origin, requests) = stand_in_answering(move |(method, target, _)| {
                let (status, body) = match method.as_str() {
                    "GET" if target.contains("/messages/g1") => (
                        200,
                        json!({"id": "g1", "threadId": "t1", "labelIds": ["SENT"]}),
                    ),
                    "GET" if copy && target.contains("first") => {
                        (200, json!({"messages": [{"id": "g1"}]}))
                    }
                    "PUT" => (404, json!({"error": {"code": 404, "message": "Not Found"}})),
                    "POST" if target.ends_with("/drafts/send") => (
                        200,
                        json!({"id": "g3", "threadId": "t1", "labelIds": ["SENT"]}),
                    ),
                    "POST" => (
                        200,
                        json!({"id": "d2", "message": {"id": "g2", "threadId": "t1"}}),
                    ),
                    _ => (200, json!({})),
                };
                (status, "application/json".into(), body.to_string())
            })
            .await;
            let base = format!("{origin}/gmail/v1/users/me");
            let api = GmailApi::new(ctx.clone(), config).unwrap();
            let (message_id, action) = ctx
                .db
                .read(move |conn| {
                    let row = repo::messages::get_row(conn, 9)?.unwrap();
                    let action = repo::actions::get(conn, send)?.unwrap();
                    Ok((row.message_id.unwrap(), action))
                })
                .await
                .unwrap();
            let prepared = PreparedDraft {
                raw: b"Subject: Plans\r\n\r\nHello".to_vec(),
                protected: false,
                message_id: format!("<{message_id}>"),
                provider_thread_id: None,
                provider_draft_id: Some("d1".into()),
                provider_message_id: None,
            };
            let bases = (base.as_str(), base.as_str());
            let result =
                send_prepared_draft(&api, bases, send, 9, prepared, versions::Other::GivesWay)
                    .await;
            assert_eq!(result.is_ok(), copy && !fails, "{result:?}");
            let _ = settle(&api, vec![action], result).await;
            let went_out = requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, target, _)| target.ends_with("/drafts/send"))
                .count();
            assert_eq!(went_out, usize::from(changed));
            let (state, untold) = ctx
                .db
                .read(move |conn| {
                    let state = repo::actions::get(conn, send)?.unwrap().state;
                    Ok((state, repo::actions::untold_uncertain_sends(conn)?.len()))
                })
                .await
                .unwrap();
            let expected = if copy && !fails {
                ("done", 0)
            } else {
                ("failed", 1)
            };
            assert_eq!((state.as_str(), untold), expected);
        }
    }

    /// Mail sync reads whole at once waits for room in the minute's quota,
    /// as the conversations do: a batch of conversations can bring more of
    /// it than a minute's quota reads.
    #[tokio::test]
    async fn whole_messages_read_at_once_wait_for_room_in_the_minutes_quota() {
        let (_dir, ctx, config) = caught_up_account().await;
        let answered = Arc::new(Mutex::new(Vec::new()));
        let (origin, _requests) = stand_in_answering({
            let answered = answered.clone();
            move |_| {
                answered.lock().unwrap().push(tokio::time::Instant::now());
                (
                    404,
                    "application/json".into(),
                    json!({"error": {"code": 404, "message": "Not Found"}}).to_string(),
                )
            }
        })
        .await;
        let base = format!("{origin}/gmail/v1/users/me");
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        api.spend(cost::CHANGES_MINUTE);
        let (_send_tx, mut send_rx) = mpsc::channel(1);
        hydrate_now_at(&ctx, &config, &api, &base, &mut send_rx, vec!["m1".into()])
            .await
            .unwrap();
        let answered = answered.lock().unwrap();
        assert_eq!(answered.len(), 1);
        assert!(answered[0] >= start + Duration::from_secs(60));
    }
}

#[cfg(test)]
mod forwarded_message_tests {
    use super::search_tests::stand_in;
    use super::tests::gmail_account;
    use super::*;

    /// The message of #455 as Gmail keeps it.
    const RAW: &str = "From: sender@example.com\r\n\
        To: me@test.dev\r\n\
        Date: Wed, 18 Nov 2026 12:00:00 +0900\r\n\
        Subject: Inline forward reproduction\r\n\
        Message-ID: <fwd@example.com>\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=repro\r\n\
        \r\n\
        --repro\r\n\
        Content-Type: text/plain\r\n\
        \r\n\
        Outer body.\r\n\
        --repro\r\n\
        Content-Type: message/rfc822\r\n\
        Content-Disposition: inline\r\n\
        \r\n\
        From: original@example.com\r\n\
        Subject: Original message\r\n\
        \r\n\
        Forwarded body.\r\n\
        --repro--\r\n";

    /// The same message in Gmail's full format, its forward sent `disposition`.
    fn resource(disposition: &str) -> Value {
        let data = |text: &str| URL_SAFE_NO_PAD.encode(text);
        json!({
            "id": "fwd", "threadId": "thread-fwd", "labelIds": ["INBOX"],
            "internalDate": "1763434800000", "sizeEstimate": RAW.len(),
            "snippet": "Outer body.",
            "payload": {
                "partId": "", "mimeType": "multipart/mixed", "filename": "",
                "headers": [
                    {"name": "From", "value": "sender@example.com"},
                    {"name": "To", "value": "me@test.dev"},
                    {"name": "Subject", "value": "Inline forward reproduction"},
                    {"name": "Date", "value": "Wed, 18 Nov 2026 12:00:00 +0900"},
                    {"name": "Message-ID", "value": "<fwd@example.com>"},
                ],
                "body": {"size": 0},
                "parts": [
                    {
                        "partId": "0", "mimeType": "text/plain", "filename": "",
                        "headers": [{"name": "Content-Type", "value": "text/plain"}],
                        "body": {"size": 11, "data": data("Outer body.")},
                    },
                    {
                        "partId": "1", "mimeType": "message/rfc822", "filename": "",
                        "headers": [
                            {"name": "Content-Type", "value": "message/rfc822"},
                            {"name": "Content-Disposition", "value": disposition},
                        ],
                        "body": {"size": 0},
                        "parts": [{
                            "partId": "1.0", "mimeType": "text/plain", "filename": "",
                            "headers": [
                                {"name": "From", "value": "original@example.com"},
                                {"name": "Subject", "value": "Original message"},
                            ],
                            "body": {"size": 15, "data": data("Forwarded body.")},
                        }],
                    },
                ],
            }
        })
    }

    #[test]
    fn issue_257_a_message_carrying_any_message_is_read_from_its_original() {
        assert!(shows_messages(&resource("inline")["payload"]));
        assert!(shows_messages(&resource("INLINE; foo=bar")["payload"]));
        assert!(shows_messages(&resource("attachment")["payload"]));
        assert!(!shows_messages(
            &json!({"mimeType": "text/plain", "headers": []})
        ));
    }

    #[tokio::test]
    async fn issue_455_a_gmail_message_shows_the_message_forwarded_in_it() {
        let (_dir, ctx, config) = gmail_account().await;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        let resource = resource("inline");
        store_resources(
            &ctx,
            &config,
            std::slice::from_ref(&resource),
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
        let (origin, requests) = stand_in(|(_, target, _)| {
            assert_eq!(target, "/gmail/v1/users/me/messages/fwd?format=raw");
            (
                "application/json".into(),
                json!({"id": "fwd", "raw": URL_SAFE_NO_PAD.encode(RAW)}).to_string(),
            )
        })
        .await;
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let body = hydrate_at(
            &ctx,
            &config,
            &api,
            &format!("{origin}/gmail/v1/users/me"),
            &resource,
            true,
        )
        .await
        .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 1);
        let raw_path = body.raw_path.clone().unwrap();
        assert_eq!(std::fs::read_to_string(&raw_path).unwrap(), RAW);
        store_hydrated_body(&ctx, &config, "fwd".into(), body)
            .await
            .unwrap();

        let (text, written, stored_path, files) = ctx
            .db
            .read(|conn| {
                let (id, raw_path): (i64, Option<String>) = conn.query_row(
                    "SELECT id, raw_path FROM messages WHERE gm_msgid = 'fwd'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let detail = repo::messages::detail(conn, id)?;
                let files: Vec<_> = detail
                    .attachments
                    .iter()
                    .map(|file| (file.filename.clone(), file.mime_type.clone()))
                    .collect();
                let written = repo::messages::written_body(conn, id)?;
                Ok((detail.text_body, written, raw_path, files))
            })
            .await
            .unwrap();
        let text = text.unwrap();
        assert!(text.starts_with("Outer body.\n\n---------- Forwarded message"));
        assert!(text.ends_with("Subject: Original message\n\nForwarded body."));
        // A reply quotes what was written (#257).
        assert_eq!(
            written.and_then(|written| written.text).as_deref(),
            Some("Outer body.")
        );
        assert_eq!(stored_path.as_deref(), Some(raw_path.as_str()));
        assert_eq!(
            files,
            vec![(
                Some("Original message.eml".to_owned()),
                Some("message/rfc822".to_owned())
            )]
        );
    }
}

#[cfg(test)]
#[path = "gmail/text_encoding_tests.rs"]
mod text_encoding_tests;

#[cfg(test)]
mod label_list_tests {
    use super::search_tests::stand_in_answering;
    use super::tests::gmail_account;
    use super::*;
    use crate::models::Favorite;

    /// A Gmail account signed in, as the stand-in needs no more.
    pub(super) async fn signed_in() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
        let (dir, ctx, config) = gmail_account().await;
        ctx.tokens
            .store_initial(
                config.id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        (dir, ctx, config)
    }

    /// labels.list as Gmail answers it, with how its label list shows each.
    fn listed_by_gmail(work: &str) -> String {
        json!({"labels": [
            {"id": "INBOX", "name": "INBOX", "type": "system",
             "labelListVisibility": "labelShow", "messageListVisibility": "hide"},
            {"id": "Label_1", "name": "Work", "type": "user",
             "labelListVisibility": work, "messageListVisibility": "show"},
            {"id": "Label_2", "name": "Receipts", "type": "user",
             "labelListVisibility": "labelShowIfUnread", "messageListVisibility": "show"},
            {"id": "Label_3", "name": "Old", "type": "user",
             "labelListVisibility": "labelHide", "messageListVisibility": "show"},
            {"id": "Label_4", "name": "Notes", "type": "user"},
        ]})
        .to_string()
    }

    /// Keeps the labels Gmail lists, from a stand-in answering `answer`.
    async fn store_listed(ctx: &SyncCtx, config: &AccountConfig, answer: String) {
        let (origin, _) =
            stand_in_answering(move |_| (200, "application/json".into(), answer.clone())).await;
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        let labels = api
            .labels_at(&format!("{origin}/gmail/v1/users/me"))
            .await
            .unwrap();
        store_labels(ctx, config.id, labels).await.unwrap();
    }

    /// The account's labels by name, with how they show.
    async fn shown(ctx: &SyncCtx) -> Vec<(String, LabelListVisibility)> {
        let mut labels = ctx
            .db
            .read(|conn| repo::labels::list(conn))
            .await
            .unwrap()
            .into_iter()
            .filter(|label| label.owner_account_id == Some(1))
            .map(|label| (label.name, label.list_visibility))
            .collect::<Vec<_>>();
        labels.sort_by(|a, b| a.0.cmp(&b.0));
        labels
    }

    #[tokio::test]
    async fn labels_show_as_gmails_label_list_shows_them() {
        let (_dir, ctx, config) = signed_in().await;
        store_listed(&ctx, &config, listed_by_gmail("labelShow")).await;
        assert_eq!(
            shown(&ctx).await,
            [
                ("Notes".to_owned(), LabelListVisibility::Show),
                ("Old".to_owned(), LabelListVisibility::Hide),
                ("Receipts".to_owned(), LabelListVisibility::ShowIfUnread),
                ("Work".to_owned(), LabelListVisibility::Show),
            ]
        );
        // Hidden in Gmail later, it hides here at the next listing.
        store_listed(&ctx, &config, listed_by_gmail("labelHide")).await;
        assert!(
            shown(&ctx)
                .await
                .contains(&("Work".to_owned(), LabelListVisibility::Hide))
        );
    }

    /// A label renamed in Gmail stays a favorite. One deleted there isn't
    /// shown any more.
    #[tokio::test]
    async fn a_favorite_label_follows_its_name_in_gmail() {
        let (_dir, ctx, config) = signed_in().await;
        ctx.db
            .write(|conn| {
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'gmail' WHERE id = 1",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let listed = |names: &[(&str, &str)]| {
            let labels = names
                .iter()
                .map(|(id, name)| json!({"id": id, "name": name, "type": "user"}))
                .collect::<Vec<_>>();
            json!({ "labels": labels }).to_string()
        };
        let both = listed(&[("Label_1", "Work"), ("Label_2", "Notes")]);
        store_listed(&ctx, &config, both).await;
        let label = async |name: &str| {
            let labels = ctx.db.read(|conn| repo::labels::list(conn)).await.unwrap();
            let label = labels.into_iter().find(|label| label.name == name);
            Favorite::Label(label.unwrap().id)
        };
        let (work, notes) = (label("Work").await, label("Notes").await);
        ctx.db
            .write(move |conn| {
                repo::favorite_folders::add(conn, work)?;
                repo::favorite_folders::add(conn, notes)
            })
            .await
            .unwrap();
        let favorites = async || {
            let list = ctx.db.read(|conn| repo::favorite_folders::list(conn));
            list.await.unwrap()
        };
        let renamed = listed(&[("Label_1", "Jobs"), ("Label_2", "Notes")]);
        store_listed(&ctx, &config, renamed).await;
        assert_eq!(favorites().await, [work, notes]);
        store_listed(&ctx, &config, listed(&[("Label_2", "Notes")])).await;
        assert_eq!(favorites().await, [notes]);
    }

    #[tokio::test]
    async fn edits_made_here_hold_until_they_reach_gmail() {
        let (_dir, ctx, config) = signed_in().await;
        store_listed(&ctx, &config, listed_by_gmail("labelShow")).await;
        // Work hidden here, and Old renamed here, neither in Gmail yet.
        let actions = ctx
            .db
            .write(|conn| {
                conn.execute(
                    "UPDATE gmail_labels SET list_visibility = 'labelHide'
                     WHERE account_id = 1 AND provider_id = 'Label_1'",
                    [],
                )?;
                conn.execute(
                    "UPDATE labels SET name = 'Archive 2024' WHERE id =
                       (SELECT local_label_id FROM gmail_labels
                         WHERE account_id = 1 AND provider_id = 'Label_3')",
                    [],
                )?;
                let hide = repo::actions::enqueue(
                    conn,
                    1,
                    "gmail_label_list_visibility",
                    None,
                    None,
                    &json!({"providerId": "Label_1", "listVisibility": "labelHide"}),
                    None,
                )?;
                let rename = repo::actions::enqueue(
                    conn,
                    1,
                    "gmail_label_update",
                    None,
                    None,
                    &json!({"providerId": "Label_3", "name": "Archive 2024", "color": "#6b7280"}),
                    None,
                )?;
                Ok([hide, rename])
            })
            .await
            .unwrap();
        store_listed(&ctx, &config, listed_by_gmail("labelShow")).await;
        let held = shown(&ctx).await;
        assert!(held.contains(&("Work".to_owned(), LabelListVisibility::Hide)));
        assert!(held.contains(&("Archive 2024".to_owned(), LabelListVisibility::Hide)));
        // Once Gmail has them, what it lists counts again.
        ctx.db
            .write(move |conn| {
                for id in actions {
                    conn.execute(
                        "UPDATE pending_actions SET state = 'done' WHERE id = ?1",
                        [id],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        store_listed(&ctx, &config, listed_by_gmail("labelShow")).await;
        let listed = shown(&ctx).await;
        assert!(listed.contains(&("Work".to_owned(), LabelListVisibility::Show)));
        assert!(listed.contains(&("Old".to_owned(), LabelListVisibility::Hide)));
    }

    #[tokio::test]
    async fn label_edits_patch_only_what_they_change() {
        let (_dir, ctx, config) = signed_in().await;
        let (origin, requests) =
            stand_in_answering(|_| (200, "application/json".into(), "{}".into())).await;
        let base = format!("{origin}/gmail/v1/users/me");
        let api = GmailApi::new(ctx, config).unwrap();
        api.set_label_list_visibility_at(&base, "Label_1", LabelListVisibility::Hide)
            .await
            .unwrap();
        api.update_label_at(&base, "Label_1", "Projects", None)
            .await
            .unwrap();
        let requests = requests.lock().unwrap().clone();
        let sent = requests
            .iter()
            .map(|(method, target, body)| {
                (
                    method.as_str(),
                    target.as_str(),
                    serde_json::from_str::<Value>(body).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sent,
            [
                (
                    "PATCH",
                    "/gmail/v1/users/me/labels/Label_1",
                    json!({"labelListVisibility": "labelHide"})
                ),
                (
                    "PATCH",
                    "/gmail/v1/users/me/labels/Label_1",
                    json!({"name": "Projects"})
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_label_gmail_no_longer_has_has_nothing_to_hide() {
        let (_dir, ctx, config) = signed_in().await;
        let (origin, _) = stand_in_answering(|_| {
            (
                404,
                "application/json".into(),
                json!({"error": {"code": 404, "message": "Not Found"}}).to_string(),
            )
        })
        .await;
        let api = GmailApi::new(ctx, config).unwrap();
        api.set_label_list_visibility_at(
            &format!("{origin}/gmail/v1/users/me"),
            "Label_9",
            LabelListVisibility::Hide,
        )
        .await
        .unwrap();
    }
}

#[cfg(test)]
mod body_retry_tests {
    use super::tests::gmail_account;
    use super::*;

    /// `messages` with their Gmail threads, each body claimed by the reader.
    async fn claimed(ctx: &SyncCtx, messages: &'static [(i64, Option<&'static str>)]) {
        ctx.db
            .write(move |conn| {
                for (id, thread) in messages {
                    conn.execute(
                        "INSERT INTO messages (id, account_id, folder_id, gm_msgid, gm_thrid,
                             subject, date, body_state)
                         VALUES (?1, 1, 1, ?2, ?3, 'Plans', 1788265800000, 'fetching')",
                        params![id, format!("gm-{id}"), thread],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let ids = messages.iter().map(|(id, _)| *id).collect();
        crate::sync::body_failures::testing::reader_asked(ctx, 1, ids).await;
    }

    async fn body_state(ctx: &SyncCtx, id: i64) -> String {
        ctx.db
            .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().body_state))
            .await
            .unwrap()
    }

    /// The reader asks for `ids` and finishes.
    async fn read(ctx: &SyncCtx, config: &AccountConfig, ids: &[i64]) {
        let (tx, rx) = mpsc::channel(8);
        for id in ids {
            tx.send(PriorityFetchCmd::Body(*id)).await.unwrap();
        }
        drop(tx);
        run_reader(ctx.clone(), config.clone(), rx).await;
    }

    /// A body Gmail couldn't send, here for want of a sign-in, is released,
    /// so opening the message again asks for it again (#1003).
    #[tokio::test]
    async fn issue_1003_a_gmail_body_that_failed_to_download_is_asked_for_again() {
        let (_dir, ctx, config) = gmail_account().await;
        claimed(&ctx, &[(800, Some("thread-1"))]).await;

        read(&ctx, &config, &[800]).await;

        assert_eq!(body_state(&ctx, 800).await, "none");
        // The reader says it failed (#1116).
        assert!(ctx.body_failures.recorded(800).is_some());
        let again = ctx
            .db
            .write(|conn| repo::messages::begin_body_fetch(conn, 800))
            .await
            .unwrap();
        assert!(again, "asking again claims the body");
    }

    /// A message without a Gmail thread can't be read from Gmail's threads,
    /// so its claim is released too.
    #[tokio::test]
    async fn issue_1003_a_gmail_message_without_a_thread_is_released() {
        let (_dir, ctx, config) = gmail_account().await;
        claimed(&ctx, &[(801, None)]).await;

        read(&ctx, &config, &[801]).await;

        assert_eq!(body_state(&ctx, 801).await, "none");
    }

    /// In a batch, the bodies stored stay, and only those that weren't are
    /// released: one whose thread failed and one its thread came without.
    /// A claim outside the batch is left to its own request.
    #[tokio::test]
    async fn issue_1003_a_partial_gmail_batch_releases_only_what_it_did_not_store() {
        let (_dir, ctx, _config) = gmail_account().await;
        claimed(
            &ctx,
            &[
                (810, Some("thread-a")),
                (811, Some("thread-b")),
                (812, Some("thread-a")),
                (813, Some("thread-c")),
            ],
        )
        .await;
        let asked = std::sync::Mutex::new(Vec::new());

        read_bodies(&ctx, 1, vec![812, 810, 811, 810], |thread_id| {
            asked.lock().unwrap().push(thread_id.clone());
            let ctx = &ctx;
            async move {
                if thread_id == "thread-b" {
                    return Err(CoreError::Offline);
                }
                // Gmail's thread came with 810 only.
                ctx.db
                    .write(|conn| repo::messages::set_body_state(conn, 810, "cached"))
                    .await?;
                Ok(Vec::new())
            }
        })
        .await;

        assert_eq!(*asked.lock().unwrap(), ["thread-a", "thread-b"]);
        assert_eq!(body_state(&ctx, 810).await, "cached");
        assert_eq!(body_state(&ctx, 811).await, "none");
        assert_eq!(body_state(&ctx, 812).await, "none");
        assert_eq!(body_state(&ctx, 813).await, "fetching");
        // Each says why, as its thread failed (#1116).
        let failures = &ctx.body_failures;
        assert_eq!(failures.recorded(810), None);
        assert_eq!(failures.recorded(811), Some(BodyFailure::Unreachable));
        assert_eq!(failures.recorded(812), Some(BodyFailure::Failed));
        assert_eq!(failures.recorded(813), None);
    }

    /// A Gmail server error or an answer that isn't JSON came from a
    /// server that answered, so the reader doesn't say to check the
    /// connection.
    #[tokio::test]
    async fn a_gmail_server_error_is_not_a_connection_problem() {
        let (_dir, ctx, _config) = gmail_account().await;
        claimed(
            &ctx,
            &[
                (830, Some("thread-a")),
                (831, Some("thread-b")),
                (832, Some("thread-c")),
            ],
        )
        .await;

        read_bodies(&ctx, 1, vec![830, 831, 832], |thread_id| async move {
            let error =
                r#"{"error":{"errors":[{"reason":"backendError"}],"message":"Backend Error"}}"#;
            let (status, body) = match thread_id.as_str() {
                "thread-a" => (503, error),
                "thread-b" => (500, error),
                _ => (200, "<html>not JSON</html>"),
            };
            let response = hyper::Response::builder()
                .status(status)
                .body(body.to_owned())
                .unwrap();
            google_json(reqwest::Response::from(response))
                .await
                .map(|_| Vec::new())
        })
        .await;

        for id in [830, 831, 832] {
            assert_eq!(
                ctx.body_failures.recorded(id),
                Some(BodyFailure::Failed),
                "{id}"
            );
        }
    }

    #[tokio::test]
    async fn a_gmail_account_is_back_soon_after_its_server() {
        use crate::net::proxy;
        let server = crate::sync::outage::Outage::start().await;
        let (_dir, ctx, mut config) = gmail_account().await;
        // Its requests go to a proxy that is away, so none leaves this
        // computer. Proxies are kept by account for the whole process, hence
        // the id of its own.
        config.id = 9_501;
        config.auth_kind = AuthKind::Oauth2;
        let manual = proxy::ManualProxy {
            kind: proxy::ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: server.port,
            user: String::new(),
            bypass: String::new(),
        };
        proxy::set_account(
            config.id,
            Some(proxy::AccountOverride::Own(proxy::Manual::new(
                &manual, None,
            ))),
        );
        config.settings.connection.proxy = proxy::AccountProxy::Own(manual);
        ctx.tokens
            .store_initial(
                config.id,
                "token".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        let (commands, rx) = mpsc::channel(8);
        let (_settings, settings) = watch::channel(config.settings.clone());
        let (prefetch, _prefetch) = mpsc::channel(1);
        let (signed_in, _signed_in) = watch::channel(false);
        let (_signal, signal) = mpsc::channel(1);
        let (_send, send) = mpsc::channel(1);
        let wakes = Wakes {
            prefetch,
            signed_in,
            signal,
            send,
        };
        let worker = tokio::spawn(run_actor(ctx.clone(), config, rx, settings, wakes));
        server
            .passes(&ctx, 9_501, || {
                commands.try_send(SyncCmd::RunActions).unwrap()
            })
            .await;
        worker.abort();
    }

    #[tokio::test]
    async fn a_gmail_account_tries_once_the_network_is_back() {
        use crate::net::proxy;
        let server = crate::sync::outage::Outage::start().await;
        let (_dir, ctx, mut config) = gmail_account().await;
        // Its requests go to a proxy that is away, so none leaves this
        // computer. Proxies are kept by account for the whole process, hence
        // the id of its own.
        config.id = 9_502;
        config.auth_kind = AuthKind::Oauth2;
        let manual = proxy::ManualProxy {
            kind: proxy::ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: server.port,
            user: String::new(),
            bypass: String::new(),
        };
        proxy::set_account(
            config.id,
            Some(proxy::AccountOverride::Own(proxy::Manual::new(
                &manual, None,
            ))),
        );
        config.settings.connection.proxy = proxy::AccountProxy::Own(manual);
        ctx.tokens
            .store_initial(
                config.id,
                "token".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        let (commands, rx) = mpsc::channel(8);
        let (_settings, settings) = watch::channel(config.settings.clone());
        let (prefetch, _prefetch) = mpsc::channel(1);
        let (signed_in, _signed_in) = watch::channel(false);
        let (_signal, signal) = mpsc::channel(1);
        let (_send, send) = mpsc::channel(1);
        let wakes = Wakes {
            prefetch,
            signed_in,
            signal,
            send,
        };
        let worker = tokio::spawn(run_actor(ctx.clone(), config, rx, settings, wakes));
        server
            .is_tried_once_the_network_is_back(&ctx.db, || {
                commands.try_send(SyncCmd::NetworkBack).unwrap()
            })
            .await;
        worker.abort();
    }

    /// A failed TLS handshake, such as over a certificate this device
    /// doesn't trust, isn't the device being offline, so the reader doesn't
    /// say to check the connection.
    #[tokio::test]
    async fn a_failed_tls_handshake_is_not_offline() {
        let error = network_error(crate::net::tls::failed_handshake().await);
        assert!(!matches!(error, CoreError::Offline), "{error}");
        assert_eq!(BodyFailure::of(&error), BodyFailure::Failed, "{error}");
    }

    #[tokio::test]
    async fn a_failed_request_keeps_its_address_out_of_the_error() {
        let request = "gmail/v1/users/me/messages/18c?q=rfc822msgid:hidden";
        let error = network_error(crate::net::unanswered_request(request).await).to_string();
        assert_eq!(error, "network error: error sending request");
    }

    /// When Gmail asks to wait, the reader stops asking, the account
    /// pauses, and every claim in the batch is released.
    #[tokio::test]
    async fn issue_1003_a_gmail_rate_limit_stops_the_batch_and_pauses_the_account() {
        let (_dir, ctx, _config) = gmail_account().await;
        claimed(&ctx, &[(820, Some("thread-a")), (821, Some("thread-b"))]).await;
        let asked = std::sync::Mutex::new(Vec::new());

        read_bodies(&ctx, 1, vec![820, 821], |thread_id| {
            asked.lock().unwrap().push(thread_id);
            async move {
                Err::<Vec<i64>, _>(CoreError::RateLimited {
                    service: "Gmail".into(),
                    kind: crate::error::LimitKind::Requests,
                    retry_after: None,
                    detail: "userRateLimitExceeded".into(),
                })
            }
        })
        .await;

        assert_eq!(*asked.lock().unwrap(), ["thread-a"]);
        assert_eq!(body_state(&ctx, 820).await, "none");
        assert_eq!(body_state(&ctx, 821).await, "none");
        assert!(ctx.pace.account(1).paused().is_some());
    }

    #[tokio::test]
    async fn issue_1199_reader_skips_requests_while_account_is_paused() {
        let (_dir, ctx, config) = gmail_account().await;
        let api = GmailApi::new(ctx.clone(), config.clone()).unwrap();
        claimed(&ctx, &[(830, Some("thread-a"))]).await;
        let limit = CoreError::RateLimited {
            service: "Gmail".into(),
            kind: crate::error::LimitKind::Requests,
            retry_after: Some(Duration::from_secs(60)),
            detail: "userRateLimitExceeded".into(),
        };
        let pause = ctx.pace.account(1).limited_with(&limit, 0.0);

        let asked = std::sync::Mutex::new(Vec::new());
        read_bodies(&ctx, 1, vec![830], |thread_id| {
            asked.lock().unwrap().push(thread_id);
            async { Ok(Vec::new()) }
        })
        .await;
        assert!(asked.lock().unwrap().is_empty());
        assert_eq!(body_state(&ctx, 830).await, "none");

        let (att_tx, att_rx) = tokio::sync::oneshot::channel();
        answer_reader_command(
            &ctx,
            &config,
            &api,
            PriorityFetchCmd::Attachment {
                attachment_id: 1,
                complete: att_tx,
            },
        )
        .await;
        assert_eq!(att_rx.await.unwrap(), Err(pause.reason.clone()));

        let (search_tx, search_rx) = tokio::sync::oneshot::channel();
        let tree = crate::search::parse("invoice from:ana").tree.unwrap();
        answer_reader_command(
            &ctx,
            &config,
            &api,
            PriorityFetchCmd::Search {
                tree,
                cursor: Box::default(),
                limit: 10,
                complete: search_tx,
            },
        )
        .await;
        assert_eq!(search_rx.await.unwrap().unwrap_err(), pause.reason);

        let after = ctx.pace.account(1).paused().unwrap();
        assert_eq!(after.until, pause.until);
        assert_eq!(after.reason, pause.reason);

        // Once the pause ends, requests reach Gmail again.
        ctx.pace.account(1).reached();
        claimed(&ctx, &[(831, Some("thread-a"))]).await;
        read_bodies(&ctx, 1, vec![831], |thread_id| {
            asked.lock().unwrap().push(thread_id);
            async { Ok(Vec::new()) }
        })
        .await;
        assert_eq!(*asked.lock().unwrap(), ["thread-a"]);
        let mut called = false;
        let answer = while_not_paused(&ctx, 1, || {
            called = true;
            async { Ok("ok") }
        })
        .await;
        assert!(called);
        assert_eq!(answer, Ok("ok"));
    }

    fn told_to_wait() -> CoreError {
        CoreError::RateLimited {
            service: "Gmail".into(),
            kind: crate::error::LimitKind::Requests,
            retry_after: None,
            detail: "userRateLimitExceeded".into(),
        }
    }

    /// The account's sync can be told to wait while a batch is read.
    #[tokio::test]
    async fn issue_1199_a_pause_during_a_batch_stops_the_rest_of_it() {
        let (_dir, ctx, _config) = gmail_account().await;
        claimed(&ctx, &[(840, Some("thread-a")), (841, Some("thread-b"))]).await;
        let asked = std::sync::Mutex::new(Vec::new());

        read_bodies(&ctx, 1, vec![840, 841], |thread_id| {
            asked.lock().unwrap().push(thread_id);
            note_limit(&ctx, 1, &told_to_wait());
            async { Ok(Vec::new()) }
        })
        .await;

        assert_eq!(*asked.lock().unwrap(), ["thread-a"]);
        assert_eq!(body_state(&ctx, 841).await, "none");
    }

    /// Told to wait for an attachment or a search, the account pauses as it
    /// does for a body. Another failure doesn't pause it.
    #[tokio::test]
    async fn issue_1199_a_refused_attachment_or_search_pauses_the_account() {
        let (_dir, ctx, _config) = gmail_account().await;
        for (error, pauses) in [(CoreError::Offline, false), (told_to_wait(), true)] {
            let answer = while_not_paused(&ctx, 1, || async { Err::<(), _>(error) }).await;
            assert!(answer.is_err());
            assert_eq!(ctx.pace.account(1).paused().is_some(), pauses);
        }
    }
}
