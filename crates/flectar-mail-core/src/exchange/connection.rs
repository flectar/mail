//! One HTTP/1.1 connection to an Exchange server, through the proxy the
//! account's HTTP requests take and with its certificate checks. NTLM signs
//! in a connection rather than a request, so these connections are the
//! app's own instead of a shared HTTP client's.

use super::{Server, channel_bindings};
use crate::error::{CoreError, Result};
use crate::net;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body as _, Bytes, Incoming};
use hyper::client::conn::http1;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use negotiate_auth::ChannelBinding;
use std::time::Duration;
use tokio_rustls::TlsConnector;

/// How long the server, its proxy and TLS may take to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the server may take to start an answer: as long as the EWS
/// Managed API waits by default (`ExchangeService.Timeout`, 100 seconds).
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(100);

/// How long an answer may stall once it has started.
const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) type Body = Full<Bytes>;

pub(super) struct Connection {
    sender: http1::SendRequest<Body>,
    /// The channel bindings NTLM binds its sign-in to.
    pub(super) channel_bindings: Option<Vec<u8>>,
    /// The same bindings as a Kerberos sign-in carries them: the MD5 of the
    /// structure (RFC 4121 4.1.1.2), or none when NTLM has none either.
    pub(super) kerberos_binding: ChannelBinding,
    /// Whether NTLM, or Kerberos on a server that said so, signed this
    /// connection in.
    pub(super) signed_in: bool,
}

/// What became of a request.
pub(super) enum Sent {
    Answered(Response<Incoming>),
    /// The connection had closed before any of the request went out, so it
    /// can go out on another connection without reaching the server twice.
    NotSent,
}

impl Connection {
    pub(super) async fn open(server: &Server, connector: &TlsConnector) -> Result<Self> {
        let timeout = net::timeouts::scaled(CONNECT_TIMEOUT);
        let deadline = tokio::time::Instant::now() + timeout;
        let timed_out = || {
            CoreError::Network(format!(
                "connect {}: timed out after {}s",
                server.authority,
                timeout.as_secs()
            ))
        };
        let tcp = tokio::time::timeout_at(
            deadline,
            net::proxy::connect_http(server.owner, &server.url),
        )
        .await
        .map_err(|_| CoreError::NotConnected(Box::new(timed_out())))?
        .map_err(|error| {
            let told = CoreError::Network(format!("connect {}: {error}", server.authority));
            net::proxy::not_connected(&error, told)
        })?;
        let tls =
            tokio::time::timeout_at(deadline, net::tls::handshake(connector, tcp, &server.host))
                .await
                .map_err(|_| timed_out())?
                .map_err(|error| {
                    CoreError::Tls(format!(
                        "Exchange {}: {error}. {}",
                        server.authority,
                        net::tls::https_handshake_advice(&error)
                    ))
                })?;
        // Sign-ins bind to the certificate the server sent, which rustls
        // keeps for resumed sessions too.
        let certificate = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
        let channel_bindings =
            certificate.and_then(|certificate| channel_bindings::tls_server_end_point(certificate));
        let kerberos_binding = match certificate {
            Some(certificate) if channel_bindings.is_some() => {
                ChannelBinding::tls_server_end_point(certificate)
            }
            _ => ChannelBinding::unbound(),
        };
        let (sender, connection) = http1::handshake(TokioIo::new(tls)).await.map_err(|error| {
            CoreError::Network(format!("connect {}: {error}", server.authority))
        })?;
        // The connection runs until the server closes it or the client lets
        // go of its sender.
        crate::tasks::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "exchange connection ended");
            }
        });
        Ok(Self {
            sender,
            channel_bindings,
            kerberos_binding,
            signed_in: false,
        })
    }

    /// Whether the connection can take another request.
    pub(super) fn is_open(&self) -> bool {
        !self.sender.is_closed()
    }

    /// Send `request` and wait for the head of its answer.
    pub(super) async fn send(&mut self, request: Request<Body>) -> Result<Sent> {
        if self.sender.ready().await.is_err() {
            return Ok(Sent::NotSent);
        }
        let timeout = net::timeouts::scaled(RESPONSE_TIMEOUT);
        match tokio::time::timeout(timeout, self.sender.try_send_request(request)).await {
            Ok(Ok(response)) => Ok(Sent::Answered(response)),
            // hyper gives a request back only when none of it was written.
            Ok(Err(error)) if error.message().is_some() => Ok(Sent::NotSent),
            Ok(Err(error)) => Err(CoreError::Network(format!(
                "Exchange request failed: {}",
                error.into_error()
            ))),
            // Dropping the request closes the connection, as hyper does with
            // an HTTP/1.1 request it can't finish.
            Err(_) => Err(CoreError::Network(format!(
                "Exchange didn't answer within {}s",
                timeout.as_secs()
            ))),
        }
    }
}

/// The body of an answer, of at most `max_bytes`. Reading it to the end
/// readies the connection for the next request.
pub(super) async fn read_body(
    mut body: Incoming,
    max_bytes: usize,
    context: &'static str,
) -> Result<Vec<u8>> {
    if body.size_hint().lower() > max_bytes as u64 {
        return Err(CoreError::ResponseTooLarge { context, max_bytes });
    }
    let idle = net::timeouts::scaled(BODY_IDLE_TIMEOUT);
    let mut bytes = Vec::new();
    loop {
        let frame = tokio::time::timeout(idle, body.frame())
            .await
            .map_err(|_| {
                CoreError::Network(format!("{context} stalled for {}s", idle.as_secs()))
            })?;
        match frame {
            None => return Ok(bytes),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    crate::http_body::append_bounded(&mut bytes, &data, max_bytes, context)?;
                }
            }
            Some(Err(error)) => {
                return Err(CoreError::Network(format!(
                    "{context} read failed: {error}"
                )));
            }
        }
    }
}
