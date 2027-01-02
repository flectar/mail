//! `flectar-mail mcp`, the process an agent's app starts. It speaks the Model
//! Context Protocol over stdio with rmcp, which handles both the 2025-11-25
//! handshake and the 2026-07-28 discovery. It lists the tools itself, so an
//! agent can connect while Flectar Mail is closed, and hands each call to the
//! running app, which alone decides what it may see.

use super::{
    endpoint, mcp_tool,
    protocol::{self, Request, Response},
    request_from_call, response_from_call, server_config, tools,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, ListToolsResult, PaginatedRequestParams,
        ServerConfig, Tool,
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
        server_config()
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
        let request = request_from_call(request, agent);
        let response = forward(&self.data_dir, &request).await;
        Ok(response_from_call(response))
    }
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
    mod rules;
    mod sync;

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

    /// A host that is connected to an app with one account. Agents can write
    /// drafts, attach files to them and save attachments.
    struct ConnectedHost {
        core: Arc<flectar_mail_core::Core>,
        account_id: i64,
        write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        calls: u64,
        _app: super::super::server::AgentServer,
    }

    impl ConnectedHost {
        async fn start(data_dir: &std::path::Path) -> Self {
            Self::start_with(flectar_mail_core::config::Paths::for_tests(data_dir)).await
        }

        /// Starts the app with its own data and cache folders.
        async fn start_with(paths: flectar_mail_core::config::Paths) -> Self {
            use flectar_mail_core::models::{
                AccountSettings, AuthKind, ConnectionSecurity, MailConnectionSettings,
                MailProtocol, PortableAccountConfig, Provider,
            };

            let data_dir = paths.data_dir.clone();
            let data_dir = data_dir.as_path();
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
                jmap_account_id: None,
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
                access.can_write_drafts = true;
                access.can_attach_files = true;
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
                account_id: core.list_accounts().await.unwrap()[0].id,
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

        async fn create(&mut self, attach: Value) -> Result<Value, String> {
            let account_id = self.account_id;
            self.call(
                "create_draft",
                json!({
                    "account_id": account_id, "subject": "Plans", "text": "Hi",
                    "attach": attach,
                }),
            )
            .await
        }

        /// The names and contents of the draft's files, as the composer
        /// opens them for the user.
        async fn files(&self, draft_id: i64) -> Vec<(String, String)> {
            let draft = self.core.get_draft(draft_id).await.unwrap();
            draft
                .attachments
                .into_iter()
                .map(|file| {
                    let contents = std::fs::read_to_string(&file.file_path).unwrap();
                    (file.filename, contents)
                })
                .collect()
        }
    }

    fn file(name: &str, contents: &str) -> (String, String) {
        (name.into(), contents.into())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agents_attach_files_to_their_drafts_and_take_them_off() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let plan = home.path().join("plan.txt");
        let notes = home.path().join("notes.txt");
        std::fs::write(&plan, "first plan").unwrap();
        std::fs::write(&notes, "notes").unwrap();

        // Two spellings of one path give one attachment.
        let created = host
            .create(json!([plan, home.path().join(".").join("plan.txt")]))
            .await
            .unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        assert_eq!(created["attachments"], json!(["plan.txt"]));
        let text = created["text"].as_str().unwrap();
        assert!(text.contains("Attached plan.txt."), "{text}");
        // The user opens the draft in a composer, which keeps it as it is now.
        let composer = host.core.hold_draft(draft_id);
        let open = host.core.get_draft(draft_id).await.unwrap();
        // The draft has its own copy of the file, made at the call. The copy
        // that the call read goes after it.
        std::fs::write(&plan, "second plan").unwrap();
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "first plan")]);
        let copies = host.core.agent_file_copies_dir();
        assert_eq!(std::fs::read_dir(&copies).unwrap().count(), 0, "{copies:?}");

        // A change of a different field does not change the files.
        host.call(
            "update_draft",
            json!({ "draft_id": draft_id, "subject": "New plans" }),
        )
        .await
        .unwrap();
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "first plan")]);

        // A file replaces the attachment of the same name on each call.
        for _ in 0..2 {
            let updated = host
                .call(
                    "update_draft",
                    json!({ "draft_id": draft_id, "attach": [plan, notes] }),
                )
                .await
                .unwrap();
            assert_eq!(updated["attachments"], json!(["plan.txt", "notes.txt"]));
        }
        assert_eq!(
            host.files(draft_id).await,
            [file("plan.txt", "second plan"), file("notes.txt", "notes")]
        );

        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "remove_attachments": ["plan.txt"] }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["notes.txt"]));
        let text = updated["text"].as_str().unwrap();
        assert!(text.contains("Removed plan.txt."), "{text}");
        assert_eq!(host.files(draft_id).await, [file("notes.txt", "notes")]);
        let missing = host
            .call(
                "update_draft",
                json!({
                    "draft_id": draft_id, "subject": "Changed",
                    "remove_attachments": ["notes.txt", "plan.txt"],
                }),
            )
            .await
            .unwrap_err();
        assert!(
            missing.contains("no attachment named plan.txt"),
            "{missing}"
        );
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "New plans");
        assert_eq!(host.files(draft_id).await, [file("notes.txt", "notes")]);

        // The agent replaced and removed the file that the composer shows.
        // The user can still save what the composer shows.
        host.core.save_draft(open).await.unwrap();
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "first plan")]);
        // The composer closes once it has saved. The draft keeps its own copy
        // of the file, and the copies that it no longer has go.
        drop(composer);
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "first plan")]);
        let staging =
            flectar_mail_core::config::Paths::for_tests(profile.path()).draft_attachments_dir();
        let copies: Vec<_> = std::fs::read_dir(&staging)
            .unwrap()
            .flat_map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap())
            .collect();
        assert_eq!(copies.len(), 1, "{copies:?}");
        // After the user saves the draft, agents cannot remove its files.
        let refused = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "remove_attachments": ["plan.txt"] }),
            )
            .await
            .unwrap_err();
        assert!(refused.contains("only their own drafts"), "{refused}");
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "first plan")]);

        // The permission to write drafts also controls the attachments.
        host.core
            .update_agent_access(|access| access.can_write_drafts = false)
            .await
            .unwrap();
        let off = host.create(json!([plan])).await.unwrap_err();
        assert!(off.contains("Writing drafts is off"), "{off}");
    }

    /// An agent reads its draft back and sees the files of the draft, but not
    /// where the app keeps them.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_read_the_files_of_their_drafts() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let plan = home.path().join("plan.txt");
        std::fs::write(&plan, "first plan").unwrap();
        let created = host.create(json!([plan])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();

        let expected = json!([{ "name": "plan.txt", "type": "text/plain", "size": 10 }]);
        let read = host
            .call("read_message", json!({ "message_id": draft_id }))
            .await
            .unwrap();
        assert_eq!(read["draft"], true);
        assert_eq!(read["attachments"], expected);
        let text = read["text"].as_str().unwrap();
        assert!(text.contains("Attachments: plan.txt (10 bytes)"), "{text}");
        let conversation = host
            .call(
                "read_conversation",
                json!({ "conversation_id": read["conversation_id"] }),
            )
            .await
            .unwrap();
        assert_eq!(conversation["messages"][0]["attachments"], expected);
        for answer in [&read, &conversation] {
            let answer = answer.to_string();
            assert!(!answer.contains("draft_attachments"), "{answer}");
            assert!(
                !answer.contains(&*profile.path().to_string_lossy()),
                "{answer}"
            );
        }

        // After the agent removes the file, the draft has no files.
        host.call(
            "update_draft",
            json!({ "draft_id": draft_id, "remove_attachments": ["plan.txt"] }),
        )
        .await
        .unwrap();
        let read = host
            .call("read_message", json!({ "message_id": draft_id }))
            .await
            .unwrap();
        assert_eq!(read["attachments"], json!([]));
        assert!(!read["text"].as_str().unwrap().contains("Attachments:"));
    }

    /// A read removes bidi and zero-width characters from a file name. The
    /// agent removes the file with the name that it read, and a file with the
    /// same read name replaces it.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_remove_files_by_the_names_that_they_read() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let mut files = vec![
            home.path().join("report\u{202E}fdp.txt"),
            home.path().join("نامه\u{200C}ها.txt"),
        ];
        let mut expected = vec![json!("reportfdp.txt"), json!("نامهها.txt")];
        // Windows does not permit `?` in a file name. The read name looks
        // like an encoded word, but the draft tools do not decode it again.
        if cfg!(unix) {
            files.push(home.path().join("=\u{200B}?utf-8?q?b?=.txt"));
            expected.push(json!("=?utf-8?q?b?=.txt"));
        }
        let kept = home.path().join("b.txt");
        for file in files.iter().chain([&kept]) {
            std::fs::write(file, "text").unwrap();
        }
        let created = host
            .create(json!(files.iter().chain([&kept]).collect::<Vec<_>>()))
            .await
            .unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        let read = host
            .call("read_message", json!({ "message_id": draft_id }))
            .await
            .unwrap();
        let names = read["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["name"].clone())
            .collect::<Vec<_>>();
        expected.push(json!("b.txt"));
        assert_eq!(names, expected);
        assert_eq!(created["attachments"], json!(names));

        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "remove_attachments": names[..names.len() - 1] }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["b.txt"]));
        assert_eq!(host.files(draft_id).await, [file("b.txt", "text")]);

        // A file replaces the attachment with the same read name, also when
        // the stored names are different.
        std::fs::create_dir(home.path().join("other")).unwrap();
        let other = home.path().join("other").join("b\u{200B}.txt");
        std::fs::write(&other, "other text").unwrap();
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [other] }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["b.txt"]));
        assert_eq!(
            host.files(draft_id).await,
            [file("b\u{200B}.txt", "other text")]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_cant_be_attached_leaves_the_draft_as_it_was() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let at = |name: &str| home.path().join(name);
        let sized = |name: &str, megabytes: u64| {
            let path = at(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(megabytes * 1024 * 1024).unwrap();
            path
        };
        std::fs::write(at("plan.txt"), "plan").unwrap();
        std::fs::create_dir(at("other")).unwrap();
        std::fs::write(at("other/plan.txt"), "other plan").unwrap();
        std::fs::write(at("plan\u{202E}.txt"), "plan").unwrap();
        let half = sized("half.bin", 13);
        let too_large = sized("large.bin", 26);
        let many = (0..33)
            .map(|index| at(&format!("{index}.txt")))
            .collect::<Vec<_>>();
        let database = profile.path().join("flectar-mail.db");
        assert!(database.is_file());

        let created = host.create(json!([half])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        #[allow(unused_mut)]
        let mut refusals = vec![
            (json!("plan.txt"), "must be a list of files"),
            (json!([1]), "must be a list of files"),
            (json!(["plan.txt"]), "isn't the absolute path"),
            (json!(["~/plan.txt"]), "isn't the absolute path"),
            (json!([at("missing.txt")]), "There's no file at"),
            (json!([home.path()]), "isn't a regular file"),
            (
                json!([at("plan.txt"), at("other/plan.txt")]),
                "Two of the files",
            ),
            (
                json!([at("plan.txt"), at("plan\u{202E}.txt")]),
                "Two of the files",
            ),
            (json!(many), "32 files at most"),
            (json!([too_large]), "25 MB in all"),
            // The files of Flectar Mail hold mail that agents cannot read.
            (json!([database]), "keeps its own data"),
            // One bad file also stops the good files.
            (
                json!([at("plan.txt"), at("missing.txt")]),
                "There's no file at",
            ),
        ];
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};

            refusals.push((json!(["/dev/null"]), "closed to them"));
            symlink(&database, at("link.txt")).unwrap();
            refusals.push((json!([at("link.txt")]), "is a link"));
            std::fs::write(at("secret.txt"), "secret").unwrap();
            std::fs::set_permissions(at("secret.txt"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
            // The root user can read the file.
            if std::fs::File::open(at("secret.txt")).is_err() {
                refusals.push((json!([at("secret.txt")]), "can't read"));
            }
        }
        for (attach, reason) in &refusals {
            let error = host.create(attach.clone()).await.unwrap_err();
            assert!(error.contains(reason), "{attach}: {error}");
            let error = host
                .call(
                    "update_draft",
                    json!({ "draft_id": draft_id, "subject": "Changed", "attach": attach }),
                )
                .await
                .unwrap_err();
            assert!(error.contains(reason), "{attach}: {error}");
        }
        // Each file is below the limit, but the total is above it. The error
        // gives the name that the agent reads.
        let second_half = sized("second\u{202E}.bin", 13);
        let error = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [second_half] }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("second.bin doesn't fit"), "{error}");

        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(draft.attachments[0].filename, "half.bin");
        // No refused call saved a new draft or kept a copy of a file.
        let drafts: i64 = host
            .core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE is_draft = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(drafts, 1);
        let staged = std::fs::read_dir(profile.path().join("draft_attachments"))
            .unwrap()
            .count();
        assert_eq!(staged, 1);

        // The copy of an attachment that the draft has is gone.
        std::fs::remove_file(&draft.attachments[0].file_path).unwrap();
        let error = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "subject": "Changed", "attach": [at("plan.txt")] }),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("can't read the attachment half.bin"),
            "{error}"
        );
        let unchanged = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(unchanged.subject, "Plans");
        assert_eq!(unchanged.attachments.len(), 1);
        assert_eq!(unchanged.attachments[0].filename, "half.bin");
    }

    /// The app does not follow a link at the end of a path. Thus a link
    /// cannot hide which file the user sends. A link to a folder is followed,
    /// and the attachment has the name of the file.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_to_a_file_is_refused() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let at = |name: &str| home.path().join(name);
        std::fs::create_dir(at("reports")).unwrap();
        std::fs::write(at("reports/private.key"), "key").unwrap();
        std::os::unix::fs::symlink(at("reports/private.key"), at("plan.txt")).unwrap();
        std::os::unix::fs::symlink(at("reports"), at("shared")).unwrap();
        std::os::unix::fs::symlink(at("missing.txt"), at("broken.txt")).unwrap();
        let created = host.create(json!([])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();

        for link in [at("plan.txt"), at("broken.txt")] {
            let error = host.create(json!([link])).await.unwrap_err();
            assert!(error.contains("is a link"), "{link:?}: {error}");
            let error = host
                .call(
                    "update_draft",
                    json!({ "draft_id": draft_id, "subject": "Changed", "attach": [link] }),
                )
                .await
                .unwrap_err();
            assert!(error.contains("is a link"), "{link:?}: {error}");
        }
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert!(draft.attachments.is_empty());

        let created = host
            .create(json!([at("shared/private.key")]))
            .await
            .unwrap();
        assert_eq!(created["attachments"], json!(["private.key"]));
    }

    /// "Attach files" is a switch of its own, off until the user turns it
    /// on. The other fields of the draft tools work without it.
    #[tokio::test(flavor = "multi_thread")]
    async fn attaching_files_is_a_switch_of_its_own() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let plan = home.path().join("plan.txt");
        let notes = home.path().join("notes.txt");
        std::fs::write(&plan, "plan").unwrap();
        std::fs::write(&notes, "notes").unwrap();
        let created = host.create(json!([plan])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        host.core
            .update_agent_access(|access| access.can_attach_files = false)
            .await
            .unwrap();

        let error = host.create(json!([notes])).await.unwrap_err();
        assert!(error.contains("Attaching files is off"), "{error}");
        assert!(error.contains("Attach files"), "{error}");
        let error = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "subject": "Changed", "attach": [notes] }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("Attaching files is off"), "{error}");
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "plan")]);
        let drafts: i64 = host
            .core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE is_draft = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(drafts, 1);
        let activity = host.core.agent_activity(1).await.unwrap();
        assert_eq!(
            activity[0].outcome,
            flectar_mail_core::models::AgentOutcome::Refused
        );

        // The other fields still work, and agents can take files off.
        let plain = host.create(json!([])).await.unwrap();
        assert_eq!(plain["attachments"], json!([]));
        let updated = host
            .call(
                "update_draft",
                json!({
                    "draft_id": draft_id, "subject": "Changed",
                    "remove_attachments": ["plan.txt"],
                }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!([]));
        assert_eq!(
            host.core.get_draft(draft_id).await.unwrap().subject,
            "Changed"
        );

        host.core
            .update_agent_access(|access| access.can_attach_files = true)
            .await
            .unwrap();
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [notes] }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["notes.txt"]));
    }

    /// Hidden files and folders, and the files of the system for processes
    /// and devices, are closed to agents: as the agent gives the path, and
    /// through a link to a folder.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_cannot_attach_hidden_files_or_files_of_the_system() {
        use std::os::unix::fs::symlink;

        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let at = |name: &str| home.path().join(name);
        std::fs::write(at(".env"), "TOKEN=example").unwrap();
        std::fs::create_dir(at(".ssh")).unwrap();
        std::fs::write(at(".ssh/id_ed25519"), "key").unwrap();
        symlink(at(".ssh"), at("keys")).unwrap();
        symlink("/proc/self", at("process")).unwrap();
        symlink("/sys", at("system")).unwrap();
        let created = host.create(json!([])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();

        let mut refusals = vec![
            (at(".env"), "Hidden files and folders"),
            (at(".ssh/id_ed25519"), "Hidden files and folders"),
            (at("keys/id_ed25519"), "Hidden files and folders"),
            (
                home.path().join("..").join(".hidden").join("plan.txt"),
                "Hidden files and folders",
            ),
            ("/proc/self/environ".into(), "/proc, /sys and /dev"),
            ("/sys/kernel/notes".into(), "/proc, /sys and /dev"),
            ("/dev/zero".into(), "/proc, /sys and /dev"),
        ];
        // Other systems have no /proc and /sys to link to.
        if cfg!(linux_desktop) {
            refusals.push((at("process/environ"), "/proc, /sys and /dev"));
            refusals.push((at("system/kernel/notes"), "/proc, /sys and /dev"));
        }
        for (path, reason) in &refusals {
            let error = host.create(json!([path])).await.unwrap_err();
            assert!(error.contains(reason), "{path:?}: {error}");
            let error = host
                .call(
                    "update_draft",
                    json!({ "draft_id": draft_id, "subject": "Changed", "attach": [path] }),
                )
                .await
                .unwrap_err();
            assert!(error.contains(reason), "{path:?}: {error}");
        }
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert!(draft.attachments.is_empty());
    }

    /// The app refuses a folder where apps keep their settings before it
    /// opens the file. Thus a file that is not there gets the same refusal.
    #[tokio::test(flavor = "multi_thread")]
    async fn settings_folders_are_refused_before_the_open() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let mut paths = vec![home.path().join(".config").join("missing.pdf")];
        if cfg!(windows) {
            paths.push(r"C:\ProgramData\missing.pdf".into());
            paths.push(home.path().join("AppData").join("missing.pdf"));
        }
        if cfg!(target_os = "macos") {
            paths.push(home.path().join("Library").join("missing.pdf"));
        }
        for path in &paths {
            let error = host.create(json!([path])).await.unwrap_err();
            assert!(
                error.contains("Hidden files and folders"),
                "{path:?}: {error}"
            );
        }
    }

    /// The checks of the place also read the path with the links of its
    /// folder resolved, before the app opens the file. Thus a path through
    /// `..`, a link or another name of a closed folder gets the refusal of
    /// that folder, for a file that isn't there too.
    #[tokio::test(flavor = "multi_thread")]
    async fn closed_folders_are_refused_before_the_open_at_any_path() {
        let profile = visible_folder();
        let cache = visible_folder();
        let home = visible_folder();
        let data_dir = profile.path().join("data");
        std::fs::create_dir(&data_dir).unwrap();
        let mut host = ConnectedHost::start_with(flectar_mail_core::config::Paths::new(
            data_dir.clone(),
            cache.path().to_path_buf(),
        ))
        .await;
        let at = |name: &str| home.path().join(name);
        // The two folders are in the same folder.
        let mut refusals = vec![(
            at("..")
                .join(profile.path().file_name().unwrap())
                .join("data")
                .join("missing.db"),
            "keeps its own data",
        )];
        #[cfg(unix)]
        {
            std::fs::create_dir(at(".private")).unwrap();
            std::os::unix::fs::symlink(at(".private"), at("notes")).unwrap();
            refusals.push((at("notes").join("missing.txt"), "Hidden files and folders"));
        }
        // Windows drops the dots at the end of a name.
        if cfg!(windows) {
            std::fs::create_dir(at("AppData")).unwrap();
            refusals.push((
                at("AppData.").join("missing.pdf"),
                "Hidden files and folders",
            ));
        }
        for (path, reason) in &refusals {
            let error = host.create(json!([path])).await.unwrap_err();
            assert!(error.contains(reason), "{path:?}: {error}");
        }
    }

    /// A pipe is not a regular file, and the app does not wait for a process
    /// to write to it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pipe_is_refused_at_once() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let pipe = home.path().join("report.pdf");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let error = tokio::time::timeout(Duration::from_secs(10), host.create(json!([pipe])))
            .await
            .expect("the app waited for the pipe")
            .unwrap_err();
        assert!(error.contains("isn't a regular file"), "{error}");
    }

    /// The folders of copies that the calls of agents left in the cache of
    /// the app.
    fn left_copies(host: &ConnectedHost) -> Vec<String> {
        let folder = host.core.agent_file_copies_dir();
        if !folder.exists() {
            return Vec::new();
        }
        names_in(&folder)
    }

    /// The names and bytes of the draft's files, as the composer opens them
    /// for the user.
    async fn bytes_of(host: &ConnectedHost, draft_id: i64) -> Vec<(String, Vec<u8>)> {
        let draft = host.core.get_draft(draft_id).await.unwrap();
        draft
            .attachments
            .into_iter()
            .map(|file| (file.filename, std::fs::read(&file.file_path).unwrap()))
            .collect()
    }

    async fn drafts(host: &ConnectedHost) -> i64 {
        host.core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE is_draft = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The user leaves "Attach files" off at first. The call of the agent is
    /// refused and changes nothing. After the user turns the switch on, the
    /// same calls attach the file with its exact bytes, and the draft keeps
    /// them when the file changes or goes.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_call_attaches_the_file_after_the_user_turns_the_switch_on() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let pdf = home.path().join("invoice.pdf");
        let plan = home.path().join("plan.txt");
        std::fs::write(&pdf, invoice()).unwrap();
        std::fs::write(&plan, "plan").unwrap();
        let created = host.create(json!([plan])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        host.core
            .update_agent_access(|access| access.can_attach_files = false)
            .await
            .unwrap();
        let swap = json!({
            "draft_id": draft_id, "subject": "Invoice",
            "remove_attachments": ["plan.txt"], "attach": [pdf],
        });

        let error = host.create(json!([pdf])).await.unwrap_err();
        assert!(error.contains("Attaching files is off"), "{error}");
        assert!(
            error.contains("turn on Attach files in Flectar Mail, in Settings, AI agents"),
            "{error}"
        );
        // The file that the same call removes stays too.
        let error = host.call("update_draft", swap.clone()).await.unwrap_err();
        assert!(error.contains("Attaching files is off"), "{error}");
        assert_eq!(
            host.core.get_draft(draft_id).await.unwrap().subject,
            "Plans"
        );
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "plan")]);
        assert_eq!(drafts(&host).await, 1);
        assert_eq!(left_copies(&host), Vec::<String>::new());

        host.core
            .update_agent_access(|access| access.can_attach_files = true)
            .await
            .unwrap();
        let created = host.create(json!([pdf])).await.unwrap();
        assert_eq!(created["attachments"], json!(["invoice.pdf"]));
        let new_id = created["draft_id"].as_i64().unwrap();
        let updated = host.call("update_draft", swap).await.unwrap();
        assert_eq!(updated["attachments"], json!(["invoice.pdf"]));
        assert_eq!(
            host.core.get_draft(draft_id).await.unwrap().subject,
            "Invoice"
        );
        let expected = [("invoice.pdf".to_owned(), invoice())];
        for id in [new_id, draft_id] {
            assert_eq!(bytes_of(&host, id).await, expected);
        }
        assert_eq!(left_copies(&host), Vec::<String>::new());

        // The draft has the bytes of the call time.
        std::fs::write(&pdf, "changed").unwrap();
        for id in [new_id, draft_id] {
            assert_eq!(bytes_of(&host, id).await, expected);
        }
        std::fs::remove_file(&pdf).unwrap();
        for id in [new_id, draft_id] {
            assert_eq!(bytes_of(&host, id).await, expected);
        }
    }

    /// Each refused call leaves the draft as it was. The app refuses these
    /// calls before it copies a file, thus no copy stays. A pipe next to a
    /// good file is refused at once.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn refused_calls_leave_no_copies_and_the_draft_as_it_was() {
        use std::os::unix::fs::symlink;

        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let at = |name: &str| home.path().join(name);
        let sized = |name: &str, megabytes: u64| {
            let path = at(name);
            std::fs::File::create(&path)
                .unwrap()
                .set_len(megabytes * 1024 * 1024)
                .unwrap();
            path
        };
        std::fs::write(at("plan.txt"), "plan").unwrap();
        std::fs::write(at("notes.txt"), "notes").unwrap();
        let half = sized("half.bin", 13);
        std::fs::create_dir(at("reports")).unwrap();
        std::fs::write(at("reports/q1.txt"), "q1").unwrap();
        symlink(at("reports"), at("shared")).unwrap();
        let pipe = at("report.pdf");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        symlink(&pipe, at("pipe.pdf")).unwrap();
        symlink("/", at("root")).unwrap();
        // A path that goes up to the root folder and into /proc. The steps
        // up follow the real path, because the temp folder can go through a
        // link.
        let mut up = home.path().to_path_buf();
        for _ in 1..home.path().canonicalize().unwrap().components().count() {
            up.push("..");
        }
        let up = up.join("proc").join("self").join("status");
        let many = (0..31)
            .map(|index| {
                let path = at(&format!("{index:02}.txt"));
                std::fs::write(&path, "x").unwrap();
                path
            })
            .collect::<Vec<_>>();
        let created = host.create(json!([at("plan.txt"), half])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        let before = bytes_of(&host, draft_id).await;
        let staged = names_in(&profile.path().join("draft_attachments"));

        let mut refusals = vec![
            (json!([at("shared")]), "is a link"),
            (json!([at("notes.txt"), pipe]), "isn't a regular file"),
            (json!([at("pipe.pdf")]), "is a link"),
            // The draft has 13 MB, and the two files add 13 MB.
            (
                json!([sized("six.bin", 6), sized("seven.bin", 7)]),
                "25 MB in all",
            ),
            // The draft has 2 files, and the 31 files make 33.
            (json!(many), "32 attachments at most"),
        ];
        // Other systems have no /proc and /sys to resolve into.
        if cfg!(linux_desktop) {
            refusals.push((json!([up]), "closed to them"));
            refusals.push((json!([at("root/proc/self/status")]), "/proc, /sys and /dev"));
            refusals.push((json!([at("root/sys/kernel/notes")]), "/proc, /sys and /dev"));
        }
        for (attach, reason) in &refusals {
            let call = host.call(
                "update_draft",
                json!({ "draft_id": draft_id, "subject": "Changed", "attach": attach }),
            );
            let error = tokio::time::timeout(Duration::from_secs(10), call)
                .await
                .unwrap_or_else(|_| panic!("{attach}: no answer in time"))
                .unwrap_err();
            assert!(error.contains(reason), "{attach}: {error}");
            assert_eq!(left_copies(&host), Vec::<String>::new(), "{attach}");
        }
        assert_eq!(
            host.core.get_draft(draft_id).await.unwrap().subject,
            "Plans"
        );
        assert_eq!(bytes_of(&host, draft_id).await, before);
        assert_eq!(drafts(&host).await, 1);
        assert_eq!(names_in(&profile.path().join("draft_attachments")), staged);

        // The files of the user in the linked folder are still open to agents.
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [at("shared/q1.txt")] }),
            )
            .await
            .unwrap();
        assert_eq!(
            updated["attachments"],
            json!(["plan.txt", "half.bin", "q1.txt"])
        );
        assert_eq!(left_copies(&host), Vec::<String>::new());
    }

    /// The app of an agent reads the tool list to know how to attach files.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tool_list_tells_agents_how_to_attach_files() {
        let profile = tempfile::tempdir().unwrap();
        let mut host = ConnectedHost::start(profile.path()).await;
        let tools = host.list_tools().await;
        let paths = json!({
            "type": "array",
            "items": { "type": "string", "minLength": 1, "maxLength": 1024 },
            "maxItems": 32,
        });

        for name in ["create_draft", "update_draft"] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            let description = tool["description"].as_str().unwrap();
            assert!(description.contains("attach"), "{name}: {description}");
            assert!(
                description.contains("lets agents attach files"),
                "{name}: {description}"
            );
            let attach = &schema(&tools, name)["properties"]["attach"];
            for key in ["type", "items", "maxItems"] {
                assert_eq!(attach[key], paths[key], "{name}: {attach}");
            }
            let text = attach["description"].as_str().unwrap();
            assert!(text.contains("Absolute paths"), "{name}: {text}");
            assert!(text.contains("25 MB"), "{name}: {text}");
            for rule in ["lets agents attach files", "Links, hidden files"] {
                assert!(text.contains(rule), "{name}: {text}");
            }
            assert_eq!(schema(&tools, name)["additionalProperties"], false);
        }
        let create = schema(&tools, "create_draft");
        assert_eq!(create["required"], json!(["subject", "text"]));
        assert!(create["properties"].get("remove_attachments").is_none());

        let update = schema(&tools, "update_draft");
        assert_eq!(update["required"], json!(["draft_id"]));
        let remove = &update["properties"]["remove_attachments"];
        for key in ["type", "items", "maxItems"] {
            assert_eq!(remove[key], paths[key], "{remove}");
        }
        assert!(
            remove["description"]
                .as_str()
                .unwrap()
                .contains("File names"),
            "{remove}"
        );
        assert!(
            update["properties"]["attach"]["description"]
                .as_str()
                .unwrap()
                .contains("replaces an attachment of the same name")
        );
    }

    /// The text of the message file that "Show original" gives for a draft,
    /// which is the message as the app sends it.
    async fn original(host: &ConnectedHost, draft_id: i64) -> String {
        String::from_utf8_lossy(&host.core.message_original(draft_id).await.unwrap()).into_owned()
    }

    /// Tells if the message file holds one part with this file name, type
    /// and contents. The name is decoded, as a mail client shows it.
    fn carries(message: &str, name: &str, mime_type: &str, contents: &str) -> bool {
        use flectar_mail_core::mime::{extract_attachment, parse_message};

        let raw = message.as_bytes();
        parse_message(raw).unwrap().attachments.iter().any(|part| {
            part.filename.as_deref() == Some(name)
                && part.mime_type.as_deref() == Some(mime_type)
                && extract_attachment(raw, &part.part_id)
                    .is_ok_and(|(file, _)| file == contents.as_bytes())
        })
    }

    /// The flag that shows a paper clip on the draft in the message list.
    async fn listed_with_attachments(host: &mut ConnectedHost, draft_id: i64) -> bool {
        let account_id = host.account_id;
        let folders = host
            .call("list_folders", json!({ "account_id": account_id }))
            .await
            .unwrap();
        let drafts = folders["folders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|folder| folder["role"] == "drafts")
            .unwrap_or_else(|| panic!("no Drafts folder: {folders}"))["id"]
            .as_i64()
            .unwrap();
        let listed = host
            .call("list_messages", json!({ "folder_id": drafts }))
            .await
            .unwrap();
        let message = listed["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["id"] == draft_id)
            .unwrap_or_else(|| panic!("draft {draft_id} is not listed: {listed}"));
        assert_eq!(message["draft"], true);
        message["has_attachments"].as_bool().unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn agents_attach_several_files_that_the_user_then_sends() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let at = |name: &str| home.path().join(name);
        std::fs::create_dir(at("other")).unwrap();
        for (name, contents) in [
            ("Q3 plan.pdf", "%PDF-1.4 plan"),
            ("notes.txt", "meeting notes"),
            ("photo.png", "png data"),
            ("Résumé — Alex.txt", "résumé"),
            ("budget.csv", "a,b"),
            ("other/notes.txt", "notes from Sam"),
        ] {
            std::fs::write(at(name), contents).unwrap();
        }

        // An empty list attaches nothing.
        let plain = host.create(json!([])).await.unwrap();
        assert_eq!(plain["attachments"], json!([]));
        let text = plain["text"].as_str().unwrap();
        assert!(!text.contains("Attached"), "{text}");

        let created = host
            .create(json!([
                at("Q3 plan.pdf"),
                at("notes.txt"),
                at("photo.png"),
                at("Résumé — Alex.txt"),
            ]))
            .await
            .unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        assert_eq!(
            created["attachments"],
            json!(["Q3 plan.pdf", "notes.txt", "photo.png", "Résumé — Alex.txt"])
        );
        let text = created["text"].as_str().unwrap();
        assert!(
            text.contains("Attached Q3 plan.pdf, notes.txt, photo.png, Résumé — Alex.txt."),
            "{text}"
        );
        assert_eq!(
            host.files(draft_id).await,
            [
                file("Q3 plan.pdf", "%PDF-1.4 plan"),
                file("notes.txt", "meeting notes"),
                file("photo.png", "png data"),
                file("Résumé — Alex.txt", "résumé"),
            ]
        );
        // The user sees a paper clip on the draft, and the message goes out
        // with each file and its type.
        assert!(listed_with_attachments(&mut host, draft_id).await);
        let message = original(&host, draft_id).await;
        assert!(
            carries(&message, "Q3 plan.pdf", "application/pdf", "%PDF-1.4 plan"),
            "{message}"
        );
        assert!(carries(&message, "photo.png", "image/png", "png data"));
        assert!(carries(
            &message,
            "Résumé — Alex.txt",
            "text/plain",
            "résumé"
        ));
        assert!(carries(
            &message,
            "notes.txt",
            "text/plain",
            "meeting notes"
        ));

        // A file from another folder replaces the attachment of the same name.
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [at("other/notes.txt")] }),
            )
            .await
            .unwrap();
        assert_eq!(
            updated["attachments"],
            json!(["Q3 plan.pdf", "photo.png", "Résumé — Alex.txt", "notes.txt"])
        );
        let text = updated["text"].as_str().unwrap();
        assert!(text.contains("Attached notes.txt."), "{text}");
        assert!(!text.contains("Removed"), "{text}");
        assert_eq!(
            host.files(draft_id).await[3],
            file("notes.txt", "notes from Sam")
        );

        // One call removes files and attaches others.
        let updated = host
            .call(
                "update_draft",
                json!({
                    "draft_id": draft_id,
                    "remove_attachments": ["Q3 plan.pdf", "photo.png"],
                    "attach": [at("budget.csv")],
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            updated["attachments"],
            json!(["Résumé — Alex.txt", "notes.txt", "budget.csv"])
        );
        let text = updated["text"].as_str().unwrap();
        assert!(
            text.contains("Removed Q3 plan.pdf, photo.png. Attached budget.csv."),
            "{text}"
        );
        let message = original(&host, draft_id).await;
        assert!(!message.contains("Q3 plan.pdf"), "{message}");
        assert!(carries(
            &message,
            "notes.txt",
            "text/plain",
            "notes from Sam"
        ));

        // A name that the agent removes and attaches again in one call
        // stays on the draft.
        let updated = host
            .call(
                "update_draft",
                json!({
                    "draft_id": draft_id,
                    "remove_attachments": ["budget.csv"],
                    "attach": [at("budget.csv")],
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            updated["attachments"],
            json!(["Résumé — Alex.txt", "notes.txt", "budget.csv"])
        );

        // When the agent removes the last file, the paper clip goes.
        let updated = host
            .call(
                "update_draft",
                json!({
                    "draft_id": draft_id,
                    "remove_attachments": ["Résumé — Alex.txt", "notes.txt", "budget.csv"],
                }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!([]));
        assert!(host.files(draft_id).await.is_empty());
        assert!(!listed_with_attachments(&mut host, draft_id).await);
        let message = original(&host, draft_id).await;
        assert!(!message.contains("budget.csv"), "{message}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_limits_count_the_files_that_the_draft_has() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let at = |name: &str| home.path().join(name);
        let sized = |name: &str, bytes: u64| {
            let path = at(name);
            std::fs::File::create(&path)
                .unwrap()
                .set_len(bytes)
                .unwrap();
            path
        };
        let many = (0..33)
            .map(|index| {
                let path = at(&format!("{index:02}.txt"));
                std::fs::write(&path, index.to_string()).unwrap();
                path
            })
            .collect::<Vec<_>>();
        let names = |range: std::ops::Range<usize>| {
            range
                .map(|index| format!("{index:02}.txt"))
                .collect::<Vec<_>>()
        };

        // 32 files is the most that a draft can hold.
        let created = host.create(json!(many[..32])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        assert_eq!(created["attachments"], json!(names(0..32)));
        let error = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "subject": "Changed", "attach": [many[32]] }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("32 attachments at most"), "{error}");
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert_eq!(draft.attachments.len(), 32);
        // A file that replaces one of the same name does not add to the count.
        let replaced = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [many[0]] }),
            )
            .await
            .unwrap();
        assert_eq!(replaced["attachments"].as_array().unwrap().len(), 32);
        // A file that the agent removes in the same call makes space.
        let swapped = host
            .call(
                "update_draft",
                json!({
                    "draft_id": draft_id,
                    "remove_attachments": ["05.txt"],
                    "attach": [many[32]],
                }),
            )
            .await
            .unwrap();
        let listed = swapped["attachments"].as_array().unwrap();
        assert_eq!(listed.len(), 32);
        assert!(!listed.contains(&json!("05.txt")));
        assert_eq!(listed[31], "32.txt");

        // 25 MB in all is the most that a draft can hold.
        let full = sized("full.bin", 25 * 1024 * 1024);
        let created = host.create(json!([full])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        let one_byte = sized("one.bin", 1);
        let error = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "subject": "Changed", "attach": [one_byte] }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("one.bin doesn't fit"), "{error}");
        assert!(error.contains("25 MB in all"), "{error}");
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert_eq!(names_of(&draft), ["full.bin"]);
        // The file that a new file replaces does not count.
        std::fs::create_dir(at("smaller")).unwrap();
        let smaller = at("smaller/full.bin");
        std::fs::write(&smaller, "small").unwrap();
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [smaller, one_byte] }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["full.bin", "one.bin"]));
        assert_eq!(host.files(draft_id).await[0], file("full.bin", "small"));
    }

    fn names_of(draft: &flectar_mail_core::models::SaveDraftArgs) -> Vec<&str> {
        draft
            .attachments
            .iter()
            .map(|attachment| attachment.filename.as_str())
            .collect()
    }

    /// The data and cache folders of Flectar Mail hold mail that the user
    /// can hide from agents.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_cannot_attach_the_files_of_flectar_mail() {
        // Folders that are not hidden: the files of the app are refused for
        // that reason alone.
        let profile = visible_folder();
        let cache = visible_folder();
        let home = visible_folder();
        let data_dir = profile.path().join("data");
        std::fs::create_dir(&data_dir).unwrap();
        let mut host = ConnectedHost::start_with(flectar_mail_core::config::Paths::new(
            data_dir.clone(),
            cache.path().to_path_buf(),
        ))
        .await;
        let at = |name: &str| home.path().join(name);
        std::fs::write(at("plan.txt"), "plan").unwrap();
        let created = host.create(json!([at("plan.txt")])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        // The copy of a file that the app keeps for a draft.
        let staged = host.core.get_draft(draft_id).await.unwrap().attachments[0]
            .file_path
            .clone();
        assert!(std::path::Path::new(&staged).starts_with(&data_dir));
        let cached = cache.path().join("files").join("1").join("invoice.pdf");
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, "invoice").unwrap();

        let refused = vec![
            json!([data_dir.join("flectar-mail.db")]),
            json!([staged]),
            json!([cached]),
            // A path that goes out of a folder and into the data folder.
            json!([home
                .path()
                .join("..")
                .join(
                    data_dir
                        .strip_prefix(home.path().parent().unwrap())
                        .unwrap_or(&data_dir)
                )
                .join("flectar-mail.db")]),
            // One file of the app also stops the files of the user.
            json!([at("plan.txt"), data_dir.join("flectar-mail.db")]),
        ];
        // A link to the data folder.
        #[cfg(unix)]
        let refused = {
            std::os::unix::fs::symlink(&data_dir, at("mail")).unwrap();
            let mut refused = refused;
            refused.push(json!([at("mail").join("flectar-mail.db")]));
            refused
        };
        for attach in &refused {
            let error = host.create(attach.clone()).await.unwrap_err();
            assert!(error.contains("keeps its own data"), "{attach}: {error}");
            let error = host
                .call(
                    "update_draft",
                    json!({ "draft_id": draft_id, "subject": "Changed", "attach": attach }),
                )
                .await
                .unwrap_err();
            assert!(error.contains("keeps its own data"), "{attach}: {error}");
        }
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert_eq!(names_of(&draft), ["plan.txt"]);
        // The activity log shows the refusals to the user.
        let activity = host.core.agent_activity(1).await.unwrap();
        assert_eq!(activity[0].tool, "update_draft");
        assert_eq!(
            activity[0].outcome,
            flectar_mail_core::models::AgentOutcome::Refused
        );
    }

    /// The setting "Write drafts" also controls the files of drafts.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_files_change_while_agents_cannot_write_drafts() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let plan = home.path().join("plan.txt");
        let notes = home.path().join("notes.txt");
        std::fs::write(&plan, "plan").unwrap();
        std::fs::write(&notes, "notes").unwrap();
        let created = host.create(json!([plan])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();

        host.core
            .update_agent_access(|access| access.can_write_drafts = false)
            .await
            .unwrap();
        for arguments in [
            json!({ "draft_id": draft_id, "attach": [notes] }),
            json!({ "draft_id": draft_id, "remove_attachments": ["plan.txt"] }),
        ] {
            let error = host.call("update_draft", arguments).await.unwrap_err();
            assert!(error.contains("Writing drafts is off"), "{error}");
        }
        let error = host.create(json!([notes])).await.unwrap_err();
        assert!(error.contains("Writing drafts is off"), "{error}");
        host.core
            .update_agent_access(|access| access.enabled = false)
            .await
            .unwrap();
        let error = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [notes] }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("Agent access is off"), "{error}");
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "plan")]);

        // When the user allows it again, the agent can continue.
        host.core
            .update_agent_access(|access| {
                access.enabled = true;
                access.can_write_drafts = true;
            })
            .await
            .unwrap();
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": [notes] }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["plan.txt", "notes.txt"]));
    }

    /// Mistakes that an agent can make with `remove_attachments`, and paths
    /// that are too long.
    #[tokio::test(flavor = "multi_thread")]
    async fn bad_lists_of_files_leave_the_draft_as_it_was() {
        let profile = tempfile::tempdir().unwrap();
        let home = visible_folder();
        let mut host = ConnectedHost::start(profile.path()).await;
        let plan = home.path().join("plan.txt");
        std::fs::write(&plan, "plan").unwrap();
        let created = host.create(json!([plan])).await.unwrap();
        let draft_id = created["draft_id"].as_i64().unwrap();
        let long = format!("/{}", "a".repeat(1024));

        for (arguments, reason) in [
            (
                json!({ "remove_attachments": "plan.txt" }),
                "remove_attachments must be a list of files",
            ),
            (
                json!({ "remove_attachments": [{ "name": "plan.txt" }] }),
                "remove_attachments must be a list of files",
            ),
            // The agent gives the path that it attached, not the name.
            (
                json!({ "remove_attachments": [plan] }),
                "no attachment named /",
            ),
            (
                json!({ "remove_attachments": ["PLAN.TXT"] }),
                "no attachment named PLAN.TXT",
            ),
            (json!({ "attach": [long] }), "1024 characters at most"),
            (json!({ "attach": [""] }), "isn't the absolute path"),
            // A good change of the files and a bad one: neither occurs.
            (
                json!({ "remove_attachments": ["plan.txt"], "attach": ["notes.txt"] }),
                "isn't the absolute path",
            ),
        ] {
            let mut arguments = arguments;
            arguments["draft_id"] = draft_id.into();
            arguments["subject"] = "Changed".into();
            let error = host
                .call("update_draft", arguments.clone())
                .await
                .unwrap_err();
            assert!(error.contains(reason), "{arguments}: {error}");
        }
        let error = host.create(json!([long])).await.unwrap_err();
        assert!(error.contains("1024 characters at most"), "{error}");
        let draft = host.core.get_draft(draft_id).await.unwrap();
        assert_eq!(draft.subject, "Plans");
        assert_eq!(host.files(draft_id).await, [file("plan.txt", "plan")]);

        // A null list is the same as no list.
        let updated = host
            .call(
                "update_draft",
                json!({ "draft_id": draft_id, "attach": null, "remove_attachments": null }),
            )
            .await
            .unwrap();
        assert_eq!(updated["attachments"], json!(["plan.txt"]));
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

    /// A link does for an agent what the id of its message does. One that
    /// fits several messages reads the first and changes none, and one to a
    /// message that agents can't read is answered as one to no message.
    #[tokio::test(flavor = "multi_thread")]
    async fn agents_name_messages_by_their_links() {
        const NOBODYS: &str = "mid:nobody@supplier.example";
        let profile = tempfile::tempdir().unwrap();
        let mut host = ConnectedHost::start(profile.path()).await;
        host.core
            .update_agent_access(|access| access.can_mark = true)
            .await
            .unwrap();
        let first = receive_invoice(&mut host, "Invoice", "Hello.").await;
        let link = "mid:Invoice@supplier.example";
        let read = host.call("read_message", json!({ "message_id": link }));
        let read = read.await.unwrap();
        assert_eq!((&read["id"], &read["link"]), (&json!(first), &json!(link)));
        let text = read["text"].as_str().unwrap();
        assert!(text.contains(&format!("\nLink: {link}\n")), "{text}");
        let folder_id = host.core.agent_folder_ids(first).await.unwrap()[0];
        for (tool, arguments) in [
            ("list_messages", json!({ "folder_id": folder_id })),
            ("search_messages", json!({ "query": link })),
            (
                "read_conversation",
                json!({ "conversation_id": read["conversation_id"] }),
            ),
        ] {
            let listed = host.call(tool, arguments).await.unwrap();
            assert_eq!(listed["messages"][0]["link"], link, "{tool}");
        }

        // By a link, a message changes once, also when it is named twice.
        let flag = |ids: Value| json!({ "message_ids": ids, "flagged": true });
        let flagged = host.call("mark_messages", flag(json!([link, first])));
        flagged.await.unwrap();
        assert!(host.core.stored_message(first).await.unwrap().is_starred);

        let error = host
            .call("read_message", json!({ "message_id": NOBODYS }))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "No message that agents can read on this device has that link."
        );
        let second = receive_invoice(&mut host, "Other", "Hello.").await;
        host.core
            .db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET message_id = 'Invoice@supplier.example' WHERE id = ?1",
                    [second],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let read = host.call("read_message", json!({ "message_id": link }));
        assert_eq!(read.await.unwrap()["id"], first);
        for (tool, arguments) in [
            ("mark_messages", flag(json!([link]))),
            (
                "create_draft",
                json!({ "reply_to_message_id": link, "text": "Hi" }),
            ),
        ] {
            assert_eq!(
                host.call(tool, arguments).await.unwrap_err(),
                format!(
                    "More than one message has that link: {first}, {second}. Pass the id of the \
                     one you mean."
                ),
                "{tool}"
            );
        }
        assert!(!host.core.stored_message(second).await.unwrap().is_starred);

        let account_id = read_account(&mut host, first).await;
        host.core
            .update_agent_access(move |access| access.hidden_accounts = vec![account_id])
            .await
            .unwrap();
        for (tool, link) in [("read_message", link), ("read_message", NOBODYS)] {
            let hidden = host.call(tool, json!({ "message_id": link }));
            assert_eq!(hidden.await.unwrap_err(), error);
        }
        let hidden = host.call("mark_messages", flag(json!([link])));
        assert_eq!(hidden.await.unwrap_err(), error);
    }

    async fn read_account(host: &mut ConnectedHost, message_id: i64) -> i64 {
        let read = host.call("read_message", json!({ "message_id": message_id }));
        read.await.unwrap()["account_id"].as_i64().unwrap()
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
        // A message sent as an attachment stays one file. The reader shows it
        // below the text with its files, so they are listed after it (#257).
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
        assert_eq!(
            names,
            [
                json!("Receipt.eml"),
                json!("receipt.csv"),
                json!("receipt.pdf")
            ]
        );
        let saved = save_named(&mut host, &read, "Receipt.eml", archive.path()).await;
        assert_eq!(
            String::from_utf8_lossy(&saved),
            String::from_utf8_lossy(&forwarded)
        );
        assert_eq!(saved, forwarded);
        let saved = save_named(&mut host, &read, "receipt.csv", archive.path()).await;
        assert_eq!(saved, "Prévu;€12".as_bytes());
        let saved = save_named(&mut host, &read, "receipt.pdf", archive.path()).await;
        assert_eq!(saved, invoice());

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
        assert_eq!(
            properties["message_id"]["type"],
            json!(["integer", "string"])
        );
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
