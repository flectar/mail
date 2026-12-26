//! A fake AD FS for tests, over plain HTTP on this device: its discovery
//! document, a token endpoint that redeems the codes of its fake browser
//! and refresh tokens, and access tokens a fake Exchange server takes.

use super::oauth::CLIENT_ID;
use super::test_server::Taken;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// A sign-in the browser finished, waiting for its code to be redeemed.
struct Pending {
    challenge: String,
    redirect_uri: String,
    resource: String,
}

#[derive(Default)]
struct State {
    /// Codes handed out, with their sign-ins.
    codes: HashMap<String, Pending>,
    /// Refresh tokens that work, with the resource of their sign-in.
    refresh_tokens: HashMap<String, String>,
    /// Whether a refresh hands out a new refresh token.
    rotate: bool,
    /// Whether the token endpoint leaves out the refresh token.
    no_refresh_token: bool,
    issued: usize,
    /// The token requests, as their form fields.
    requests: Vec<Vec<(String, String)>>,
    /// The sign-in pages the browser opened.
    opened: Vec<String>,
}

pub(crate) struct FakeAdfs {
    pub(crate) port: u16,
    state: Arc<Mutex<State>>,
    /// The access tokens the Exchange server takes.
    taken: Taken,
}

impl FakeAdfs {
    /// An AD FS whose access tokens the server taking `taken` takes.
    pub(crate) async fn start(taken: Taken) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let (kept_state, kept_taken) = (Arc::clone(&state), Arc::clone(&taken));
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let (state, taken) = (Arc::clone(&kept_state), Arc::clone(&kept_taken));
                tokio::spawn(serve(tcp, port, state, taken));
            }
        });
        Self { port, state, taken }
    }

    /// Its sign-in page, as an Exchange server names it.
    pub(crate) fn authorize_url(&self) -> String {
        format!("http://127.0.0.1:{}/adfs/oauth2/authorize/", self.port)
    }

    /// A Bearer challenge of an Exchange server whose users sign in here,
    /// as Exchange sends one.
    pub(crate) fn challenge(&self) -> &'static str {
        Box::leak(
            format!(
                concat!(
                    r#"Bearer client_id="00000002-0000-0ff1-ce00-000000000000", "#,
                    r#"trusted_issuers="00000001-0000-0000-c000-000000000000@*", "#,
                    r#"token_types="app_asserted_user_v1 service_asserted_app_v1", "#,
                    r#"authorization_uri="{}""#,
                ),
                self.authorize_url()
            )
            .into_boxed_str(),
        )
    }

    /// What the browser does with the sign-in page `url`: the user signs in,
    /// and the page sends the browser back to the redirect address with a
    /// code.
    pub(crate) fn browser(&self) -> impl FnOnce(String) -> Result<(), String> + Send + 'static {
        let state = Arc::clone(&self.state);
        let port = self.port;
        move |url: String| {
            let page = url::Url::parse(&url).map_err(|error| error.to_string())?;
            assert_eq!(page.port(), Some(port), "{url}");
            assert_eq!(page.path(), "/adfs/oauth2/authorize/", "{url}");
            let query: HashMap<String, String> = page.query_pairs().into_owned().collect();
            assert_eq!(query["client_id"], CLIENT_ID);
            assert_eq!(query["response_type"], "code");
            assert_eq!(query["code_challenge_method"], "S256");
            let redirect_uri = query["redirect_uri"].clone();
            let code = {
                let mut state = state.lock().unwrap();
                state.opened.push(url.clone());
                state.issued += 1;
                let code = format!("code-{}", state.issued);
                state.codes.insert(
                    code.clone(),
                    Pending {
                        challenge: query["code_challenge"].clone(),
                        redirect_uri: redirect_uri.clone(),
                        resource: query["resource"].clone(),
                    },
                );
                code
            };
            let back = format!(
                "/?code={code}&state={}",
                url::form_urlencoded::byte_serialize(query["state"].as_bytes()).collect::<String>()
            );
            let address = url::Url::parse(&redirect_uri).unwrap();
            let address = format!("127.0.0.1:{}", address.port().unwrap());
            tokio::spawn(async move {
                let mut tcp = TcpStream::connect(address).await.unwrap();
                tcp.write_all(format!("GET {back} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
                let mut reply = Vec::new();
                let _ = tcp.read_to_end(&mut reply).await;
            });
            Ok(())
        }
    }

    /// Refreshes hand out a new refresh token from now on.
    pub(crate) fn rotate(&self) {
        self.state.lock().unwrap().rotate = true;
    }

    /// Whether the token endpoint leaves out refresh tokens from now on.
    pub(crate) fn withhold_refresh_tokens(&self, withhold: bool) {
        self.state.lock().unwrap().no_refresh_token = withhold;
    }

    /// The Exchange server stops taking the access tokens handed out, as
    /// when they expire.
    pub(crate) fn expire_access_tokens(&self) {
        self.taken.lock().unwrap().clear();
    }

    /// No refresh token works any more, as when the user's sign-ins were
    /// revoked or ran out.
    pub(crate) fn revoke(&self) {
        self.state.lock().unwrap().refresh_tokens.clear();
    }

    /// The refresh tokens that work.
    pub(crate) fn refresh_tokens(&self) -> Vec<String> {
        let mut tokens: Vec<String> = self
            .state
            .lock()
            .unwrap()
            .refresh_tokens
            .keys()
            .cloned()
            .collect();
        tokens.sort();
        tokens
    }

    /// The sign-in pages the browser opened.
    pub(crate) fn opened(&self) -> Vec<String> {
        self.state.lock().unwrap().opened.clone()
    }

    /// The token requests, as their form fields.
    pub(crate) fn requests(&self) -> Vec<Vec<(String, String)>> {
        self.state.lock().unwrap().requests.clone()
    }
}

/// Answer one connection's request.
async fn serve(tcp: TcpStream, port: u16, state: Arc<Mutex<State>>, taken: Taken) {
    let mut stream = BufReader::new(tcp);
    let mut line = String::new();
    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let mut length = 0;
    loop {
        let mut header = String::new();
        if stream.read_line(&mut header).await.unwrap_or(0) == 0 {
            return;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    if stream.read_exact(&mut body).await.is_err() {
        return;
    }
    let (status, answer) = match line.split_whitespace().take(2).collect::<Vec<_>>()[..] {
        ["GET", "/adfs/.well-known/openid-configuration"] => (
            200,
            format!(
                concat!(
                    r#"{{"issuer":"http://127.0.0.1:{port}/adfs","#,
                    r#""authorization_endpoint":"http://127.0.0.1:{port}/adfs/oauth2/authorize/","#,
                    r#""token_endpoint":"http://127.0.0.1:{port}/adfs/oauth2/token/","#,
                    r#""code_challenge_methods_supported":["plain","S256"]}}"#,
                ),
                port = port
            ),
        ),
        ["POST", "/adfs/oauth2/token/"] => {
            let form: Vec<(String, String)> =
                url::form_urlencoded::parse(&body).into_owned().collect();
            token(&mut state.lock().unwrap(), &taken, form)
        }
        _ => (404, String::new()),
    };
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        answer.len()
    );
    let stream = stream.get_mut();
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The token endpoint's answer to `form`.
fn token(state: &mut State, taken: &Taken, form: Vec<(String, String)>) -> (u16, String) {
    state.requests.push(form.clone());
    let field = |name: &str| {
        form.iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    let refused = |error: &str| (400, format!(r#"{{"error":"{error}"}}"#));
    if field("client_id") != CLIENT_ID {
        return refused("invalid_client");
    }
    let (resource, refresh_token) = match field("grant_type").as_str() {
        "authorization_code" => {
            let Some(pending) = state.codes.remove(&field("code")) else {
                return refused("invalid_grant");
            };
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")));
            if challenge != pending.challenge
                || field("redirect_uri") != pending.redirect_uri
                || field("resource") != pending.resource
            {
                return refused("invalid_grant");
            }
            (pending.resource, None)
        }
        "refresh_token" => {
            let old = field("refresh_token");
            let Some(resource) = state.refresh_tokens.get(&old).cloned() else {
                return refused("invalid_grant");
            };
            if field("resource") != resource {
                return refused("invalid_resource");
            }
            (resource, Some(old))
        }
        _ => return refused("unsupported_grant_type"),
    };
    state.issued += 1;
    let access_token = format!("access.{}.token", state.issued);
    taken.lock().unwrap().push(access_token.clone());
    let refresh_token = match refresh_token {
        // None at all where the administrator doesn't allow them.
        _ if state.no_refresh_token => None,
        // AD FS hands out a new refresh token only when it would last
        // longer than the old one.
        Some(_) if !state.rotate => None,
        old => {
            if let Some(old) = old {
                state.refresh_tokens.remove(&old);
            }
            let new = format!("refresh-{}", state.issued);
            state.refresh_tokens.insert(new.clone(), resource);
            Some(new)
        }
    };
    let refresh = refresh_token
        .map(|token| format!(r#","refresh_token":"{token}","refresh_token_expires_in":28800"#))
        .unwrap_or_default();
    (
        200,
        format!(
            r#"{{"access_token":"{access_token}","token_type":"bearer","expires_in":3600{refresh}}}"#
        ),
    )
}
