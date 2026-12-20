//! Microsoft 365 shared mailboxes (#266). One is added from an Outlook
//! account with Full Access to it and opens with that account's sign-in, as
//! in Microsoft's own apps. Graph addresses the shared mailbox via /users
//! with separately consented scopes. IMAP signs in with its address and the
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
    /// Exchange answers that one the same way. Full Access through a
    /// mail-enabled security group opens it too, though Outlook doesn't add
    /// such a mailbox by itself.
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
    /// sign-in. This entry point only uses permissions already granted.
    pub async fn add_microsoft_shared_mailbox(
        &self,
        owner_id: i64,
        address: &str,
    ) -> Result<std::result::Result<Account, SharedMailboxRefusal>> {
        self.add_microsoft_shared_mailbox_with_consent(
            owner_id,
            address,
            None::<fn(String) -> std::result::Result<(), String>>,
        )
        .await
    }

    /// Check the mailbox's Inbox before saving it. A Graph account may
    /// need one browser prompt to authorize shared mail.
    pub async fn add_microsoft_shared_mailbox_with_consent(
        &self,
        owner_id: i64,
        address: &str,
        open_url: Option<impl FnOnce(String) -> std::result::Result<(), String> + Send>,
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
                Some(_) if account.mail_protocol == owner.mail_protocol => Some(account),
                Some(_) => return Ok(Err(Refusal::OtherAccount)),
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
            mail_protocol: owner.mail_protocol,
            username: address.clone(),
            jmap_url: String::new(),
            jmap_account_id: None,
            ews_url: String::new(),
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
        let opened = if owner.mail_protocol == MailProtocol::Graph {
            let client =
                crate::graph::mail::Mail::shared(owner.id, route, &address, self.tokens.clone())?;
            let mut inbox = client.folder_id("inbox").await;
            if matches!(inbox, Err(CoreError::NeedsReauth))
                && let Some(open_url) = open_url
            {
                let account = self
                    .db
                    .read(move |conn| repo::accounts::get(conn, owner_id))
                    .await?
                    .ok_or_else(|| CoreError::NotFound("Outlook account".into()))?;
                self.grant_graph_feature(
                    &account,
                    &crate::oauth::providers::MS_SHARED_SCOPES,
                    open_url,
                )
                .await?;
                inbox = client.folder_id("inbox").await;
            }
            match inbox {
                Ok(_) => Ok(()),
                Err(CoreError::NeedsReauth | CoreError::Auth(_)) => Err(Refusal::NeedsSignIn),
                Err(CoreError::NotFound(_) | CoreError::ExchangeRefused(_)) => {
                    Err(Refusal::NotOpened)
                }
                Err(error) => return Err(error),
            }
        } else {
            self.open_shared_mailbox(&owner, &mailbox, route).await?
        };
        if let Err(refusal) = opened {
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
                                ews_url: "",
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
                        ews_url: "",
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
        let direct = crate::oauth::flow::OAuthOutcome {
            email: added.email.clone(),
            display_name: None,
            avatar_url: None,
            microsoft_tenant: None,
            access_token: "unused-token".into(),
            expires_in: Some(3600),
            refresh_token: Some("unused-refresh".into()),
            client_id: "oauth-client".into(),
            client_secret: None,
        };
        assert!(matches!(
            core.store_sign_in(&added, direct).await,
            Err(CoreError::Auth(reason)) if reason.contains("megan@contoso.test")
        ));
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
            ews_url: String::new(),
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

    /// How the stand-in Exchange answers the end of every message.
    #[derive(Clone, Copy)]
    enum Submission {
        /// The account that signed in has no Send As on the sender.
        SendAsDenied,
        /// A run of those stopped the account sending for a while.
        Throttled,
    }

    /// A TLS SMTP server that takes any XOAUTH2 sign-in and answers the end
    /// of every message as `answers` says. It sends the sender of each
    /// message that reached its end.
    async fn exchange_smtp(
        answers: Submission,
    ) -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ended, messages) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let ended = ended.clone();
                tokio::spawn(async move {
                    let tls = crate::sieve::test_server::acceptor()
                        .accept(tcp)
                        .await
                        .unwrap();
                    let mut stream = BufReader::new(tls);
                    stream.write_all(b"220 Exchange ready\r\n").await.unwrap();
                    let mut sender = String::new();
                    loop {
                        let mut line = String::new();
                        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let verb = line.split([' ', '\r']).next().unwrap_or_default();
                        let reply = match verb.to_ascii_uppercase().as_str() {
                            "EHLO" => "250-Exchange\r\n250 AUTH LOGIN XOAUTH2\r\n".to_owned(),
                            "AUTH" => "235 2.7.0 Authentication successful\r\n".to_owned(),
                            "MAIL" => {
                                sender = line
                                    .split_once('<')
                                    .and_then(|(_, rest)| rest.split_once('>'))
                                    .map(|(address, _)| address.to_owned())
                                    .unwrap_or_default();
                                "250 2.1.0 Sender OK\r\n".to_owned()
                            }
                            "DATA" => {
                                stream.write_all(b"354 Start mail input\r\n").await.unwrap();
                                loop {
                                    let mut next = String::new();
                                    if stream.read_line(&mut next).await.unwrap_or(0) == 0 {
                                        return;
                                    }
                                    if next == ".\r\n" {
                                        break;
                                    }
                                }
                                let _ = ended.send(sender.clone());
                                match answers {
                                    Submission::SendAsDenied => format!(
                                        "554 5.2.252 SendAsDenied; megan@contoso.test not allowed to send as {sender}; STOREDRV.Submission.Exception:SendAsDeniedException.MapiExceptionSendAsDenied; Failed to process message due to a permanent exception with message [BeginDiagnosticData]Cannot submit message. 1.84300:0A000000, 1.84300:0E000000, 5.50564:00000000532D312D352D32312D3730313433393238312D, 1.42738:05000000 [Hostname=AM0PR04MB1234.eurprd04.prod.outlook.com]\r\n"
                                    ),
                                    Submission::Throttled => "550 5.2.252 SendAsDenied; Sender throttled due to continuous send as denied errors.\r\n".to_owned(),
                                }
                            }
                            "QUIT" => {
                                let _ = stream.write_all(b"221 2.0.0 Service closing\r\n").await;
                                return;
                            }
                            _ => "250 2.0.0 OK\r\n".to_owned(),
                        };
                        if stream.write_all(reply.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, messages)
    }

    /// Account `id` as the SMTP worker has it, sending through the stand-in
    /// SMTP server at `port`, with the folders a send needs.
    async fn sends_through(core: &Core, id: i64, port: u16) -> AccountConfig {
        core.db
            .write(move |conn| {
                for (path, role) in [
                    ("INBOX", roles::INBOX),
                    ("Sent Items", roles::SENT),
                    ("Drafts", roles::DRAFTS),
                ] {
                    repo::folders::upsert(conn, id, path, None, Some(role))?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let mut config = core
            .db
            .read(move |conn| repo::accounts::get_config(conn, id))
            .await
            .unwrap()
            .unwrap();
        config.smtp_port = port;
        config.settings.connection.smtp_security = ConnectionSecurity::Tls;
        config
    }

    /// The shared mailbox sales@contoso.test, with the settings adding it
    /// from the Outlook account `owner` gives it, sending through the
    /// stand-in SMTP server at `port`. It has no worker, so only the test
    /// sends its mail.
    async fn shared_mailbox(core: &Core, owner: i64, port: u16) -> AccountConfig {
        let mut settings = core
            .db
            .read(move |conn| repo::accounts::get_config(conn, owner))
            .await
            .unwrap()
            .unwrap()
            .settings;
        settings.connection.oauth_login_email = Some("megan@contoso.test".into());
        let id = core
            .db
            .write(move |conn| {
                repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: "sales@contoso.test",
                        display_name: None,
                        avatar_url: None,
                        provider: Provider::Microsoft,
                        auth_kind: AuthKind::Oauth2,
                        mail_protocol: MailProtocol::Imap,
                        username: "sales@contoso.test",
                        jmap_url: "",
                        jmap_account_id: None,
                        ews_url: "",
                        incoming_host: "127.0.0.1",
                        incoming_port: 993,
                        smtp_host: "127.0.0.1",
                        smtp_port: 587,
                    },
                    &settings,
                )
            })
            .await
            .unwrap();
        sends_through(core, id, port).await
    }

    /// A message from account `id` to Alice in the outbox, past the time to
    /// undo it.
    async fn queue_message(core: &Core, id: i64, subject: &str) -> i64 {
        let draft_id = core
            .save_draft(SaveDraftArgs {
                draft_id: None,
                account_id: id,
                from: None,
                to: vec![Address {
                    name: None,
                    email: "alice@example.test".into(),
                }],
                cc: vec![],
                bcc: vec![],
                subject: subject.into(),
                body_text: "See you then.".into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: vec![],
                request_read_receipt: false,
                importance: Default::default(),
            })
            .await
            .unwrap();
        let action = core
            .queue_send(QueueSendArgs {
                draft_id,
                send_at: None,
                remind_at: None,
            })
            .await
            .unwrap()
            .action_id;
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE pending_actions SET not_before = ?2 WHERE id = ?1",
                    rusqlite::params![action, now_ms() - 1],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        action
    }

    /// Action `id`'s state, its attempts, when it may run next and why it
    /// last didn't.
    async fn action(core: &Core, id: i64) -> (String, i64, Option<i64>, Option<String>) {
        core.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT state, attempts, not_before, last_error FROM pending_actions
                     WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?)
            })
            .await
            .unwrap()
    }

    /// The action states told since `events` began.
    fn action_states(
        events: &mut tokio::sync::broadcast::Receiver<crate::events::CoreEvent>,
    ) -> Vec<(i64, String)> {
        let mut states = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let crate::events::CoreEvent::ActionState {
                action_id, state, ..
            } = event
            {
                states.push((action_id, state));
            }
        }
        states
    }

    /// Microsoft refuses all of a shared mailbox's mail alike when the
    /// Outlook account has no Send As on it, and a run of refusals stops the
    /// account sending. So the first refusal fails its message, and the
    /// mailbox's other mail waits an hour without being tried.
    #[tokio::test]
    async fn a_send_as_refusal_holds_the_shared_mailboxs_other_mail() {
        let directory = tempfile::tempdir().unwrap();
        let (core, owner) = outlook(&directory, 993).await;
        let (port, mut messages) = exchange_smtp(Submission::SendAsDenied).await;
        let shared = shared_mailbox(&core, owner, port).await;
        let first = queue_message(&core, shared.id, "Monday plans").await;
        let second = queue_message(&core, shared.id, "Tuesday plans").await;
        let mut events = core.bus.subscribe();
        let ctx = core.sync_ctx();

        let before = now_ms();
        let ran = crate::queue::execute_due_sends(&ctx, &shared)
            .await
            .unwrap();
        let after = now_ms();
        assert_eq!(ran.processed, 1);
        assert!(!ran.due_remaining);
        assert_eq!(messages.try_recv().unwrap(), "sales@contoso.test");
        assert!(messages.try_recv().is_err());

        let (state, _, _, error) = action(&core, first).await;
        assert_eq!(state, "failed");
        let error = error.unwrap();
        assert!(
            error.contains("megan@contoso.test needs Send As on it"),
            "{error}"
        );
        // Exchange's diagnostics stay out of it.
        assert!(
            error.ends_with(
                "permanent error (554): 5.2.252 SendAsDenied; megan@contoso.test not allowed to send as sales@contoso.test)"
            ),
            "{error}"
        );
        let (state, attempts, not_before, reason) = action(&core, second).await;
        assert_eq!((state.as_str(), attempts), ("pending", 0));
        let hold = i64::try_from(SEND_AS_HOLD.as_millis()).unwrap();
        assert!((before + hold..=after + hold).contains(&not_before.unwrap()));
        assert_eq!(reason, Some(error));
        // One error to show, for the message tried.
        assert_eq!(
            action_states(&mut events),
            [
                (first, "failed".to_owned()),
                (second, "retrying".to_owned())
            ]
        );
        // Nothing else is due, so nothing more reaches Microsoft.
        let again = crate::queue::execute_due_sends(&ctx, &shared)
            .await
            .unwrap();
        assert_eq!(again.processed, 0);
        assert!(messages.try_recv().is_err());
    }

    /// After a run of Send As refusals Microsoft stops the Outlook account
    /// sending for a while, without saying how long. The SMTP worker would go
    /// on to the next message at once, so all of the mailbox's due mail
    /// waits, and none of it fails.
    #[tokio::test]
    async fn a_send_as_throttle_holds_all_the_shared_mailboxs_mail() {
        let directory = tempfile::tempdir().unwrap();
        let (core, owner) = outlook(&directory, 993).await;
        let (port, mut messages) = exchange_smtp(Submission::Throttled).await;
        let shared = shared_mailbox(&core, owner, port).await;
        let first = queue_message(&core, shared.id, "Monday plans").await;
        let second = queue_message(&core, shared.id, "Tuesday plans").await;
        let mut events = core.bus.subscribe();
        let ctx = core.sync_ctx();

        let before = now_ms();
        let ran = crate::queue::execute_due_sends(&ctx, &shared).await;
        let after = now_ms();
        let wait = std::time::Duration::from_secs(15 * 60);
        assert!(
            matches!(
                ran,
                Err(CoreError::RateLimited { retry_after: Some(named), .. }) if named == wait
            ),
            "{ran:?}"
        );
        assert_eq!(messages.try_recv().unwrap(), "sales@contoso.test");
        assert!(messages.try_recv().is_err());

        let wait = i64::try_from(wait.as_millis()).unwrap();
        let mut until = Vec::new();
        for id in [first, second] {
            let (state, attempts, not_before, reason) = action(&core, id).await;
            assert_eq!((state.as_str(), attempts), ("pending", 0), "{id}");
            let not_before = not_before.unwrap();
            assert!((before + wait..=after + wait).contains(&not_before), "{id}");
            until.push(not_before);
            let reason = reason.unwrap();
            assert!(
                reason.contains("throttled due to continuous send as denied"),
                "{reason}"
            );
        }
        assert_eq!(until[0], until[1]);
        assert_eq!(
            action_states(&mut events),
            [
                (first, "retrying".to_owned()),
                (second, "retrying".to_owned())
            ]
        );
        let again = crate::queue::execute_due_sends(&ctx, &shared)
            .await
            .unwrap();
        assert_eq!(again.processed, 0);
        assert!(messages.try_recv().is_err());
    }

    /// A refused sender on an account's own mail is about that message, as
    /// when it goes from an address the server doesn't allow, so the
    /// account's other mail still goes.
    #[tokio::test]
    async fn a_refused_sender_holds_no_other_mail_of_an_account_of_its_own() {
        let directory = tempfile::tempdir().unwrap();
        let (core, owner) = outlook(&directory, 993).await;
        let (port, mut messages) = exchange_smtp(Submission::SendAsDenied).await;
        let account = sends_through(&core, owner, port).await;
        let first = queue_message(&core, owner, "Monday plans").await;
        let second = queue_message(&core, owner, "Tuesday plans").await;
        let ctx = core.sync_ctx();

        let ran = crate::queue::execute_due_sends(&ctx, &account)
            .await
            .unwrap();
        assert_eq!(ran.processed, 2);
        for id in [first, second] {
            assert_eq!(messages.try_recv().unwrap(), "megan@contoso.test");
            assert_eq!(action(&core, id).await.0, "failed", "{id}");
        }
    }
}
