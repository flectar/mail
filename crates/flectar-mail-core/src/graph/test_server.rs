//! Real loopback HTTP transport for Graph regressions. Production origin
//! validation still runs before the test-only transport rewrite; mock next and
//! delta links must therefore use the trusted Graph origin too.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn endpoints() -> &'static Mutex<HashMap<String, String>> {
    static ENDPOINTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    ENDPOINTS.get_or_init(Default::default)
}

pub(super) fn endpoint(token: &str) -> Option<String> {
    endpoints().lock().unwrap().get(token).cloned()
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

pub(crate) struct MockGraph {
    pub token: String,
    task: Option<tokio::task::JoinHandle<Vec<Request>>>,
}

impl MockGraph {
    pub async fn start(responses: Vec<Response>) -> Self {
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
            for response in responses {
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
                requests.push(Request {
                    method: request_line.next().unwrap().into(),
                    path: request_line.next().unwrap().into(),
                    body: if length == 0 {
                        serde_json::Value::Null
                    } else {
                        serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap()
                    },
                    headers,
                });
                let body = if response.status == 204 {
                    String::new()
                } else {
                    response.body.to_string()
                };
                let reply = format!(
                    "HTTP/1.1 {} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.status,
                    body.len(),
                    body,
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
            requests
        });
        Self {
            token,
            task: Some(task),
        }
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
