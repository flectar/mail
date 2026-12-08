//! Microsoft 365 shared mailboxes (#266). One is added from an Outlook
//! account with Full Access to it and opens with that account's sign-in, as
//! in Microsoft's own apps: IMAP signs in with the shared address and the
//! account's token, and SMTP signs in as the account itself, with the shared
//! address as the sender, which takes Send As. The shared mailbox keeps no
//! tokens of its own, so one sign-in, refreshed once, serves them all.

use crate::Core;
use crate::accounts::same_mailbox;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::imap;
use crate::models::*;

/// Why a shared mailbox wasn't added. The app words each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedMailboxRefusal {
    /// What was entered isn't an email address.
    NotAnAddress,
    /// The account isn't a work or school Microsoft 365 account, the only
    /// kind with shared mailboxes.
    NotWorkAccount,
    /// The address is the account's own.
    OwnAddress,
    /// The shared mailbox was added from this account already.
    AlreadyAdded,
    /// Another account here has the address.
    OtherAccount,
    /// The account needs to sign in again first.
    NeedsSignIn,
    /// Microsoft signed the account in but didn't open the mailbox. Full
    /// Access is missing or hasn't applied yet, the address is an alias
    /// rather than the mailbox's own, or no mailbox has it, as after a typo:
    /// Exchange answers that one the same way. Admins also report it for Full
    /// Access given only through a group, which Microsoft hasn't confirmed.
    NotOpened,
    /// Microsoft refused the sign-in to the address even with a fresh token.
    Refused,
}

/// How long the other mail of a shared mailbox waits after Microsoft
/// refused to send as it: new permissions take up to an hour to apply, and
/// a run of refusals stops the Outlook account sending for a while.
pub(crate) const SEND_AS_HOLD: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Whether Exchange signed the Outlook account in but didn't open the shared
/// mailbox, which it says as "User is authenticated but not connected" to
/// the sign-in or to the first command after it.
pub(crate) fn not_opened(error: &CoreError) -> bool {
    error
        .to_string()
        .to_ascii_lowercase()
        .contains("authenticated but not connected")
}

/// Whether Microsoft 365 stopped an account sending for a while after a run
/// of refusals to send as a shared mailbox ("550 5.2.252 Sender throttled
/// due to continuous send as denied errors"). The throttle is on the account
/// that signed in, its own mail too, so its address is no refused sender.
pub(crate) fn send_as_throttled(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("throttled due to continuous send as denied")
}

/// What a failure to sync a shared mailbox says. Exchange can't tell why it
/// didn't open the mailbox, so this names what usually causes it.
pub(crate) fn sync_failure(config: &AccountConfig, error: &CoreError) -> String {
    match config.shared_mailbox_owner() {
        Some(owner) if not_opened(error) => format!(
            "Microsoft signed in {owner} but didn't open {}. {owner} needs Full Access to it, and the address must be the mailbox's main one, not an alias. New access can take up to an hour to apply.",
            config.email
        ),
        Some(owner) if matches!(error, CoreError::Auth(_) | CoreError::NeedsReauth) => format!(
            "Microsoft didn't open {} for {owner}: it refused the sign-in to that address. {owner} needs Full Access to it. ({error})",
            config.email
        ),
        _ => error.to_string(),
    }
}

impl Core {
    /// Add the Microsoft 365 shared mailbox at `address`, which the Outlook
    /// account `owner_id` has Full Access to. It opens with that account's
    /// sign-in, so no browser opens: signing in to the mailbox and opening
    /// its Inbox prove the access first. A shared mailbox added from another
    /// Outlook account moves to this one.
    pub async fn add_microsoft_shared_mailbox(
        &self,
        owner_id: i64,
        address: &str,
    ) -> Result<std::result::Result<Account, SharedMailboxRefusal>> {
        use SharedMailboxRefusal as Refusal;
        let Some(address) = crate::normalize_account_email(address) else {
            return Ok(Err(Refusal::NotAnAddress));
        };
        let lookup = address.clone();
        let (owner, existing) = self
            .db
            .read(move |conn| {
                let existing = match repo::accounts::find_by_mailbox(conn, &lookup)? {
                    Some(account) => repo::accounts::get_config(conn, account.id)?,
                    None => None,
                };
                Ok((repo::accounts::get_config(conn, owner_id)?, existing))
            })
            .await?;
        let owner = owner.ok_or_else(|| CoreError::NotFound(format!("account {owner_id}")))?;
        if !owner.opens_shared_mailboxes() {
            return Ok(Err(Refusal::NotWorkAccount));
        }
        if same_mailbox(&address, &owner.email) {
            return Ok(Err(Refusal::OwnAddress));
        }
        let moving = match existing {
            None => None,
            Some(account) => match account.shared_mailbox_owner() {
                Some(current) if same_mailbox(current, &owner.email) => {
                    return Ok(Err(Refusal::AlreadyAdded));
                }
                Some(_) => Some(account),
                None => return Ok(Err(Refusal::OtherAccount)),
            },
        };

        // The shared mailbox is on its Outlook account's servers, and takes
        // its proxy too: its connections sign in as that account.
        let mut connection = MailConnectionSettings {
            smtp_username: None,
            ..owner.settings.connection.clone()
        };
        connection.oauth_login_email = Some(owner.email.clone());
        let mailbox = AccountConfig {
            id: 0,
            email: address.clone(),
            display_name: None,
            name: None,
            avatar_url: None,
            provider: Provider::Microsoft,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Imap,
            username: address.clone(),
            jmap_url: String::new(),
            jmap_account_id: None,
            incoming_host: owner.incoming_host.clone(),
            incoming_port: owner.incoming_port,
            smtp_host: owner.smtp_host.clone(),
            smtp_port: owner.smtp_port,
            settings: AccountSettings::new(connection),
        };
        // It's opened the way it will connect once added: a mailbox that
        // moves keeps its own proxy, and a new one takes the account's.
        let route = match &moving {
            Some(moved) => moved.proxy_owner(),
            None => owner.proxy_owner(),
        };
        if let Err(refusal) = self.open_shared_mailbox(&owner, &mailbox, route).await? {
            return Ok(Err(refusal));
        }

        let id = match moving {
            Some(mut moved) => {
                let id = moved.id;
                moved.settings.connection.oauth_login_email = Some(owner.email.clone());
                self.db
                    .write(move |conn| repo::accounts::set_settings(conn, id, &moved.settings))
                    .await?;
                self.restart_actor(id).await;
                id
            }
            None => {
                let proxy = mailbox.settings.connection.proxy.clone();
                let id = self
                    .db
                    .write(move |conn| {
                        repo::accounts::insert(
                            conn,
                            &repo::accounts::NewAccount {
                                email: &mailbox.email,
                                display_name: None,
                                avatar_url: None,
                                provider: mailbox.provider,
                                auth_kind: mailbox.auth_kind,
                                mail_protocol: mailbox.mail_protocol,
                                username: &mailbox.username,
                                jmap_url: "",
                                jmap_account_id: None,
                                incoming_host: &mailbox.incoming_host,
                                incoming_port: mailbox.incoming_port,
                                smtp_host: &mailbox.smtp_host,
                                smtp_port: mailbox.smtp_port,
                            },
                            &mailbox.settings,
                        )
                    })
                    .await?;
                // Before its first connection, with the proxy's password.
                self.copy_account_proxy(owner.id, id, &proxy).await;
                id
            }
        };
        // Signed in already, as its Outlook account is: it starts at once.
        self.resume_signed_in(id).await?;
        self.device_sync_now();
        let account = self
            .db
            .read(move |conn| repo::accounts::get(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {id}")))?;
        Ok(Ok(account))
    }

    /// Sign in to `mailbox` with `owner`'s token and open its Inbox through
    /// the proxy of `route`, as its sync will. A refused sign-in tries once
    /// more with a fresh token, as sync does, so a refusal after it is about
    /// the mailbox.
    async fn open_shared_mailbox(
        &self,
        owner: &AccountConfig,
        mailbox: &AccountConfig,
        route: crate::net::proxy::Owner,
    ) -> Result<std::result::Result<(), SharedMailboxRefusal>> {
        use SharedMailboxRefusal as Refusal;
        let mut refreshed = false;
        loop {
            let token = match self.tokens.access_token(owner.id, owner.provider).await {
                Ok(token) => token,
                Err(CoreError::NeedsReauth | CoreError::Auth(_)) => {
                    return Ok(Err(Refusal::NeedsSignIn));
                }
                Err(error) => return Err(error),
            };
            let signed_in = imap::connect_as(
                route,
                &mailbox.incoming_host,
                mailbox.incoming_port,
                imap::ImapCredentials::XOAuth2 {
                    user: mailbox.username.clone(),
                    access_token: token.clone(),
                },
                &mailbox.settings.connection,
            )
            .await;
            let mut session = match signed_in {
                Ok(session) => session,
                Err(error) if not_opened(&error) => return Ok(Err(Refusal::NotOpened)),
                Err(CoreError::NeedsReauth | CoreError::Auth(_)) if !refreshed => {
                    refreshed = true;
                    self.tokens.invalidate_rejected(owner.id, &token).await;
                    continue;
                }
                Err(CoreError::NeedsReauth | CoreError::Auth(_)) => {
                    return Ok(Err(Refusal::Refused));
                }
                Err(error) => return Err(error),
            };
            let opened = imap::select(&mut session, "INBOX").await;
            imap::logout(session).await;
            return match opened {
                Ok(_) => Ok(Ok(())),
                Err(error) if not_opened(&error) => Ok(Err(Refusal::NotOpened)),
                Err(error) => Err(error),
            };
        }
    }

    /// Start the shared mailboxes that wait for a sign-in while the Outlook
    /// account they open with has one, as after it signed in again, or when
    /// they arrive from another device after it did.
    pub(crate) async fn wake_shared_mailboxes(&self) -> Result<()> {
        let waiting = self
            .db
            .read(|conn| {
                let accounts = repo::accounts::list(conn)?;
                let state = |id: i64| {
                    accounts
                        .iter()
                        .find(|account| account.id == id)
                        .map(|account| account.sync_state.as_str())
                };
                let mut waiting = Vec::new();
                for config in repo::accounts::list_configs(conn)? {
                    if !config.is_shared_mailbox() || state(config.id) != Some("needs_reauth") {
                        continue;
                    }
                    let Ok(owner) = repo::accounts::token_owner(conn, &config) else {
                        continue;
                    };
                    if state(owner).is_some_and(|state| state != "needs_reauth") {
                        waiting.push(config.id);
                    }
                }
                Ok(waiting)
            })
            .await?;
        for id in waiting {
            self.resume_signed_in(id).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
    use crate::config::Paths;
    use base64::Engine as _;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// What the stand-in Exchange server does once a sign-in is in.
    #[derive(Clone, Copy)]
    enum Exchange {
        Opens,
        /// It answers every command as Exchange does when the account that
        /// signed in can't open the mailbox.
        NotConnected,
    }

    /// A TLS IMAP server for one connection that takes any XOAUTH2 sign-in
    /// and sends what it was.
    async fn exchange(behaves: Exchange) -> (u16, tokio::sync::oneshot::Receiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (signed_in, sign_in) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            drop(listener);
            let tls = crate::sieve::test_server::acceptor()
                .accept(tcp)
                .await
                .unwrap();
            let mut stream = BufReader::new(tls);
            stream.write_all(b"* OK Exchange ready\r\n").await.unwrap();
            let mut signed_in = Some(signed_in);
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                let verb = command.split(' ').next().unwrap().to_ascii_uppercase();
                let reply = match verb.as_str() {
                    "AUTHENTICATE" => {
                        stream.write_all(b"+ \r\n").await.unwrap();
                        let mut response = String::new();
                        stream.read_line(&mut response).await.unwrap();
                        let response = base64::engine::general_purpose::STANDARD
                            .decode(response.trim())
                            .unwrap();
                        if let Some(signed_in) = signed_in.take() {
                            let _ = signed_in.send(String::from_utf8(response).unwrap());
                        }
                        format!("{tag} OK AUTHENTICATE completed.\r\n")
                    }
                    "LOGOUT" => format!("* BYE closing\r\n{tag} OK LOGOUT completed.\r\n"),
                    _ if matches!(behaves, Exchange::NotConnected) => {
                        format!("{tag} BAD User is authenticated but not connected.\r\n")
                    }
                    "CAPABILITY" => format!(
                        "* CAPABILITY IMAP4rev1 AUTH=XOAUTH2\r\n{tag} OK CAPABILITY completed.\r\n"
                    ),
                    "SELECT" => format!(
                        "* FLAGS (\\Seen \\Deleted)\r\n* 0 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n* OK [UIDNEXT 1] next\r\n{tag} OK [READ-WRITE] SELECT completed.\r\n"
                    ),
                    _ => format!("{tag} BAD unexpected\r\n"),
                };
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (port, sign_in)
    }

    /// A core with an Outlook work account, signed in, on the stand-in server
    /// at `port`, and the generic IMAP account 1.
    async fn outlook(directory: &tempfile::TempDir, port: u16) -> (Core, i64) {
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
                .await
                .unwrap();
        let mut settings = AccountSettings::new(MailConnectionSettings {
            trusted_certificate_pem: crate::sieve::test_server::CERT.into(),
            ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Starttls)
        });
        settings.microsoft_tenant = Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into());
        let owner = core
            .db
            .write(move |conn| {
                crate::db::testutil::seed_account(conn);
                repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: "megan@contoso.test",
                        display_name: Some("Megan Bowen"),
                        avatar_url: None,
                        provider: Provider::Microsoft,
                        auth_kind: AuthKind::Oauth2,
                        mail_protocol: MailProtocol::Imap,
                        username: "megan@contoso.test",
                        jmap_url: "",
                        jmap_account_id: None,
                        incoming_host: "127.0.0.1",
                        incoming_port: port,
                        smtp_host: "127.0.0.1",
                        smtp_port: 587,
                    },
                    &settings,
                )
            })
            .await
            .unwrap();
        core.tokens
            .store_initial(
                owner,
                "owner-token".into(),
                Some(3600),
                Some("refresh-token".into()),
                "oauth-client".into(),
                None,
            )
            .await
            .unwrap();
        (core, owner)
    }

    async fn refusal(core: &Core, owner: i64, address: &str) -> Option<SharedMailboxRefusal> {
        core.add_microsoft_shared_mailbox(owner, address)
            .await
            .unwrap()
            .err()
    }

    #[tokio::test]
    async fn a_shared_mailbox_opens_with_its_outlook_accounts_sign_in() {
        let directory = tempfile::tempdir().unwrap();
        let (port, sign_in) = exchange(Exchange::Opens).await;
        let (core, owner) = outlook(&directory, port).await;

        let added = core
            .add_microsoft_shared_mailbox(owner, " sales@Contoso.test ")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(added.email, "sales@contoso.test");
        assert_eq!(
            sign_in.await.unwrap(),
            "user=sales@contoso.test\x01auth=Bearer owner-token\x01\x01"
        );
        let id = added.id;
        let config = core
            .db
            .read(move |conn| repo::accounts::get_config(conn, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(config.shared_mailbox_owner(), Some("megan@contoso.test"));
        assert_eq!(config.username, "sales@contoso.test");
        assert_eq!(config.smtp_oauth_username(), "megan@contoso.test");
        assert_eq!(
            (config.incoming_host.as_str(), config.incoming_port),
            ("127.0.0.1", port)
        );
        // It keeps no sign-in of its own, and signs in with the account's.
        assert!(
            credentials::load_async(core.credentials.clone(), id, Slot::OAuthBundle)
                .await
                .is_err()
        );
        let token_owner = core
            .db
            .read(move |conn| repo::accounts::token_owner(conn, &config))
            .await
            .unwrap();
        assert_eq!(token_owner, owner);

        // What's refused before Microsoft is asked.
        use SharedMailboxRefusal::*;
        assert_eq!(
            refusal(&core, owner, "sales@contoso.test").await,
            Some(AlreadyAdded)
        );
        assert_eq!(
            refusal(&core, owner, "Megan@contoso.test").await,
            Some(OwnAddress)
        );
        assert_eq!(
            refusal(&core, owner, "me@test.dev").await,
            Some(OtherAccount)
        );
        assert_eq!(
            refusal(&core, owner, "sales at contoso").await,
            Some(NotAnAddress)
        );
        assert_eq!(
            refusal(&core, 1, "sales@test.dev").await,
            Some(NotWorkAccount)
        );
        assert_eq!(
            refusal(&core, id, "support@contoso.test").await,
            Some(NotWorkAccount)
        );

        // Removing the account removes the shared mailboxes it opens.
        core.remove_account(owner).await.unwrap();
        let left = core
            .db
            .read(|conn| repo::accounts::list(conn))
            .await
            .unwrap()
            .into_iter()
            .map(|account| account.id)
            .collect::<Vec<_>>();
        assert_eq!(left, [1]);
    }

    #[tokio::test]
    async fn a_shared_mailbox_microsoft_does_not_open_is_not_added() {
        let directory = tempfile::tempdir().unwrap();
        let (port, sign_in) = exchange(Exchange::NotConnected).await;
        let (core, owner) = outlook(&directory, port).await;

        assert_eq!(
            refusal(&core, owner, "sales@contoso.test").await,
            Some(SharedMailboxRefusal::NotOpened)
        );
        assert!(
            sign_in
                .await
                .unwrap()
                .starts_with("user=sales@contoso.test\x01")
        );
        let accounts = core
            .db
            .read(|conn| repo::accounts::list(conn))
            .await
            .unwrap();
        assert_eq!(accounts.len(), 2);
    }

    /// Its connections sign in as the Outlook account, so they go through
    /// that account's proxy, password and all.
    #[tokio::test]
    async fn a_shared_mailbox_takes_its_outlook_accounts_proxy() {
        use crate::net::proxy::{self, AccountOverride, AccountProxy, ManualProxy, ProxyKind};
        // The proxy in force is the process's (`proxy::test_turns`).
        let _turn = proxy::test_turns::take();
        let directory = tempfile::tempdir().unwrap();
        let (port, _sign_in) = exchange(Exchange::Opens).await;
        let (core, owner) = outlook(&directory, port).await;
        // The account's saved proxy, loaded as when the app starts, which
        // leaves the stand-in Exchange's one connection to the mailbox. It
        // skips every server, so the stand-in answers directly.
        let own = AccountProxy::Own(ManualProxy {
            kind: ProxyKind::Http,
            host: "proxy.example".into(),
            port: 3128,
            user: "megan".into(),
            bypass: "*".into(),
        });
        let mut settings = core
            .db
            .read(move |conn| repo::accounts::get_config(conn, owner))
            .await
            .unwrap()
            .unwrap()
            .settings;
        settings.connection.proxy = own.clone();
        core.db
            .write(move |conn| repo::accounts::set_settings(conn, owner, &settings))
            .await
            .unwrap();
        credentials::store_async(
            core.credentials.clone(),
            owner,
            Slot::ProxyPassword,
            "s3cret".into(),
        )
        .await
        .unwrap();
        core.load_proxy_settings().await.unwrap();

        let id = core
            .add_microsoft_shared_mailbox(owner, "sales@contoso.test")
            .await
            .unwrap()
            .unwrap()
            .id;
        let chosen = core.account_network(id).await.unwrap();
        assert_eq!(chosen.proxy, own);
        assert!(chosen.password_saved);
        assert!(matches!(
            proxy::account_in_force(id),
            Some(AccountOverride::Own(own))
                if own.server.credentials.as_ref().is_some_and(|c| c.password == "s3cret")
        ));
        for account in [owner, id] {
            proxy::set_account(account, None);
        }
    }

    fn shared(owner: Option<&str>) -> AccountConfig {
        let mut settings = crate::db::testutil::account_settings();
        settings.connection.oauth_login_email = owner.map(str::to_owned);
        AccountConfig {
            id: 2,
            email: "sales@contoso.test".into(),
            display_name: None,
            name: None,
            avatar_url: None,
            provider: Provider::Microsoft,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Imap,
            username: "sales@contoso.test".into(),
            jmap_url: String::new(),
            jmap_account_id: None,
            incoming_host: "outlook.office365.com".into(),
            incoming_port: 993,
            smtp_host: "smtp.office365.com".into(),
            smtp_port: 587,
            settings,
        }
    }

    #[test]
    fn exchange_not_opening_a_mailbox_is_told_apart() {
        // On the sign-in, as the IMAP client words it, and on a command.
        for error in [
            CoreError::Imap(
                "outlook.office365.com signed in sales@contoso.test but could not open the mailbox (\"User is authenticated but not connected.\")".into(),
            ),
            CoreError::ImapRefused("BAD User is authenticated but not connected.".into()),
        ] {
            assert!(not_opened(&error), "{error}");
            let text = sync_failure(&shared(Some("megan@contoso.test")), &error);
            assert!(
                text.starts_with(
                    "Microsoft signed in megan@contoso.test but didn't open sales@contoso.test."
                ),
                "{text}"
            );
            // Other accounts keep the server's words.
            assert_eq!(sync_failure(&shared(None), &error), error.to_string());
        }
        let refused = CoreError::Auth("outlook.office365.com rejected the OAuth sign-in".into());
        assert!(!not_opened(&refused));
        assert!(
            sync_failure(&shared(Some("megan@contoso.test")), &refused)
                .starts_with("Microsoft didn't open sales@contoso.test for megan@contoso.test")
        );
    }

    #[test]
    fn the_send_as_throttle_is_no_refused_sender() {
        let throttled = "smtp.office365.com:587: permanent error (550): 5.2.252 SendAsDenied; Sender throttled due to continuous send as denied errors.";
        assert!(send_as_throttled(throttled));
        assert!(!send_as_throttled(
            "smtp.office365.com:587: permanent error (554): 5.2.252 SendAsDenied; megan@contoso.test not allowed to send as sales@contoso.test"
        ));
    }

    #[test]
    fn only_work_and_school_outlook_accounts_open_shared_mailboxes() {
        let mut account = shared(None);
        account.email = "megan@contoso.test".into();
        assert!(account.opens_shared_mailboxes());
        assert!(!account.personal_microsoft_account());
        // Personal Microsoft accounts, by their tenant or else their domain.
        account.settings.microsoft_tenant = Some(PERSONAL_MICROSOFT_TENANT.into());
        assert!(account.personal_microsoft_account());
        assert!(!account.opens_shared_mailboxes());
        account.settings.microsoft_tenant = Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into());
        assert!(account.opens_shared_mailboxes());
        account.settings.microsoft_tenant = None;
        for personal in [
            "someone@outlook.com",
            "someone@hotmail.co.uk",
            "someone@live.fr",
            "someone@live.com.au",
            "someone@msn.com",
        ] {
            account.email = personal.into();
            assert!(account.personal_microsoft_account(), "{personal}");
            assert!(!account.opens_shared_mailboxes(), "{personal}");
        }
        // A school's domain on Microsoft 365 that starts like one.
        account.email = "student@live.example.edu".into();
        assert!(!account.personal_microsoft_account());
        assert!(account.opens_shared_mailboxes());
        // Nor do shared mailboxes themselves, or other accounts.
        assert!(!shared(Some("megan@contoso.test")).opens_shared_mailboxes());
        account.provider = Provider::Gmail;
        account.email = "someone@outlook.com".into();
        assert!(!account.personal_microsoft_account());
        assert!(!account.opens_shared_mailboxes());
    }
}
