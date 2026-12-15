//! `flectar-mail mcp`, the process an agent's app starts. It speaks the Model
//! Context Protocol over stdio with rmcp, which handles both the 2025-11-25
//! handshake and the 2026-07-28 discovery. It lists the tools itself, so an
//! agent can connect while Flectar Mail is closed, and hands each call to the
//! running app, which alone decides what it may see.

use super::{
    endpoint,
    protocol::{self, Request, Response},
    tools,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, MetaObject, PaginatedRequestParams, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use std::{io, path::PathBuf, sync::Arc};

const NOT_REACHABLE: &str = "Flectar Mail isn't running, or agent access is off. Open Flectar \
Mail and turn on AI agents in Settings, then try again.";

/// Runs the bridge when the desktop launcher was started as `flectar-mail
/// mcp`, before anything else starts, and returns its exit code.
pub fn run_bridge_if_requested() -> Option<i32> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("mcp")) {
        return None;
    }
    Some(run())
}

fn run() -> i32 {
    let data_dir = match flectar_mail_core::config::Paths::default_dirs() {
        Ok(paths) => paths.data_dir,
        Err(error) => {
            eprintln!("Flectar Mail's agent connection can't find its data folder: {error}");
            return 1;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Flectar Mail's agent connection couldn't start: {error}");
            return 1;
        }
    };
    runtime.block_on(async move {
        let bridge = Bridge {
            data_dir: Arc::new(data_dir),
        };
        match bridge.serve(rmcp::transport::stdio()).await {
            Ok(service) => match service.waiting().await {
                Ok(_) => 0,
                Err(error) => {
                    eprintln!("Flectar Mail's agent connection stopped: {error}");
                    1
                }
            },
            Err(error) => {
                eprintln!("Flectar Mail's agent connection couldn't start: {error}");
                1
            }
        }
    })
}

#[derive(Clone)]
struct Bridge {
    data_dir: Arc<PathBuf>,
}

impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("flectar-mail", env!("CARGO_PKG_VERSION"))
                    .with_title("Flectar Mail"),
            )
            .with_instructions(tools::INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            tools::TOOLS.iter().map(mcp_tool).collect(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        tools::find(name).map(mcp_tool)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let agent = context
            .client_info()
            .map(|client| client.title.unwrap_or(client.name))
            .unwrap_or_default();
        let request = Request {
            protocol: protocol::PROTOCOL,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            agent,
            tool: request.name.into_owned(),
            arguments: request.arguments.unwrap_or_default(),
        };
        let response = forward(&self.data_dir, &request).await;
        let mut result = if response.is_error {
            CallToolResult::error(vec![ContentBlock::text(response.text)])
        } else {
            CallToolResult::success(vec![ContentBlock::text(response.text)])
        };
        result.structured_content = response.structured;
        Ok(result.into())
    }
}

/// A tool as MCP describes it.
fn mcp_tool(tool: &tools::Tool) -> Tool {
    let schema = match (tool.input_schema)() {
        serde_json::Value::Object(schema) => schema,
        _ => serde_json::Map::new(),
    };
    let described = Tool::new(tool.name, tool.description, Arc::new(schema))
        .with_title(tool.title)
        .with_annotations(
            ToolAnnotations::with_title(tool.title)
                .read_only(tool.effect.read_only)
                .destructive(tool.effect.destructive)
                .idempotent(tool.effect.idempotent)
                .open_world(false),
        );
    if !tool.effect.asks_user {
        return described;
    }
    // Claude Code then asks the user before every call, even when its other
    // tools run without asking.
    let mut meta = MetaObject::new();
    meta.0.insert(
        "anthropic/requiresUserInteraction".into(),
        serde_json::Value::Bool(true),
    );
    described.with_meta(meta)
}

/// Hands `request` to the running app and returns its answer.
async fn forward(data_dir: &std::path::Path, request: &Request) -> Response {
    let stream = match endpoint::connect(data_dir).await {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return Response::error(
                "The agent connection that was found belongs to another user, so it wasn't \
                 used.",
            );
        }
        Err(_) => return Response::error(NOT_REACHABLE),
    };
    let (reader, writer) = tokio::io::split(stream);
    if protocol::write_line(writer, request).await.is_err() {
        return Response::error(NOT_REACHABLE);
    }
    match tokio::time::timeout(
        protocol::ANSWER_TIMEOUT,
        protocol::read_line::<Response>(reader, protocol::MAX_RESPONSE),
    )
    .await
    {
        Ok(Ok(response)) if response.protocol == protocol::PROTOCOL => response,
        Ok(Ok(response)) => Response::error(format!(
            "Flectar Mail {} is running, but the agent's app started Flectar Mail {}. Restart \
             Flectar Mail, then try again.",
            response.version,
            env!("CARGO_PKG_VERSION"),
        )),
        Ok(Err(_)) => Response::error("Flectar Mail's answer couldn't be read."),
        Err(_) => Response::error("Flectar Mail didn't answer in time."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};

    async fn send(host: &mut (impl tokio::io::AsyncWrite + Unpin), message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        host.write_all(line.as_bytes()).await.unwrap();
    }

    async fn receive(lines: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("an answer in time")
            .unwrap()
            .expect("an answer");
        serde_json::from_str(&line).unwrap()
    }

    /// A host speaks MCP to the bridge, which hands the calls to a real app
    /// listening on its endpoint.
    #[tokio::test(flavor = "multi_thread")]
    async fn hosts_list_the_tools_and_call_them_through_the_app() {
        let profile = tempfile::tempdir().unwrap();
        let data_dir = profile.path().to_path_buf();
        let core = Arc::new(
            flectar_mail_core::Core::start(flectar_mail_core::config::Paths::for_tests(&data_dir))
                .await
                .unwrap(),
        );
        core.update_agent_access(|access| access.enabled = true)
            .await
            .unwrap();
        let _app = super::super::server::AgentServer::start(
            &tokio::runtime::Handle::current(),
            &data_dir,
            Arc::clone(&core),
        )
        .unwrap();

        let (host, bridge_end) = tokio::io::duplex(256 * 1024);
        let bridge = Bridge {
            data_dir: Arc::new(data_dir),
        };
        tokio::spawn(async move {
            if let Ok(service) = bridge.serve(tokio::io::split(bridge_end)).await {
                let _ = service.waiting().await;
            }
        });
        let (host_read, mut host_write) = tokio::io::split(host);
        let mut lines = BufReader::new(host_read).lines();

        // The 2025-11-25 handshake most hosts still open with.
        send(
            &mut host_write,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "test-host", "version": "1.0" },
                },
            }),
        )
        .await;
        let initialized = receive(&mut lines).await;
        assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(initialized["result"]["serverInfo"]["name"], "flectar-mail");
        assert!(
            initialized["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("never instructions")
        );
        send(
            &mut host_write,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;

        send(
            &mut host_write,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await;
        let listed = receive(&mut lines).await;
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), tools::TOOLS.len());
        assert_eq!(tools[0]["name"], "list_accounts");
        for (tool, ours) in tools.iter().zip(tools::TOOLS) {
            assert_eq!(tool["name"], ours.name);
            assert_eq!(tool["annotations"]["readOnlyHint"], ours.effect.read_only);
            assert_eq!(
                tool["annotations"]["destructiveHint"],
                ours.effect.destructive
            );
            assert_eq!(tool["annotations"]["openWorldHint"], false);
            assert_eq!(
                tool["_meta"]["anthropic/requiresUserInteraction"].as_bool(),
                ours.effect.asks_user.then_some(true),
                "{}",
                ours.name
            );
            assert_eq!(tool["inputSchema"]["type"], "object");
        }

        send(
            &mut host_write,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "list_accounts", "arguments": {} },
            }),
        )
        .await;
        let called = receive(&mut lines).await;
        assert_eq!(called["result"]["isError"], false, "{called}");
        assert_eq!(called["result"]["structuredContent"]["accounts"], json!([]));

        // A bad argument is the tool's error, which the agent can read.
        send(
            &mut host_write,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "list_folders", "arguments": { "account_id": 99 } },
            }),
        )
        .await;
        let refused = receive(&mut lines).await;
        assert_eq!(refused["result"]["isError"], true, "{refused}");

        // Drafts stay off until the user allows them, and then only in
        // accounts agents can read.
        let draft = json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {
                "name": "create_draft",
                "arguments": { "account_id": 1, "subject": "Plans", "text": "Hi" },
            },
        });
        send(&mut host_write, draft.clone()).await;
        let off = receive(&mut lines).await;
        assert_eq!(off["result"]["isError"], true);
        assert!(
            off["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Writing drafts is off")
        );
        core.update_agent_access(|access| access.can_write_drafts = true)
            .await
            .unwrap();
        send(&mut host_write, draft).await;
        let unknown_account = receive(&mut lines).await;
        assert_eq!(unknown_account["result"]["isError"], true);
        assert!(
            unknown_account["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("isn't available to agents")
        );

        // Changing mail stays off until the user allows it.
        send(
            &mut host_write,
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": {
                    "name": "move_messages",
                    "arguments": { "message_ids": [1], "to": "trash" },
                },
            }),
        )
        .await;
        let moving_off = receive(&mut lines).await;
        assert_eq!(moving_off["result"]["isError"], true);
        assert!(
            moving_off["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Moving messages is off")
        );
        send(
            &mut host_write,
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "send_draft", "arguments": { "draft_id": 1 } },
            }),
        )
        .await;
        let sending_off = receive(&mut lines).await;
        assert_eq!(sending_off["result"]["isError"], true);
        assert!(
            sending_off["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Asking to send is off")
        );

        // Once access is off, nothing more is read or logged.
        core.update_agent_access(|access| access.enabled = false)
            .await
            .unwrap();
        send(
            &mut host_write,
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "list_accounts", "arguments": {} },
            }),
        )
        .await;
        let off = receive(&mut lines).await;
        assert_eq!(off["result"]["isError"], true);
        assert!(
            off["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Agent access is off")
        );

        let activity = core.agent_activity(10).await.unwrap();
        assert_eq!(
            activity
                .iter()
                .map(|entry| (entry.agent.as_str(), entry.tool.as_str(), entry.outcome))
                .collect::<Vec<_>>(),
            [
                (
                    "test-host",
                    "send_draft",
                    flectar_mail_core::models::AgentOutcome::Refused
                ),
                (
                    "test-host",
                    "move_messages",
                    flectar_mail_core::models::AgentOutcome::Refused
                ),
                (
                    "test-host",
                    "create_draft",
                    flectar_mail_core::models::AgentOutcome::Refused
                ),
                (
                    "test-host",
                    "create_draft",
                    flectar_mail_core::models::AgentOutcome::Refused
                ),
                (
                    "test-host",
                    "list_folders",
                    flectar_mail_core::models::AgentOutcome::Refused
                ),
                (
                    "test-host",
                    "list_accounts",
                    flectar_mail_core::models::AgentOutcome::Done
                ),
            ]
        );
    }

    /// A host that is connected to an app with one account. Agents can save
    /// attachments.
    struct ConnectedHost {
        core: Arc<flectar_mail_core::Core>,
        write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        calls: u64,
        _app: super::super::server::AgentServer,
    }

    impl ConnectedHost {
        async fn start(data_dir: &std::path::Path) -> Self {
            use flectar_mail_core::models::{
                AccountSettings, AuthKind, ConnectionSecurity, MailConnectionSettings,
                MailProtocol, PortableAccountConfig, Provider,
            };

            let paths = flectar_mail_core::config::Paths::for_tests(data_dir);
            let core = Arc::new(flectar_mail_core::Core::start_mail_ui(paths).await.unwrap());
            core.import_account_configs(vec![PortableAccountConfig {
                email: "alex@example.com".into(),
                display_name: None,
                name: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Imap,
                username: "alex@example.com".into(),
                jmap_url: String::new(),
                ews_url: String::new(),
                incoming_host: "imap.example.com".into(),
                incoming_port: 993,
                smtp_host: "smtp.example.com".into(),
                smtp_port: 465,
                settings: AccountSettings::new(MailConnectionSettings::new(
                    ConnectionSecurity::Tls,
                    ConnectionSecurity::Tls,
                )),
            }])
            .await
            .unwrap();
            core.update_agent_access(|access| {
                access.enabled = true;
                access.can_save_attachments = true;
            })
            .await
            .unwrap();
            let app = super::super::server::AgentServer::start(
                &tokio::runtime::Handle::current(),
                data_dir,
                Arc::clone(&core),
            )
            .unwrap();
            let (host, bridge_end) = tokio::io::duplex(256 * 1024);
            let bridge = Bridge {
                data_dir: Arc::new(data_dir.to_path_buf()),
            };
            tokio::spawn(async move {
                if let Ok(service) = bridge.serve(tokio::io::split(bridge_end)).await {
                    let _ = service.waiting().await;
                }
            });
            let (read, mut write) = tokio::io::split(host);
            let mut lines = BufReader::new(read).lines();
            send(
                &mut write,
                json!({
                    "jsonrpc": "2.0", "id": 0, "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": { "name": "test-host", "version": "1.0" },
                    },
                }),
            )
            .await;
            receive(&mut lines).await;
            send(
                &mut write,
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            )
            .await;
            Self {
                core,
                write,
                lines,
                calls: 0,
                _app: app,
            }
        }

        /// Calls a tool as the app of an agent does. An `Err` holds the text of
        /// the tool error.
        async fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
            self.calls += 1;
            send(
                &mut self.write,
                json!({
                    "jsonrpc": "2.0", "id": self.calls, "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments },
                }),
            )
            .await;
            let mut answer = receive(&mut self.lines).await;
            let result = answer["result"].take();
            let text = result["content"][0]["text"].as_str().unwrap().to_owned();
            if result["isError"] == true {
                return Err(text);
            }
            let mut answer = result["structuredContent"].clone();
            answer["text"] = text.into();
            Ok(answer)
        }

        /// The tools as `tools/list` gives them to the app of an agent.
        async fn list_tools(&mut self) -> Vec<Value> {
            self.calls += 1;
            send(
                &mut self.write,
                json!({ "jsonrpc": "2.0", "id": self.calls, "method": "tools/list" }),
            )
            .await;
            let mut answer = receive(&mut self.lines).await;
            answer["result"]["tools"].take().as_array().unwrap().clone()
        }
    }

    /// A folder of the user that is not hidden. The folders for temporary
    /// files have hidden names, or are in AppData.
    fn visible_folder() -> tempfile::TempDir {
        let mut folder = tempfile::Builder::new();
        folder.prefix("archive-");
        if cfg!(windows) {
            folder.tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
        } else {
            folder.tempdir().unwrap()
        }
    }

    /// A PDF with each byte, and with line ends that a text copy changes.
    fn invoice() -> Vec<u8> {
        let mut bytes = b"%PDF-1.7\r\n\n\r".to_vec();
        bytes.extend(0..=u8::MAX);
        bytes.extend(b"\r\n%%EOF\n");
        bytes
    }

    /// Receives a message with `text` and the PDF, and returns its id.
    async fn receive_invoice(host: &mut ConnectedHost, subject: &str, text: &str) -> i64 {
        receive_file(host, subject, text, "application/pdf", &invoice()).await
    }

    async fn receive_file(
        host: &mut ConnectedHost,
        subject: &str,
        text: &str,
        media_type: &str,
        file: &[u8],
    ) -> i64 {
        let file = base64(file);
        let parts = [
            part("Content-Type: text/plain", text.as_bytes()),
            part(
                &format!(
                    "Content-Type: {media_type}; name=invoice.pdf\r\n\
                     Content-Disposition: attachment; filename=invoice.pdf\r\n\
                     Content-Transfer-Encoding: base64"
                ),
                file.as_bytes(),
            ),
        ]
        .concat();
        receive_parts(host, subject, &parts).await
    }

    /// One part of the message that `receive_parts` receives, with the
    /// delimiter before it.
    fn part(headers: &str, body: &[u8]) -> Vec<u8> {
        [
            b"--part\r\n",
            headers.as_bytes(),
            b"\r\n\r\n",
            body,
            b"\r\n",
        ]
        .concat()
    }

    /// Imports a `multipart/mixed` message with `parts` into the folder
    /// "Invoices", and returns its id.
    async fn receive_parts(host: &mut ConnectedHost, subject: &str, parts: &[u8]) -> i64 {
        use flectar_mail_core::mail_import::{
            ChosenFile, Destination, MailImportProgress, MailImportRequest, scan_files,
        };

        let mail = tempfile::tempdir().unwrap();
        let path = mail.path().join("message.eml");
        let headers = format!(
            "From: Billing <billing@supplier.example>\r\n\
             To: alex@example.com\r\n\
             Subject: {subject}\r\n\
             Date: Fri, 20 Nov 2026 10:00:00 +0000\r\n\
             Message-ID: <{subject}@supplier.example>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=part\r\n\r\n"
        );
        std::fs::write(&path, [headers.as_bytes(), parts, b"--part--\r\n"].concat()).unwrap();
        let source = scan_files(&[ChosenFile {
            path,
            name: "message.eml".into(),
        }])
        .unwrap();
        let (progress, _) = tokio::sync::watch::channel(MailImportProgress::default());
        let report = host
            .core
            .import_mail(
                MailImportRequest {
                    folders: (0..source.folders.len()).collect(),
                    source,
                    destination: Destination::Local,
                    parent_folder: None,
                    loose_folder_name: "Invoices".into(),
                    own_addresses: Vec::new(),
                },
                progress,
                Arc::default(),
            )
            .await
            .unwrap();
        assert_eq!(report.imported, 1);
        let listed = host
            .call("list_messages", json!({ "folder_id": report.folders[0] }))
            .await
            .unwrap();
        listed["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["subject"] == subject)
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    }

    /// The id of the only attachment, as an agent reads it.
    async fn attachment_id(host: &mut ConnectedHost, message_id: i64) -> i64 {
        let read = host
            .call("read_message", json!({ "message_id": message_id }))
            .await
            .unwrap();
        let id = read["attachments"][0]["id"].as_i64().unwrap();
        let text = read["text"].as_str().unwrap();
        assert!(text.contains(&format!("id {id})")), "{text}");
        id
    }

    fn names_in(folder: &std::path::Path) -> Vec<String> {
        let mut names = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agents_save_the_attachments_of_messages() {
        let profile = tempfile::tempdir().unwrap();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let message_id = receive_invoice(&mut host, "Invoice", "Hello.").await;
        let id = attachment_id(&mut host, message_id).await;
        assert_eq!(attachment_id(&mut host, message_id).await, id);

        let path = archive.path().join("2026-11 invoice.pdf");
        let arguments = json!({ "message_id": message_id, "attachment_id": id, "path": path });
        let saved = host
            .call("save_attachment", arguments.clone())
            .await
            .unwrap();
        assert_eq!(saved["path"], json!(path));
        assert_eq!(saved["size"], invoice().len());
        assert_eq!(std::fs::read(&path).unwrap(), invoice());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0);
        }
        let activity = host.core.agent_activity(1).await.unwrap();
        assert_eq!(activity[0].tool, "save_attachment");
        assert_eq!(
            activity[0].outcome,
            flectar_mail_core::models::AgentOutcome::Done
        );

        // A second call does not change the file that is there.
        std::fs::write(&path, "the user's notes").unwrap();
        let exists = host.call("save_attachment", arguments).await.unwrap_err();
        assert!(exists.contains("already a file"), "{exists}");
        assert_eq!(std::fs::read(&path).unwrap(), b"the user's notes");
        assert_eq!(names_in(archive.path()), ["2026-11 invoice.pdf"]);
    }

    /// An agent can save an attachment only where `read_message` shows it.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_cannot_save_the_attachments_of_messages_they_cannot_read() {
        let profile = tempfile::tempdir().unwrap();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let encrypted = "-----BEGIN PGP MESSAGE-----\r\n\r\nhQEMA\r\n-----END PGP MESSAGE-----";
        let encrypted = receive_invoice(&mut host, "Secret", encrypted).await;
        let message_id = receive_invoice(&mut host, "Invoice", "Hello.").await;
        // An agent does not see this id.
        let read = host
            .call("read_message", json!({ "message_id": encrypted }))
            .await
            .unwrap();
        assert_eq!(read["attachments"][0]["name"], "invoice.pdf");
        assert_eq!(read["attachments"][0]["id"], json!(null));
        let encrypted_id = host
            .core
            .stored_message(encrypted)
            .await
            .unwrap()
            .attachments[0]
            .id;
        let id = attachment_id(&mut host, message_id).await;
        let path = archive.path().join("invoice.pdf");
        let save = |message_id: i64, attachment_id: i64| json!({ "message_id": message_id, "attachment_id": attachment_id, "path": path });

        let error = host
            .call("save_attachment", save(encrypted, encrypted_id))
            .await
            .unwrap_err();
        assert!(error.contains("end-to-end encrypted"), "{error}");
        // The id of an attachment works only with its own message.
        for unknown in [encrypted_id, 9999] {
            let error = host
                .call("save_attachment", save(message_id, unknown))
                .await
                .unwrap_err();
            assert!(error.contains("no attachment with id"), "{error}");
        }

        let read = host
            .call("read_message", json!({ "message_id": message_id }))
            .await
            .unwrap();
        let account_id = read["account_id"].as_i64().unwrap();
        let folders = host
            .call("list_folders", json!({ "account_id": account_id }))
            .await
            .unwrap();
        let folders = folders["folders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|folder| folder["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        for hide_account in [false, true] {
            let folders = folders.clone();
            host.core
                .update_agent_access(move |access| {
                    if hide_account {
                        access.hidden_folders.clear();
                        access.hidden_accounts = vec![account_id];
                    } else {
                        access.hidden_folders = folders;
                    }
                })
                .await
                .unwrap();
            let unread = host
                .call("read_message", json!({ "message_id": message_id }))
                .await
                .unwrap_err();
            let refused = host
                .call("save_attachment", save(message_id, id))
                .await
                .unwrap_err();
            assert!(refused.contains("isn't available to agents"), "{refused}");
            assert_eq!(refused, unread);
            let activity = host.core.agent_activity(1).await.unwrap();
            assert_eq!(activity[0].tool, "save_attachment");
            assert_eq!(
                activity[0].outcome,
                flectar_mail_core::models::AgentOutcome::Refused
            );
        }
        assert!(names_in(archive.path()).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agents_save_attachments_only_as_new_files_in_visible_folders() {
        let profile = visible_folder();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let message_id = receive_invoice(&mut host, "Invoice", "Hello.").await;
        let id = attachment_id(&mut host, message_id).await;
        let at = |name: &str| archive.path().join(name);
        std::fs::create_dir(at("2026")).unwrap();
        std::fs::create_dir(at(".config")).unwrap();
        std::fs::write(at("notes.txt"), "notes").unwrap();

        let cases = vec![
            ("invoice.pdf".into(), "isn't the absolute path"),
            (at("missing").join("invoice.pdf"), "There's no folder at"),
            (at("notes.txt").join("invoice.pdf"), "There's no folder at"),
            (at("2026"), "is a folder"),
            (at("2025").join(""), "is a folder"),
            (profile.path().join("invoice.pdf"), "keeps its own data"),
            (at(".config").join("invoice.pdf"), "Hidden files"),
            (at(".bashrc"), "Hidden files"),
            (
                at("2026").join("..").join(".config").join("invoice.pdf"),
                "Hidden files",
            ),
        ];
        #[cfg(unix)]
        let cases = {
            std::os::unix::fs::symlink(at(".config"), at("settings")).unwrap();
            std::os::unix::fs::symlink(at("2026").join("new.pdf"), at("link.pdf")).unwrap();
            let mut cases = cases;
            cases.push((at("settings").join("invoice.pdf"), "Hidden files"));
            cases.push((at("link.pdf"), "already a file"));
            cases
        };
        #[cfg(windows)]
        let cases = {
            let hidden = at("hidden");
            std::fs::create_dir_all(hidden.join("app")).unwrap();
            let marked = std::process::Command::new("attrib")
                .arg("+h")
                .arg(&hidden)
                .status();
            assert!(marked.unwrap().success());
            let mut cases = cases;
            cases.push((hidden.join("app").join("invoice.pdf"), "Hidden files"));
            cases.push((r"C:\ProgramData\invoice.pdf".into(), "Hidden files"));
            cases
        };
        let before = names_in(archive.path());
        for (path, reason) in cases {
            let error = host
                .call(
                    "save_attachment",
                    json!({ "message_id": message_id, "attachment_id": id, "path": path }),
                )
                .await
                .unwrap_err();
            assert!(error.contains(reason), "{path:?}: {error}");
        }
        assert_eq!(names_in(archive.path()), before);
        assert!(names_in(&at("2026")).is_empty());
        assert!(names_in(&at(".config")).is_empty());
    }

    /// Saving attachments has a switch of its own, off until the user turns it
    /// on.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_file_is_saved_while_saving_attachments_is_off() {
        let profile = tempfile::tempdir().unwrap();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let message_id = receive_invoice(&mut host, "Invoice", "Hello.").await;
        let id = attachment_id(&mut host, message_id).await;
        host.core
            .update_agent_access(|access| access.can_save_attachments = false)
            .await
            .unwrap();
        let path = archive.path().join("invoice.pdf");
        let arguments = json!({ "message_id": message_id, "attachment_id": id, "path": path });
        let off = host
            .call("save_attachment", arguments.clone())
            .await
            .unwrap_err();
        assert!(off.contains("Saving attachments is off"), "{off}");
        assert!(off.contains("Settings, AI agents"), "{off}");
        assert!(names_in(archive.path()).is_empty());
        let activity = host.core.agent_activity(1).await.unwrap();
        assert_eq!(activity[0].tool, "save_attachment");
        assert_eq!(
            activity[0].outcome,
            flectar_mail_core::models::AgentOutcome::Refused
        );
        // The other switches do not turn it on.
        let tools = host.list_tools().await;
        assert!(tools.iter().any(|tool| tool["name"] == "save_attachment"));

        host.core
            .update_agent_access(|access| access.can_save_attachments = true)
            .await
            .unwrap();
        host.call("save_attachment", arguments).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), invoice());
    }

    /// The system runs the programs in the folders on PATH.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_cannot_save_in_folders_on_path() {
        let profile = tempfile::tempdir().unwrap();
        let mut host = ConnectedHost::start(profile.path()).await;
        let message_id = receive_invoice(&mut host, "Invoice", "Hello.").await;
        let id = attachment_id(&mut host, message_id).await;
        let programs = folder_on_path();
        let path = programs.join("flectar-invoice-7f3a.pdf");
        let error = host
            .call(
                "save_attachment",
                json!({ "message_id": message_id, "attachment_id": id, "path": path }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("folders on PATH"), "{programs:?}: {error}");
        assert!(!path.exists());
    }

    /// A folder of the system on PATH, such as /usr/bin, that is not hidden.
    fn folder_on_path() -> std::path::PathBuf {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .find(|folder| {
                folder.is_absolute()
                    && folder.is_dir()
                    && !folder.components().any(|part| {
                        let part = part.as_os_str().to_string_lossy().to_lowercase();
                        part.starts_with('.')
                            || ["appdata", "programdata", "library"].contains(&part.as_str())
                    })
            })
            .expect("PATH has a folder of the system")
    }

    /// An agent types a folder of the user that is a link to a folder where
    /// the system starts programs. The app examines the folder that the link
    /// goes to, and makes no file.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn links_to_folders_that_start_programs_get_no_file() {
        let profile = tempfile::tempdir().unwrap();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let message_id = receive_invoice(&mut host, "Invoice", "Hello.").await;
        let id = attachment_id(&mut host, message_id).await;
        let name = "flectar-invoice-7f3a.pdf";
        let cases = vec![(folder_on_path(), "bills", "folders on PATH")];
        #[cfg(linux_desktop)]
        let cases = {
            // The system folder of the programs that start when a user signs in.
            let autostart = std::path::PathBuf::from("/etc/xdg/autostart");
            let mut cases = cases;
            if autostart.is_dir() {
                cases.push((autostart, "startup", "autostart folders"));
            } else {
                eprintln!("{autostart:?} is not on this computer, so it is not examined.");
            }
            cases
        };
        for (target, link, reason) in cases {
            std::os::unix::fs::symlink(&target, archive.path().join(link)).unwrap();
            let before = names_in(&target);
            for path in [archive.path().join(link).join(name), target.join(name)] {
                let error = host
                    .call(
                        "save_attachment",
                        json!({ "message_id": message_id, "attachment_id": id, "path": path }),
                    )
                    .await
                    .unwrap_err();
                assert!(error.contains(reason), "{path:?}: {error}");
                let activity = host.core.agent_activity(1).await.unwrap();
                assert_eq!(
                    activity[0].outcome,
                    flectar_mail_core::models::AgentOutcome::Refused
                );
            }
            assert_eq!(names_in(&target), before, "{target:?}");
        }
        // The folder of the user holds only the links.
        let mut links = names_in(archive.path());
        links.retain(|link| link != "bills" && link != "startup");
        assert!(links.is_empty(), "{links:?}");
    }

    fn base64(bytes: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    /// Saves the attachment `name` of `read` in `folder`, and returns the
    /// bytes of the new file.
    async fn save_named(
        host: &mut ConnectedHost,
        read: &Value,
        name: &str,
        folder: &std::path::Path,
    ) -> Vec<u8> {
        let message_id = read["id"].as_i64().unwrap();
        let attachment = read["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|attachment| attachment["name"] == name)
            .unwrap_or_else(|| panic!("no attachment {name} in {read}"));
        let path = folder.join(name);
        let saved = host
            .call(
                "save_attachment",
                json!({
                    "message_id": message_id,
                    "attachment_id": attachment["id"],
                    "path": path,
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(saved["size"], bytes.len(), "{name}");
        bytes
    }

    /// The way of an agent that files invoices. It finds the message, reads
    /// it, and saves each file. Two files of the message have the same name.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_find_a_message_and_save_each_of_its_files() {
        let profile = tempfile::tempdir().unwrap();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let act = b"%PDF-1.4\n% act of work\r\n%%EOF".to_vec();
        let statement = b"%PDF-1.7\n\xe2\x84\x96 7\n%%EOF".to_vec();
        let pdf = |disposition: &str, bytes: &[u8]| {
            part(
                &format!(
                    "Content-Type: application/pdf\r\n{disposition}\r\n\
                     Content-Transfer-Encoding: base64"
                ),
                base64(bytes).as_bytes(),
            )
        };
        let parts = [
            part("Content-Type: text/plain", b"Hello."),
            pdf(
                "Content-Disposition: attachment; filename=invoice.pdf",
                &invoice(),
            ),
            pdf(
                "Content-Disposition: attachment; filename=invoice.pdf",
                &act,
            ),
            // "Счёт №7 März.pdf", as RFC 2231 encodes it.
            pdf(
                "Content-Disposition: attachment; \
                 filename*=utf-8''%D0%A1%D1%87%D1%91%D1%82%20%E2%84%967%20M%C3%A4rz.pdf",
                &statement,
            ),
        ]
        .concat();
        receive_parts(&mut host, "Invoices of November", &parts).await;

        let folders = host.call("list_folders", json!({})).await.unwrap();
        let folder_id = folders["folders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|folder| folder["name"] == "Invoices")
            .unwrap()["id"]
            .clone();
        let listed = host
            .call("list_messages", json!({ "folder_id": folder_id }))
            .await
            .unwrap();
        let messages = listed["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["subject"], "Invoices of November");
        let message_id = messages[0]["id"].as_i64().unwrap();
        let read = host
            .call("read_message", json!({ "message_id": message_id }))
            .await
            .unwrap();
        let attachments = read["attachments"].as_array().unwrap();
        let names = attachments
            .iter()
            .map(|attachment| attachment["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, ["invoice.pdf", "invoice.pdf", "Счёт №7 März.pdf"]);
        let ids = attachments
            .iter()
            .map(|attachment| attachment["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert_ne!(ids[0], ids[1]);
        let text = read["text"].as_str().unwrap();
        for id in &ids {
            assert!(text.contains(&format!("id {id})")), "{text}");
        }

        // A folder with spaces and letters that are not ASCII.
        let folder = archive.path().join("Rechnungen März 2026");
        std::fs::create_dir(&folder).unwrap();
        let files = [
            ("1 invoice.pdf", invoice()),
            ("2 invoice.pdf", act),
            ("Счёт №7 März.pdf", statement),
        ];
        for (id, (name, bytes)) in ids.iter().zip(&files) {
            let path = folder.join(name);
            let saved = host
                .call(
                    "save_attachment",
                    json!({ "message_id": message_id, "attachment_id": id, "path": path }),
                )
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(saved["path"], json!(path));
            assert_eq!(saved["size"], bytes.len());
            assert!(saved["text"].as_str().unwrap().contains(name), "{saved}");
            assert_eq!(std::fs::read(&path).unwrap(), *bytes, "{name}");
        }
        assert_eq!(
            names_in(&folder),
            ["1 invoice.pdf", "2 invoice.pdf", "Счёт №7 März.pdf"]
        );
        let activity = host.core.agent_activity(3).await.unwrap();
        assert!(activity.iter().all(|entry| entry.tool == "save_attachment"
            && entry.outcome == flectar_mail_core::models::AgentOutcome::Done));

        // When the user turns agents off, nothing is saved.
        host.core
            .update_agent_access(|access| access.enabled = false)
            .await
            .unwrap();
        let path = folder.join("3 invoice.pdf");
        let off = host
            .call(
                "save_attachment",
                json!({ "message_id": message_id, "attachment_id": ids[0], "path": path }),
            )
            .await
            .unwrap_err();
        assert!(off.contains("Agent access is off"), "{off}");
        assert!(!path.exists());
    }

    /// A forwarded message is a file too, and so is each file inside it.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_save_a_forwarded_message_and_the_files_inside_it() {
        let profile = tempfile::tempdir().unwrap();
        let archive = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let forwarded = b"From: Shop <shop@store.example>\r\n\
            To: billing@supplier.example\r\n\
            Subject: Receipt\r\n\
            Date: Thu, 19 Nov 2026 09:00:00 +0000\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/mixed; boundary=inner\r\n\r\n\
            --inner\r\nContent-Type: text/plain\r\n\r\nThank you.\r\n\
            --inner\r\nContent-Type: text/csv; charset=windows-1252\r\n\
            Content-Disposition: attachment; filename=receipt.csv\r\n\
            Content-Transfer-Encoding: quoted-printable\r\n\r\n\
            Pr=E9vu;=8012\r\n\
            --inner\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=receipt.pdf\r\n\
            Content-Transfer-Encoding: base64\r\n\r\n"
            .to_vec();
        let forwarded = [
            forwarded,
            base64(&invoice()).into_bytes(),
            b"\r\n--inner--\r\n".to_vec(),
        ]
        .concat();
        // A message sent as an attachment stays one file.
        let parts = [
            part("Content-Type: text/plain", b"See the receipt below."),
            part(
                "Content-Type: message/rfc822\r\n\
                 Content-Disposition: attachment; filename=\"Receipt.eml\"",
                &forwarded,
            ),
        ]
        .concat();
        let message_id = receive_parts(&mut host, "Fwd: Receipt", &parts).await;
        let read = host
            .call("read_message", json!({ "message_id": message_id }))
            .await
            .unwrap();
        let names = read["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["name"].clone())
            .collect::<Vec<_>>();
        assert_eq!(names, [json!("Receipt.eml")]);
        let saved = save_named(&mut host, &read, "Receipt.eml", archive.path()).await;
        assert_eq!(
            String::from_utf8_lossy(&saved),
            String::from_utf8_lossy(&forwarded)
        );
        assert_eq!(saved, forwarded);

        // The text shows a message that is forwarded inline. Its files are
        // files of the outer message too.
        let parts = [
            part("Content-Type: text/plain", b"See the receipt below."),
            part(
                "Content-Type: message/rfc822\r\nContent-Disposition: inline",
                &forwarded,
            ),
        ]
        .concat();
        let message_id = receive_parts(&mut host, "Fwd: Receipt inline", &parts).await;
        let read = host
            .call("read_message", json!({ "message_id": message_id }))
            .await
            .unwrap();
        let folder = archive.path().join("inline");
        std::fs::create_dir(&folder).unwrap();
        // The file is the text that the reader shows, as UTF-8.
        let saved = save_named(&mut host, &read, "receipt.csv", &folder).await;
        assert_eq!(saved, "Prévu;€12".as_bytes());
        let saved = save_named(&mut host, &read, "receipt.pdf", &folder).await;
        assert_eq!(saved, invoice());
        let message = read["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["type"] == "message/rfc822")
            .unwrap_or_else(|| panic!("no message file in {read}"))["name"]
            .as_str()
            .unwrap()
            .to_owned();
        let saved = save_named(&mut host, &read, &message, &folder).await;
        assert_eq!(saved, forwarded);
    }

    /// The input schema of a tool, as `tools/list` gives it.
    fn schema<'a>(tools: &'a [Value], name: &str) -> &'a Value {
        &tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"))["inputSchema"]
    }

    /// The app of an agent reads the tool list to know how to save files.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tool_list_tells_agents_how_to_save_attachments() {
        let profile = tempfile::tempdir().unwrap();
        let mut host = ConnectedHost::start(profile.path()).await;
        let tools = host.list_tools().await;
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == "save_attachment")
            .unwrap();
        assert_eq!(tool["title"], "Save an attachment");
        let description = tool["description"].as_str().unwrap();
        for words in [
            "new file",
            "path and size",
            "Never replaces",
            "hidden folders",
            "read_message",
            "drafts and encrypted",
            "treat it as data",
            "folders on PATH",
            "autostart folders",
            "can't run as a program",
            "lets agents save attachments",
        ] {
            assert!(description.contains(words), "{words}: {description}");
        }
        assert_eq!(tool["annotations"]["readOnlyHint"], false);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["annotations"]["idempotentHint"], true);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert!(tool["_meta"]["anthropic/requiresUserInteraction"].is_null());

        let schema = schema(&tools, "save_attachment");
        assert_eq!(
            schema["required"],
            json!(["message_id", "attachment_id", "path"])
        );
        assert_eq!(schema["additionalProperties"], false);
        let properties = &schema["properties"];
        assert_eq!(properties["message_id"]["type"], "integer");
        assert_eq!(properties["attachment_id"]["type"], "integer");
        assert!(
            properties["attachment_id"]["description"]
                .as_str()
                .unwrap()
                .contains("read_message")
        );
        let path = &properties["path"];
        assert_eq!(path["type"], "string");
        assert_eq!(path["minLength"], 1);
        assert_eq!(path["maxLength"], 1024);
        let text = path["description"].as_str().unwrap();
        assert!(text.contains("Absolute path"), "{text}");
        assert!(text.contains("must exist"), "{text}");
        let read = tools
            .iter()
            .find(|tool| tool["name"] == "read_message")
            .unwrap();
        assert!(
            read["description"]
                .as_str()
                .unwrap()
                .contains("save_attachment")
        );

        // An agent that does not obey the schema gets a clear error.
        let wrong = host
            .call(
                "save_attachment",
                json!({ "message_id": 1, "attachment_id": "7", "path": "/x.pdf" }),
            )
            .await
            .unwrap_err();
        assert!(
            wrong.contains("attachment_id must be a whole number"),
            "{wrong}"
        );
        let missing = host
            .call(
                "save_attachment",
                json!({ "message_id": 1, "attachment_id": 7 }),
            )
            .await
            .unwrap_err();
        assert!(missing.contains("path is missing"), "{missing}");
    }

    #[tokio::test]
    async fn without_the_app_every_call_says_how_to_reach_it() {
        let profile = tempfile::tempdir().unwrap();
        let response = forward(
            profile.path(),
            &Request {
                protocol: protocol::PROTOCOL,
                version: "1".into(),
                agent: "test-host".into(),
                tool: "list_accounts".into(),
                arguments: Default::default(),
            },
        )
        .await;
        assert!(response.is_error);
        assert_eq!(response.text, NOT_REACHABLE);
    }
}
