//! A signed-in EWS session and the typed SOAP calls made through it.

use crate::error::{CoreError, Result};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ews::server_version::ExchangeServerVersion;
use ews::soap::{Envelope, Header};
use ews::{Operation, OperationResponse, ResponseClass};
use ntlmclient::{Credentials, Flags, Message, NegotiateMessage};
use std::time::Duration;

/// Bound for any one EWS request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// EWS responses are XML mail data; bound one like other network replies.
const MAX_RESPONSE_BYTES: usize = 256 * 1024 * 1024;

/// A signed-in EWS session.
///
/// NTLM authentication is completed once when the session opens; the server's
/// session cookie then carries every later request through the same
/// [`reqwest::Client`].
pub struct EwsClient {
    http: reqwest::Client,
    /// The Exchange Web Services endpoint, such as
    /// `https://owa.example.com/EWS/Exchange.asmx`.
    url: String,
}

impl EwsClient {
    /// Signs in to the EWS endpoint at `url` with a domain account.
    ///
    /// `username` may be `DOMAIN\user`, `user@domain`, or a bare user name.
    pub async fn connect(url: &str, username: &str, password: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .cookie_store(true)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| CoreError::Network(format!("EWS client: {error}")))?;
        let client = Self {
            http,
            url: url.to_owned(),
        };
        client.sign_in(username, password).await?;
        Ok(client)
    }

    /// The endpoint this session talks to.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Runs the NTLM negotiate/challenge/authenticate exchange once.
    async fn sign_in(&self, username: &str, password: &str) -> Result<()> {
        let local_hostname = hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok())
            .unwrap_or_default();
        let (domain, user) = split_login(username);

        let nego_flags = Flags::NEGOTIATE_UNICODE
            | Flags::REQUEST_TARGET
            | Flags::NEGOTIATE_NTLM
            | Flags::NEGOTIATE_WORKSTATION_SUPPLIED;
        let nego_msg = Message::Negotiate(NegotiateMessage {
            flags: nego_flags,
            supplied_domain: String::new(),
            supplied_workstation: local_hostname.clone(),
            os_version: Default::default(),
        });
        let nego_b64 = BASE64_STANDARD.encode(
            nego_msg
                .to_bytes()
                .map_err(|error| CoreError::Ews(format!("NTLM negotiate: {error}")))?,
        );

        let response = self
            .http
            .get(&self.url)
            .header(reqwest::header::AUTHORIZATION, format!("NTLM {nego_b64}"))
            .send()
            .await
            .map_err(|error| CoreError::Network(format!("EWS sign-in: {error}")))?;
        // Exchange may redirect to a specialized authentication URL.
        let auth_url = response.url().clone();
        let challenge_header = response
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| {
                CoreError::Auth(format!(
                    "EWS sign-in at {} did not offer NTLM (HTTP {})",
                    self.url,
                    response.status()
                ))
            })?;
        let challenge_b64 = challenge_header
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| CoreError::Auth("EWS sign-in: malformed NTLM challenge".into()))?;
        let challenge_bytes = BASE64_STANDARD
            .decode(challenge_b64)
            .map_err(|error| CoreError::Auth(format!("EWS sign-in: {error}")))?;
        let challenge = Message::try_from(challenge_bytes.as_slice())
            .map_err(|error| CoreError::Auth(format!("EWS sign-in: {error}")))?;
        let challenge_content = match challenge {
            Message::Challenge(challenge) => challenge,
            other => {
                return Err(CoreError::Auth(format!(
                    "EWS sign-in: unexpected NTLM message {other:?}"
                )));
            }
        };
        let target_info_bytes: Vec<u8> = challenge_content
            .target_information
            .iter()
            .flat_map(|entry| entry.to_bytes())
            .collect();
        let credentials = Credentials {
            username: user,
            password: password.to_owned(),
            domain,
        };
        let challenge_response = ntlmclient::respond_challenge_ntlm_v2(
            challenge_content.challenge,
            &target_info_bytes,
            ntlmclient::get_ntlm_time(),
            &credentials,
        );
        let auth_flags = Flags::NEGOTIATE_UNICODE | Flags::NEGOTIATE_NTLM;
        let auth_msg = challenge_response.to_message(&credentials, &local_hostname, auth_flags);
        let auth_b64 = BASE64_STANDARD.encode(
            auth_msg
                .to_bytes()
                .map_err(|error| CoreError::Ews(format!("NTLM authenticate: {error}")))?,
        );
        let response = self
            .http
            .get(auth_url)
            .header(reqwest::header::AUTHORIZATION, format!("NTLM {auth_b64}"))
            .send()
            .await
            .map_err(|error| CoreError::Network(format!("EWS sign-in: {error}")))?;
        if !response.status().is_success() && response.status() != reqwest::StatusCode::FOUND {
            return Err(CoreError::Auth(format!(
                "EWS sign-in was refused (HTTP {})",
                response.status()
            )));
        }
        Ok(())
    }

    /// Runs one typed EWS operation and returns its typed response message.
    ///
    /// A `ResponseClass::Error` or `Warning` in the response messages is an
    /// error here; callers that need every message use [`Self::call_raw`].
    pub async fn call<Op>(&self, operation: Op) -> Result<<Op::Response as OperationResponse>::Message>
    where
        Op: Operation,
    {
        let response = self.call_raw(operation).await?;
        let mut messages = response.into_response_messages();
        match messages.pop() {
            Some(ResponseClass::Success(message)) => Ok(message),
            Some(ResponseClass::Error(error)) => Err(CoreError::Ews(format!(
                "{}: {:?}: {}",
                <Op as Operation>::NAME,
                error.response_code,
                error.message_text
            ))),
            Some(ResponseClass::Warning(_)) => Err(CoreError::Ews(format!(
                "{}: the server answered with a warning",
                <Op as Operation>::NAME
            ))),
            None => Err(CoreError::Ews(format!(
                "{}: the server answered without a response message",
                <Op as Operation>::NAME
            ))),
        }
    }

    /// Runs one typed EWS operation and returns the whole response body,
    /// leaving the response messages for the caller to inspect.
    pub async fn call_raw<Op>(&self, operation: Op) -> Result<Op::Response>
    where
        Op: Operation,
    {
        let envelope = Envelope {
            headers: vec![Header::RequestServerVersion {
                version: ExchangeServerVersion::Exchange2013,
            }],
            body: operation,
        };
        let xml = envelope
            .as_xml_document()
            .map_err(|error| CoreError::Ews(format!("{}: {error}", <Op as Operation>::NAME)))?;
        let response = self
            .http
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .body(xml)
            .send()
            .await
            .map_err(|error| {
                CoreError::Network(format!("EWS {}: {error}", <Op as Operation>::NAME))
            })?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(CoreError::Auth(format!(
                "EWS {}: the server asked to sign in again",
                <Op as Operation>::NAME
            )));
        }
        let bytes = response.bytes().await.map_err(|error| {
            CoreError::Network(format!("EWS {}: {error}", <Op as Operation>::NAME))
        })?;
        if !status.is_success() {
            // Exchange reports a request it cannot take as a SOAP fault,
            // often with an HTTP error status.
            let fault = Envelope::<Op::Response>::from_xml_document(&bytes)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            return Err(CoreError::Ews(format!(
                "EWS {}: HTTP {status}{}",
                <Op as Operation>::NAME,
                if fault.is_empty() {
                    String::new()
                } else {
                    format!(": {fault}")
                }
            )));
        }
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(CoreError::ResponseTooLarge {
                context: "EWS response",
                max_bytes: MAX_RESPONSE_BYTES,
            });
        }
        let envelope = Envelope::<Op::Response>::from_xml_document(&bytes)
            .map_err(|error| CoreError::Ews(format!("EWS {}: {error}", <Op as Operation>::NAME)))?;
        Ok(envelope.body)
    }
}

/// The EWS endpoint for an account whose server is `host`.
pub fn ews_url(host: &str) -> String {
    let host = host.trim().trim_end_matches('/');
    if host.starts_with("http://") || host.starts_with("https://") {
        // A URL that already names an .asmx service is the endpoint, wherever
        // it lives: Autodiscover may name a non-standard virtual directory.
        let is_endpoint = url::Url::parse(host)
            .ok()
            .is_some_and(|url| url.path().to_ascii_lowercase().ends_with(".asmx"));
        if is_endpoint {
            return host.to_owned();
        }
        return format!("{host}/EWS/Exchange.asmx");
    }
    format!("https://{host}/EWS/Exchange.asmx")
}

/// Splits a sign-in name into NTLM's domain and user parts.
fn split_login(username: &str) -> (String, String) {
    let username = username.trim();
    if let Some((domain, user)) = username.split_once('\\') {
        (domain.trim().to_owned(), user.trim().to_owned())
    } else if let Some((user, domain)) = username.split_once('@') {
        (domain.trim().to_owned(), user.trim().to_owned())
    } else {
        (String::new(), username.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins_split_into_domain_and_user() {
        assert_eq!(
            split_login("CROC\\abeliakov"),
            ("CROC".to_string(), "abeliakov".to_string())
        );
        assert_eq!(
            split_login("abeliakov@orionsoft.ru"),
            ("orionsoft.ru".to_string(), "abeliakov".to_string())
        );
        assert_eq!(
            split_login("abeliakov"),
            (String::new(), "abeliakov".to_string())
        );
    }

    #[test]
    fn ews_url_uses_the_standard_endpoint() {
        assert_eq!(ews_url("owa.croc.ru"), "https://owa.croc.ru/EWS/Exchange.asmx");
        assert_eq!(
            ews_url("https://owa.croc.ru/EWS/Exchange.asmx"),
            "https://owa.croc.ru/EWS/Exchange.asmx"
        );
        assert_eq!(
            ews_url("https://exchange.example.com/"),
            "https://exchange.example.com/EWS/Exchange.asmx"
        );
        assert_eq!(
            ews_url("https://exchange.example.com/custom/exchange.asmx"),
            "https://exchange.example.com/custom/exchange.asmx"
        );
    }
}
