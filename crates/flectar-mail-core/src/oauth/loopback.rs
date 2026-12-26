//! Minimal localhost loopback server for the OAuth authorization-code
//! redirect. Binds an ephemeral port on both IPv4 (127.0.0.1) and IPv6 (::1)
//! loopback so it is reachable however the browser resolves `localhost`, waits
//! for exactly one GET /?code=...&state=..., and replies with a close-this-tab
//! page.

use crate::error::{CoreError, Result};
use crate::oauth::redirect::refused;
use std::net::{Ipv4Addr, Ipv6Addr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub struct LoopbackServer {
    v4: TcpListener,
    v6: Option<TcpListener>,
    pub port: u16,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AuthCode {
    pub code: String,
    pub state: Option<String>,
}

impl std::fmt::Debug for AuthCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthCode")
            .field("code", &"[REDACTED]")
            .field("state", &self.state.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// What the browser shows once the provider sent the person back. The app
/// still redeems the answer and saves the account, so the page promises no more
/// than the sign-in itself.
const SIGNED_IN: &str = "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Flectar Mail</title></head>\
    <body style=\"font-family:sans-serif;padding:4rem;text-align:center\">\
    <h2>You're signed in.</h2><p>Return to Flectar Mail to finish. You can close this tab.</p></body></html>";
const FAILED: &str = "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Flectar Mail</title></head>\
    <body style=\"font-family:sans-serif;padding:4rem;text-align:center\">\
    <h2>Sign-in failed.</h2><p>Return to Flectar Mail and try again.</p></body></html>";

impl LoopbackServer {
    pub async fn bind() -> Result<Self> {
        // Bind IPv4 loopback on an ephemeral port first, then try to grab the
        // same port on IPv6 loopback. `localhost` may resolve to either 127.0.0.1
        // or ::1 depending on the OS/browser, so we must listen on both to
        // reliably catch the redirect. IPv6 is best-effort: if it (or the port)
        // is unavailable we fall back to IPv4-only.
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = v4.local_addr()?.port();
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await.ok();
        tracing::debug!(
            port,
            ipv6 = v6.is_some(),
            "oauth: loopback redirect server listening"
        );
        Ok(LoopbackServer { v4, v6, port })
    }

    /// Listen on 127.0.0.1 alone at `port`, for a redirect address that
    /// names that address and port, as `http://127.0.0.1:23614/`. Port 0
    /// takes any that's free.
    pub async fn bind_ipv4(port: u16) -> Result<Self> {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = v4.local_addr()?.port();
        Ok(LoopbackServer { v4, v6: None, port })
    }

    pub fn localhost_redirect_uri(&self) -> String {
        // `localhost` (not the 127.0.0.1 literal) matches the redirect URI
        // registered for desktop OAuth clients and is what Microsoft requires
        // to ignore the ephemeral port. We listen on both loopback stacks so
        // whichever address `localhost` resolves to reaches us.
        format!("http://localhost:{}/", self.port)
    }

    /// Google desktop registrations use the loopback-IP redirect described by
    /// the installed-app OAuth flow. Keep this separate from Microsoft's
    /// `localhost` redirect, whose dynamic port matching has different rules.
    pub fn ipv4_redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// Wait (with timeout) for the browser redirect carrying ?code= for the
    /// sign-in whose state is `expected_state`.
    pub async fn wait_for_code(
        &self,
        expected_state: &str,
        timeout: std::time::Duration,
    ) -> Result<AuthCode> {
        let fut = async {
            loop {
                let (mut stream, _) = match &self.v6 {
                    Some(v6) => tokio::select! {
                        r = self.v4.accept() => r?,
                        r = v6.accept() => r?,
                    },
                    None => self.v4.accept().await?,
                };
                if let Some(result) = handle_connection(&mut stream, expected_state).await? {
                    return Ok(result);
                }
                // Ignore stray/speculative requests (favicon etc.) and keep
                // listening.
            }
        };
        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| CoreError::Auth("sign-in timed out".into()))?
    }
}

/// Parse one loopback request. Returns `Ok(Some(code))` on a callback carrying
/// a code, `Err` if the provider redirected back without one, and `Ok(None)`
/// for connections we should ignore (dropped/speculative/stray requests).
async fn handle_connection(
    stream: &mut TcpStream,
    expected_state: &str,
) -> Result<Option<AuthCode>> {
    let mut buf = vec![0u8; 8192];
    // Browsers open speculative connections to localhost and drop them without
    // sending anything; a reset or empty read must not abort the whole sign-in
    // (it used to surface as a bogus "File system error" toast).
    let n = match tokio::time::timeout(std::time::Duration::from_secs(3), stream.read(&mut buf))
        .await
    {
        Err(_) => {
            tracing::debug!("oauth: ignoring silent loopback connection");
            return Ok(None);
        }
        Ok(Ok(0)) => return Ok(None),
        Ok(Ok(n)) => n,
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "oauth: ignoring dropped loopback connection");
            return Ok(None);
        }
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    // GET /?code=...&state=... HTTP/1.1
    let target = first_line.split_whitespace().nth(1).unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for pair in query.split('&') {
        let mut it = pair.splitn(2, '=');
        let k = it.next().unwrap_or("");
        let v = it.next().unwrap_or("");
        let v = urldecode(v);
        match k {
            "code" => code = Some(v),
            "state" => state = Some(v),
            "error" => error = Some(v),
            _ => {}
        }
    }
    // Only the provider's redirect for this sign-in counts. Any program on
    // this device can reach the listener, so a request on another path or
    // without this sign-in's state neither finishes nor ends it.
    if path != "/" || state.as_deref() != Some(expected_state) {
        let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
        return Ok(None);
    }
    let answer = match (error, code) {
        (Some(error), _) => {
            tracing::warn!(%error, "oauth: provider redirected back with an error");
            Err(refused(&error))
        }
        (None, Some(code)) => Ok(Some(AuthCode { code, state })),
        (None, None) => Err(CoreError::Auth(
            "the sign-in page came back without an answer; try again".into(),
        )),
    };
    let body = if answer.is_ok() { SIGNED_IN } else { FAILED };
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
    answer
}

fn urldecode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(b);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn request(port: u16, target: &str) -> String {
        let mut tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(format!("GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut reply = Vec::new();
        let _ = tcp.read_to_end(&mut reply).await;
        String::from_utf8(reply).unwrap()
    }

    /// What the browser and the app are told when the provider sends the
    /// person back with `answer`.
    async fn sent_back(answer: &str) -> (String, Result<AuthCode>) {
        let server = LoopbackServer::bind().await.unwrap();
        let port = server.port;
        let waiting = tokio::spawn(async move {
            server
                .wait_for_code("expected", std::time::Duration::from_secs(10))
                .await
        });
        let page = request(port, &format!("/?{answer}&state=expected")).await;
        (page, waiting.await.unwrap())
    }

    #[tokio::test]
    async fn the_page_says_no_more_than_that_the_person_signed_in() {
        let (page, answer) = sent_back("code=real").await;
        assert_eq!(answer.unwrap().code, "real");
        assert!(page.contains("You're signed in."), "{page}");
        assert!(page.contains("Return to Flectar Mail to finish."), "{page}");
        assert!(!page.contains("connected"), "{page}");
    }

    #[tokio::test]
    async fn an_error_beside_a_code_shows_the_page_of_a_failed_sign_in() {
        for answer in ["error=access_denied", "code=real&error=access_denied"] {
            let (page, answer) = sent_back(answer).await;
            assert!(page.contains("Sign-in failed."), "{page}");
            assert_eq!(
                answer.unwrap_err().to_string(),
                "auth failed: access wasn't allowed on the sign-in page: access_denied"
            );
        }
    }

    // Waiting on would leave the window at "Complete sign-in in your browser".
    #[tokio::test]
    async fn coming_back_without_an_answer_ends_the_sign_in() {
        let (page, answer) = sent_back("session_state=1").await;
        assert!(page.contains("Sign-in failed."), "{page}");
        let error = answer.unwrap_err().to_string();
        assert!(error.contains("without an answer"), "{error}");
    }

    #[tokio::test]
    async fn only_this_sign_ins_redirect_counts() {
        let server = LoopbackServer::bind().await.unwrap();
        let port = server.port;
        let waiting = tokio::spawn(async move {
            server
                .wait_for_code("expected", std::time::Duration::from_secs(10))
                .await
        });
        // Another program's requests neither end the sign-in nor finish it.
        request(port, "/?error=access_denied&state=other").await;
        request(port, "/?error=access_denied").await;
        request(port, "/?code=forged&state=other").await;
        request(port, "/elsewhere?code=forged&state=expected").await;
        request(port, "/?code=real&state=expected").await;
        let code = waiting.await.unwrap().unwrap();
        assert_eq!(code.code, "real");
        assert_eq!(code.state.as_deref(), Some("expected"));
    }

    #[tokio::test]
    async fn provider_loopback_uris_use_the_expected_host_and_dynamic_port() {
        let server = LoopbackServer::bind().await.unwrap();
        assert_eq!(
            server.localhost_redirect_uri(),
            format!("http://localhost:{}/", server.port)
        );
        assert_eq!(
            server.ipv4_redirect_uri(),
            format!("http://127.0.0.1:{}/", server.port)
        );
    }
}
