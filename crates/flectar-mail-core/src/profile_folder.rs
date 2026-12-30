//! Create a top-level folder on the accounts chosen in a profile. Each
//! account has its own outcome. Never undo one server's success on another
//! server's failure, or retry a request whose reply might have been lost.

use super::*;
use rusqlite::Connection;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Availability {
    Server,
    OnDevice,
    Exists,
    Labels,
    Shared,
    NoPermission,
    Unavailable,
    InvalidName,
}

impl Availability {
    pub fn selectable(self) -> bool {
        matches!(self, Self::Server | Self::OnDevice)
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Outcome {
    Created,
    Exists,
    Changed,
    NotCreated(String),
    Unconfirmed,
}

/// A refusal answers CREATE. A connection that dropped after sending it
/// does not. After a successful create only the local copy needs a refresh.
#[derive(Clone, Copy)]
pub(crate) enum Progress {
    Ready,
    Sent,
    Created,
}

impl Progress {
    fn failure(self, error: CoreError) -> Outcome {
        use CoreError::*;
        if matches!(self, Self::Created) {
            return Outcome::Created;
        }
        if matches!(&error, Other(reason) if reason == FOLDER_EXISTS)
            || matches!(&error, ImapRefused(reply) if matches!(self, Self::Sent)
                && imap::refusal_code(reply).as_deref() == Some("ALREADYEXISTS"))
        {
            return Outcome::Exists;
        }
        if matches!(self, Self::Ready)
            || error.never_connected()
            || matches!(
                error,
                ImapRefused(_)
                    | JmapRefused(_)
                    | ExchangeRefused(_)
                    | Auth(_)
                    | NeedsReauth
                    | Keyring(_)
                    | CredentialStoreUnavailable(_)
                    // A 503 with Retry-After (Busy) can come from a proxy
                    // after the write. A 429 or a protocol limit is a refusal.
                    | RateLimited {
                        kind: error::LimitKind::Requests | error::LimitKind::Connections,
                        ..
                    }
                    | NotFound(_)
            )
        {
            let reason = match &error {
                ImapRefused(reply) => imap::server_words(reply).unwrap_or(reply).to_owned(),
                JmapRefused(reason) | ExchangeRefused(reason) => reason.clone(),
                _ => error.to_string(),
            };
            return Outcome::NotCreated(http_body::single_line_excerpt(&reason, 240));
        }
        Outcome::Unconfirmed
    }
}

/// One use, bound to the exact account and profile shown at review.
/// Editing the name only needs this snapshot. Recheck it before writing.
pub struct Request {
    profile: Arc<MailProfile>,
    name: String,
    account_id: i64,
    label: String,
    destination: Destination,
    rules: Rules,
}

impl Request {
    pub fn account_id(&self) -> i64 {
        self.account_id
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn email(&self) -> &str {
        &self.destination.email
    }

    /// Whether this is a different name from the one last reviewed.
    pub fn set_name(&mut self, name: &str) -> bool {
        let name = name.trim();
        if self.name == name {
            return false;
        }
        name.clone_into(&mut self.name);
        true
    }

    pub fn availability(&self) -> Availability {
        self.rules.review(&self.name).0
    }

    pub fn similar_name(&self) -> Option<&str> {
        self.rules.review(&self.name).1
    }
}

#[derive(PartialEq, Eq)]
struct Destination {
    created_at: i64,
    email: String,
    protocol: MailProtocol,
    provider: Provider,
    auth_kind: AuthKind,
    username: String,
    incoming_host: String,
    incoming_port: u16,
    incoming_security: ConnectionSecurity,
    ews_url: String,
    jmap_url: String,
    jmap_account_id: Option<String>,
}

fn current(conn: &Connection, profile: &MailProfile) -> Result<bool> {
    let settings = repo::settings::get(conn)?;
    Ok(settings.active_mail_profile.as_deref() == Some(&profile.id)
        && settings.mail_profiles.contains(profile))
}

fn destination(conn: &Connection, config: &AccountConfig) -> Result<Destination> {
    Ok(Destination {
        created_at: repo::accounts::created_at(conn, config.id)?,
        email: config.email.clone(),
        protocol: config.mail_protocol,
        provider: config.provider,
        auth_kind: config.auth_kind,
        username: config.username.clone(),
        incoming_host: config.incoming_host.clone(),
        incoming_port: config.incoming_port,
        incoming_security: config.settings.connection.incoming_security,
        ews_url: config.ews_url.clone(),
        jmap_url: config.jmap_url.clone(),
        jmap_account_id: config.jmap_account_id.clone(),
    })
}

struct Rules {
    status: Availability,
    imap: bool,
    separator: Option<String>,
    names: HashMap<String, Vec<String>>,
}

impl Rules {
    fn load(conn: &Connection, account: &Account, config: &AccountConfig) -> Result<Self> {
        use Availability::*;
        let protocol = account.mail_protocol;
        let imap = protocol == MailProtocol::Imap;
        // The same listing as the sidebar, before hiding folders. It
        // excludes missing folders and detached JMAP rows with local mail.
        let folders = repo::folders::list(conn, Some(account.id))?;
        let separator = match protocol {
            MailProtocol::Imap => folders
                .iter()
                .filter_map(|f| f.delimiter.as_ref())
                .find(|d| !d.is_empty())
                .cloned(),
            MailProtocol::Pop3 => Some(repo::folders::DEVICE_DELIMITER.into()),
            _ => Some(repo::ews::DELIMITER.into()),
        };
        let status = if config.is_shared_mailbox() {
            Shared
        } else if protocol == MailProtocol::Gmail {
            Labels
        } else if protocol == MailProtocol::Local {
            Unavailable
        } else if !account.can_create_top_level_mailbox {
            NoPermission
        } else if protocol == MailProtocol::Pop3 {
            OnDevice
        } else if matches!(
            account.sync_state.as_str(),
            "needs_reauth" | "offline" | "throttled"
        ) || (protocol == MailProtocol::Jmap && config.jmap_account_id.is_none())
        {
            Unavailable
        } else {
            Server
        };
        let mut names = HashMap::<_, Vec<_>>::new();
        for folder in folders {
            let name = if imap {
                imap::decode_mailbox_name(&folder.path)
            } else {
                folder.path
            };
            names.entry(name.to_lowercase()).or_default().push(name);
        }
        Ok(Self {
            status,
            imap,
            separator,
            names,
        })
    }

    fn review(&self, name: &str) -> (Availability, Option<&str>) {
        use Availability::*;
        if matches!(self.status, Labels | Shared) || name.is_empty() {
            return (self.status, None);
        }
        if let Some(separator) = &self.separator
            && (name.contains(separator)
                || (self.imap && imap::encode_mailbox_name(name).contains(separator)))
        {
            return (InvalidName, None);
        }
        if let Some(similar) = self.names.get(&name.to_lowercase()) {
            if similar.iter().any(|other| other == name) {
                return (Exists, None);
            }
            // Servers may distinguish names differing only in case.
            return (self.status, similar.first().map(String::as_str));
        }
        (self.status, None)
    }
}

/// A server may make an archive folder the default destination for mail.
/// Leave that choice to the account's own folder command.
pub fn valid_name(name: &str) -> bool {
    validate_folder_leaf(name)
        .is_ok_and(|name| !name.eq_ignore_ascii_case("INBOX") && !roles::names_archive(&name))
}

enum Prepared {
    Skipped(Outcome),
    OnDevice,
    Server(Box<AccountConfig>),
}

impl Core {
    pub async fn profile_folder_accounts(&self, profile: MailProfile) -> Result<Vec<Request>> {
        let profile = Arc::new(profile);
        self.db
            .read(move |conn| {
                let tx = conn.transaction()?;
                if !current(&tx, &profile)? {
                    return Err(CoreError::Other("the profile changed".into()));
                }
                let mut rows = Vec::new();
                for account in repo::accounts::list(&tx)? {
                    if !profile.account_ids.contains(&account.id) {
                        continue;
                    }
                    let config = repo::accounts::get_config(&tx, account.id)?
                        .ok_or_else(|| CoreError::NotFound("profile account".into()))?;
                    let destination = destination(&tx, &config)?;
                    let rules = Rules::load(&tx, &account, &config)?;
                    rows.push(Request {
                        name: String::new(),
                        label: account.label().to_owned(),
                        profile: profile.clone(),
                        account_id: account.id,
                        destination,
                        rules,
                    });
                }
                if rows.len() < 2 || rows.len() != profile.account_ids.len() {
                    return Err(CoreError::Other("the profile accounts changed".into()));
                }
                tx.commit()?;
                Ok(rows)
            })
            .await
    }

    pub async fn create_profile_folder(&self, request: Request) -> Outcome {
        let availability = request.availability();
        if !valid_name(&request.name) || !availability.selectable() {
            return Outcome::Changed;
        }
        let id = request.account_id;
        let name = request.name.clone();
        let prepared = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let Some(account) = repo::accounts::get(&tx, id)? else {
                    return Ok(Prepared::Skipped(Outcome::Changed));
                };
                if !current(&tx, &request.profile)?
                    || account.sync_state == repo::accounts::CREDENTIAL_SETUP_STATE
                {
                    return Ok(Prepared::Skipped(Outcome::Changed));
                }
                let Some(config) = repo::accounts::get_config(&tx, id)? else {
                    return Ok(Prepared::Skipped(Outcome::Changed));
                };
                let target = destination(&tx, &config)?;
                if target != request.destination {
                    return Ok(Prepared::Skipped(Outcome::Changed));
                }
                let rules = Rules::load(&tx, &account, &config)?;
                let (now, similar) = rules.review(&request.name);
                if now == Availability::Exists {
                    return Ok(Prepared::Skipped(Outcome::Exists));
                }
                if now != availability
                    || similar != request.similar_name()
                    || account.label() != request.label
                {
                    return Ok(Prepared::Skipped(Outcome::Changed));
                }
                if now == Availability::OnDevice {
                    insert_device_folder(&tx, id, None, &request.name)?;
                    tx.commit()?;
                    return Ok(Prepared::OnDevice);
                }
                tx.commit()?;
                Ok(Prepared::Server(Box::new(config)))
            })
            .await;
        match prepared {
            Err(error) => return Progress::Ready.failure(error),
            Ok(Prepared::Skipped(skipped)) => return skipped,
            Ok(Prepared::OnDevice) => self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] }),
            Ok(Prepared::Server(config)) => {
                self.credentials.ask_again();
                let mut progress = Progress::Ready;
                if let Err(error) = self
                    .create_remote_folder(*config, None, name, &mut progress)
                    .await
                {
                    // Even a plain refusal can mean the name is taken. Refresh
                    // the folder list before another attempt if we reached the server.
                    if (matches!(progress, Progress::Created)
                        || matches!(progress, Progress::Sent) && !error.never_connected())
                        && let Some(handle) = self.handles.read().await.get(&id)
                    {
                        handle.refresh_folders();
                    }
                    return progress.failure(error);
                }
            }
        }
        Outcome::Created
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Add a POP3 account alongside the fixture's account.
    pub(crate) async fn pair(core: &Core) -> MailProfile {
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, mail_protocol, username,
                    incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json)
                 SELECT 2, 'two@example.test', 'generic', 'password', 'pop3', 'two',
                        'h', 995, 'h', 587, 1, settings_json FROM accounts WHERE id=1",
                    [],
                )?;
                let profile = MailProfile {
                    id: "team".into(),
                    name: "Team".into(),
                    color: "#123456".into(),
                    account_ids: vec![1, 2],
                };
                let mut settings = repo::settings::get(conn)?;
                settings.mail_profiles.push(profile.clone());
                settings.active_mail_profile = Some(profile.id.clone());
                repo::settings::set(conn, &settings)?;
                Ok(profile)
            })
            .await
            .unwrap()
    }

    async fn setup() -> (tempfile::TempDir, Core, MailProfile) {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let profile = pair(&core).await;
        (temp, core, profile)
    }

    async fn change(core: &Core, sql: &'static str) {
        core.db
            .write(move |conn| {
                conn.execute_batch(sql)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    pub(crate) async fn review(core: &Core, profile: &MailProfile, name: &str) -> Vec<Request> {
        let mut rows = core.profile_folder_accounts(profile.clone()).await.unwrap();
        for row in &mut rows {
            row.set_name(name);
        }
        rows
    }

    async fn plans(core: &Core, profile: &MailProfile) -> Vec<Request> {
        review(core, profile, "  Plans  ").await
    }

    #[tokio::test]
    async fn only_the_chosen_account_gets_the_folder_and_a_second_review_cannot_replace_it() {
        let (_temp, core, profile) = setup().await;
        let mut rows = plans(&core, &profile).await;
        assert_eq!(rows[0].availability(), Availability::Server);
        assert_eq!(rows[1].availability(), Availability::OnDevice);
        assert_eq!(rows[1].email(), "two@example.test");
        let later = plans(&core, &profile).await.pop().unwrap();
        assert_eq!(
            core.create_profile_folder(rows.pop().unwrap()).await,
            Outcome::Created
        );
        assert_eq!(core.create_profile_folder(later).await, Outcome::Exists);
        assert_eq!(
            plans(&core, &profile).await[1].availability(),
            Availability::Exists
        );
        core.db
            .read(|conn| {
                assert!(repo::folders::path_exists(conn, 2, "Plans")?);
                assert!(!repo::folders::path_exists(conn, 1, "Plans")?);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_changed_account_or_profile_stops_the_write() {
        let (_temp, core, profile) = setup().await;
        for sql in [
            "UPDATE accounts SET email='new@example.test' WHERE id=2",
            "UPDATE accounts SET incoming_host='new.example.test' WHERE id=2",
            "UPDATE accounts SET created_at=42 WHERE id=2",
            "UPDATE accounts SET can_create_top_level_mailbox=0 WHERE id=2",
            "UPDATE accounts SET sync_state='credential_setup' WHERE id=2",
        ] {
            let chosen = plans(&core, &profile).await.pop().unwrap();
            assert!(chosen.availability().selectable());
            change(&core, sql).await;
            assert_eq!(core.create_profile_folder(chosen).await, Outcome::Changed);
            change(
                &core,
                "UPDATE accounts SET can_create_top_level_mailbox=1, sync_state='idle' WHERE id=2",
            )
            .await;
        }
        let chosen = plans(&core, &profile).await.pop().unwrap();
        core.set_active_mail_profile(None).await.unwrap();
        assert_eq!(core.create_profile_folder(chosen).await, Outcome::Changed);
        assert!(core.profile_folder_accounts(profile).await.is_err());
        assert!(core.list_folders(Some(2)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn each_account_keeps_its_own_name_and_permission_rules() {
        let (_temp, core, profile) = setup().await;
        for name in [" ", "inBOX", "Archive", "X\nY", &"X".repeat(256)] {
            let request = review(&core, &profile, name).await.pop().unwrap();
            assert_eq!(core.create_profile_folder(request).await, Outcome::Changed);
        }
        let rows = review(&core, &profile, "Q1/Q2").await;
        assert_eq!(rows[1].availability(), Availability::InvalidName);
        for (sql, expected) in [
            (
                "UPDATE accounts SET sync_state='offline'",
                Availability::Unavailable,
            ),
            (
                "UPDATE accounts SET mail_protocol='gmail', provider='gmail', auth_kind='oauth2' WHERE id=1",
                Availability::Labels,
            ),
            (
                "UPDATE accounts SET mail_protocol='jmap', provider='generic', auth_kind='password',
                    sync_state='idle', can_create_top_level_mailbox=0 WHERE id=1",
                Availability::NoPermission,
            ),
            (
                "UPDATE accounts SET can_create_top_level_mailbox=1 WHERE id=1",
                Availability::Unavailable,
            ),
        ] {
            change(&core, sql).await;
            let mut rows = plans(&core, &profile).await;
            assert_eq!(rows[1].availability(), Availability::OnDevice);
            let first = rows.remove(0);
            assert_eq!(first.availability(), expected);
            assert_eq!(
                core.create_profile_folder(first).await,
                Outcome::Changed
            );
        }
    }

    #[tokio::test]
    async fn review_checks_known_separators_and_only_current_names() {
        let (_temp, core, profile) = setup().await;
        core.db
            .write(|conn| {
                repo::folders::upsert(conn, 1, "Work", Some("-"), None)?;
                repo::folders::upsert(conn, 1, "Old", Some("-"), None)?;
                conn.execute(
                    "UPDATE folders SET missing_on_server=1 WHERE path='Old'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let mut request = plans(&core, &profile).await.remove(0);
        for name in ["R&D", "A-B"] {
            request.set_name(name);
            assert_eq!(request.availability(), Availability::InvalidName);
        }
        request.set_name("Work");
        assert_eq!(request.availability(), Availability::Exists);
        request.set_name("work");
        assert_eq!(request.availability(), Availability::Server);
        assert_eq!(request.similar_name(), Some("Work"));
        request.set_name("Old");
        assert_eq!(request.availability(), Availability::Server);
        change(
            &core,
            "UPDATE accounts SET mail_protocol='jmap',jmap_account_id='remote' WHERE id=1",
        )
        .await;
        let rows = review(&core, &profile, "Work").await;
        assert_eq!(
            rows[0].availability(),
            Availability::Server,
            "the IMAP row has no JMAP id"
        );
    }

    #[test]
    fn a_folder_request_to_a_busy_server_may_have_reached_it() {
        let response = |status| {
            jmap::client::mailbox_create_error(jmap_client::Error::Server(format!(
                "{status}; retry after 120000 ms"
            )))
        };
        let busy = || response("503 Service Unavailable");
        assert!(matches!(
            Progress::Ready.failure(busy()),
            Outcome::NotCreated(_)
        ));
        assert_eq!(Progress::Sent.failure(busy()), Outcome::Unconfirmed);
        assert!(matches!(
            Progress::Sent.failure(response("429 Too Many Requests")),
            Outcome::NotCreated(_)
        ));
    }

    #[test]
    fn jmap_folder_failures_distinguish_partial_changes_from_refusals() {
        use jmap_client::core::error::{
            JMAPError, MethodError, MethodErrorType, ProblemDetails, ProblemType,
        };
        let failed = |error| Progress::Sent.failure(jmap::client::mailbox_create_error(error));
        let method = |p_type| failed(jmap_client::Error::Method(MethodError { p_type }));
        assert_eq!(
            method(MethodErrorType::ServerPartialFail),
            Outcome::Unconfirmed
        );
        for kind in [
            MethodErrorType::InvalidArguments,
            MethodErrorType::ServerFail,
        ] {
            assert!(matches!(method(kind), Outcome::NotCreated(reason) if !reason.is_empty()));
        }
        let problem = ProblemDetails::new(
            ProblemType::JMAP(JMAPError::UnknownCapability),
            Some(400),
            None,
            None,
            None,
            None,
        );
        assert!(matches!(failed(problem.into()), Outcome::NotCreated(_)));
    }

    #[tokio::test]
    async fn a_failed_jmap_folder_connection_differs_from_a_lost_reply() {
        let failed = |error| {
            let error = jmap_client::Error::Transport(error);
            Progress::Sent.failure(jmap::client::mailbox_create_error(error))
        };
        let (port, _held) = crate::net::closed_loopback_port();
        let refusal = crate::net::tls::client_builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{port}/jmap/"))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .unwrap_err();
        assert!(matches!(failed(refusal), Outcome::NotCreated(_)));
        let lost = crate::net::unanswered_request("jmap/").await;
        assert_eq!(failed(lost), Outcome::Unconfirmed);
    }

    #[test]
    fn a_lost_reply_leaves_a_create_unconfirmed() {
        let sent = Progress::Sent;
        assert_eq!(
            sent.failure(CoreError::ImapRefused("NO [alreadyexists] Taken".into())),
            Outcome::Exists
        );
        assert_eq!(sent.failure(folder_exists()), Outcome::Exists);
        for error in [
            CoreError::Offline,
            CoreError::Auth("failed".into()),
            CoreError::ImapRefused("NO [NOPERM] denied".into()),
            CoreError::JmapRefused("forbidden".into()),
            CoreError::ExchangeRefused("denied".into()),
        ] {
            assert!(
                matches!(sent.failure(error), Outcome::NotCreated(reason) if !reason.is_empty())
            );
        }
        let lost = || CoreError::Network("connection lost".into());
        assert!(matches!(
            Progress::Ready.failure(lost()),
            Outcome::NotCreated(_)
        ));
        assert_eq!(sent.failure(lost()), Outcome::Unconfirmed);
        assert_eq!(
            Progress::Created.failure(CoreError::NeedsReauth),
            Outcome::Created
        );
    }
}
