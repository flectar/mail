//! The running app's MCP endpoint on OpenHarmony: MCP's Streamable HTTP
//! transport served on loopback, on a per-start path token. Desktop starts a
//! separate `flectar-mail mcp` bridge process. On a 2-in-1 device, where no
//! app can start another, the app itself answers the MCP apps beside it.

use super::{
    mcp_tool, protocol,
    server::{self, RateLimiter},
    server_config, tools,
};
use bytes::Bytes;
use flectar_mail_core::Core;
use flectar_mail_core::tasks::SpawnTask as _;
use http::{Request as HttpRequest, Response as HttpResponse, StatusCode};
use http_body_util::{BodyExt, Empty, combinators::BoxBody};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::{
        StreamableHttpServerConfig,
        streamable_http_server::{
            session::never::NeverSessionManager, tower::StreamableHttpService,
        },
    },
};
use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

/// The most loopback connections served at once. Excess connections are
/// closed instead of spawning unbounded tasks.
const MAX_CONNECTIONS: usize = 32;

/// What the settings page shows of the endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Endpoint {
    /// Nothing is served: agent access is off, or the app hasn't started
    /// the server yet.
    Closed,
    /// The Streamable HTTP address a local MCP app can use.
    Open(String),
    /// The server couldn't start.
    Failed,
}

static ENDPOINT: Mutex<Endpoint> = Mutex::new(Endpoint::Closed);

pub(super) fn endpoint() -> Endpoint {
    match ENDPOINT.lock() {
        Ok(endpoint) => endpoint.clone(),
        Err(_) => Endpoint::Closed,
    }
}

/// Answers MCP requests in the app process, using the same tool dispatch,
/// permissions, rate limits and activity log as the desktop bridge. It
/// offers the tools apps in sandboxes of their own can use.
#[derive(Clone)]
struct DirectHandler {
    core: Arc<Core>,
    limiter: Arc<Mutex<RateLimiter>>,
}

impl ServerHandler for DirectHandler {
    fn get_info(&self) -> ServerConfig {
        server_config()
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            tools::TOOLS
                .iter()
                .filter_map(tools::for_sandboxed_apps)
                .map(|tool| mcp_tool(&tool))
                .collect(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        tools::find(name)
            .and_then(tools::for_sandboxed_apps)
            .map(|tool| mcp_tool(&tool))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = client_name(context.client_info());
        let request = super::request_from_call(request, agent);
        let response = server::answer(&self.core, &self.limiter, request).await;
        Ok(super::response_from_call(response))
    }
}

/// The name an MCP app gave itself, or nothing. Stateless requests carry
/// the app's name only from protocol 2026-07-28 on. For older apps rmcp
/// reports its own default, named after rmcp, so that counts as no name
/// and the activity log says "Unnamed agent".
fn client_name(client: Option<Implementation>) -> String {
    let Some(client) = client else {
        return String::new();
    };
    if client.title.is_none() && client.name == Implementation::default().name {
        return String::new();
    }
    client.title.unwrap_or(client.name)
}

/// The random path token that guards the loopback endpoint.
fn new_token() -> String {
    format_endpoint_token(rand::random::<u128>())
}

/// Formats a 128-bit endpoint token as 32 lowercase hex digits.
fn format_endpoint_token(value: u128) -> String {
    format!("{value:032x}")
}

/// Whether a request path matches the expected token path, comparing every
/// byte so the check doesn't reveal a shared prefix through timing.
fn request_matches_path(request_path: &str, expected_path: &str) -> bool {
    let request = request_path.as_bytes();
    let expected = expected_path.as_bytes();
    if request.len() != expected.len() {
        return false;
    }
    request
        .iter()
        .zip(expected)
        .fold(0u8, |difference, (actual, wanted)| {
            difference | (actual ^ wanted)
        })
        == 0
}

/// The running loopback MCP server. Dropping it stops listening.
pub(super) struct HttpAgentServer {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    url: String,
}

impl Drop for HttpAgentServer {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
        if let Ok(mut endpoint) = ENDPOINT.lock()
            && matches!(&*endpoint, Endpoint::Open(url) if *url == self.url)
        {
            *endpoint = Endpoint::Closed;
        }
    }
}

impl HttpAgentServer {
    /// Bind loopback and start serving MCP's Streamable HTTP transport. The
    /// endpoint then shows its address, or that it couldn't start.
    pub(super) fn start(runtime: &Handle, core: Arc<Core>) -> io::Result<Self> {
        let started = Self::serve(runtime, core);
        if let Ok(mut endpoint) = ENDPOINT.lock() {
            *endpoint = match &started {
                Ok(server) => Endpoint::Open(server.url.clone()),
                Err(_) => Endpoint::Failed,
            };
        }
        started
    }

    fn serve(runtime: &Handle, core: Arc<Core>) -> io::Result<Self> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let expected_path = format!("/mcp/{}", new_token());
        let url = format!("http://{address}{expected_path}");
        let listener = {
            let _context = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let cancel = CancellationToken::new();
        let limiter = Arc::new(Mutex::new(RateLimiter::default()));
        let handler = {
            let core = Arc::clone(&core);
            let limiter = Arc::clone(&limiter);
            move || {
                Ok(DirectHandler {
                    core: Arc::clone(&core),
                    limiter: Arc::clone(&limiter),
                })
            }
        };
        let config = StreamableHttpServerConfig::default()
            // The desktop bridge's limit, which every request the tools
            // take fits in.
            .with_max_request_body_bytes(protocol::MAX_REQUEST as usize)
            .with_sse_keep_alive(None)
            .with_legacy_session_mode(false)
            .enforce_origin_validation()
            .with_cancellation_token(cancel.child_token());
        // Each request stands alone, so no session is ever kept.
        let service: StreamableHttpService<DirectHandler, NeverSessionManager> =
            StreamableHttpService::new(handler, Arc::new(NeverSessionManager::default()), config);
        let task_cancel = cancel.clone();
        let connection_cancel = cancel.clone();
        let connections = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        let task = runtime.spawn_task(async move {
            loop {
                let (stream, _) = tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            tracing::warn!(%error, "MCP endpoint could not accept a connection");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    },
                };
                let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
                    tracing::warn!("MCP endpoint closed an extra connection");
                    drop(stream);
                    continue;
                };
                let service = service.clone();
                let expected_path = expected_path.clone();
                let connection_cancel = connection_cancel.clone();
                flectar_mail_core::tasks::spawn(async move {
                    let _permit = permit;
                    let handler = service_fn(move |request: HttpRequest<Incoming>| {
                        let service = service.clone();
                        let expected_path = expected_path.clone();
                        async move {
                            if !request_matches_path(request.uri().path(), &expected_path) {
                                let body: BoxBody<Bytes, Infallible> =
                                    Empty::<Bytes>::new().boxed();
                                let response = HttpResponse::builder()
                                    .status(StatusCode::NOT_FOUND)
                                    .body(body)
                                    .expect("a not-found response has valid headers");
                                return Ok::<_, Infallible>(response);
                            }
                            let response = tower::ServiceExt::oneshot(service, request).await;
                            Ok(match response {
                                Ok(response) => response,
                                Err(never) => match never {},
                            })
                        }
                    });
                    let mut builder = http1::Builder::new();
                    builder
                        .header_read_timeout(Duration::from_secs(10))
                        .timer(hyper_util::rt::TokioTimer::new());
                    let connection = builder.serve_connection(TokioIo::new(stream), handler);
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = connection_cancel.cancelled() => {}
                        _ = connection.as_mut() => {}
                    }
                });
            }
        });
        Ok(Self { cancel, task, url })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::models::AgentOutcome;
    use http::Method;
    use http_body_util::Full;
    use serde_json::{Value, json};

    #[test]
    fn endpoint_tokens_are_128_bit_hex() {
        assert_eq!(
            format_endpoint_token(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef),
            "0123456789abcdef0123456789abcdef"
        );
        let token = new_token();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(token, new_token());
    }

    #[test]
    fn apps_that_give_no_name_are_unnamed() {
        // What rmcp reports for an app on a protocol before 2026-07-28.
        assert_eq!(client_name(Some(Implementation::default())), "");
        assert_eq!(client_name(Some(Implementation::new("rmcp", "0.1.0"))), "");
        assert_eq!(client_name(None), "");
        assert_eq!(
            client_name(Some(Implementation::new("claude-code", "2.1.0"))),
            "claude-code"
        );
        assert_eq!(
            client_name(Some(
                Implementation::new("claude-code", "2.1.0").with_title("Claude Code")
            )),
            "Claude Code"
        );
        assert_eq!(
            client_name(Some(Implementation::new("rmcp", "0.1.0").with_title("Ask"))),
            "Ask"
        );
    }

    #[test]
    fn only_the_token_path_is_served() {
        let token = new_token();
        let path = format!("/mcp/{token}");
        assert!(request_matches_path(&path, &path));
        assert!(!request_matches_path("/mcp/other", &path));
        assert!(!request_matches_path("/mcp/", &path));
        assert!(!request_matches_path("/", &path));
    }

    /// Sends `request` on a connection of its own and reads the whole answer.
    async fn send(address: &str, request: HttpRequest<Full<Bytes>>) -> HttpResponse<Bytes> {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(connection);
        let answer = async {
            let (parts, body) = sender.send_request(request).await.unwrap().into_parts();
            let body = body.collect().await.unwrap().to_bytes();
            HttpResponse::from_parts(parts, body)
        };
        tokio::time::timeout(Duration::from_secs(10), answer)
            .await
            .expect("an answer in time")
    }

    /// A JSON-RPC message as an MCP app posts it, on the 2025-11-25
    /// protocol most apps still speak.
    fn post(address: &str, path: &str, message: &Value) -> HttpRequest<Full<Bytes>> {
        HttpRequest::post(path)
            .header(http::header::HOST, address)
            .header(http::header::ACCEPT, "application/json, text/event-stream")
            .header(http::header::CONTENT_TYPE, "application/json")
            .header("mcp-protocol-version", "2025-11-25")
            .body(Full::new(Bytes::from(message.to_string())))
            .unwrap()
    }

    /// The JSON-RPC answer in an event stream.
    fn answer(response: &HttpResponse<Bytes>) -> Value {
        assert_eq!(response.status(), StatusCode::OK);
        std::str::from_utf8(response.body())
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message.get("id").is_some())
            .expect("an answer")
    }

    /// An MCP app on the device reaches the tools through the endpoint, and
    /// nothing else gets past it.
    #[tokio::test(flavor = "multi_thread")]
    async fn local_apps_call_the_tools_and_nothing_else_reaches_them() {
        let profile = tempfile::tempdir().unwrap();
        let core = Arc::new(
            crate::test_support::start_core(flectar_mail_core::config::Paths::for_tests(
                profile.path(),
            ))
            .await,
        );
        core.update_agent_access(|access| access.enabled = true)
            .await
            .unwrap();
        let server = HttpAgentServer::start(&Handle::current(), Arc::clone(&core)).unwrap();
        assert_eq!(endpoint(), Endpoint::Open(server.url.clone()));
        let (address, token_path) = server
            .url
            .strip_prefix("http://")
            .and_then(|url| url.split_once('/'))
            .unwrap();
        let address = address.to_owned();
        let path = format!("/{token_path}");
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test-app", "version": "1.0" },
            },
        });

        // Without the token there's nothing there.
        let wrong = format!("/mcp/{}", format_endpoint_token(0));
        for elsewhere in [wrong.as_str(), "/mcp/", "/"] {
            let response = send(&address, post(&address, elsewhere, &initialize)).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{elsewhere}");
            assert!(response.body().is_empty());
        }

        // Web pages can't use it, not even one served from its own address,
        // and neither can a site that rebinds its name to it.
        for origin in [
            "https://example.com".to_owned(),
            format!("http://{address}"),
        ] {
            let mut request = post(&address, &path, &initialize);
            request
                .headers_mut()
                .insert(http::header::ORIGIN, origin.parse().unwrap());
            let response = send(&address, request).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
        }
        let mut rebound = post(&address, &path, &initialize);
        rebound
            .headers_mut()
            .insert(http::header::HOST, "example.com".parse().unwrap());
        assert_eq!(
            send(&address, rebound).await.status(),
            StatusCode::FORBIDDEN
        );

        // Every request stands alone, so there's no stream to open and no
        // session to end.
        for method in [Method::GET, Method::DELETE] {
            let request = HttpRequest::builder()
                .method(method.clone())
                .uri(&path)
                .header(http::header::HOST, &address)
                .header(http::header::ACCEPT, "text/event-stream")
                .body(Full::new(Bytes::new()))
                .unwrap();
            let response = send(&address, request).await;
            assert_eq!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method}"
            );
            assert_eq!(response.headers()[http::header::ALLOW], "POST");
        }

        let initialized = answer(&send(&address, post(&address, &path, &initialize)).await);
        assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(initialized["result"]["serverInfo"]["name"], "flectar-mail");

        // The file tools, send_draft and the tools that write rules are left out.
        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let listed = answer(&send(&address, post(&address, &path, &list)).await);
        let listed = listed["result"]["tools"].as_array().unwrap();
        let offered = tools::TOOLS
            .iter()
            .filter_map(tools::for_sandboxed_apps)
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        assert_eq!(
            listed
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            offered
        );
        assert_eq!(offered.len(), tools::TOOLS.len() - 4);
        for tool in listed {
            let name = &tool["name"];
            assert_ne!(name, "save_attachment");
            assert_ne!(name, "send_draft");
            assert_ne!(name, "create_rule");
            assert_ne!(name, "update_rule");
            assert!(
                tool["inputSchema"]["properties"].get("attach").is_none(),
                "{name}"
            );
        }

        let call = json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "list_accounts", "arguments": {} },
        });
        let called = answer(&send(&address, post(&address, &path, &call)).await);
        assert_eq!(called["result"]["isError"], false, "{called}");
        assert_eq!(called["result"]["structuredContent"]["accounts"], json!([]));

        // The call is in the activity log. Before protocol 2026-07-28 an app
        // names itself only when it opens, which a stateless server forgets.
        let activity = core.agent_activity(10).await.unwrap();
        assert_eq!(
            activity
                .iter()
                .map(|entry| (entry.agent.as_str(), entry.tool.as_str(), entry.outcome))
                .collect::<Vec<_>>(),
            [("Unnamed agent", "list_accounts", AgentOutcome::Done)]
        );

        // The address goes with the server.
        drop(server);
        assert_eq!(endpoint(), Endpoint::Closed);
    }
}
