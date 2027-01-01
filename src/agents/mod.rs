//! AI agents using mail through the Model Context Protocol (#237).
//!
//! `flectar-mail mcp` is a bridge that an agent's app starts on desktop. It
//! speaks MCP over stdio and forwards each tool call to the running Flectar
//! Mail over a local endpoint only this user can open, which the app opens
//! only while agent access is on in Settings. On OpenHarmony, where no launcher
//! command exists, the app serves MCP's Streamable HTTP transport itself on a
//! loopback address with a per-start path token. It does so only where the
//! host offers agents: on 2-in-1 devices, since the system suspends an app in
//! the background. Either way there is still one sync engine and one database
//! writer, and the app alone decides what each call may see.

#[cfg(desktop)]
mod bridge;
#[cfg(desktop)]
pub(crate) mod endpoint;
// Linux desktop tests run it too, since CI builds no OpenHarmony.
#[cfg(any(http_agents, all(test, linux_desktop)))]
mod http;
pub(crate) mod protocol;
mod rule_words;
mod sandbox;
pub(crate) mod server;
mod settings;
pub(crate) mod tools;

#[cfg(desktop)]
pub use bridge::run_bridge_if_requested;
pub(crate) use settings::register as register_settings;

use self::protocol::{Request, Response};
use flectar_mail_core::tasks::SpawnTask as _;
use flectar_mail_core::{Core, models::MailRule};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    MetaObject, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
#[cfg(desktop)]
use std::path::PathBuf;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{runtime::Handle, sync::oneshot};

/// The MCP server identity and capabilities shared by the desktop bridge and
/// the in-app HTTP endpoint.
pub(super) fn server_config() -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        .with_server_info(
            Implementation::new("flectar-mail", env!("CARGO_PKG_VERSION"))
                .with_title("Flectar Mail"),
        )
        .with_instructions(tools::INSTRUCTIONS)
}

/// A tool as MCP describes it.
pub(super) fn mcp_tool(tool: &tools::Tool) -> Tool {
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

/// Convert one MCP tool call into the app's request.
pub(super) fn request_from_call(request: CallToolRequestParams, agent: String) -> Request {
    Request {
        protocol: protocol::PROTOCOL,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        agent,
        tool: request.name.into_owned(),
        arguments: request.arguments.unwrap_or_default(),
    }
}

/// Convert the app's answer into an MCP tool result.
pub(super) fn response_from_call(response: Response) -> CallToolResponse {
    let mut result = if response.is_error {
        CallToolResult::error(vec![ContentBlock::text(response.text)])
    } else {
        CallToolResult::success(vec![ContentBlock::text(response.text)])
    };
    result.structured_content = response.structured;
    result.into()
}

/// What it takes to open the endpoint, once the core is ready, and the
/// server while it's open.
struct Lifecycle {
    runtime: Handle,
    #[cfg(desktop)]
    data_dir: PathBuf,
    core: Arc<Core>,
    #[cfg(desktop)]
    server: Option<server::AgentServer>,
    #[cfg(http_agents)]
    server: Option<http::HttpAgentServer>,
}

static LIFECYCLE: Mutex<Option<Lifecycle>> = Mutex::new(None);

/// Whether agents can connect on this device at all.
fn offered() -> bool {
    #[cfg(http_agents)]
    if !crate::platform::serves_agents() {
        return false;
    }
    flectar_mail_core::ai::offered()
}

/// Starts answering agents once the core is ready, if access is on.
pub(crate) fn core_ready(runtime: &Handle, data_dir: &Path, core: Arc<Core>) {
    if !offered() {
        return;
    }
    #[cfg(not(desktop))]
    let _ = data_dir;
    let settings_core = Arc::clone(&core);
    if let Ok(mut lifecycle) = LIFECYCLE.lock() {
        *lifecycle = Some(Lifecycle {
            runtime: runtime.clone(),
            #[cfg(desktop)]
            data_dir: data_dir.to_owned(),
            core,
            server: None,
        });
    }
    let copies = settings_core.agent_file_copies_dir();
    runtime.spawn_blocking_task(move || server::remove_left_copies(&copies));
    runtime.spawn_task(async move {
        match settings_core.get_settings().await {
            Ok(settings) => set_enabled(settings.agent_access.enabled),
            Err(error) => tracing::warn!(%error, "could not read AI agent access at startup"),
        }
        settings::refresh_soon();
    });
}

/// Opens or closes the endpoint to match the access setting. The endpoint
/// exists only while access is on.
pub(crate) fn set_enabled(enabled: bool) {
    let Ok(mut lifecycle) = LIFECYCLE.lock() else {
        return;
    };
    let Some(lifecycle) = lifecycle.as_mut() else {
        return;
    };
    match (enabled, lifecycle.server.is_some()) {
        (true, false) => {
            #[cfg(http_agents)]
            let started =
                http::HttpAgentServer::start(&lifecycle.runtime, Arc::clone(&lifecycle.core));
            #[cfg(desktop)]
            let started = server::AgentServer::start(
                &lifecycle.runtime,
                &lifecycle.data_dir,
                Arc::clone(&lifecycle.core),
            );
            match started {
                Ok(server) => lifecycle.server = Some(server),
                Err(error) => {
                    tracing::error!(%error, "AI agent access couldn't open its connection");
                }
            }
        }
        (false, true) => lifecycle.server = None,
        _ => {}
    }
}

/// Closes the endpoint as the app quits.
pub(crate) fn shutdown() {
    if let Ok(mut lifecycle) = LIFECYCLE.lock() {
        *lifecycle = None;
    }
}

type ActivityListener = Box<dyn Fn() + Send>;

static ACTIVITY_LISTENER: Mutex<Option<ActivityListener>> = Mutex::new(None);

/// Calls `listener`, on the thread that recorded it, whenever an agent's
/// request lands in the activity log.
pub(crate) fn on_activity(listener: impl Fn() + Send + 'static) {
    if let Ok(mut slot) = ACTIVITY_LISTENER.lock() {
        *slot = Some(Box::new(listener));
    }
}

type ReviewListener = Box<dyn Fn(i64, String) + Send>;

/// Drafts agents asked to send, which open for the user to check.
struct Reviews {
    /// Opens a draft for the user, given its id and the agent's name.
    listener: Mutex<Option<ReviewListener>>,
    /// The draft the user is checking. One at a time, so an agent can't bury
    /// the user in windows.
    in_review: Mutex<Option<i64>>,
}

static REVIEWS: Reviews = Reviews::new();

/// Why a draft an agent asked to send didn't open.
#[derive(Debug, PartialEq, Eq)]
enum ReviewRefused {
    /// The user is checking this other draft.
    Checking(i64),
    /// Nothing in the app can show it.
    NoComposer,
}

impl Reviews {
    const fn new() -> Self {
        Self {
            listener: Mutex::new(None),
            in_review: Mutex::new(None),
        }
    }

    #[cfg(desktop)]
    fn listen(&self, listener: ReviewListener) {
        if let Ok(mut slot) = self.listener.lock() {
            *slot = Some(listener);
        }
    }

    /// Opens draft `draft_id` for the user to check and send, unless
    /// they're checking another one.
    fn request(&self, draft_id: i64, agent: String) -> Result<(), ReviewRefused> {
        let Ok(mut in_review) = self.in_review.lock() else {
            return Err(ReviewRefused::NoComposer);
        };
        match *in_review {
            Some(other) if other != draft_id => return Err(ReviewRefused::Checking(other)),
            _ => *in_review = Some(draft_id),
        }
        drop(in_review);
        let listener = self.listener.lock();
        if let Ok(slot) = &listener
            && let Some(listener) = slot.as_ref()
        {
            listener(draft_id, agent);
            Ok(())
        } else {
            self.ended(draft_id);
            Err(ReviewRefused::NoComposer)
        }
    }

    fn ended(&self, draft_id: i64) {
        if let Ok(mut in_review) = self.in_review.lock()
            && *in_review == Some(draft_id)
        {
            *in_review = None;
        }
    }
}

/// Calls `listener` with a draft and the agent's name when an agent asks to
/// send that draft. It opens the draft for the user to check, and calls
/// [`review_ended`] once the user sent or closed it, or when it couldn't open.
#[cfg(desktop)]
pub(crate) fn on_send_review(listener: impl Fn(i64, String) + Send + 'static) {
    REVIEWS.listen(Box::new(listener));
}

fn request_review(draft_id: i64, agent: String) -> Result<(), ReviewRefused> {
    REVIEWS.request(draft_id, agent)
}

/// The user sent or closed draft `draft_id`, which an agent asked to send.
#[cfg(desktop)]
pub(crate) fn review_ended(draft_id: i64) {
    REVIEWS.ended(draft_id);
}

/// How long the app gets to open a rule an agent wrote.
const RULE_REVIEW_TIMEOUT: Duration = Duration::from_secs(15);

/// A rule an agent wrote, for the user to check in the rule editor. Nothing
/// is stored until they save it there.
#[cfg_attr(not(desktop), allow(dead_code))]
pub(crate) struct RuleReview {
    /// A new rule (id 0), or a rule as the agent would change it.
    pub(crate) rule: MailRule,
    pub(crate) agent: String,
    /// Takes whether the editor shows it. Closed once nobody waits for that,
    /// and then the rule must not open any more.
    pub(crate) answer: oneshot::Sender<RuleReviewAnswer>,
}

/// What became of a rule an agent asked the user to check.
#[cfg_attr(not(desktop), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuleReviewAnswer {
    /// The editor shows it, now or since the agent asked before.
    Opened,
    /// The user has another rule or a dialog open, which stays as it is.
    Busy,
    /// Nothing in the app can show it.
    NoEditor,
}

type RuleReviewListener = Box<dyn Fn(RuleReview) + Send>;

static RULE_REVIEW_LISTENER: Mutex<Option<RuleReviewListener>> = Mutex::new(None);

/// Calls `listener` with each rule an agent asks the user to check. It opens
/// the rule in the rule editor, and answers the review.
#[cfg(desktop)]
pub(crate) fn on_rule_review(listener: impl Fn(RuleReview) + Send + 'static) {
    if let Ok(mut slot) = RULE_REVIEW_LISTENER.lock() {
        *slot = Some(Box::new(listener));
    }
}

#[cfg(all(test, desktop))]
fn forget_rule_reviews() {
    if let Ok(mut slot) = RULE_REVIEW_LISTENER.lock() {
        *slot = None;
    }
}

/// Opens `rule`, which `agent` wrote, for the user to check and save.
async fn request_rule_review(rule: MailRule, agent: String) -> RuleReviewAnswer {
    let opened = {
        let (answer, opened) = oneshot::channel();
        if let Ok(slot) = RULE_REVIEW_LISTENER.lock()
            && let Some(listener) = slot.as_ref()
        {
            listener(RuleReview {
                rule,
                agent,
                answer,
            });
        }
        opened
    };
    // If nothing took the sender, it is gone here, so the agent does not wait.
    match tokio::time::timeout(RULE_REVIEW_TIMEOUT, opened).await {
        Ok(Ok(answer)) => answer,
        _ => RuleReviewAnswer::NoEditor,
    }
}

fn activity_recorded() {
    if let Ok(slot) = ACTIVITY_LISTENER.lock()
        && let Some(listener) = slot.as_ref()
    {
        listener();
    }
}

/// A word for the user's shell: quoted when it needs to be. The settings page
/// uses it in the commands that add the server to an agent's app. The tools
/// use it in the command that shares a folder with the Flatpak.
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-=:@+,".contains(c));
    if plain {
        word.to_owned()
    } else if cfg!(windows) {
        // Windows paths can't hold quotes, so double quotes always do.
        format!("\"{word}\"")
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The id of the app in the Flatpak, or `None` outside it.
fn flatpak_id() -> Option<String> {
    #[cfg(linux_desktop)]
    {
        if let Some(id) = std::env::var("FLATPAK_ID").ok().filter(|id| !id.is_empty()) {
            return Some(id);
        }
        if cfg!(feature = "flatpak") || Path::new("/.flatpak-info").exists() {
            return Some("com.flectar.mail".to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell takes a quote, `$` or a backtick in a quoted word as text.
    #[test]
    fn odd_folders_stay_one_word_for_the_shell() {
        assert_eq!(shell_word("/home/alex/Bills"), "/home/alex/Bills");
        if !cfg!(windows) {
            assert_eq!(
                shell_word("/home/alex/Alex's \"$HOME\" `date`"),
                r#"'/home/alex/Alex'\''s "$HOME" `date`'"#
            );
        }
    }

    #[cfg(desktop)]
    #[test]
    fn the_user_checks_one_draft_an_agent_asks_to_send_at_a_time() {
        let reviews = Reviews::new();
        assert_eq!(
            reviews.request(7, "Claude".into()),
            Err(ReviewRefused::NoComposer),
            "nothing can show it yet"
        );
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&opened);
        reviews.listen(Box::new(move |draft_id, agent| {
            seen.lock().unwrap().push((draft_id, agent));
        }));

        assert_eq!(reviews.request(7, "Claude".into()), Ok(()));
        // Asked again, it comes forward again.
        assert_eq!(reviews.request(7, "Claude".into()), Ok(()));
        assert_eq!(
            reviews.request(8, "Codex".into()),
            Err(ReviewRefused::Checking(7))
        );
        // Another draft's end leaves this one in review.
        reviews.ended(8);
        assert_eq!(
            reviews.request(8, "Codex".into()),
            Err(ReviewRefused::Checking(7))
        );
        reviews.ended(7);
        assert_eq!(reviews.request(8, "Codex".into()), Ok(()));
        assert_eq!(
            *opened.lock().unwrap(),
            [
                (7, "Claude".into()),
                (7, "Claude".into()),
                (8, "Codex".into())
            ]
        );
    }
}
