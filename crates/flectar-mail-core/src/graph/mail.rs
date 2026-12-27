//! Microsoft Graph v1.0 mail in a personal or delegated mailbox. Each request
//! uses the same account-scoped, rotating OAuth credentials as the calendar.
//! The Exchange worker owns local storage and the durable action queue.

use super::{
    MAX_GRAPH_RESPONSE_BODY_BYTES, graph_resource_url, send_error as transport_error, throttled,
    transport, validated_graph_url,
};
use crate::error::{CoreError, Result};
use crate::exchange::BeforeSend;
use crate::exchange::mail::MAX_MESSAGE_BYTES;
use crate::http_body;
use crate::net::{proxy::Owner, timeouts};
use crate::oauth::tokens::TokenProvider;
use crate::sync::progress;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::atomic::AtomicBool;
use url::Url;

mod batch;
mod changes;
mod delta;
mod search;
mod upload;

pub(crate) use batch::{Answer, BATCH_MOST};
pub(crate) use changes::Marked;
pub(crate) use search::Query;
pub(crate) use upload::{Upload, prepare};

/// Room for the base64 encoding inside a 4 MiB single request.
const MAX_MIME: usize = 3 * 1024 * 1024;

/// What each request asks for. Immutable IDs stay the same when messages move,
/// and a request without this gets the other kind.
const PREFER: &str = r#"IdType="ImmutableId", odata.maxpagesize=50"#;

/// The same while a folder is listed, which can hold many years of mail.
const PREFER_LARGE: &str = r#"IdType="ImmutableId", odata.maxpagesize=200"#;

/// The same for a change to a message, which would answer with all of it.
const PREFER_MINIMAL: &str = r#"IdType="ImmutableId", return=minimal"#;

enum Payload<'a> {
    Json(Value),
    /// A change to a message.
    Change(Value),
    Mime(&'a [u8]),
}

fn too_large() -> CoreError {
    CoreError::ExchangeRefused(
        "This message exceeds the Microsoft Graph request limit. Send large files by link or reduce the message size.".into(),
    )
}

fn uncertain() -> CoreError {
    CoreError::SendUncertain(
        "Microsoft Graph didn't confirm submission. Check Sent Items before sending again.".into(),
    )
}

pub(crate) struct Mail {
    owner: i64,
    route: Owner,
    shared: Option<String>,
    tokens: TokenProvider,
    submission: Option<crate::SendPermission>,
    deadline: Option<i64>,
    /// How long a small request may take, and a download may stand still.
    /// Tests shorten it.
    wait: std::time::Duration,
    /// Whether a message was seen to be marked read only without a change to
    /// `isReadReceiptRequested`, as on personal accounts. That saves the first
    /// try for the next ones, and says nothing certain about them.
    keeps_receipts: AtomicBool,
}

fn invalid(what: &str) -> CoreError {
    CoreError::Exchange(format!("Microsoft Graph returned an invalid {what}"))
}

async fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    let bytes = http_body::bytes(response, MAX_GRAPH_RESPONSE_BODY_BYTES, "Graph mail").await?;
    progress::moved();
    serde_json::from_slice(&bytes).map_err(|_| invalid("mail response"))
}

fn refused(status: StatusCode) -> CoreError {
    match status {
        StatusCode::NOT_FOUND => CoreError::NotFound("Microsoft Graph mailbox item".into()),
        StatusCode::FORBIDDEN => CoreError::ExchangeRefused(
            "Microsoft Graph denied mailbox access. Check the app permissions with your administrator."
                .into(),
        ),
        StatusCode::CONFLICT => CoreError::Exchange("Microsoft Graph reported a conflict".into()),
        status if status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT => {
            CoreError::ExchangeRefused(format!("Microsoft Graph refused the request ({status})"))
        }
        status => CoreError::Network(format!("{ANSWERED}{status})")),
    }
}

const ANSWERED: &str = "Microsoft Graph request failed (";

/// Whether a network error is an answer of the server, which has its status,
/// and not a request that got none.
pub(crate) fn is_answer(reason: &str) -> bool {
    reason.starts_with(ANSWERED)
}

/// What to log of a failure that is only about what was asked for, so the check
/// can go on. None for one that ends it: no answer, a refused sign-in, or a
/// server that asks to wait.
pub(crate) fn only_this_failed(error: &CoreError) -> Option<&'static str> {
    match error {
        CoreError::Exchange(_) => Some("an answer the app can't use"),
        CoreError::ExchangeRefused(_) => Some("a refusal"),
        CoreError::ResponseTooLarge { .. } => Some("an answer that is too large"),
        CoreError::NotFound(_) => Some("not found"),
        CoreError::Network(reason) if is_answer(reason) => Some("a fault of the server"),
        _ => None,
    }
}

impl Mail {
    pub(crate) fn new(account_id: i64, tokens: TokenProvider) -> Self {
        Self {
            owner: account_id,
            route: Owner::Account(account_id),
            tokens,
            shared: None,
            submission: None,
            deadline: None,
            wait: timeouts::STANDARD,
            keeps_receipts: AtomicBool::new(false),
        }
    }

    pub(crate) fn shared(
        owner: i64,
        route: Owner,
        address: &str,
        tokens: TokenProvider,
    ) -> Result<Self> {
        let address = crate::normalize_account_email(address)
            .ok_or_else(|| CoreError::Auth("Invalid Microsoft shared mailbox address".into()))?;
        Ok(Self {
            owner,
            route,
            shared: Some(address),
            submission: None,
            deadline: None,
            wait: timeouts::STANDARD,
            keeps_receipts: AtomicBool::new(false),
            tokens,
        })
    }

    /// Only for a queued submission by a Microsoft IMAP account. Its primary
    /// token is for Exchange protocols and must never be sent to Graph.
    pub(crate) fn for_submission(
        account_id: i64,
        tokens: TokenProvider,
        permission: crate::SendPermission,
    ) -> Self {
        Self {
            submission: Some(permission),
            ..Self::new(account_id, tokens)
        }
    }

    pub(crate) fn with_deadline(mut self, deadline: Option<i64>) -> Self {
        self.deadline = deadline;
        self
    }

    async fn token(&self) -> Result<String> {
        if let Some(permission) = self.submission {
            self.tokens
                .graph_submission_token(self.owner, permission)
                .await
                .map_err(|error| match error {
                    CoreError::NeedsReauth => CoreError::NeedsSendPermission(permission),
                    // A rejected optional grant must not suspend IMAP sync.
                    CoreError::Auth(_) => CoreError::ExchangeRefused(
                        "Microsoft rejected Graph authorization. Check the app registration and your organization's permissions.".into(),
                    ),
                    CoreError::Offline => CoreError::NotConnected(Box::new(CoreError::Network(
                        "could not connect to Microsoft's sign-in".into(),
                    ))),
                    other => other,
                })
        } else {
            let token = if self.shared.is_some() {
                self.tokens.shared_graph_token(self.owner).await
            } else {
                self.tokens.graph_mail_token(self.owner).await
            };
            // Graph saw nothing of a request that got no token.
            token.map_err(|error| match error {
                CoreError::Offline => CoreError::NotConnected(Box::new(error)),
                other => other,
            })
        }
    }

    /// Makes sure of a sign-in for the next request. That can mean waiting for
    /// the device's store of sign-ins, which has no time limit.
    pub(crate) async fn signed_in(&self) -> Result<()> {
        self.token().await.map(drop)
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url> {
        if segments.iter().any(|id| matches!(*id, "" | "." | "..")) {
            return Err(invalid("resource ID"));
        }
        let mut path = match &self.shared {
            Some(address) => vec!["users", address.as_str()],
            None => vec!["me"],
        };
        path.extend_from_slice(segments);
        graph_resource_url(&path)
    }

    /// The URL builder and the pagination validator are the only sources of
    /// request URLs. A 401 is a definitive refusal, so one fresh token can be
    /// tried without reapplying a successful change.
    async fn response(
        &self,
        method: Method,
        url: Url,
        body: Option<Payload<'_>>,
        before: Option<BeforeSend<'_>>,
    ) -> Result<Response> {
        let prefer = match body {
            Some(Payload::Change(_)) => PREFER_MINIMAL,
            _ => PREFER,
        };
        self.response_as(prefer, method, url, body, before).await
    }

    async fn response_as(
        &self,
        prefer: &str,
        method: Method,
        url: Url,
        body: Option<Payload<'_>>,
        before: Option<BeforeSend<'_>>,
    ) -> Result<Response> {
        self.answer(prefer, method, url, body, before, false).await
    }

    /// [`Self::response_as`], or with `download`, one whose body may take as
    /// long as it needs. Its answer has to start in time, and whoever reads
    /// the body limits the pauses in it.
    async fn answer(
        &self,
        prefer: &str,
        method: Method,
        url: Url,
        body: Option<Payload<'_>>,
        before: Option<BeforeSend<'_>>,
        download: bool,
    ) -> Result<Response> {
        let url = validated_graph_url(url.as_str())?;
        for attempt in 0..2 {
            let token = self.token().await?;
            let (target, http) = transport(self.route, url.clone(), &token)?;
            let mut request = http
                .request(method.clone(), target)
                .bearer_auth(&token)
                .header("Prefer", prefer);
            request = match &body {
                Some(Payload::Json(value) | Payload::Change(value)) => request.json(value),
                Some(Payload::Mime(raw)) => request
                    .header("Content-Type", "text/plain")
                    .body(STANDARD.encode(raw)),
                None => request,
            };
            let mut request = request.build().map_err(transport_error)?;
            let size = request.body().and_then(|body| body.as_bytes());
            let wait = timeouts::for_size(
                timeouts::scaled(self.wait),
                size.map_or(0, |bytes| bytes.len() as u64),
            );
            let (start, whole) = if download {
                (wait, std::time::Duration::MAX)
            } else {
                (std::time::Duration::MAX, wait)
            };
            // The client has a timeout too, which this one replaces.
            *request.timeout_mut() = Some(whole);
            if attempt == 0
                && let Some(before) = before
            {
                before().await?;
            }
            // The durable write and a 401 refresh can outlast this device's
            // claim. Recheck immediately before *each* submission, and bound
            // the HTTP exchange itself by the time left on the claim.
            if before.is_some()
                && let Some(until) = self.deadline
            {
                let left = until.saturating_sub(crate::models::now_ms());
                if left <= 0 {
                    return Err(CoreError::Network("scheduled send claim expired".into()));
                }
                let remaining = std::time::Duration::from_millis(left as u64);
                *request.timeout_mut() = Some(remaining.min(whole));
            }
            let Ok(answer) = tokio::time::timeout(start, http.execute(request)).await else {
                return Err(CoreError::Offline);
            };
            let response = match answer {
                Ok(response) => response,
                Err(error) if before.is_some() && !error.is_connect() => return Err(uncertain()),
                Err(error) if error.is_connect() => {
                    return Err(CoreError::NotConnected(Box::new(CoreError::Offline)));
                }
                Err(error) => return Err(transport_error(error)),
            };
            progress::moved();
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                self.tokens.invalidate_rejected(self.owner, &token).await;
                if attempt == 0 {
                    continue;
                }
                if self.submission.is_some() {
                    return Err(CoreError::ExchangeRefused("Microsoft rejected the Graph sign-in. Check the account's sending permissions.".into()));
                }
                return Err(CoreError::NeedsReauth);
            }
            // Only a definitive refusal allows automatic resubmission.
            if before.is_some()
                && (status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT)
            {
                return Err(uncertain());
            }
            if let Some(limit) = throttled(
                status.as_u16(),
                crate::net::retry_after::of(response.headers()),
                "",
            ) {
                return Err(limit);
            }
            return Ok(response);
        }
        Err(CoreError::NeedsReauth)
    }

    async fn request(&self, method: Method, url: Url, body: Option<Value>) -> Result<Response> {
        let response = self
            .response(method, url, body.map(Payload::Json), None)
            .await?;
        if !response.status().is_success() {
            return Err(refused(response.status()));
        }
        Ok(response)
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let response = self.request(Method::GET, url, None).await?;
        decode(response).await
    }

    /// Tests don't wait as long as an account does.
    #[cfg(test)]
    pub(crate) fn set_wait(&mut self, wait: std::time::Duration) {
        self.wait = wait;
    }

    /// The message `id` whole, which may take as long as it needs while it
    /// keeps coming.
    pub(crate) async fn mime(&self, id: &str, limit: usize) -> Result<Vec<u8>> {
        let url = self.endpoint(&["messages", id, "$value"])?;
        let response = self
            .answer(PREFER, Method::GET, url, None, None, true)
            .await?;
        if response.status() != StatusCode::OK {
            return Err(refused(response.status()));
        }
        http_body::bytes_within(
            response,
            MAX_MESSAGE_BYTES.min(limit),
            "Graph MIME message",
            timeouts::scaled(self.wait),
        )
        .await
    }

    /// [`Self::mime`] for a download ahead of time. The mailbox's sync waits
    /// for it, so it gets no longer than any other request.
    pub(crate) async fn mime_ahead(&self, id: &str, limit: usize) -> Result<Vec<u8>> {
        let url = self.endpoint(&["messages", id, "$value"])?;
        let response = self.request(Method::GET, url, None).await?;
        if response.status() != StatusCode::OK {
            return Err(refused(response.status()));
        }
        http_body::bytes(response, MAX_MESSAGE_BYTES.min(limit), "Graph MIME message").await
    }

    /// Send the composer's exact MIME, including its Bcc header and any
    /// signatures. Graph reads the envelope and files the sent copy itself.
    /// Once the request may have reached Exchange, never retry an ambiguous
    /// send. Saving the boundary first also covers a process crash.
    pub(crate) async fn send(&self, raw: &[u8], before: BeforeSend<'_>) -> Result<()> {
        if raw.len() > MAX_MIME {
            return Err(too_large());
        }
        self.submit(
            self.endpoint(&["sendMail"])?,
            Some(Payload::Mime(raw)),
            before,
        )
        .await
    }

    async fn submit(
        &self,
        url: Url,
        body: Option<Payload<'_>>,
        before: BeforeSend<'_>,
    ) -> Result<()> {
        let response = self.response(Method::POST, url, body, Some(before)).await?;
        match response.status() {
            StatusCode::ACCEPTED => Ok(()),
            StatusCode::PAYLOAD_TOO_LARGE => Err(too_large()),
            status if status.is_client_error() => Err(refused(status)),
            _ => Err(uncertain()),
        }
    }
}

#[cfg(test)]
mod tests;
