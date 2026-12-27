//! Real loopback HTTP transport for Graph regressions. Production origin
//! validation still runs before the test-only transport rewrite; mock next and
//! delta links must therefore use the trusted Graph origin too.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn endpoints() -> &'static Mutex<HashMap<String, String>> {
    static ENDPOINTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    ENDPOINTS.get_or_init(Default::default)
}

pub(crate) fn endpoint(token: &str) -> Option<String> {
    endpoints().lock().unwrap().get(token).cloned()
}

/// From here on, a request with `token` goes to `origin`.
pub(crate) fn route(token: &str, origin: String) {
    endpoints().lock().unwrap().insert(token.to_owned(), origin);
}

/// From here on, a request with `token` has no route.
pub(crate) fn unroute(token: &str) {
    endpoints().lock().unwrap().remove(token);
}

type Grants = HashMap<(String, String), Option<String>>;

/// The token each stand-in sign-in gets, by its refresh token and the scope,
/// or none while the user hasn't allowed it.
fn grants() -> &'static Mutex<Grants> {
    static GRANTS: OnceLock<Mutex<Grants>> = OnceLock::new();
    GRANTS.get_or_init(Default::default)
}

/// From here on, the sign-in with `refresh_token` gets `token` for `scope`,
/// which is empty for the mail scopes. With None it's told that the user must
/// allow it.
pub(crate) fn grant(refresh_token: &str, scope: &str, token: Option<&str>) {
    grants().lock().unwrap().insert(
        (refresh_token.to_owned(), scope.to_owned()),
        token.map(str::to_owned),
    );
}

pub(crate) fn granted(refresh_token: &str, scope: &str) -> Option<crate::error::Result<String>> {
    let key = (refresh_token.to_owned(), scope.to_owned());
    let token = grants().lock().unwrap().get(&key)?.clone();
    Some(token.ok_or(crate::error::CoreError::NeedsReauth))
}

#[derive(Debug)]
pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub headers: String,
    pub body: serde_json::Value,
}

pub(crate) struct Response {
    pub status: u16,
    pub body: serde_json::Value,
}

impl Response {
    pub fn json(body: serde_json::Value) -> Self {
        Self { status: 200, body }
    }
}

/// How a response goes out, once its request is here.
pub(crate) enum Pace {
    AtOnce,
    After(Duration),
    /// The body in so many pieces, with this long before each.
    Pieces(usize, Duration),
    /// Half of the body, and then nothing more.
    Stops,
}

/// What an answer is about, as far as it says.
#[derive(PartialEq)]
enum About {
    /// The id of a folder that is asked for by name.
    Name,
    Tree,
    Other,
}

impl About {
    fn answer(response: &Response) -> Self {
        let links = ["@odata.nextLink", "@odata.deltaLink"];
        let link = links.iter().find_map(|link| response.body[link].as_str());
        let fields = response.body.as_object().map_or(0, |body| body.len());
        if link.is_some_and(|link| link.contains("/mailFolders/delta")) {
            Self::Tree
        } else if fields == 1 && response.body.get("id").is_some() {
            Self::Name
        } else {
            Self::Other
        }
    }

    /// The first of `answers` that a request for `path` can get. The Inbox's
    /// changes can come before the ids of the folders and before their tree.
    fn place(path: &str, answers: &VecDeque<(Response, Pace)>) -> usize {
        let passes = |about: Self| match about {
            Self::Name => path.contains("/delta?"),
            Self::Tree => !path.contains("/mailFolders/delta"),
            Self::Other => false,
        };
        let place = answers
            .iter()
            .position(|(answer, _)| !passes(Self::answer(answer)));
        place.unwrap_or(0)
    }
}

/// The requests in a batch that only reads, unless its answer is in `answers`
/// as one. Each gets one of its own then.
fn reads(request: &Request, answers: &VecDeque<(Response, Pace)>) -> Option<Vec<Request>> {
    let (next, _) = answers.front()?;
    if !request.path.ends_with("/$batch") || !next.body["responses"].is_null() {
        return None;
    }
    let parts = request.body["requests"].as_array()?.iter();
    let parts = parts.map(|part| {
        (part["method"] == "GET").then(|| Request {
            method: "GET".into(),
            path: format!("/v1.0{}", part["url"].as_str().unwrap()),
            headers: format!("Prefer: {}", part["headers"]["Prefer"].as_str().unwrap()),
            body: serde_json::Value::Null,
        })
    });
    parts.collect()
}

pub(crate) struct MockGraph {
    pub token: String,
    task: Option<tokio::task::JoinHandle<Vec<Request>>>,
}

impl MockGraph {
    pub async fn start(responses: Vec<Response>) -> Self {
        let responses = responses.into_iter();
        Self::start_paced(responses.map(|response| (response, Pace::AtOnce)).collect()).await
    }

    pub async fn start_paced(responses: Vec<(Response, Pace)>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let token = format!(
            "graph-regression-{}-{}",
            address.port(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        endpoints()
            .lock()
            .unwrap()
            .insert(token.clone(), format!("http://{address}"));
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            let mut responses = VecDeque::from(responses);
            while !responses.is_empty() {
                let (mut stream, _) =
                    tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                        .await
                        .expect("expected Graph request")
                        .unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0; 8192];
                let header_end = loop {
                    let read = stream.read(&mut chunk).await.unwrap();
                    assert_ne!(read, 0, "Graph request ended before its headers");
                    bytes.extend_from_slice(&chunk[..read]);
                    if let Some(at) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let headers = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
                let length = headers
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map(|(_, length)| length.trim().parse::<usize>().unwrap())
                    .unwrap_or(0);
                while bytes.len() < header_end + length {
                    let read = stream.read(&mut chunk).await.unwrap();
                    assert_ne!(read, 0, "Graph request ended before its body");
                    bytes.extend_from_slice(&chunk[..read]);
                }
                let mut request_line = headers.lines().next().unwrap().split_whitespace();
                let request = Request {
                    method: request_line.next().unwrap().into(),
                    path: request_line.next().unwrap().into(),
                    body: if length == 0 {
                        serde_json::Value::Null
                    } else if headers
                        .to_ascii_lowercase()
                        .contains("content-type: application/octet-stream")
                    {
                        use base64::Engine;
                        base64::engine::general_purpose::STANDARD
                            .encode(&bytes[header_end..header_end + length])
                            .into()
                    } else if headers
                        .to_ascii_lowercase()
                        .contains("content-type: text/plain")
                    {
                        String::from_utf8(bytes[header_end..header_end + length].to_vec())
                            .unwrap()
                            .into()
                    } else {
                        serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap()
                    },
                    headers,
                };
                let (response, pace) = if let Some(parts) = reads(&request, &responses) {
                    let answers = parts.iter().enumerate().map(|(id, part)| {
                        let place = About::place(&part.path, &responses);
                        let (response, _) = responses.remove(place).expect("expected Graph batch");
                        let headers = match response.status {
                            429 => serde_json::json!({"Retry-After": "37"}),
                            _ => serde_json::json!({}),
                        };
                        serde_json::json!({
                            "id": id.to_string(),
                            "status": response.status,
                            "headers": headers,
                            "body": response.body,
                        })
                    });
                    let answers = answers.collect::<Vec<_>>();
                    requests.extend(parts);
                    let batch = Response::json(serde_json::json!({"responses": answers}));
                    (batch, Pace::AtOnce)
                } else {
                    let place = About::place(&request.path, &responses);
                    requests.push(request);
                    responses.remove(place).unwrap()
                };
                if response.status == 0 {
                    continue;
                }
                let body = if matches!(response.status, 202 | 204) {
                    String::new()
                } else if let Some(raw) = response.body.as_str() {
                    raw.to_owned()
                } else {
                    response.body.to_string()
                };
                let wait = if response.status == 429 {
                    "Retry-After: 37\r\n"
                } else {
                    ""
                };
                let head = format!(
                    "HTTP/1.1 {} Mock\r\n{wait}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response.status,
                    body.len(),
                );
                if let Pace::After(wait) = pace {
                    tokio::time::sleep(wait).await;
                }
                stream.write_all(head.as_bytes()).await.unwrap();
                match pace {
                    Pace::AtOnce | Pace::After(_) => {
                        stream.write_all(body.as_bytes()).await.unwrap();
                    }
                    Pace::Pieces(count, pause) => {
                        for piece in body.as_bytes().chunks(body.len().div_ceil(count)) {
                            tokio::time::sleep(pause).await;
                            stream.write_all(piece).await.unwrap();
                        }
                    }
                    Pace::Stops => {
                        let half = &body.as_bytes()[..body.len() / 2];
                        stream.write_all(half).await.unwrap();
                        std::future::pending::<()>().await;
                    }
                }
                stream.shutdown().await.unwrap();
            }
            requests
        });
        Self {
            token,
            task: Some(task),
        }
    }

    pub async fn sign_in(&self, tokens: &crate::oauth::tokens::TokenProvider, account: i64) {
        tokens
            .store_initial(
                account,
                self.token.clone(),
                Some(3600),
                Some("test-refresh".into()),
                "11111111-2222-4333-8444-555555555555".into(),
                None,
            )
            .await
            .unwrap();
    }

    pub async fn finish(&mut self) -> Vec<Request> {
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.task.take().unwrap(),
        )
        .await
        .expect("Graph mock did not finish")
        .expect("Graph mock task failed")
    }
}

impl Drop for MockGraph {
    fn drop(&mut self) {
        endpoints().lock().unwrap().remove(&self.token);
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
