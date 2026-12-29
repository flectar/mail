//! Create a top-level folder on the accounts chosen in a profile. Each
//! account has its own outcome. Never undo one server's success on another
//! server's failure, or retry a request whose reply might have been lost.

use super::*;
use rusqlite::{Connection, OptionalExtension};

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Created,
    Exists,
    Changed,
}

/// One use, bound to the exact name, account and profile shown at review.
/// The caller can't substitute another destination or promote a disabled row.
pub struct Request {
    profile: Arc<MailProfile>,
    name: Arc<str>,
    account_id: i64,
    destination: Destination,
    availability: Availability,
}

impl Request {
    pub fn email(&self) -> &str {
        &self.destination.email
    }

    pub fn availability(&self) -> Availability {
        self.availability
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
    mailbox_state: Option<String>,
}

fn current(conn: &Connection, profile: &MailProfile) -> Result<bool> {
    let settings = repo::settings::get(conn)?;
    Ok(settings.active_mail_profile.as_deref() == Some(&profile.id)
        && settings.mail_profiles.contains(profile))
}

fn destination(conn: &Connection, config: &AccountConfig) -> Result<Destination> {
    let mailbox_state = if config.mail_protocol == MailProtocol::Jmap {
        conn.query_row(
            "SELECT mailbox_state FROM jmap_sync_state WHERE account_id = ?1",
            [config.id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .filter(|s| !s.is_empty())
    } else {
        None
    };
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
        mailbox_state,
    })
}

fn availability(
    conn: &Connection,
    account: &Account,
    config: &AccountConfig,
    target: &Destination,
    name: &str,
) -> Result<Availability> {
    use Availability::*;
    if config.is_shared_mailbox() {
        // A shared mailbox depends on a second account's sign-in.
        return Ok(Shared);
    }
    let path = match account.mail_protocol {
        MailProtocol::Gmail => return Ok(Labels),
        MailProtocol::Local => return Ok(Unavailable),
        MailProtocol::Imap => imap::encode_mailbox_name(name),
        MailProtocol::Pop3 => {
            if name.contains(repo::folders::DEVICE_DELIMITER) {
                return Ok(InvalidName);
            }
            name.to_owned()
        }
        MailProtocol::Exchange | MailProtocol::Graph | MailProtocol::Jmap => {
            if name.contains(repo::ews::DELIMITER) {
                return Ok(InvalidName);
            }
            name.to_owned()
        }
    };
    // This includes hidden folders. Never turn a create into a merge.
    if repo::folders::path_exists(conn, account.id, &path)? {
        return Ok(Exists);
    }
    if !account.can_create_top_level_mailbox {
        return Ok(NoPermission);
    }
    if account.mail_protocol == MailProtocol::Pop3 {
        return Ok(OnDevice);
    }
    if matches!(
        account.sync_state.as_str(),
        "needs_reauth" | "offline" | "throttled"
    ) || (account.mail_protocol == MailProtocol::Jmap
        && (target.mailbox_state.is_none() || target.jmap_account_id.is_none()))
    {
        return Ok(Unavailable);
    }
    Ok(Server)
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
    Server(Box<AccountConfig>, Option<String>),
}

impl Core {
    pub async fn plan_profile_folder(
        &self,
        profile: MailProfile,
        name: String,
    ) -> Result<Vec<Request>> {
        if !valid_name(&name) {
            return Err(CoreError::Other("choose another folder name".into()));
        }
        let name: Arc<str> = name.trim().into();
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
                    let availability = availability(&tx, &account, &config, &destination, &name)?;
                    rows.push(Request {
                        name: name.clone(),
                        profile: profile.clone(),
                        account_id: account.id,
                        destination,
                        availability,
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

    pub async fn create_profile_folder(&self, request: Request) -> Result<Outcome> {
        if !request.availability.selectable() {
            return Ok(Outcome::Changed);
        }
        let id = request.account_id;
        let name = request.name.to_string();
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
                let now = availability(&tx, &account, &config, &target, &request.name)?;
                if now == Availability::Exists {
                    return Ok(Prepared::Skipped(Outcome::Exists));
                }
                if now != request.availability {
                    return Ok(Prepared::Skipped(Outcome::Changed));
                }
                if now == Availability::OnDevice {
                    insert_device_folder(&tx, id, None, &request.name)?;
                    tx.commit()?;
                    return Ok(Prepared::OnDevice);
                }
                tx.commit()?;
                Ok(Prepared::Server(Box::new(config), target.mailbox_state))
            })
            .await?;
        match prepared {
            Prepared::Skipped(skipped) => return Ok(skipped),
            Prepared::OnDevice => self.bus.emit(CoreEvent::MailUpdated { thread_ids: vec![] }),
            Prepared::Server(config, state) => {
                self.credentials.ask_again();
                self.create_remote_folder(*config, None, name, state)
                    .await?;
            }
        }
        Ok(Outcome::Created)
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

    async fn plans(core: &Core, profile: &MailProfile) -> Vec<Request> {
        core.plan_profile_folder(profile.clone(), "  Plans  ".into())
            .await
            .unwrap()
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
            core.create_profile_folder(rows.pop().unwrap())
                .await
                .unwrap(),
            Outcome::Created
        );
        assert_eq!(
            core.create_profile_folder(later).await.unwrap(),
            Outcome::Exists
        );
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
            assert_eq!(
                core.create_profile_folder(chosen).await.unwrap(),
                Outcome::Changed
            );
            change(
                &core,
                "UPDATE accounts SET can_create_top_level_mailbox=1, sync_state='idle' WHERE id=2",
            )
            .await;
        }
        let chosen = plans(&core, &profile).await.pop().unwrap();
        core.set_active_mail_profile(None).await.unwrap();
        assert_eq!(
            core.create_profile_folder(chosen).await.unwrap(),
            Outcome::Changed
        );
        assert!(
            core.plan_profile_folder(profile, "Plans".into())
                .await
                .is_err()
        );
        assert!(core.list_folders(Some(2)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn each_account_keeps_its_own_name_and_permission_rules() {
        let (_temp, core, profile) = setup().await;
        for name in [" ", "inBOX", "Archive", "X\nY", &"X".repeat(256)] {
            assert!(
                core.plan_profile_folder(profile.clone(), name.into())
                    .await
                    .is_err()
            );
        }
        let rows = core
            .plan_profile_folder(profile.clone(), "Q1/Q2".into())
            .await
            .unwrap();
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
                core.create_profile_folder(first).await.unwrap(),
                Outcome::Changed
            );
        }
    }
}
