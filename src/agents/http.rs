//! The running app's MCP endpoint on OpenHarmony: MCP's Streamable HTTP
//! transport served on loopback, on a per-start path token. Desktop starts a
//! separate `flectar-mail mcp` bridge process; on a 2in1 the app itself can
//! answer local MCP clients.

use super::{
    format_endpoint_token, mcp_tool, protocol, request_matches_path,
    server::{self, RateLimiter},
    server_config, tools,
};
use bytes::Bytes;
use flectar_mail_core::Core;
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

/// The loopback address currently served, while agents are on.
static ENDPOINT: Mutex<Option<String>> = Mutex::new(None);

/// The Streamable HTTP address a local MCP app can use, while the server is
/// running.
pub(super) fn endpoint_url() -> Option<String> {
    ENDPOINT.lock().ok().and_then(|endpoint| endpoint.clone())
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
            && endpoint.as_deref() == Some(self.url.as_str())
        {
            *endpoint = None;
        }
    }
}

impl HttpAgentServer {
    /// Bind loopback and start serving MCP's Streamable HTTP transport.
    pub(super) fn start(runtime: &Handle, core: Arc<Core>) -> io::Result<Self> {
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
        let task = runtime.spawn(async move {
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
                tokio::spawn(async move {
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
        if let Ok(mut endpoint) = ENDPOINT.lock() {
            *endpoint = Some(url.clone());
        }
        Ok(Self { cancel, task, url })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_tokens_are_128_bit_hex() {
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
}
