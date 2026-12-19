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
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

mod changes;
mod delta;
mod upload;

pub(crate) use upload::{Upload, prepare};

/// Room for the base64 encoding inside a 4 MiB single request.
const MAX_MIME: usize = 3 * 1024 * 1024;

enum Payload<'a> {
    Json(Value),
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
}

fn invalid(what: &str) -> CoreError {
    CoreError::Exchange(format!("Microsoft Graph returned an invalid {what}"))
}

async fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    let bytes = http_body::bytes(response, MAX_GRAPH_RESPONSE_BODY_BYTES, "Graph mail").await?;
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
        status => CoreError::Exchange(format!("Microsoft Graph request failed ({status})")),
    }
}

impl Mail {
    pub(crate) fn new(account_id: i64, tokens: TokenProvider) -> Self {
        Self {
            owner: account_id,
            route: Owner::Account(account_id),
            tokens,
            shared: None,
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
            tokens,
        })
    }

    async fn token(&self) -> Result<String> {
        if self.shared.is_some() {
            self.tokens.shared_graph_token(self.owner).await
        } else {
            self.tokens.graph_mail_token(self.owner).await
        }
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
    /// request URLs. Immutable IDs must be requested on *every* call, even
    /// when following a nextLink. A 401 is a definitive refusal, so one
    /// fresh token can be tried without reapplying a successful change.
    async fn response(
        &self,
        method: Method,
        url: Url,
        body: Option<Payload<'_>>,
        before: Option<BeforeSend<'_>>,
    ) -> Result<Response> {
        let url = validated_graph_url(url.as_str())?;
        for attempt in 0..2 {
            let token = self.token().await?;
            let (target, http) = transport(self.route, url.clone(), &token)?;
            let mut request = http
                .request(method.clone(), target)
                .timeout(timeouts::scaled(timeouts::STANDARD))
                .bearer_auth(&token)
                .header("Prefer", r#"IdType="ImmutableId", odata.maxpagesize=50"#);
            request = match &body {
                Some(Payload::Json(value)) => request.json(value),
                Some(Payload::Mime(raw)) => request
                    .header("Content-Type", "text/plain")
                    .body(STANDARD.encode(raw)),
                None => request,
            };
            let request = request.build().map_err(transport_error)?;
            if attempt == 0
                && let Some(before) = before
            {
                before().await?;
            }
            let response = match http.execute(request).await {
                Ok(response) => response,
                Err(error) if before.is_some() && !error.is_connect() => return Err(uncertain()),
                Err(error) => return Err(transport_error(error)),
            };
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                self.tokens.invalidate_rejected(self.owner, &token).await;
                if attempt == 0 {
                    continue;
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

    pub(crate) async fn mime(&self, id: &str, limit: usize) -> Result<Vec<u8>> {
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
