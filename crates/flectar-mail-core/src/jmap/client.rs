use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::error::{CoreError, LimitKind, Result};
use crate::models::{AccountConfig, clean_account_name, now_ms};
use crate::net::{self, proxy::Owner};
use jmap_client::URI;
use jmap_client::blob::upload::UploadResponse;
use jmap_client::client::{Client, Credentials};
use jmap_client::core::changes::ChangesResponse;
use jmap_client::core::error::MethodErrorType;
use jmap_client::core::query::{Filter, QueryResponse};
use jmap_client::core::request::Request;
use jmap_client::core::response::{
    EmailSetResponse, MailboxSetResponse, Response, SingleMethodResponse,
};
use jmap_client::core::session::{Capabilities, Session, URLPart};
use jmap_client::core::set::{SetErrorType, SetObject};
use jmap_client::email::Email;
use jmap_client::mailbox::{Mailbox, Role};
use rusqlite::{OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use url::Url;

pub const CORE_CAPABILITY: &str = "urn:ietf:params:jmap:core";
pub const MAIL_CAPABILITY: &str = "urn:ietf:params:jmap:mail";
pub const SUBMISSION_CAPABILITY: &str = "urn:ietf:params:jmap:submission";
const MAX_DISCOVERY_REDIRECTS: usize = 5;
/// Bound for any one JMAP request, upload or download.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthenticationScheme {
    Bearer,
    Basic,
}

impl AuthenticationScheme {
    const ALL: [Self; 2] = [Self::Bearer, Self::Basic];

    fn as_str(self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
            Self::Basic => "basic",
        }
    }

    fn credentials(self, username: &str, secret: &str) -> Credentials {
        match self {
            Self::Bearer => Credentials::bearer(secret),
            Self::Basic => Credentials::basic(username, secret),
        }
    }
}

/// How long a connection asks where the Session was before it looks for it
/// anew. A server that moved may go on answering at its old address.
const SESSION_KNOWN_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where an account's Session was, and the kind of sign-in it took there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    base: Url,
    session_url: Url,
    scheme: AuthenticationScheme,
}

impl Known {
    /// What was found for account `id` with the server and login `of`, unless
    /// that is long ago.
    fn read(conn: &rusqlite::Connection, id: i64, of: &str, now: i64) -> Result<Option<Self>> {
        let kept: Option<(String, String, String)> = conn
            .query_row(
                "SELECT session_base, session_url, session_scheme FROM jmap_sync_state
                 WHERE account_id = ?1 AND session_of = ?2
                   AND session_found_at BETWEEN ?3 AND ?4",
                params![id, of, now - SESSION_KNOWN_FOR.as_millis() as i64, now],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(kept.and_then(|(base, session_url, scheme)| {
            Some(Self {
                base: Url::parse(&base).ok()?,
                session_url: Url::parse(&session_url).ok()?,
                scheme: AuthenticationScheme::ALL
                    .into_iter()
                    .find(|known| known.as_str() == scheme)?,
            })
        }))
    }

    /// Keeps `known` for account `id`, or forgets where its Session was.
    fn store(
        conn: &rusqlite::Connection,
        id: i64,
        of: &str,
        known: Option<&Self>,
        now: i64,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO jmap_sync_state
               (account_id, session_of, session_base, session_url, session_scheme,
                session_found_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(account_id) DO UPDATE SET
               session_of = excluded.session_of, session_base = excluded.session_base,
               session_url = excluded.session_url, session_scheme = excluded.session_scheme,
               session_found_at = excluded.session_found_at",
            params![
                id,
                known.map(|_| of),
                known.map(|known| known.base.as_str()),
                known.map(|known| known.session_url.as_str()),
                known.map(|known| known.scheme.as_str()),
                known.map(|_| now),
            ],
        )?;
        Ok(())
    }
}

static AUTHENTICATION_SCHEMES: OnceLock<Mutex<HashMap<String, AuthenticationScheme>>> =
    OnceLock::new();

/// An authenticated, capability-checked JMAP session and the Mail account it
/// projects. A JMAP Session may expose shared accounts; Flectar intentionally
/// pins the selected account id instead of relying on map iteration order.
pub struct ConnectedClient {
    pub client: Client,
    /// Carries every request, upload and download of this session over one
    /// pooled connection. jmap-client builds a new HTTP client, and so a new
    /// DNS lookup and TLS handshake, for each request it sends.
    http: reqwest::Client,
    /// Deadline of each request; tests shorten it.
    pub timeout: Duration,
    /// A response reported another Session state, so the Session has to be
    /// fetched again before relying on it.
    session_changed: AtomicBool,
    pub account_id: String,
    /// Whether the account is one shared with the user, of which they may
    /// see only some mailboxes, and the mail in those.
    pub shared: bool,
    /// For a shared account, the user's own, which may have to take what
    /// goes up for it (see [`ConnectedClient::upload`]).
    own_account_id: Option<String>,
    /// The server took no upload into the shared account.
    uploads_to_own: AtomicBool,
    /// How much mail from before the account's history each mailbox of a
    /// shared account held when what is here of it was last looked up (see
    /// [`super::shares::check`]).
    pub(super) older_mail: Mutex<HashMap<String, usize>>,
    pub base_url: String,
    /// Whether the user can send from the account.
    pub supports_submission: bool,
    pub may_create_top_level_mailbox: bool,
    /// The server didn't answer for its mailboxes and new mail in one request
    /// (see `sync::ask_for_news`).
    pub(super) asks_apart: AtomicBool,
    /// The longest the server holds the account's submissions, in seconds,
    /// when the Session told.
    submission_delay: Option<u64>,
}

/// Which mail account of its Session a connection opens.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SessionAccount<'a> {
    /// The user's own, to change and send from: the one opened before, or
    /// else the Session's primary one.
    Own(Option<&'a str>),
    /// The one a shared mailbox shows, whatever the user may do in it.
    Shared(&'a str),
}

/// What a failure to open a shared mailbox says when the Session no longer
/// lists its mail account.
pub(crate) const NO_LONGER_SHARED: &str = "the JMAP server no longer shares this mail account";

/// What the server answered to one of [`ConnectedClient::calls`]: the
/// arguments of its response, or a method error (RFC 8620 section 3.6.2).
#[derive(Debug)]
pub enum Answer {
    Done(serde_json::Value),
    Failed {
        kind: String,
        description: Option<String>,
    },
}

impl Answer {
    /// Whether the server failed to answer just now, rather than turned the
    /// call down.
    pub(super) fn failed_for_now(&self) -> bool {
        matches!(self, Self::Failed { kind, .. }
            if matches!(kind.as_str(), "serverUnavailable" | "serverFail" | "serverPartialFail"))
    }

    /// Whether this is the server's word on what the user may do in the
    /// account: an answer, or a refusal because the account has none of it
    /// for them. Any other error may pass, as a client has to take one it
    /// doesn't know for a failure of the server (RFC 8620 section 3.6.2).
    pub(super) fn settles(&self) -> bool {
        match self {
            Self::Done(_) => true,
            Self::Failed { kind, .. } => matches!(
                kind.as_str(),
                "accountNotFound" | "accountNotSupportedByMethod" | "forbidden" | "unknownMethod"
            ),
        }
    }
}

/// The response in the answer to one call, or the error it met.
pub(super) fn read_answer<T: DeserializeOwned>(answer: &RawValue) -> jmap_client::Result<T> {
    match serde_json::from_str::<SingleMethodResponse<T>>(answer.get())? {
        SingleMethodResponse::Ok((_, response, _)) => Ok(response),
        SingleMethodResponse::Error((_, error, _)) => Err(error.into()),
    }
}

/// Start a request that declares only capabilities the session advertises.
///
/// jmap-client puts every capability it knows into `using`. RFC 8620 §3.6.1
/// lets a server reject a request naming a capability it does not support,
/// and Fastmail does so with HTTP 400 for every call. Methods that need an
/// extra capability (EmailSubmission) still add it themselves.
pub fn advertised_request(client: &Client) -> Request<'_> {
    let mut request = client.build();
    let session = client.session();
    request
        .using
        .retain(|capability| session.has_capability(capability.as_ref()));
    request
}

/// Equivalents of jmap-client's single-call helpers, which build their
/// requests with the full capability list.
impl ConnectedClient {
    pub fn request(&self) -> Request<'_> {
        advertised_request(&self.client)
    }

    /// The longest the server holds the account's submissions, in seconds,
    /// from the Session as the server sends it: jmap-client reads
    /// `submissionExtensions` as a list, while RFC 8621 makes it an object,
    /// so the capability it parses loses `maxDelayedSend`. 0 when unknown.
    pub async fn max_delayed_send(&self) -> u64 {
        if let Some(delay) = self.submission_delay {
            return delay;
        }
        let session = async {
            self.http
                .get(self.client.session_url())
                .timeout(self.timeout)
                .send()
                .await?
                .error_for_status()?
                .json::<serde_json::Value>()
                .await
        };
        match session.await {
            Ok(session) => submission_delay(&session, &self.account_id),
            Err(error) => {
                let error = error.without_url();
                tracing::debug!(%error, "could not read the JMAP session's delayed send");
                0
            }
        }
    }

    pub async fn email_changes(
        &self,
        since_state: impl Into<String>,
        max_changes: usize,
    ) -> jmap_client::Result<ChangesResponse<Email>> {
        let mut request = self.request();
        request.changes_email(since_state).max_changes(max_changes);
        self.send_single(request).await
    }

    pub async fn email_query(
        &self,
        filter: impl Into<Filter<jmap_client::email::query::Filter>>,
    ) -> jmap_client::Result<QueryResponse> {
        let mut request = self.request();
        request.query_email().filter(filter);
        self.send_single::<QueryResponse>(request).await
    }

    pub async fn email_submission_query(
        &self,
        filter: impl Into<Filter<jmap_client::email_submission::query::Filter>>,
    ) -> jmap_client::Result<QueryResponse> {
        let mut request = self.request();
        request.query_email_submission().filter(filter);
        self.send_single::<QueryResponse>(request).await
    }

    pub async fn email_set_keyword(
        &self,
        id: &str,
        keyword: &str,
        set: bool,
    ) -> jmap_client::Result<Option<Email>> {
        let mut request = self.request();
        request.set_email().update(id).keyword(keyword, set);
        self.send_single::<EmailSetResponse>(request)
            .await?
            .updated(id)
    }

    pub async fn email_destroy(&self, id: &str) -> jmap_client::Result<()> {
        let mut request = self.request();
        request.set_email().destroy([id]);
        self.send_single::<EmailSetResponse>(request)
            .await?
            .destroyed(id)
    }

    pub async fn mailbox_create(
        &self,
        name: impl Into<String>,
        parent_id: Option<impl Into<String>>,
        role: Role,
    ) -> jmap_client::Result<Mailbox> {
        let mut request = self.request();
        let id = request
            .set_mailbox()
            .create()
            .name(name)
            .role(role)
            .parent_id(parent_id)
            .create_id()
            .ok_or_else(|| jmap_client::Error::Internal("mailbox create id".into()))?;
        self.send_single::<MailboxSetResponse>(request)
            .await?
            .created(&id)
    }

    pub async fn mailbox_rename(
        &self,
        id: &str,
        name: impl Into<String>,
    ) -> jmap_client::Result<Option<Mailbox>> {
        let mut request = self.request();
        request.set_mailbox().update(id).name(name);
        self.send_single::<MailboxSetResponse>(request)
            .await?
            .updated(id)
    }

    pub async fn mailbox_destroy(&self, id: &str, delete_emails: bool) -> jmap_client::Result<()> {
        let mut request = self.request();
        request
            .set_mailbox()
            .destroy([id])
            .arguments()
            .on_destroy_remove_emails(delete_emails);
        self.send_single::<MailboxSetResponse>(request)
            .await?
            .destroyed(id)
    }

    /// Sends a request of one method call and returns its response, the
    /// first of the method responses. A server answers calls in order (RFC
    /// 8620 section 3.4), and a call that makes an implicit one has its
    /// answer follow, under the same call id: the `Email/set` of an
    /// `EmailSubmission/set` with `onSuccessUpdateEmail` or
    /// `onSuccessDestroyEmail` (RFC 8621 section 7.5), or of a `/copy` with
    /// `onSuccessDestroyOriginal` (RFC 8620 section 5.4). Those stay
    /// unparsed, as they need not fit `T`.
    pub async fn send_single<T: DeserializeOwned>(
        &self,
        request: Request<'_>,
    ) -> jmap_client::Result<T> {
        self.send_and_read(request, |answers| {
            let answer = answers
                .first()
                .ok_or_else(|| jmap_client::Error::Internal("Server returned no results".into()))?;
            read_answer(answer)
        })
        .await
    }

    /// [`Self::send_single`] for a request whose first call matters more than
    /// those after it. Returns the later answers as they came: one that is an
    /// error, or that can't be read, takes nothing from the first.
    pub(super) async fn send_with_more<T: DeserializeOwned>(
        &self,
        request: Request<'_>,
    ) -> jmap_client::Result<(T, Vec<Box<RawValue>>)> {
        self.send_and_read(request, |answers| {
            let (answer, more) = answers
                .split_first()
                .ok_or_else(|| jmap_client::Error::Internal("Server returned no results".into()))?;
            let more = more.iter().map(|answer| (*answer).to_owned()).collect();
            Ok((read_answer(answer)?, more))
        })
        .await
    }

    /// Sends the calls that `request` holds and returns the server's answer,
    /// which it may send compressed: mail and its lists are text, and come in
    /// about a third of their size. Files come another way, as they are.
    async fn answer_to(&self, request: String) -> jmap_client::Result<impl AsRef<[u8]>> {
        let api_url = self.client.session().api_url().to_owned();
        let response = self
            .http
            .post(api_url)
            .timeout(self.timeout)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT_ENCODING, "gzip")
            .body(request)
            .send()
            .await?;
        let response = unpacked(asked_to_wait(response)?).await?;
        let response = Client::handle_error(response).await?;
        Ok(response.bytes().await?)
    }

    /// Sends a request of several calls and gives `read` their answers, each
    /// for [`read_answer`].
    pub(super) async fn send_and_read<T>(
        &self,
        request: Request<'_>,
        read: impl FnOnce(&[&RawValue]) -> jmap_client::Result<T>,
    ) -> jmap_client::Result<T> {
        let body = self.answer_to(serde_json::to_string(&request)?).await?;
        let response: Response<&RawValue> = serde_json::from_slice(body.as_ref())?;
        if response.session_state() != self.client.session().state() {
            self.session_changed.store(true, Ordering::Relaxed);
        }
        read(&response.unwrap_method_responses())
    }

    /// Sends method calls, by name with their arguments, in one request that
    /// uses `capabilities`: the way to data types jmap-client has no methods
    /// for, such as those of JMAP Contacts (RFC 9610). Call `n` has the id
    /// `c{n}`, so a later call can use its result (RFC 8620 section 3.7).
    /// The answers come in call order. An implicit call's answer, which
    /// follows its call's under the same id (section 3.4), is left out.
    pub async fn calls(
        &self,
        capabilities: &[&str],
        calls: Vec<(&str, serde_json::Value)>,
    ) -> jmap_client::Result<Vec<Answer>> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Envelope {
            method_responses: Vec<(String, serde_json::Value, String)>,
            session_state: String,
        }
        let count = calls.len();
        let request = serde_json::json!({
            "using": capabilities,
            "methodCalls": calls
                .into_iter()
                .enumerate()
                .map(|(index, (name, arguments))| {
                    serde_json::json!([name, arguments, format!("c{index}")])
                })
                .collect::<Vec<_>>(),
        });
        let body = self.answer_to(serde_json::to_string(&request)?).await?;
        let envelope: Envelope = serde_json::from_slice(body.as_ref())?;
        if envelope.session_state != self.client.session().state() {
            self.session_changed.store(true, Ordering::Relaxed);
        }
        let mut answers = Vec::with_capacity(count);
        for (name, mut arguments, id) in envelope.method_responses {
            if answers
                .len()
                .checked_sub(1)
                .is_some_and(|last| id == format!("c{last}"))
            {
                continue;
            }
            if id != format!("c{}", answers.len()) {
                return Err(jmap_client::Error::Internal(format!(
                    "the server answered call {id} out of order"
                )));
            }
            answers.push(if name == "error" {
                let mut text = |key: &str| match arguments.get_mut(key).map(serde_json::Value::take)
                {
                    Some(serde_json::Value::String(text)) => Some(text),
                    _ => None,
                };
                Answer::Failed {
                    kind: text("type").unwrap_or_else(|| "serverFail".into()),
                    description: text("description"),
                }
            } else {
                Answer::Done(arguments)
            });
        }
        if answers.len() != count {
            return Err(jmap_client::Error::Internal(format!(
                "the server answered {} of {count} calls",
                answers.len()
            )));
        }
        Ok(answers)
    }

    /// How many calls the server takes in one request.
    pub(super) fn calls_per_request(&self) -> usize {
        self.client
            .session()
            .core_capabilities()
            .map_or(16, |core| core.max_calls_in_request())
            .max(1)
    }

    /// Calls `method` on each of `accounts`, by their ids, with `arguments`
    /// besides the account, as many in a request as the server takes. None
    /// for the accounts whose request failed.
    async fn call_each(
        &self,
        capabilities: &[&str],
        accounts: &[String],
        method: &str,
        arguments: serde_json::Value,
    ) -> Vec<Option<Answer>> {
        let mut answers = Vec::with_capacity(accounts.len());
        for ids in accounts.chunks(self.calls_per_request()) {
            let calls = ids
                .iter()
                .map(|id| {
                    let mut arguments = arguments.clone();
                    arguments["accountId"] = serde_json::json!(id);
                    (method, arguments)
                })
                .collect();
            match self.calls(capabilities, calls).await {
                Ok(answered) => answers.extend(answered.into_iter().map(Some)),
                Err(error) => {
                    tracing::warn!(%error, method, "JMAP: shared accounts couldn't be read");
                    answers.extend(ids.iter().map(|_| None));
                }
            }
        }
        answers
    }

    /// Uploads a blob for the selected account to use. One shared with the
    /// user may not take it: Stalwart takes uploads only into the user's own
    /// account, and lets what they file in a shared one use a blob of theirs.
    pub async fn upload(
        &self,
        blob: Vec<u8>,
        content_type: &str,
    ) -> jmap_client::Result<UploadResponse> {
        let Some(own) = &self.own_account_id else {
            return self.upload_into(&self.account_id, blob, content_type).await;
        };
        if !self.uploads_to_own.load(Ordering::Relaxed) {
            match self
                .upload_into(&self.account_id, blob.clone(), content_type)
                .await
            {
                Err(error) if has_status(&error, 403) => {
                    self.uploads_to_own.store(true, Ordering::Relaxed);
                }
                uploaded => return uploaded,
            }
        }
        self.upload_into(own, blob, content_type).await
    }

    async fn upload_into(
        &self,
        account_id: &str,
        blob: Vec<u8>,
        content_type: &str,
    ) -> jmap_client::Result<UploadResponse> {
        let mut url = String::new();
        for part in self.client.upload_url() {
            match part {
                URLPart::Value(value) => url.push_str(value),
                URLPart::Parameter(_) => url.push_str(account_id),
            }
        }
        let response = self
            .http
            .post(url)
            .timeout(net::timeouts::for_size(self.timeout, blob.len() as u64))
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(blob)
            .send()
            .await?;
        let body = Client::handle_error(asked_to_wait(response)?)
            .await?
            .bytes()
            .await?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// Where the session downloads blob `blob_id` of the selected account,
    /// named `name`, as `content_type`.
    pub fn blob_url(&self, blob_id: &str, name: &str, content_type: &str) -> String {
        self.blob_url_in(&self.account_id, blob_id, name, content_type)
    }

    /// Where the session downloads blob `blob_id` of account `account_id`,
    /// named `name`, as `content_type`.
    pub fn blob_url_in(
        &self,
        account_id: &str,
        blob_id: &str,
        name: &str,
        content_type: &str,
    ) -> String {
        use jmap_client::blob::URLParameter;
        let mut url = String::with_capacity(
            self.client.session().download_url().len() + account_id.len() + blob_id.len(),
        );
        for part in self.client.download_url() {
            match part {
                URLPart::Value(value) => url.push_str(value),
                URLPart::Parameter(URLParameter::AccountId) => url.push_str(account_id),
                URLPart::Parameter(URLParameter::BlobId) => url.push_str(blob_id),
                URLPart::Parameter(URLParameter::Name) => url.push_str(name),
                URLPart::Parameter(URLParameter::Type) => url.push_str(content_type),
            }
        }
        url
    }

    /// Opens the Session's event source (RFC 8620 section 7.3) for changes
    /// of `types`, which the server ends after the first change if
    /// `close_after_state`, and pings every `ping` seconds while quiet.
    /// `last_event_id` asks a server that keeps event ids for what changed
    /// since that one. It has no deadline, as it stays open.
    pub(crate) async fn event_source(
        &self,
        types: &[jmap_client::DataType],
        close_after_state: bool,
        ping: u32,
        last_event_id: Option<&str>,
    ) -> jmap_client::Result<reqwest::Response> {
        use jmap_client::event_source::URLParameter;
        let mut url = String::new();
        for part in self.client.event_source_url() {
            match part {
                URLPart::Value(value) => url.push_str(value),
                URLPart::Parameter(URLParameter::Types) => url.push_str(
                    &types
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                URLPart::Parameter(URLParameter::CloseAfter) => {
                    url.push_str(if close_after_state { "state" } else { "no" });
                }
                URLPart::Parameter(URLParameter::Ping) => url.push_str(&ping.to_string()),
            }
        }
        let mut request = self
            .http
            .get(url)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(id) = last_event_id
            && let Ok(id) = reqwest::header::HeaderValue::from_str(id)
        {
            request = request.header("Last-Event-ID", id);
        }
        Client::handle_error(asked_to_wait(request.send().await?)?).await
    }

    /// Starts a small download over the session's connection.
    pub fn get(&self, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.http.get(url).timeout(self.timeout)
    }

    /// Starts the download of a message or a file in one, which may take as
    /// long as it needs. It has no deadline: whoever reads it waits no more
    /// than [`Self::timeout`] for the answer and for each piece.
    pub(crate) fn get_large(&self, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.http.get(url)
    }

    /// The server reported another Session state than this one: capabilities,
    /// accounts or endpoints may have changed.
    pub fn session_changed(&self) -> bool {
        self.session_changed.load(Ordering::Relaxed)
    }

    /// The account of the Session that holds what `capability` names, such
    /// as calendars, of whom the connection is for, when the server offers
    /// it: the user's primary one (RFC 8620 section 2), or for a mail
    /// account shared with them, that account.
    pub(super) fn account_for(&self, capability: &str) -> Option<String> {
        let session = self.client.session();
        if !session.has_capability(capability) {
            return None;
        }
        let id = if self.shared {
            &self.account_id
        } else {
            session
                .primary_accounts()
                .find(|(primary, _)| primary.as_str() == capability)?
                .1
        };
        session.account(id)?.capability(capability)?;
        Some(id.clone())
    }

    /// What the server calls the open account (RFC 8620 section 2), if
    /// anything: Stalwart by its address, and Cyrus by its user's login.
    pub(super) fn account_name(&self) -> Option<String> {
        let session = self.client.session();
        let name = session.account(&self.account_id)?.name();
        Some(name.to_owned()).filter(|name| !name.is_empty())
    }

    /// Reads the Session again over this session's connection, and tells
    /// whether anything in it changed since it was read. A server names
    /// another state whenever anything in its Session does (RFC 8620 section
    /// 2), which [`Self::session_changed`] catches from any response, but
    /// Apache James keeps one state whatever accounts it lists.
    pub async fn session_moved(&self) -> jmap_client::Result<bool> {
        let body = Client::handle_error(asked_to_wait(
            self.http
                .get(self.client.session_url())
                .timeout(self.timeout)
                .send()
                .await?,
        )?)
        .await?
        .bytes()
        .await?;
        let fresh: Session = serde_json::from_slice(&body)?;
        // Both as this crate reads them, so that only a change differs.
        Ok(serde_json::to_value(&fresh)? != serde_json::to_value(&*self.client.session())?)
    }
}

/// Turn a user-entered host/base URL into the base expected by RFC 8620
/// discovery. Direct `/.well-known/jmap` and conventional `/jmap` suffixes are
/// accepted for convenience. A path prefix is preserved because Stalwart can
/// intentionally publish JMAP below a reverse-proxy mount point.
pub fn normalize_base_url(value: &str, email: &str) -> Result<String> {
    let entered = value.trim();
    let candidate = if entered.is_empty() {
        let domain = email
            .rsplit_once('@')
            .map(|(_, domain)| domain.trim())
            .filter(|domain| !domain.is_empty())
            .ok_or_else(|| CoreError::Auth("enter a valid email address".into()))?;
        format!("https://{domain}")
    } else if entered.contains("://") {
        entered.to_owned()
    } else {
        format!("https://{entered}")
    };

    let mut url = Url::parse(&candidate)
        .map_err(|error| CoreError::Auth(format!("invalid JMAP server address: {error}")))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CoreError::Auth(
            "do not include credentials in the JMAP server address".into(),
        ));
    }
    if url.host().is_none() {
        return Err(CoreError::Auth("JMAP server address has no host".into()));
    }
    let secure = url.scheme() == "https";
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    if !secure && !(url.scheme() == "http" && loopback) {
        return Err(CoreError::Auth(
            "JMAP requires HTTPS (plain HTTP is allowed only for localhost)".into(),
        ));
    }

    let path = url.path().trim_end_matches('/');
    let base_path = path
        .strip_suffix("/.well-known/jmap")
        .or_else(|| path.strip_suffix("/jmap"))
        .unwrap_or(path)
        .trim_end_matches('/')
        .to_owned();
    url.set_path(&base_path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

async fn connect(
    config: &AccountConfig,
    secret: &str,
    known: &mut Option<Known>,
) -> Result<ConnectedClient> {
    let account = match config.jmap_account_id.as_deref() {
        Some(id) if config.is_shared_mailbox() => SessionAccount::Shared(id),
        opened_before => SessionAccount::Own(opened_before),
    };
    // Every request waits as long as the account's server timeout says
    // (#252), wherever the client is used.
    let mut connected = net::timeouts::scope(
        config.settings.connection.server_timeout(),
        connect_as(
            config.proxy_owner(),
            &config.email,
            &config.username,
            secret,
            &config.jmap_url,
            account,
            known,
        ),
    )
    .await?;
    // A server may let the user submit mail in an account shared with them,
    // and give them no address there to send from.
    connected.supports_submission &= config.sends_mail();
    Ok(connected)
}

/// Connect `config` with the password it signs in with: its own, or for a
/// shared mailbox, that of the account it was added from, whose login and
/// server it takes too. A shared mailbox stays on its own account in that
/// account's Session, and keeps no password of its own.
pub(crate) async fn connect_signed_in(
    db: &crate::db::Db,
    credentials: &CredentialStoreHandle,
    config: &AccountConfig,
) -> Result<ConnectedClient> {
    let (signs_in, secret) = sign_in(db, credentials, config).await?;
    let id = config.id;
    let of = format!("{}\n{}", signs_in.jmap_url, signs_in.username);
    let before = {
        let of = of.clone();
        db.read(move |conn| Known::read(conn, id, &of, now_ms()))
            .await?
    };
    let mut known = before.clone();
    let connected = connect(&signs_in, &secret, &mut known).await;
    if known != before {
        let stored = db
            .write(move |conn| Known::store(conn, id, &of, known.as_ref(), now_ms()))
            .await;
        // Without it, the next connection looks for the Session.
        if let Err(error) = stored {
            tracing::warn!(account_id = id, %error, "JMAP: where the Session is couldn't be kept");
        }
    }
    connected
}

/// How `config` signs in to its JMAP server: the account with the login and
/// server it uses, and the password. A shared mailbox takes those of the
/// account it was added from, and keeps its own address and shared account.
pub(crate) async fn sign_in(
    db: &crate::db::Db,
    credentials: &CredentialStoreHandle,
    config: &AccountConfig,
) -> Result<(AccountConfig, String)> {
    if !config.is_shared_mailbox() {
        let secret =
            credentials::load_async(credentials.clone(), config.id, Slot::Password).await?;
        return Ok((config.clone(), secret));
    }
    // Without its own account, the Session's primary one would open: the
    // owner's own mail.
    if config.jmap_account_id.is_none() {
        return Err(CoreError::Jmap(format!(
            "the shared mailbox {} doesn't name its account on the server; add it again",
            config.email
        )));
    }
    let shared = config.clone();
    let owner = db
        .read(move |conn| crate::db::repo::accounts::sign_in_owner(conn, &shared))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("the account that opens {}", config.email)))?;
    let secret = credentials::load_async(credentials.clone(), owner.id, Slot::Password).await?;
    let signs_in = AccountConfig {
        username: owner.username,
        jmap_url: owner.jmap_url,
        ..config.clone()
    };
    Ok((signs_in, secret))
}

/// The mail accounts of `connected`'s Session besides the one it opened, such
/// as a team's, which the server shares with the user who signed in, with
/// what they may do in each. Those they may change and send from are asked
/// for their identities (RFC 8621 section 6), and those they can't send from
/// for what they may do in their mailboxes (section 2).
pub async fn other_mail_accounts(connected: &ConnectedClient) -> Vec<SessionMailAccount> {
    let (mut accounts, sending) = {
        let session = connected.client.session();
        let mut accounts = Vec::new();
        let mut sending = Vec::new();
        for id in session.accounts().filter(|id| **id != connected.account_id) {
            let Some(account) = session.account(id) else {
                continue;
            };
            if account.capability(MAIL_CAPABILITY).is_none() {
                continue;
            }
            if account_is_eligible(&session, id) {
                sending.push(id.clone());
            }
            accounts.push(SessionMailAccount {
                id: id.clone(),
                name: clean_account_name(account.name()).unwrap_or_default(),
                personal: account.is_personal(),
                access: Access::Nothing,
            });
        }
        (accounts, sending)
    };
    let identities = connected
        .call_each(
            &[CORE_CAPABILITY, MAIL_CAPABILITY, SUBMISSION_CAPABILITY],
            &sending,
            "Identity/get",
            serde_json::json!({ "ids": null, "properties": ["email"] }),
        )
        .await;
    for (id, answer) in sending.iter().zip(identities) {
        if let Some(account) = accounts.iter_mut().find(|account| account.id == *id) {
            account.access = match answer {
                Some(answer) if answer.settles() => {
                    match sending_addresses(&account.name, &answer) {
                        none if none.is_empty() => Access::Nothing,
                        addresses => Access::Sends(addresses),
                    }
                }
                _ => Access::Unknown,
            };
        }
    }
    let reading = accounts
        .iter()
        .filter(|account| account.access == Access::Nothing)
        .map(|account| account.id.clone())
        .collect::<Vec<_>>();
    let rights = connected
        .call_each(
            &[CORE_CAPABILITY, MAIL_CAPABILITY],
            &reading,
            "Mailbox/get",
            serde_json::json!({ "ids": null, "properties": ["myRights"] }),
        )
        .await;
    for (id, answer) in reading.iter().zip(rights) {
        if let Some(account) = accounts.iter_mut().find(|account| account.id == *id) {
            account.access = match answer {
                Some(Answer::Done(arguments)) if may_read_any(&arguments) => Access::Reads,
                Some(answer) if answer.settles() => Access::Nothing,
                _ => Access::Unknown,
            };
        }
    }
    accounts.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    accounts
}

/// Whether the user may read the mail of any mailbox `Mailbox/get` answered
/// with.
fn may_read_any(arguments: &serde_json::Value) -> bool {
    arguments["list"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|mailbox| mailbox["myRights"]["mayReadItems"] == true)
}

/// The addresses an account named `name` lets the user send from, as its
/// identities in `answer` say: each mailbox once, as its first identity
/// spells it, in the server's order but its name first when the user may
/// send from that. None when the server refused to list them, as Stalwart
/// up to 0.16 does for an account that only shared folders with the user,
/// while it offers to submit mail there.
fn sending_addresses(name: &str, answer: &Answer) -> Vec<String> {
    let Answer::Done(arguments) = answer else {
        return Vec::new();
    };
    let identities = arguments["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|identity| identity["email"].as_str())
        .filter_map(crate::normalize_account_email)
        .collect::<Vec<_>>();
    let mut addresses = Vec::<String>::new();
    // RFC 8621 §6: `*@domain` is no address of its own, but lets the user
    // send from any address at the domain.
    for address in identities.iter().filter(|email| !email.starts_with("*@")) {
        if !addresses
            .iter()
            .any(|known| crate::accounts::same_mailbox(known, address))
        {
            addresses.push(address.clone());
        }
    }
    if let Some(at) = addresses
        .iter()
        .position(|address| crate::accounts::same_mailbox(address, name))
    {
        let named = addresses.remove(at);
        addresses.insert(0, named);
    } else if let Some(named) = crate::normalize_account_email(name)
        && identities
            .iter()
            .any(|email| super::sync::identity_matches(email, &named))
    {
        addresses.insert(0, named);
    }
    addresses
}

/// A mail account a JMAP Session lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMailAccount {
    pub id: String,
    /// What the server calls it. RFC 8620 makes it only a name to show:
    /// Stalwart's is the account's address, Cyrus's the user's login.
    pub name: String,
    /// Whether it's the user's own, rather than shared with them.
    pub personal: bool,
    /// What the user may do in it.
    pub access: Access,
}

/// What the user may do in a mail account a JMAP Session lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Change it and send from it, from these addresses: at least one, and
    /// its own first.
    Sends(Vec<String>),
    /// Read mail in it, but not send from it.
    Reads,
    /// Nothing with its mail: the server shares something else of it, such
    /// as a calendar.
    Nothing,
    /// The server couldn't say just now.
    Unknown,
}

impl SessionMailAccount {
    /// Whether it can be a shared mailbox here.
    pub fn opens(&self) -> bool {
        matches!(self.access, Access::Sends(_) | Access::Reads)
    }

    /// The addresses the user may send from in it, its own first.
    pub fn addresses(&self) -> &[String] {
        match &self.access {
            Access::Sends(addresses) => addresses,
            _ => &[],
        }
    }

    /// What its shared mailbox is called here, in place of an account's
    /// address: the address it sends from, which is its name when the user
    /// may send from that, as on Stalwart, or else its first identity's. One
    /// that can't send has only its name, which needn't be an address: that
    /// of a Cyrus account can be a login such as "user2".
    pub fn address(&self) -> Option<String> {
        match self.addresses().first() {
            Some(address) => Some(address.clone()),
            None => crate::normalize_account_email(&self.name)
                .or_else(|| Some(self.name.clone()))
                .filter(|name| !name.is_empty() && name.len() <= 320),
        }
    }
}

/// Connect through the app's proxy settings.
pub async fn connect_with(
    email: &str,
    username: &str,
    secret: &str,
    server: &str,
    preferred_account_id: Option<&str>,
) -> Result<ConnectedClient> {
    connect_as(
        Owner::App,
        email,
        username,
        secret,
        server,
        SessionAccount::Own(preferred_account_id),
        &mut None,
    )
    .await
}

/// `known` is where the Session was before, if that is known, and takes where
/// it is now. It is looked for when it isn't there any more.
pub(crate) async fn connect_as(
    owner: Owner,
    email: &str,
    username: &str,
    secret: &str,
    server: &str,
    account: SessionAccount<'_>,
    known: &mut Option<Known>,
) -> Result<ConnectedClient> {
    let base_url = normalize_base_url(server, email)?;
    let username = if username.trim().is_empty() {
        email.trim()
    } else {
        username.trim()
    };
    if let Some(before) = known.as_ref() {
        match open_known(owner, &base_url, username, secret, account, before).await {
            Ok(connected) => return Ok(connected),
            // Asking elsewhere at once would be too early for a server that
            // asked to wait.
            Err(Missed::Limited(error)) => return Err(error),
            // Looking for it now could take as long again. The next try does.
            Err(Missed::TimedOut(error)) => {
                *known = None;
                return Err(error);
            }
            Err(Missed::Gone(error)) => {
                tracing::debug!(%error, "JMAP: the Session isn't where it was; looking for it");
            }
        }
    }
    let url = Url::parse(&base_url)
        .map_err(|error| CoreError::Auth(format!("invalid JMAP server address: {error}")))?;
    let (connect_base, session_url) = discover_connection_base(&url, owner).await?;
    let host = connect_base.host_str().unwrap_or_default().to_owned();
    // JMAP deliberately uses standard HTTP authentication without mandating a
    // scheme, and RFC 8620 discourages Basic. Prefer a usable Bearer header,
    // fall back once on 401, then remember only the scheme for this login.
    let cache_key = format!("{connect_base}\n{username}");
    let bearer_supported = can_be_bearer(secret);
    let cached_scheme = authentication_schemes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&cache_key)
        .copied();
    let first_scheme = match cached_scheme {
        Some(AuthenticationScheme::Bearer) if !bearer_supported => AuthenticationScheme::Basic,
        Some(scheme) => scheme,
        None if bearer_supported => AuthenticationScheme::Bearer,
        None => AuthenticationScheme::Basic,
    };
    let second_scheme = match (first_scheme, bearer_supported) {
        (AuthenticationScheme::Bearer, _) => Some(AuthenticationScheme::Basic),
        (AuthenticationScheme::Basic, true) => Some(AuthenticationScheme::Bearer),
        (AuthenticationScheme::Basic, false) => None,
    };
    let (client, scheme) = match connect_authenticated(
        owner,
        connect_base.as_str(),
        &host,
        username,
        secret,
        first_scheme,
    )
    .await
    {
        Ok(client) => (client, first_scheme),
        Err(error) if is_unauthorized(&error) => {
            let Some(second_scheme) = second_scheme else {
                return Err(map_error(error));
            };
            match connect_authenticated(
                owner,
                connect_base.as_str(),
                &host,
                username,
                secret,
                second_scheme,
            )
            .await
            {
                Ok(client) => (client, second_scheme),
                Err(error) => return Err(map_error(error)),
            }
        }
        Err(error) => return Err(map_error(error)),
    };
    remember_authentication_scheme(&cache_key, scheme);
    let http = session_http(owner, &host, client.headers().clone())?;
    let connected = open_account(client, http, &session_url, base_url, account)?;
    *known = Some(Known {
        base: connect_base,
        session_url,
        scheme,
    });
    Ok(connected)
}

/// Why a Session that was known isn't open.
enum Missed {
    Limited(CoreError),
    TimedOut(CoreError),
    Gone(CoreError),
}

impl From<CoreError> for Missed {
    fn from(error: CoreError) -> Self {
        Self::Gone(error)
    }
}

/// Opens the Session where it was before, with one request, over the
/// connection that the ones after it use too.
async fn open_known(
    owner: Owner,
    base_url: &str,
    username: &str,
    secret: &str,
    account: SessionAccount<'_>,
    known: &Known,
) -> std::result::Result<ConnectedClient, Missed> {
    if known.scheme == AuthenticationScheme::Bearer && !can_be_bearer(secret) {
        return Err(CoreError::Auth("the password can't be a token any more".into()).into());
    }
    let host = known.base.host_str().unwrap_or_default();
    let builder = Client::new()
        .proxy(net::proxy::reqwest_proxy(owner))
        .tls_config(net::tls::http_config())
        .credentials(known.scheme.credentials(username, secret))
        .timeout(net::timeouts::scaled(REQUEST_TIMEOUT))
        .follow_redirects([host]);
    let http = session_http(owner, host, builder.headers())?;
    let read = async {
        let response = http
            .get(known.session_url.clone())
            .timeout(net::timeouts::scaled(REQUEST_TIMEOUT))
            .send()
            .await?;
        let body = Client::handle_error(asked_to_wait(response)?)
            .await?
            .bytes()
            .await?;
        let session: Session = serde_json::from_slice(&body)?;
        Ok::<_, jmap_client::Error>((session, body))
    };
    let (session, body) = read.await.map_err(|error| match (limit(&error), error) {
        (Some(limited), _) => Missed::Limited(limited),
        (None, jmap_client::Error::Transport(error)) if error.is_timeout() => {
            let reason = transport_failure(error);
            Missed::TimedOut(CoreError::Network(discovery_failure(host, &reason)))
        }
        (None, error) => Missed::Gone(map_error(error)),
    })?;
    let client = builder
        .open(known.session_url.to_string(), session)
        .map_err(map_error)?;
    let mut connected = open_account(
        client,
        http,
        &known.session_url,
        base_url.to_owned(),
        account,
    )?;
    // jmap-client can't read it, see `max_delayed_send`.
    connected.submission_delay = serde_json::from_slice(&body)
        .ok()
        .map(|session| submission_delay(&session, &connected.account_id));
    let cache_key = format!("{}\n{username}", known.base);
    remember_authentication_scheme(&cache_key, known.scheme);
    Ok(connected)
}

/// Whether `secret` can go out as a Bearer header.
fn can_be_bearer(secret: &str) -> bool {
    secret.is_ascii()
        && reqwest::header::HeaderValue::from_bytes(format!("Bearer {secret}").as_bytes()).is_ok()
}

/// The HTTP client for a session at `host`, whose requests carry `headers`.
fn session_http(
    owner: Owner,
    host: &str,
    mut headers: reqwest::header::HeaderMap,
) -> Result<reqwest::Client> {
    // Each request names its own content type.
    headers.remove(reqwest::header::CONTENT_TYPE);
    // Like jmap-client, follow a few redirects, and only on the session host.
    let redirect_host = host.to_owned();
    net::proxy::http_builder(owner)
        .connect_timeout(net::timeouts::scaled(Duration::from_secs(10)))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else if attempt.url().host_str() == Some(redirect_host.as_str()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .default_headers(headers)
        .build()
        .map_err(|error| CoreError::Network(format!("JMAP client failed: {error}")))
}

/// Opens `account` of the Session that `client` read at `session_url`.
fn open_account(
    mut client: Client,
    http: reqwest::Client,
    session_url: &Url,
    base_url: String,
    account: SessionAccount<'_>,
) -> Result<ConnectedClient> {
    let session = client.session();
    if !session.has_capability(CORE_CAPABILITY) || !session.has_capability(MAIL_CAPABILITY) {
        return Err(CoreError::Jmap(
            "server session does not advertise JMAP Core and Mail capabilities".into(),
        ));
    }
    validate_session_endpoints(&session, session_url)?;
    let account_id = match account {
        SessionAccount::Shared(id) => {
            if !lists_mail(&session, id) {
                return Err(CoreError::Auth(NO_LONGER_SHARED.into()));
            }
            id.to_owned()
        }
        SessionAccount::Own(_) if !session.has_capability(SUBMISSION_CAPABILITY) => {
            return Err(CoreError::Jmap(
                "server does not advertise JMAP EmailSubmission".into(),
            ));
        }
        SessionAccount::Own(Some(preferred)) => {
            if !account_is_eligible(&session, preferred) {
                return Err(CoreError::Auth(
                    "the selected JMAP Mail account is no longer writable or available; reconnect the account"
                        .into(),
                ));
            }
            preferred.to_owned()
        }
        SessionAccount::Own(None) => session
            .primary_accounts()
            .find(|(capability, account_id)| {
                capability.as_str() == MAIL_CAPABILITY && account_is_eligible(&session, account_id)
            })
            .map(|(_, account_id)| account_id.clone())
            .or_else(|| {
                session
                    .accounts()
                    .find(|account_id| account_is_eligible(&session, account_id))
                    .cloned()
            })
            .ok_or_else(|| {
                CoreError::Jmap(
                    "no writable JMAP Mail account with EmailSubmission is available".into(),
                )
            })?,
    };
    let shared = matches!(account, SessionAccount::Shared(_));
    let own_account_id = shared
        .then(|| {
            session
                .primary_accounts()
                .find(|(capability, _)| capability.as_str() == MAIL_CAPABILITY)
                .map(|(_, own)| own.clone())
        })
        .flatten()
        .filter(|own| *own != account_id);
    let supports_submission = account_is_eligible(&session, &account_id);
    let may_create_top_level_mailbox = session
        .account(&account_id)
        .and_then(|account| account.capability(MAIL_CAPABILITY))
        .and_then(|capability| match capability {
            Capabilities::Mail(mail) => Some(mail.may_create_top_level_mailbox()),
            _ => None,
        })
        .or_else(|| {
            session
                .mail_capabilities()
                .map(|mail| mail.may_create_top_level_mailbox())
        })
        .unwrap_or(false);
    drop(session);
    client.set_default_account_id(account_id.clone());

    Ok(ConnectedClient {
        client,
        http,
        timeout: net::timeouts::scaled(REQUEST_TIMEOUT),
        session_changed: AtomicBool::new(false),
        account_id,
        shared,
        own_account_id,
        uploads_to_own: AtomicBool::new(false),
        older_mail: Mutex::default(),
        base_url,
        supports_submission,
        may_create_top_level_mailbox,
        asks_apart: AtomicBool::new(false),
        submission_delay: None,
    })
}

fn submission_delay(session: &serde_json::Value, account_id: &str) -> u64 {
    session["accounts"][account_id]["accountCapabilities"][SUBMISSION_CAPABILITY]["maxDelayedSend"]
        .as_u64()
        .unwrap_or(0)
}

fn authentication_schemes() -> &'static Mutex<HashMap<String, AuthenticationScheme>> {
    AUTHENTICATION_SCHEMES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_authentication_scheme(cache_key: &str, scheme: AuthenticationScheme) {
    authentication_schemes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(cache_key.to_owned(), scheme);
}

/// Discover the Session before sending credentials. The upstream client can
/// follow redirects on one host, so a cross-host redirect is usable only when
/// the destination also publishes the same Session via its own well-known URL.
async fn discover_connection_base(base_url: &Url, owner: Owner) -> Result<(Url, Url)> {
    let session_url = discover_session_url(base_url, owner).await?;
    if session_url.origin() == base_url.origin() {
        return Ok((base_url.clone(), session_url));
    }

    let mut target_base = session_url.clone();
    target_base.set_path("");
    target_base.set_query(None);
    target_base.set_fragment(None);
    let target_session_url = discover_session_url(&target_base, owner).await?;
    if target_session_url != session_url {
        return Err(CoreError::Jmap(
            "redirected JMAP host does not publish the same Session through /.well-known/jmap"
                .into(),
        ));
    }
    Ok((target_base, session_url))
}

/// Resolve the well-known resource without sending credentials.
async fn discover_session_url(base_url: &Url, owner: Owner) -> Result<Url> {
    let start = base_url
        .join(&format!(
            "{}/.well-known/jmap",
            base_url.path().trim_end_matches('/')
        ))
        .map_err(|error| CoreError::Jmap(format!("invalid JMAP discovery URL: {error}")))?;
    resolve_session_url(start, base_url.scheme() == "http", owner).await
}

/// Why discovery failed at `host`, which the person may not have typed: it can
/// come from the mail address or a redirect. A host such as
/// connect.example.com is left out where its name alone would make the text
/// read as a lost connection, which decides how the queue tries again.
fn discovery_failure(host: &str, reason: &str) -> String {
    let named = format!("JMAP discovery at {host} failed: {reason}");
    let unnamed = format!("JMAP discovery failed: {reason}");
    let lost = crate::queue::is_connection_failure;
    if lost(&named) == lost(&unnamed) {
        named
    } else {
        unnamed
    }
}

async fn resolve_session_url(
    mut current: Url,
    allow_local_http: bool,
    owner: Owner,
) -> Result<Url> {
    let http = net::proxy::http_builder(owner)
        .timeout(net::timeouts::scaled(std::time::Duration::from_secs(30)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| CoreError::Network(format!("JMAP discovery client failed: {error}")))?;
    for redirect_count in 0..=MAX_DISCOVERY_REDIRECTS {
        let response = http.get(current.clone()).send().await.map_err(|error| {
            let host = current.host_str().unwrap_or_default();
            CoreError::Network(discovery_failure(host, &transport_failure(error)))
        })?;
        // jmap-client, which asks here next, doesn't pass on how long. A 429
        // is for whoever asks without signing in, which servers count apart.
        let response = if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            asked_to_wait(response).map_err(map_error)?
        } else {
            response
        };
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(current);
        }
        if redirect_count == MAX_DISCOVERY_REDIRECTS {
            return Err(CoreError::Jmap(
                "JMAP discovery redirected too many times".into(),
            ));
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .ok_or_else(|| CoreError::Jmap("JMAP discovery redirect has no Location".into()))?
            .to_str()
            .map_err(|_| {
                CoreError::Jmap("JMAP discovery redirect has an invalid Location".into())
            })?;
        let next = current
            .join(location)
            .map_err(|_| CoreError::Jmap("JMAP discovery redirect has an invalid URL".into()))?;
        if next.host().is_none()
            || !next.username().is_empty()
            || next.password().is_some()
            || next.fragment().is_some()
        {
            return Err(CoreError::Jmap(
                "JMAP discovery redirected to an invalid URL".into(),
            ));
        }
        let local_http = allow_local_http
            && next.scheme() == "http"
            && next.host().is_some_and(|host| match host {
                url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
                url::Host::Ipv4(address) => address.is_loopback(),
                url::Host::Ipv6(address) => address.is_loopback(),
            });
        if next.scheme() != "https" && !local_http {
            return Err(CoreError::Jmap(
                "JMAP discovery redirected to an insecure URL".into(),
            ));
        }
        current = next;
    }
    unreachable!("the redirect limit returns an error")
}

async fn connect_authenticated(
    owner: Owner,
    base_url: &str,
    host: &str,
    username: &str,
    secret: &str,
    scheme: AuthenticationScheme,
) -> std::result::Result<Client, jmap_client::Error> {
    Client::new()
        .proxy(net::proxy::reqwest_proxy(owner))
        .tls_config(net::tls::http_config())
        .credentials(scheme.credentials(username, secret))
        .timeout(net::timeouts::scaled(REQUEST_TIMEOUT))
        // Public cross-host redirects are resolved before authentication.
        // The library may follow same-host redirects from this well-known URL.
        .follow_redirects([host])
        .connect(base_url.trim_end_matches('/'))
        .await
}

fn is_authentication_rejection(error: &jmap_client::Error) -> bool {
    has_status(error, 401) || has_status(error, 403)
}

/// Whether the server answered a request with the HTTP `status`.
fn has_status(error: &jmap_client::Error, status: u32) -> bool {
    match error {
        jmap_client::Error::Problem(problem) => problem.status() == Some(status),
        jmap_client::Error::Server(message) => message.starts_with(&format!("{status} ")),
        _ => false,
    }
}

/// The server didn't answer within the request timeout. Asking for fewer
/// objects may still work.
pub fn is_timeout(error: &jmap_client::Error) -> bool {
    matches!(error, jmap_client::Error::Transport(source) if source.is_timeout())
}

fn is_unauthorized(error: &jmap_client::Error) -> bool {
    has_status(error, 401)
}

/// Whether the Session lists the account with its mail.
fn lists_mail(session: &Session, account_id: &str) -> bool {
    session
        .account(account_id)
        .is_some_and(|account| account.capability(MAIL_CAPABILITY).is_some())
}

/// Whether the user can change the account's mail and send from it.
fn account_is_eligible(session: &Session, account_id: &str) -> bool {
    session.account(account_id).is_some_and(|account| {
        !account.is_read_only()
            && account.capability(MAIL_CAPABILITY).is_some()
            && account.capability(SUBMISSION_CAPABILITY).is_some()
    })
}

fn validate_session_endpoints(session: &Session, discovery: &Url) -> Result<()> {
    for (name, value) in [
        ("apiUrl", session.api_url()),
        ("downloadUrl", session.download_url()),
        ("uploadUrl", session.upload_url()),
        ("eventSourceUrl", session.event_source_url()),
    ] {
        validate_session_endpoint(name, value, discovery)?;
    }
    Ok(())
}

fn validate_session_endpoint(name: &str, value: &str, discovery: &Url) -> Result<()> {
    let expanded = [
        "accountId",
        "blobId",
        "type",
        "name",
        "types",
        "closeafter",
        "ping",
    ]
    .into_iter()
    .fold(value.to_owned(), |url, parameter| {
        url.replace(&format!("{{{parameter}}}"), "x")
    });
    let endpoint = Url::parse(&expanded)
        .map_err(|error| CoreError::Jmap(format!("Session {name} is not a valid URL: {error}")))?;
    if !endpoint.username().is_empty() || endpoint.password().is_some() {
        return Err(CoreError::Jmap(format!(
            "Session {name} must not contain embedded credentials"
        )));
    }
    if endpoint.scheme() == "https" {
        return Ok(());
    }
    let discovery_is_loopback = discovery.host().is_some_and(|host| match host {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    });
    let local_development = discovery.scheme() == "http"
        && endpoint.scheme() == "http"
        && endpoint.host_str() == discovery.host_str()
        && endpoint.port_or_known_default() == discovery.port_or_known_default()
        && discovery_is_loopback;
    if local_development {
        Ok(())
    } else {
        Err(CoreError::Jmap(format!("Session {name} must use HTTPS")))
    }
}

/// jmap-client keeps only the status of an HTTP error that isn't a problem
/// details object, so the wait a server named rides in the error's message,
/// after the status.
const NAMED_WAIT: &str = "; retry after ";

/// A server asks to wait with 429, or with 503 and how long to wait (RFC
/// 9110 sections 15.6.4 and 10.2.3). Without a time, a 503 is any other
/// server error.
fn asked_to_wait(response: reqwest::Response) -> jmap_client::Result<reqwest::Response> {
    let status = response.status();
    let wait = net::retry_after::of(response.headers());
    match (status.as_u16(), wait) {
        (429, wait) | (503, wait @ Some(_)) => Err(jmap_client::Error::Server(match wait {
            Some(wait) => format!(
                "{status}{NAMED_WAIT}{} ms",
                u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
            ),
            None => status.to_string(),
        })),
        _ => Ok(response),
    }
}

/// The most that a compressed answer may unpack to.
const MOST_UNPACKED: u64 = 256 * 1024 * 1024;

/// The response with its body unpacked, if the server compressed it.
async fn unpacked(mut response: reqwest::Response) -> jmap_client::Result<reqwest::Response> {
    use reqwest::header::{CONTENT_ENCODING, CONTENT_LENGTH};
    let encoding = response.headers().get(CONTENT_ENCODING);
    if !encoding.is_some_and(|name| name.as_bytes().eq_ignore_ascii_case(b"gzip")) {
        return Ok(response);
    }
    let status = response.status();
    let mut headers = std::mem::take(response.headers_mut());
    headers.remove(CONTENT_ENCODING);
    headers.remove(CONTENT_LENGTH);
    let body = unpack(&response.bytes().await?, MOST_UNPACKED).map_err(|error| {
        jmap_client::Error::Internal(format!("the compressed answer can't be read: {error}"))
    })?;
    let mut unpacked = hyper::Response::new(body);
    *unpacked.status_mut() = status;
    *unpacked.headers_mut() = headers;
    Ok(unpacked.into())
}

/// What `packed` holds, compressed as gzip, if that is no more than `most`
/// bytes.
fn unpack(packed: &[u8], most: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    if packed.is_empty() {
        return Ok(Vec::new());
    }
    // The end says how long it is, which saves growing step by step. It only
    // counts as far as the compression can go.
    let says = packed
        .last_chunk()
        .map_or(0, |end| u32::from_le_bytes(*end));
    let room = u64::from(says).min(packed.len() as u64 * 1032).min(most);
    let mut body = Vec::with_capacity(usize::try_from(room).unwrap_or(0));
    let mut unpacked = flate2::read::MultiGzDecoder::new(packed).take(most + 1);
    unpacked.read_to_end(&mut body)?;
    if body.len() as u64 > most {
        return Err(std::io::Error::other("it is too large"));
    }
    Ok(body)
}

/// The server asked to wait: an HTTP 429, a 503 that said how long, or too
/// many requests at once (RFC 8620 section 3.6.1).
fn limit(error: &jmap_client::Error) -> Option<CoreError> {
    let limited = |kind, retry_after, detail: &str| CoreError::RateLimited {
        service: "the JMAP server".into(),
        kind,
        retry_after,
        detail: detail.to_owned(),
    };
    match error {
        jmap_client::Error::Server(message) => {
            let (status, wait) = match message.split_once(NAMED_WAIT) {
                Some((status, wait)) => (
                    status,
                    wait.strip_suffix(" ms")
                        .and_then(|millis| millis.parse().ok())
                        .map(Duration::from_millis),
                ),
                None => (message.as_str(), None),
            };
            if status.starts_with("429 ") {
                Some(limited(LimitKind::Requests, wait, status))
            } else if status.starts_with("503 ") && wait.is_some() {
                Some(limited(LimitKind::Busy, wait, status))
            } else {
                None
            }
        }
        jmap_client::Error::Problem(problem) => {
            let too_many_at_once = matches!(
                problem.error(),
                jmap_client::core::error::ProblemType::JMAP(
                    jmap_client::core::error::JMAPError::Limit
                )
            ) && problem.limit() == Some("maxConcurrentRequests");
            if too_many_at_once {
                Some(limited(LimitKind::Connections, None, &shown(problem)))
            } else if problem.status() == Some(429) {
                Some(limited(LimitKind::Requests, None, &shown(problem)))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// An error with the server's own words, on one line and no longer than a
/// notice can take.
pub(crate) fn shown(error: &impl std::fmt::Display) -> String {
    crate::http_body::single_line_excerpt(&error.to_string(), 512)
}

pub fn map_error(error: jmap_client::Error) -> CoreError {
    if let Some(limited) = limit(&error) {
        return limited;
    }
    match error {
        _ if is_authentication_rejection(&error) => {
            CoreError::Auth("JMAP rejected the password, app password, or API token".into())
        }
        jmap_client::Error::Transport(source) if source.is_timeout() || source.is_connect() => {
            CoreError::Network(format!(
                "JMAP request failed: {}",
                transport_failure(source)
            ))
        }
        jmap_client::Error::Transport(source) => CoreError::Jmap(transport_failure(source)),
        jmap_client::Error::Problem(_) => CoreError::Jmap(shown(&error)),
        _ if is_refusal(&error) => CoreError::JmapRefused(error.to_string()),
        _ => CoreError::Jmap(error.to_string()),
    }
}

/// Whether the server couldn't be reached or dropped the connection, or the
/// proxy in front of it said so (RFC 9110 sections 15.6.3 to 15.6.5). A 503
/// that names how long to wait isn't here, see [`asked_to_wait`].
pub(crate) fn is_unreached(error: &CoreError) -> bool {
    match error {
        CoreError::Network(_) => true,
        CoreError::Jmap(message) => {
            crate::queue::is_connection_failure(message)
                || ["502", "503", "504"]
                    .iter()
                    .any(|status| message.starts_with(&format!("Server failed: {status} ")))
        }
        _ => error.never_connected(),
    }
}

/// Whether the server doesn't let this account make the change, for the
/// object (RFC 8620 section 5.3) or the whole account (section 3.6.2), or
/// can't take it as it is, for its size, its properties, a full quota or too
/// many labels on the message (RFC 8621 section 4.6). A blob that isn't found
/// is not among them, as the next try uploads it again.
pub(crate) fn is_refusal(error: &jmap_client::Error) -> bool {
    match error {
        jmap_client::Error::Set(error) => matches!(
            error.type_,
            SetErrorType::Forbidden
                | SetErrorType::OverQuota
                | SetErrorType::TooLarge
                | SetErrorType::InvalidPatch
                | SetErrorType::InvalidProperties
                | SetErrorType::TooManyKeywords
                | SetErrorType::TooManyMailboxes
        ),
        jmap_client::Error::Method(error) => matches!(
            error.p_type,
            MethodErrorType::Forbidden | MethodErrorType::AccountReadOnly
        ),
        _ => false,
    }
}

/// The server's own words in an error for an object of a /set (RFC 8620
/// section 5.3) or for the whole call (section 3.6.2): the description, which
/// a server may leave out.
pub(crate) fn server_words(reason: &str) -> Option<&str> {
    let (what, error) = reason.split_once(" failed: ")?;
    let (kind, words) = error.split_once(": ")?;
    let object = what == "Set";
    if !(object || what.contains('/')) || what.contains(' ') || kind.contains(' ') {
        return None;
    }
    let words = match words.rsplit_once(" (properties: ") {
        Some((words, rest)) if object && rest.ends_with(')') => words,
        _ => words,
    };
    let words = words.trim();
    (!words.is_empty()).then_some(words)
}

/// What went wrong in an HTTP exchange, in place of reqwest's generic "error
/// sending request": no answer in time, or the innermost cause, such as a
/// refused connection, a failed DNS lookup or an untrusted certificate. A
/// failed TLS handshake isn't worded as a failure to connect, which the
/// reader would take for a connection problem (#1116). The address stays out:
/// it may hold the ids of the account and its mail.
pub(crate) fn transport_failure(error: reqwest::Error) -> String {
    if error.is_timeout() {
        return "the server did not answer in time".into();
    }
    let error = error.without_url();
    let mut cause: &(dyn std::error::Error + 'static) = &error;
    let mut nested = false;
    while let Some(source) = cause.source() {
        cause = source;
        nested = true;
    }
    if crate::net::tls::is_handshake_failure(&error) {
        // The server was reached: this isn't a failure to connect.
        format!("the TLS handshake failed: {cause}")
    } else if error.is_connect() {
        format!("could not connect: {cause}")
    } else if nested {
        format!("{error}: {cause}")
    } else {
        error.to_string()
    }
}

pub fn supports_mail(client: &Client) -> bool {
    client.session().has_capability(URI::Mail.as_ref())
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod session_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn the_longest_hold_comes_from_the_account_capability() {
        // RFC 8621 and Fastmail: extensions as an object, which jmap-client
        // cannot read.
        let session = serde_json::json!({
            "accounts": {"u1": {"accountCapabilities": {SUBMISSION_CAPABILITY: {
                "maxDelayedSend": 44_236_800,
                "submissionExtensions": {"futurerelease": [], "size": ["50000000"]}
            }}}}
        });
        assert_eq!(submission_delay(&session, "u1"), 44_236_800);
        assert_eq!(submission_delay(&session, "u2"), 0);
        let none = serde_json::json!({"accounts": {"u1": {"accountCapabilities": {
            SUBMISSION_CAPABILITY: {"maxDelayedSend": 0, "submissionExtensions": {}}
        }}}});
        assert_eq!(submission_delay(&none, "u1"), 0);
    }

    #[test]
    fn a_shared_account_sends_from_its_identities_and_its_name_first() {
        let identities = |emails: &[&str]| {
            Answer::Done(serde_json::json!({
                "list": emails
                    .iter()
                    .map(|email| serde_json::json!({ "email": email }))
                    .collect::<Vec<_>>(),
            }))
        };
        // Each mailbox once, as its first identity spells it.
        assert_eq!(
            sending_addresses(
                "team@example.test",
                &identities(&[
                    "sales@example.test",
                    "Team@Example.test",
                    "Sales@example.test",
                    "team@example.test"
                ])
            ),
            ["Team@example.test", "sales@example.test"]
        );
        // `*@domain` is no address, but lets the name be one.
        let wildcard = identities(&["*@example.test", "help@example.test"]);
        assert_eq!(
            sending_addresses("team@example.test", &wildcard),
            ["team@example.test", "help@example.test"]
        );
        assert_eq!(
            sending_addresses("team@other.test", &wildcard),
            ["help@example.test"]
        );
        assert!(sending_addresses("IT team", &identities(&["*@example.test"])).is_empty());
        let refused = Answer::Failed {
            kind: "accountNotSupportedByMethod".into(),
            description: None,
        };
        assert!(sending_addresses("team@example.test", &refused).is_empty());
    }

    /// A shared mailbox goes with its mail when the server shares nothing in
    /// it any longer, so an error that may pass never says that.
    #[test]
    fn only_a_refusal_settles_what_an_account_allows() {
        let failed = |kind: &str| Answer::Failed {
            kind: kind.into(),
            description: None,
        };
        for kind in [
            "accountNotFound",
            "accountNotSupportedByMethod",
            "forbidden",
            "unknownMethod",
        ] {
            assert!(failed(kind).settles(), "{kind}");
        }
        assert!(Answer::Done(serde_json::json!({ "list": [] })).settles());
        for kind in [
            "serverFail",
            "serverPartialFail",
            "serverUnavailable",
            "requestTooLarge",
            "aServersOwnError",
        ] {
            assert!(!failed(kind).settles(), "{kind}");
        }
    }

    async fn read_request_head(stream: &mut tokio::net::TcpStream) -> String {
        let mut request = Vec::with_capacity(1024);
        let mut chunk = [0; 1024];
        loop {
            let size = stream.read(&mut chunk).await.unwrap();
            if size == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..size]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
            assert!(request.len() <= 16 * 1024, "request headers are too large");
        }
        String::from_utf8(request).unwrap()
    }

    pub(super) fn session_body(origin: &str, with_submission: bool) -> String {
        let core = serde_json::json!({
            "maxSizeUpload": 50_000_000,
            "maxConcurrentUpload": 4,
            "maxSizeRequest": 10_000_000,
            "maxConcurrentRequests": 4,
            "maxCallsInRequest": 16,
            "maxObjectsInGet": 500,
            "maxObjectsInSet": 500,
            "collationAlgorithms": []
        });
        let mail = serde_json::json!({
            "maxMailboxesPerEmail": null,
            "maxMailboxDepth": 10,
            "maxSizeMailboxName": 255,
            "maxSizeAttachmentsPerEmail": 50_000_000,
            "emailQuerySortOptions": ["receivedAt"],
            "mayCreateTopLevelMailbox": true
        });
        let submission = serde_json::json!({
            "maxDelayedSend": 0,
            "submissionExtensions": []
        });
        let mut capabilities = serde_json::Map::from_iter([
            (CORE_CAPABILITY.into(), core),
            (MAIL_CAPABILITY.into(), mail.clone()),
        ]);
        let mut account_capabilities = serde_json::Map::from_iter([(MAIL_CAPABILITY.into(), mail)]);
        if with_submission {
            capabilities.insert(SUBMISSION_CAPABILITY.into(), submission.clone());
            account_capabilities.insert(SUBMISSION_CAPABILITY.into(), submission);
        }
        serde_json::json!({
            "capabilities": capabilities,
            "accounts": {
                "mail-account": {
                    "name": "Test",
                    "isPersonal": true,
                    "isReadOnly": false,
                    "accountCapabilities": account_capabilities
                }
            },
            "primaryAccounts": { (MAIL_CAPABILITY): "mail-account" },
            "username": "me@example.test",
            "apiUrl": format!("{origin}/api"),
            "downloadUrl": format!("{origin}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
            "uploadUrl": format!("{origin}/upload/{{accountId}}"),
            "eventSourceUrl": format!("{origin}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
            "state": "session-1"
        })
        .to_string()
    }

    pub(crate) async fn session_server(
        with_submission: bool,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let body = session_body(&origin, with_submission);
        let task = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let _ = read_request_head(&mut stream).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (origin, task)
    }

    async fn authentication_server(
        expected_authorization: &'static str,
        request_count: usize,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let body = session_body(&origin, true);
        let task = tokio::spawn(async move {
            let mut authorizations = Vec::new();
            for _ in 0..request_count {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request_head(&mut stream).await;
                let authorization = request
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("authorization: ")
                            .or_else(|| line.strip_prefix("Authorization: "))
                    })
                    .unwrap_or_default()
                    .trim_end_matches('\r')
                    .to_owned();
                let authenticated = authorization == expected_authorization;
                authorizations.push(authorization);
                let response = if authenticated {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain\r\nContent-Length: 12\r\nConnection: close\r\n\r\nUnauthorized"
                        .to_owned()
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            authorizations
        });
        (origin, task)
    }

    #[test]
    fn normalizes_discovery_origins_and_conventional_endpoints() {
        assert_eq!(
            normalize_base_url("mail.example.test", "me@example.test").unwrap(),
            "https://mail.example.test"
        );
        assert_eq!(
            normalize_base_url("https://mail.example.test/.well-known/jmap", "x@y").unwrap(),
            "https://mail.example.test"
        );
        assert_eq!(
            normalize_base_url("", "me@example.test").unwrap(),
            "https://example.test"
        );
    }

    #[test]
    fn refuses_cleartext_remote_credentials_but_allows_local_development() {
        assert!(normalize_base_url("http://mail.example.test", "x@y").is_err());
        assert_eq!(
            normalize_base_url("http://127.0.0.1:8080", "x@y").unwrap(),
            "http://127.0.0.1:8080"
        );
    }

    #[test]
    fn rejects_embedded_credentials_and_preserves_proxy_prefixes() {
        assert!(normalize_base_url("https://user:secret@mail.example.test", "x@y").is_err());
        assert_eq!(
            normalize_base_url("https://mail.example.test/mail", "x@y").unwrap(),
            "https://mail.example.test/mail"
        );
        assert_eq!(
            normalize_base_url("https://mail.example.test/mail/.well-known/jmap", "x@y").unwrap(),
            "https://mail.example.test/mail"
        );
        assert_eq!(
            normalize_base_url("https://mail.example.test/jmap", "x@y").unwrap(),
            "https://mail.example.test"
        );
    }

    #[tokio::test]
    async fn authenticated_discovery_selects_mail_account_and_requires_submission() {
        let (origin, server) = session_server(true).await;
        let connected = connect_with(
            "me@example.test",
            "me@example.test",
            "app-password",
            &origin,
            None,
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(connected.account_id, "mail-account");
        assert!(connected.supports_submission);

        let (origin, server) = session_server(false).await;
        let error = connect_with(
            "me@example.test",
            "me@example.test",
            "app-password",
            &origin,
            None,
        )
        .await
        .err()
        .expect("receive-only JMAP must be rejected");
        server.await.unwrap();
        assert!(error.to_string().contains("EmailSubmission"));
    }

    #[tokio::test]
    async fn bearer_token_authentication_is_supported() {
        let (origin, server) = authentication_server("Bearer api-token", 2).await;
        connect_with(
            "me@example.test",
            "me@example.test",
            "api-token",
            &origin,
            None,
        )
        .await
        .unwrap();

        assert_eq!(server.await.unwrap(), ["", "Bearer api-token"]);
    }

    #[tokio::test]
    async fn basic_authentication_falls_back_once_and_is_cached() {
        let (origin, server) =
            authentication_server("Basic bWVAZXhhbXBsZS50ZXN0OmFwcC1wYXNzd29yZA==", 5).await;
        for _ in 0..2 {
            connect_with(
                "me@example.test",
                "me@example.test",
                "app-password",
                &origin,
                None,
            )
            .await
            .unwrap();
        }

        assert_eq!(
            server.await.unwrap(),
            [
                "",
                "Bearer app-password",
                "Basic bWVAZXhhbXBsZS50ZXN0OmFwcC1wYXNzd29yZA==",
                "",
                "Basic bWVAZXhhbXBsZS50ZXN0OmFwcC1wYXNzd29yZA==",
            ]
        );
    }

    #[tokio::test]
    async fn secrets_that_cannot_be_bearer_headers_use_basic_directly() {
        let (origin, server) =
            authentication_server("Basic bWVAZXhhbXBsZS50ZXN0OnDDpHNzd29yZA==", 2).await;
        connect_with(
            "me@example.test",
            "me@example.test",
            "pässword",
            &origin,
            None,
        )
        .await
        .unwrap();

        assert_eq!(
            server.await.unwrap(),
            ["", "Basic bWVAZXhhbXBsZS50ZXN0OnDDpHNzd29yZA=="]
        );
    }

    #[tokio::test]
    async fn discovers_cross_host_redirect_via_destination_well_known_url() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_origin = format!("http://localhost:{}", target.local_addr().unwrap().port());
        let session_url = format!("{target_origin}/jmap/session");
        let session = session_body(&target_origin, true);
        let target_task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..7 {
                let (mut stream, _) = target.accept().await.unwrap();
                let request = read_request_head(&mut stream).await;
                let well_known = request.starts_with("GET /.well-known/jmap ");
                let authenticated = request.contains("Bearer api-token");
                requests.push(request);
                let response = if well_known {
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: /jmap/session\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else if authenticated {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        session.len(),
                        session
                    )
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_origin = format!("http://{}", source.local_addr().unwrap());
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: {session_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let source_task = tokio::spawn(async move {
            let (mut stream, _) = source.accept().await.unwrap();
            let request = read_request_head(&mut stream).await;
            stream.write_all(redirect.as_bytes()).await.unwrap();
            request
        });

        let connected = connect_with(
            "me@example.test",
            "me@example.test",
            "api-token",
            &source_origin,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            connected.client.session_url(),
            format!("{target_origin}/.well-known/jmap")
        );
        assert_eq!(connected.base_url, source_origin);
        assert_eq!(connected.account_id, "mail-account");
        connected.client.refresh_session().await.unwrap();
        let source_request = source_task.await.unwrap();
        let target_requests = target_task.await.unwrap();
        assert!(
            !source_request
                .to_ascii_lowercase()
                .contains("authorization:")
        );
        assert!(target_requests[0].starts_with("GET /jmap/session "));
        assert!(target_requests[1].starts_with("GET /.well-known/jmap "));
        assert!(target_requests[2].starts_with("GET /jmap/session "));
        assert!(
            target_requests[..3]
                .iter()
                .all(|request| { !request.to_ascii_lowercase().contains("authorization:") })
        );
        assert!(
            target_requests[3..]
                .iter()
                .all(|request| { request.contains("Bearer api-token") })
        );
    }

    #[tokio::test]
    async fn rejects_cross_host_target_without_matching_well_known_url() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_origin = format!("http://localhost:{}", target.local_addr().unwrap().port());
        let session_url = format!("{target_origin}/custom/session");
        let target_task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = target.accept().await.unwrap();
                let request = read_request_head(&mut stream).await;
                requests.push(request);
                stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
            }
            requests
        });
        let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_origin = format!("http://{}", source.local_addr().unwrap());
        let source_task = tokio::spawn(async move {
            let (mut stream, _) = source.accept().await.unwrap();
            let request = read_request_head(&mut stream).await;
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: {session_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(redirect.as_bytes()).await.unwrap();
            request
        });

        let error = connect_with("me@example.test", "", "api-token", &source_origin, None)
            .await
            .err()
            .expect("a different destination well-known URL must be rejected");
        assert!(
            error
                .to_string()
                .contains("does not publish the same Session")
        );
        assert!(
            !source_task
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization:")
        );
        let target_requests = target_task.await.unwrap();
        assert!(target_requests[0].starts_with("GET /custom/session "));
        assert!(target_requests[1].starts_with("GET /.well-known/jmap "));
        assert!(
            target_requests
                .iter()
                .all(|request| { !request.to_ascii_lowercase().contains("authorization:") })
        );
    }

    #[tokio::test]
    async fn rejects_discovery_redirect_to_cleartext_remote_host() {
        let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_origin = format!("http://{}", source.local_addr().unwrap());
        let source_task = tokio::spawn(async move {
            let (mut stream, _) = source.accept().await.unwrap();
            let request = read_request_head(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: http://mail.example.test/session\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            request
        });

        let error = connect_with("me@example.test", "", "secret", &source_origin, None)
            .await
            .err()
            .expect("cleartext remote redirect must fail");
        assert!(error.to_string().contains("insecure URL"));
        assert!(
            !source_task
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization:")
        );
    }

    /// A connection to a server on a slow line, which waits a second where an
    /// account waits 30. The blob it's asked for says how it answers, and so
    /// does the content type of an upload.
    async fn on_a_slow_line() -> (ConnectedClient, tokio::task::JoinHandle<()>) {
        async fn answer(mut stream: tokio::net::TcpStream, session: String) {
            const TENTH: &str = "ten bytes.";
            let mut request = Vec::new();
            let mut chunk = vec![0; 64 * 1024];
            let (head, body) = loop {
                let size = stream.read(&mut chunk).await.unwrap();
                if size == 0 {
                    return;
                }
                request.extend_from_slice(&chunk[..size]);
                if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    let head = String::from_utf8(request[..end].to_vec()).unwrap();
                    break (head.to_ascii_lowercase(), request.len() - end - 4);
                }
            };
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |length| length.trim().parse::<usize>().unwrap());
            let mut left = length - body;
            while left > 0 {
                let size = stream.read(&mut chunk).await.unwrap();
                assert_ne!(size, 0, "the upload ended early");
                left -= size;
            }
            let pause = std::time::Duration::from_millis;
            let ok = |length: usize| {
                format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")
            };
            let reply = if head.starts_with("post /upload/") {
                tokio::time::sleep(pause(1500)).await;
                r#"{"accountId":"mail-account","blobId":"b","type":"message/rfc822","size":1}"#
                    .to_owned()
            } else if head.starts_with("get /download/") {
                if head.contains("/silent/") {
                    std::future::pending::<()>().await;
                }
                stream.write_all(ok(100).as_bytes()).await.unwrap();
                for _ in 0..10 {
                    stream.write_all(TENTH.as_bytes()).await.unwrap();
                    if head.contains("/stops/") {
                        std::future::pending::<()>().await;
                    }
                    tokio::time::sleep(pause(200)).await;
                }
                return;
            } else {
                session
            };
            let reply = format!("{}{reply}", ok(reply.len()));
            // One that gave up closed the connection.
            let _ = stream.write_all(reply.as_bytes()).await;
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let session = session_body(&origin, true);
        let task = tokio::spawn(async move {
            let mut answers = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                answers.spawn(answer(stream, session.clone()));
            }
        });
        let mut connected = connect_with("me@example.test", "", "secret", &origin, None)
            .await
            .unwrap();
        connected.timeout = std::time::Duration::from_secs(1);
        (connected, task)
    }

    /// A message on a slow line takes longer than a small request may, and
    /// comes for as long as its data does (#1701).
    #[tokio::test]
    async fn issue_1701_a_jmap_message_comes_for_as_long_as_data_does() {
        use crate::jmap::sync::download_message_bounded;

        let (connected, server) = on_a_slow_line().await;
        // Two seconds in all, without a pause near the limit of one.
        let whole = download_message_bounded(&connected, "slow").await.unwrap();
        assert_eq!(whole.len(), 100);

        // One that stops in the middle, or never starts, ends all the same.
        for blob in ["stops", "silent"] {
            let started = std::time::Instant::now();
            let error = download_message_bounded(&connected, blob)
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("did not answer in time"),
                "{error}"
            );
            let took = started.elapsed();
            assert!(took >= std::time::Duration::from_millis(900), "{took:?}");
            assert!(took < std::time::Duration::from_secs(20), "{took:?}");
        }
        server.abort();
    }

    /// What goes up gets time for its size (#1701).
    #[tokio::test]
    async fn issue_1701_a_jmap_upload_gets_time_for_its_size() {
        let (connected, server) = on_a_slow_line().await;
        // The server answers after a second and a half. 256 KiB have four.
        let large = vec![b'a'; 256 * 1024];
        connected.upload(large, "message/rfc822").await.unwrap();
        let small = connected.upload(b"mail".to_vec(), "message/rfc822").await;
        assert!(is_timeout(&small.err().unwrap()));
        server.abort();
    }

    #[tokio::test]
    async fn transport_failures_say_what_went_wrong() {
        let http = crate::net::tls::client_builder()
            .timeout(std::time::Duration::from_millis(200))
            .build()
            .unwrap();

        // A server that takes the connection but never answers.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_url = format!("http://{}/jmap/", silent.local_addr().unwrap());
        let held = tokio::spawn(async move {
            let _connection = silent.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let error = http.post(&silent_url).send().await.unwrap_err();
        assert!(matches!(
            map_error(jmap_client::Error::Transport(error)),
            CoreError::Network(message)
                if message == "JMAP request failed: the server did not answer in time"
        ));
        held.abort();

        // Nothing listens on this port. Windows retries a refused connection
        // for about two seconds before reporting it, longer than the client's
        // 200 ms timeout, so this request overrides it.
        let (port, _port_in_use) = crate::net::closed_loopback_port();
        let closed_url = format!("http://127.0.0.1:{port}/jmap/");
        let error = http
            .post(&closed_url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .unwrap_err();
        // The OS words the refusal in the system language, so check that the
        // message carries the root cause and that the cause is a refusal,
        // rather than looking for the English word.
        let mut cause: &(dyn std::error::Error + 'static) = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        assert_eq!(
            cause
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::ConnectionRefused),
            "{error:?}"
        );
        let expected = format!("could not connect: {cause}");
        assert_eq!(transport_failure(error), expected);
    }

    /// A TLS handshake that fails reached the server, so it isn't worded
    /// as a failure to connect, and the reader doesn't say to check the
    /// connection for it (#1116).
    #[tokio::test]
    async fn a_failed_tls_handshake_is_not_a_connection_problem() {
        use crate::sync::body_failures::BodyFailure;
        let error = crate::net::tls::failed_handshake().await;
        assert!(crate::net::tls::is_handshake_failure(&error), "{error:?}");
        let mapped = map_error(jmap_client::Error::Transport(error));
        assert!(
            mapped.to_string().contains("the TLS handshake failed: "),
            "{mapped}"
        );
        assert_eq!(BodyFailure::of(&mapped), BodyFailure::Failed, "{mapped}");
    }

    #[tokio::test]
    async fn a_failed_request_keeps_its_address_out_of_the_error() {
        let error = crate::net::unanswered_request("jmap/A1/blob?accept=hidden").await;
        let error = map_error(jmap_client::Error::Transport(error)).to_string();
        assert!(error.contains("error sending request: "), "{error}");
        assert!(
            !error.contains("A1") && !error.contains("hidden"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_failed_discovery_names_the_host_but_no_path() {
        // A server that takes the request and never answers it.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/me/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_request_head(&mut stream).await;
            }
        });
        let failed = discover_session_url(&base.parse().unwrap(), Owner::App).await;
        let error = failed.unwrap_err().to_string();
        server.abort();
        assert!(
            error.contains("JMAP discovery at 127.0.0.1 failed: error sending request"),
            "{error}"
        );
        assert!(!error.contains("/me"), "{error}");
    }

    /// A server counts requests without a sign-in apart from the others, so a
    /// limit on those says nothing of the account's.
    #[tokio::test]
    async fn a_limit_on_the_discovery_leaves_the_sign_in_to_try() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let body = session_body(&origin, true);
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let request = read_request_head(&mut stream).await.to_lowercase();
                let (status, body) = if request.contains("authorization: ") {
                    ("200 OK", body.as_str())
                } else {
                    ("429 Too Many Requests\r\nRetry-After: 600", "")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let connected = connect_with(
            "me@example.test",
            "me@example.test",
            "app-password",
            &origin,
            None,
        )
        .await
        .unwrap();
        server.abort();
        assert_eq!(connected.account_id, "mail-account");
    }

    /// The queue takes "connect", "closed" and "broken" in a text for a lost
    /// connection, so a host with such a name must not bring them in.
    #[test]
    fn the_host_of_a_failed_discovery_decides_nothing() {
        use crate::queue::is_connection_failure;
        let refused = "could not connect: refused";
        let silent = "the server did not answer in time";
        for host in ["connect.example.com", "closed.example", "unbroken.example"] {
            let error = discovery_failure(host, refused);
            assert!(error.contains(host) && is_connection_failure(&error));
            let error = discovery_failure(host, silent);
            assert_eq!(error, format!("JMAP discovery failed: {silent}"));
            assert!(!is_connection_failure(&error));
        }
        assert_eq!(
            discovery_failure("mail.example.com", silent),
            format!("JMAP discovery at mail.example.com failed: {silent}")
        );
    }

    fn packed(text: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packer.write_all(text).unwrap();
        packer.finish().unwrap()
    }

    #[tokio::test]
    async fn answers_and_refusals_come_compressed_where_the_server_does_that() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let session = session_body(&origin, true);
        let server = tokio::spawn(async move {
            let mut posts = 0;
            while let Ok((mut stream, _)) = listener.accept().await {
                let head = read_request_head(&mut stream).await;
                let asks = head.to_lowercase().contains("accept-encoding: gzip");
                let (about, body) = if head.starts_with("POST ") {
                    assert!(asks, "{head}");
                    posts += 1;
                    let answer = br#"{"sessionState":"s","methodResponses":[["Core/echo",{"text":"Gr\u00fc\u00dfe"},"c0"]]}"#;
                    match posts {
                        1 => (
                            "200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip",
                            packed(answer),
                        ),
                        2 => ("200 OK\r\nContent-Type: application/json", answer.to_vec()),
                        3 => (
                            "413 Content Too Large\r\nContent-Encoding: GZIP\r\n\
                             Content-Type: application/problem+json",
                            packed(br#"{"type":"about:blank","title":"The request is too large"}"#),
                        ),
                        _ => (
                            "200 OK\r\nContent-Encoding: gzip",
                            packed(answer)[..30].to_vec(),
                        ),
                    }
                } else {
                    assert!(!asks, "{head}");
                    (
                        "200 OK\r\nContent-Type: application/json",
                        session.clone().into_bytes(),
                    )
                };
                let head = format!(
                    "HTTP/1.1 {about}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });
        let connected = connect_with("me@example.test", "", "secret", &origin, None)
            .await
            .unwrap();
        let ask = || {
            connected.calls(
                &[CORE_CAPABILITY],
                vec![("Core/echo", serde_json::json!({}))],
            )
        };
        for _ in ["compressed", "as it is"] {
            let answers = ask().await.unwrap();
            assert!(
                matches!(&answers[..], [Answer::Done(answer)] if answer["text"] == "Grüße"),
                "{answers:?}"
            );
        }
        let refused = ask().await.unwrap_err().to_string();
        assert!(refused.contains("The request is too large"), "{refused}");
        let broken = ask().await.unwrap_err().to_string();
        assert!(broken.contains("can't be read"), "{broken}");
        server.abort();
    }

    #[test]
    fn a_compressed_answer_unpacks_no_further_than_it_may() {
        let text = vec![b'a'; 100_000];
        let small = packed(&text);
        assert!(small.len() < 1_000);
        assert_eq!(unpack(&small, 100_000).unwrap(), text);
        assert!(unpack(&small, 99_999).is_err());
        // It can come in several pieces, and its end can say anything.
        let two = [packed(b"one "), packed(b"two")].concat();
        assert_eq!(unpack(&two, 100).unwrap(), b"one two");
        let mut wrong = packed(b"one");
        wrong.splice(wrong.len() - 4.., [0xff; 4]);
        assert!(unpack(&wrong, 100).is_err());
        assert!(unpack(b"", 100).unwrap().is_empty());
    }

    async fn answer_once(status: &'static str, headers: &'static str, body: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jmap/", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request_head(&mut stream).await;
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        url
    }

    async fn status_error(status: &'static str, headers: &'static str, body: &str) -> CoreError {
        let url = answer_once(status, headers, body).await;
        let response = crate::net::tls::client_builder()
            .build()
            .unwrap()
            .get(&url)
            .send()
            .await
            .unwrap();
        let error = match asked_to_wait(response) {
            Ok(response) => Client::handle_error(response).await.unwrap_err(),
            Err(error) => error,
        };
        map_error(error)
    }

    #[tokio::test]
    async fn a_server_that_asks_to_wait_is_waited_for() {
        match status_error("429 Too Many Requests", "Retry-After: 30\r\n", "").await {
            CoreError::RateLimited {
                kind: LimitKind::Requests,
                retry_after,
                detail,
                ..
            } => {
                assert_eq!(retry_after, Some(Duration::from_secs(30)));
                assert_eq!(detail, "429 Too Many Requests");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            status_error("429 Too Many Requests", "", "").await,
            CoreError::RateLimited {
                retry_after: None,
                ..
            }
        ));
        assert!(matches!(
            status_error("503 Service Unavailable", "Retry-After: 120\r\n", "").await,
            CoreError::RateLimited {
                kind: LimitKind::Busy,
                retry_after: Some(wait),
                ..
            } if wait == Duration::from_secs(120)
        ));
        // Without a time, a 503 is any other server error.
        assert!(matches!(
            status_error("503 Service Unavailable", "", "").await,
            CoreError::Jmap(_)
        ));
    }

    /// Stalwart names the type of a refusal alone, and Cyrus adds a charset.
    #[tokio::test]
    async fn a_refusal_tells_its_reason_whatever_follows_its_type() {
        for headers in [
            "Content-Type: application/problem+json\r\n",
            "Content-Type: application/problem+json; charset=utf-8\r\n",
            "Content-Type: Application/Problem+JSON ;charset=UTF-8\r\n",
        ] {
            let too_large = r#"{"type":"urn:ietf:params:jmap:error:limit","status":413,
                "title":"The request is too large","limit":"maxSizeRequest"}"#;
            let error = status_error("413 Content Too Large", headers, too_large).await;
            assert!(matches!(error, CoreError::Jmap(_)), "{headers}{error:?}");
            let shown = error.to_string();
            assert!(
                shown.contains("The request is too large"),
                "{headers}{shown}"
            );
            let at_once = r#"{"type":"urn:ietf:params:jmap:error:limit","status":400,
                "limit":"maxConcurrentRequests"}"#;
            let error = status_error("400 Bad Request", headers, at_once).await;
            assert!(
                matches!(
                    error,
                    CoreError::RateLimited {
                        kind: LimitKind::Connections,
                        ..
                    }
                ),
                "{headers}{error:?}"
            );
        }
        // The object may leave its status out, or not be one after all.
        let headers = "Content-Type: application/problem+json; charset=utf-8\r\n";
        let error = status_error("401 Unauthorized", headers, r#"{"type":"about:blank"}"#).await;
        assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
        for body in [r#"{"title":"Not now"}"#, "Not now", ""] {
            let error = status_error("400 Bad Request", headers, body).await;
            assert!(error.to_string().contains("400 Bad Request"), "{error:?}");
        }
        // Its words stay on one line, and end.
        let long = format!(
            r#"{{"type":"about:blank","detail":"one\ntwo {}"}}"#,
            "word ".repeat(500)
        );
        let error = status_error("400 Bad Request", headers, &long).await;
        let shown = error.to_string();
        assert!(shown.contains("one two word"), "{shown}");
        assert!(shown.chars().count() < 600, "{shown}");
        // Any other type is no problem details object, whatever it holds.
        let headers = "Content-Type: text/html; note=application/problem+json\r\n";
        let error = status_error("502 Bad Gateway", headers, "<p>Bad gateway</p>").await;
        assert!(error.to_string().contains("502 Bad Gateway"), "{error:?}");
    }

    #[test]
    fn too_many_requests_at_once_is_a_limit_but_too_big_a_request_is_not() {
        use jmap_client::core::error::{JMAPError, ProblemDetails, ProblemType};
        let problem = |limit: &str| {
            jmap_client::Error::Problem(Box::new(ProblemDetails::new(
                ProblemType::JMAP(JMAPError::Limit),
                Some(400),
                None,
                Some("The request exceeds a limit".into()),
                Some(limit.into()),
                None,
            )))
        };
        assert!(matches!(
            map_error(problem("maxConcurrentRequests")),
            CoreError::RateLimited {
                kind: LimitKind::Connections,
                ..
            }
        ));
        assert!(matches!(
            map_error(problem("maxSizeRequest")),
            CoreError::Jmap(_)
        ));
    }

    /// A rate limit may let the same change through later (RFC 8620 section
    /// 5.3), and a blob that is gone can be uploaded again (RFC 8621 section
    /// 4.6).
    #[test]
    fn a_change_that_the_server_cannot_take_is_refused() {
        for (kind, refused) in [
            ("forbidden", true),
            ("overQuota", true),
            ("tooLarge", true),
            ("invalidPatch", true),
            ("invalidProperties", true),
            ("tooManyKeywords", true),
            ("tooManyMailboxes", true),
            ("rateLimit", false),
            ("blobNotFound", false),
        ] {
            let error = serde_json::from_value(serde_json::json!({"type": kind})).unwrap();
            let error = map_error(jmap_client::Error::Set(error));
            let is_refused = matches!(error, CoreError::JmapRefused(_));
            assert_eq!(is_refused, refused, "{kind}");
        }
    }

    #[test]
    fn plain_http_authentication_statuses_are_classified_as_auth_errors() {
        assert!(matches!(
            map_error(jmap_client::Error::Server("401 Unauthorized".into())),
            CoreError::Auth(_)
        ));
        assert!(matches!(
            map_error(jmap_client::Error::Server("403 Forbidden".into())),
            CoreError::Auth(_)
        ));
    }
}
