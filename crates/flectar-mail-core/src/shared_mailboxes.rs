//! Shared mailboxes, which open with the sign-in of the account they were
//! added from and keep none of their own.
//!
//! Microsoft 365 ones (#266) are added from an Outlook account with Full
//! Access to them, as in Microsoft's own apps. Graph addresses the shared
//! mailbox via /users with separately consented scopes. IMAP signs in with
//! its address and the account's token, and SMTP signs in as the account
//! itself, with the shared address as the sender, which takes Send As. One
//! sign-in, refreshed once, serves them all.
//!
//! JMAP ones are the mail accounts a JMAP account's Session lists besides its
//! own (RFC 8620 §2), such as a team's that Stalwart shares with its members,
//! or one whose owner shares some folders. Each opens over that account's
//! sign-in, pinned to its own account id, so its mail, folders, calendars,
//! contacts and sending stay apart from the account's own. What the user may
//! do in one is up to the server: some only show mail, or can't send.

use crate::Core;
use crate::accounts::same_mailbox;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::imap;
use crate::jmap::client::{Access, SessionMailAccount};
use crate::models::*;
use crate::waiting::large_step;

/// Why a shared mailbox wasn't added. The app words each one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedMailboxRefusal {
    /// What was entered isn't an email address.
    NotAnAddress,
    /// The account isn't one with shared mailboxes: a work or school
    /// Microsoft 365 account, or a JMAP one.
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
    /// The account's JMAP Session lists no mail account at the address, or
    /// none whose mail it may read. It holds the addresses of those it lists
    /// that would open, if any.
    NotShared(Vec<String>),
}

/// How long to wait before the server is asked again whether it no longer
/// shares a mailbox that holds unsent messages.
const ASK_AGAIN_AFTER: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 10 } else { 3_000 });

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
        Some(owner)
            if config.jmap_shared_mailbox()
                && error
                    .to_string()
                    .contains(crate::jmap::client::NO_LONGER_SHARED) =>
        {
            format!(
                "The server no longer shares {} with {owner}. Ask its administrator to share it again, or remove it here.",
                config.email
            )
        }
        Some(_) if config.provider != Provider::Microsoft => error.to_string(),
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

/// What the user may do in the mailbox `shared`, of the accounts `listed` in
/// a Session, or `None` when it isn't among them.
fn access_to<'a>(shared: &AccountConfig, listed: &'a [SessionMailAccount]) -> Option<&'a Access> {
    listed
        .iter()
        .find(|account| shared.jmap_account_id.as_deref() == Some(account.id.as_str()))
        .map(|account| &account.access)
}

impl Core {
    /// Add the shared mailbox at `address` to the account `owner_id`, whose
    /// sign-in opens it: a Microsoft 365 one to a work or school Outlook
    /// account, or one a JMAP account's Session lists to that account. This
    /// entry point only uses permissions already granted.
    pub async fn add_shared_mailbox(
        &self,
        owner_id: i64,
        address: &str,
    ) -> Result<std::result::Result<Account, SharedMailboxRefusal>> {
        self.add_shared_mailbox_with_consent(
            owner_id,
            address,
            None::<fn(String) -> std::result::Result<(), String>>,
        )
        .await
    }

    /// [`Self::add_shared_mailbox`], where a Graph account may need one
    /// browser prompt to authorize shared mail, which `open_url` opens.
    pub async fn add_shared_mailbox_with_consent(
        &self,
        owner_id: i64,
        address: &str,
        open_url: Option<impl FnOnce(String) -> std::result::Result<(), String> + Send>,
    ) -> Result<std::result::Result<Account, SharedMailboxRefusal>> {
        self.credentials.ask_again();
        let protocol = self
            .db
            .read(move |conn| repo::accounts::protocol(conn, owner_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {owner_id}")))?;
        if protocol == MailProtocol::Jmap {
            self.add_jmap_shared_mailbox(owner_id, address).await
        } else {
            self.add_microsoft_shared_mailbox_with_consent(owner_id, address, open_url)
                .await
        }
    }

    /// Add the mail account at `address` that the JMAP account `owner_id`'s
    /// Session lists besides its own, such as a team's. It opens over that
    /// account's sign-in, pinned to its own account id, so its mail and
    /// folders stay apart from the account's own. The Session is read first,
    /// which proves the access.
    pub async fn add_jmap_shared_mailbox(
        &self,
        owner_id: i64,
        address: &str,
    ) -> Result<std::result::Result<Account, SharedMailboxRefusal>> {
        use SharedMailboxRefusal as Refusal;
        // A server without domains names its accounts by their logins.
        let Some(address) =
            crate::normalize_account_email(address).or_else(|| clean_account_name(address))
        else {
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
        if !owner.opens_shared_mailboxes() || owner.mail_protocol != MailProtocol::Jmap {
            return Ok(Err(Refusal::NotWorkAccount));
        }
        if same_mailbox(&address, &owner.email) {
            return Ok(Err(Refusal::OwnAddress));
        }
        if let Some(existing) = existing {
            return Ok(Err(if owner.opens_shared_mailbox(&existing) {
                Refusal::AlreadyAdded
            } else {
                Refusal::OtherAccount
            }));
        }

        let connected =
            match crate::jmap::client::connect_signed_in(&self.db, &self.credentials, &owner).await
            {
                Ok(connected) => connected,
                Err(CoreError::Auth(_) | CoreError::NeedsReauth) => {
                    return Ok(Err(Refusal::NeedsSignIn));
                }
                Err(error) if crate::accounts::credentials::is_missing(&error) => {
                    return Ok(Err(Refusal::NeedsSignIn));
                }
                Err(error) => return Err(error),
            };
        let listed = crate::jmap::client::other_mail_accounts(&connected).await;
        // An account is found by an address it sends from, or by its name.
        let shared = listed
            .iter()
            .find(|account| {
                account
                    .addresses()
                    .iter()
                    .any(|sending| same_mailbox(sending, &address))
            })
            .or_else(|| {
                listed
                    .iter()
                    .find(|account| same_mailbox(&account.name, &address))
            });
        if shared.is_some_and(|account| account.access == Access::Unknown) {
            return Err(CoreError::Jmap(format!(
                "the server didn't say what it shares of {address}; try again"
            )));
        }
        let Some((shared, shared_address)) = shared
            .filter(|account| account.opens())
            .and_then(|account| Some((account, account.address()?)))
        else {
            return Ok(Err(Refusal::NotShared(
                listed
                    .iter()
                    .filter(|account| !account.personal && account.opens())
                    .filter_map(SessionMailAccount::address)
                    .collect(),
            )));
        };
        // Found by another of its addresses, the mailbox still takes its
        // own, which another account here may have.
        if same_mailbox(&shared_address, &owner.email) {
            return Ok(Err(Refusal::OwnAddress));
        }
        let lookup = shared_address.clone();
        let (configs, existing) = self
            .db
            .read(move |conn| {
                let existing = match repo::accounts::find_by_mailbox(conn, &lookup)? {
                    Some(account) => repo::accounts::get_config(conn, account.id)?,
                    None => None,
                };
                Ok((repo::accounts::list_configs(conn)?, existing))
            })
            .await?;
        if configs.iter().any(|config| {
            owner.opens_shared_mailbox(config)
                && config.jmap_account_id.as_deref() == Some(shared.id.as_str())
        }) {
            return Ok(Err(Refusal::AlreadyAdded));
        }
        if let Some(existing) = existing {
            return Ok(Err(if owner.opens_shared_mailbox(&existing) {
                Refusal::AlreadyAdded
            } else {
                Refusal::OtherAccount
            }));
        }

        let id = self
            .insert_jmap_shared_mailbox(&owner, &shared_address, shared, &connected.base_url)
            .await?;
        // Added by hand, it's no longer declined.
        self.undecline_shared_account(owner_id, &shared.id).await?;
        let account = self
            .db
            .read(move |conn| repo::accounts::get(conn, id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {id}")))?;
        Ok(Ok(account))
    }

    /// Add the shared mailbox at `address` that `owner`'s JMAP Session lists
    /// as `shared`, and start it. It's on its account's server, signs in as
    /// that account, and takes its proxy too.
    async fn insert_jmap_shared_mailbox(
        &self,
        owner: &AccountConfig,
        address: &str,
        shared: &SessionMailAccount,
        jmap_url: &str,
    ) -> Result<i64> {
        let mut connection = MailConnectionSettings {
            smtp_username: None,
            ..owner.settings.connection.clone()
        };
        connection.oauth_login_email = Some(owner.email.clone());
        let settings = AccountSettings {
            receives_only: shared.access == Access::Reads,
            ..AccountSettings::new(connection)
        };
        let proxy = settings.connection.proxy.clone();
        let (address, shared_id, jmap_url) =
            (address.to_owned(), shared.id.clone(), jmap_url.to_owned());
        let owner_id = owner.id;
        let owner = owner.clone();
        let id = self
            .db
            .write(move |conn| {
                repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: &address,
                        display_name: None,
                        avatar_url: None,
                        provider: Provider::Generic,
                        auth_kind: AuthKind::Password,
                        mail_protocol: MailProtocol::Jmap,
                        username: &owner.username,
                        jmap_url: &jmap_url,
                        jmap_account_id: Some(&shared_id),
                        ews_url: "",
                        incoming_host: &owner.incoming_host,
                        incoming_port: owner.incoming_port,
                        smtp_host: &owner.smtp_host,
                        smtp_port: owner.smtp_port,
                    },
                    &settings,
                )
            })
            .await?;
        // Before its first connection, with the proxy's password.
        self.copy_account_proxy(owner_id, id, &proxy).await;
        // Signed in already, as its account is: it starts at once.
        self.resume_signed_in(id).await?;
        self.device_sync_now();
        Ok(id)
    }

    /// Follow what JMAP accounts' Sessions share with them, as each is read
    /// again: see [`Core::follow_jmap_shared_accounts`].
    pub(crate) async fn shared_mailboxes_loop(&self) {
        use tokio::sync::broadcast::error::RecvError;
        let mut rx = self.bus.subscribe();
        loop {
            match rx.recv().await {
                Ok(crate::events::CoreEvent::SharedAccountsListed(listed)) => {
                    let crate::events::SharedAccountsListed {
                        account_id,
                        accounts,
                    } = *listed;
                    let follow = self.follow_jmap_shared_accounts(account_id, &accounts);
                    if let Err(error) = large_step(follow).await {
                        tracing::warn!(account_id, %error, "shared mailboxes didn't follow the server");
                    }
                }
                Ok(_) => {}
                // A Session missed now is read again at the next connection.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    }

    /// Keep the JMAP account `owner_id`'s shared mailboxes as its Session
    /// lists them in `listed`: each mail account shared with it that opens
    /// and that the user didn't remove gets one. One whose account the
    /// Session no longer lists, as the server stopped sharing it or deleted
    /// it, or none of whose mail the user may read any longer, goes with its
    /// mail on this device. Whether any came, went or changed.
    pub(crate) async fn follow_jmap_shared_accounts(
        &self,
        owner_id: i64,
        listed: &[SessionMailAccount],
    ) -> Result<bool> {
        let (owner, configs) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::accounts::get_config(conn, owner_id)?,
                    repo::accounts::list_configs(conn)?,
                ))
            })
            .await?;
        let Some(owner) = owner else {
            return Ok(false);
        };
        if !owner.opens_shared_mailboxes() || owner.mail_protocol != MailProtocol::Jmap {
            return Ok(false);
        }
        let added = configs
            .iter()
            .filter(|config| owner.opens_shared_mailbox(config))
            .collect::<Vec<_>>();
        let mut changed = false;
        for config in &added {
            match access_to(config, listed) {
                Some(Access::Unknown) => {}
                Some(Access::Sends(addresses)) => {
                    changed |= self.follow_sending(config, addresses).await?;
                }
                Some(Access::Reads) => changed |= self.follow_sending(config, &[]).await?,
                None | Some(Access::Nothing) => {
                    match self.still_unshared(&owner, config).await {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::info!(
                                account_id = config.id,
                                owner_id,
                                "the server shares a mailbox again; it stays"
                            );
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(account_id = config.id, %error, "whether a mailbox is still shared isn't known; it stays");
                            continue;
                        }
                    }
                    tracing::info!(
                        account_id = config.id,
                        owner_id,
                        "the server no longer shares a mailbox; removing it"
                    );
                    match self.remove_unshared_mailbox(config, owner_id).await {
                        Ok(()) => changed = true,
                        Err(error) => {
                            tracing::warn!(account_id = config.id, %error, "an unshared mailbox stayed");
                        }
                    }
                }
            }
        }
        let wanted = listed.iter().filter(|account| {
            !account.personal
                && account.opens()
                && !owner
                    .settings
                    .declined_shared_accounts
                    .contains(&account.id)
                && !added
                    .iter()
                    .any(|config| config.jmap_account_id.as_deref() == Some(account.id.as_str()))
        });
        for account in wanted {
            // Only one account here has each address.
            let Some(address) = account.address() else {
                continue;
            };
            if configs
                .iter()
                .any(|config| same_mailbox(&config.email, &address))
            {
                continue;
            }
            match self
                .insert_jmap_shared_mailbox(&owner, &address, account, &owner.jmap_url)
                .await
            {
                Ok(id) => {
                    tracing::info!(
                        account_id = id,
                        owner_id,
                        "the server shares a mailbox; added it"
                    );
                    changed = true;
                }
                Err(error) => {
                    tracing::warn!(owner_id, %error, "a shared mailbox couldn't be added");
                }
            }
        }
        if changed {
            self.bus
                .emit(crate::events::CoreEvent::SharedMailboxesChanged);
            self.bus.emit(crate::events::CoreEvent::MailUpdated {
                thread_ids: Vec::new(),
            });
        }
        Ok(changed)
    }

    /// Whether the mailbox `shared`, which `owner`'s Session no longer shared
    /// a moment ago, is to go. With unsent messages in it, the Session is read
    /// once more, as they don't come back with the mailbox: a server can leave
    /// an account out of one answer.
    async fn still_unshared(&self, owner: &AccountConfig, shared: &AccountConfig) -> Result<bool> {
        if !self.has_unsent(shared.id).await? {
            return Ok(true);
        }
        tokio::time::sleep(ASK_AGAIN_AFTER).await;
        let connected =
            crate::jmap::client::connect_signed_in(&self.db, &self.credentials, owner).await?;
        let listed = crate::jmap::client::other_mail_accounts(&connected).await;
        Ok(matches!(
            access_to(shared, &listed),
            None | Some(Access::Nothing)
        ))
    }

    /// Removes a mailbox that its server no longer shares, and its events and
    /// contacts with it. Events that exist only here, and edits that never
    /// reached the server, as far as [`repo::caldav::forget_calendar`] keeps
    /// them, stay as events of the user's own on this device. So do such
    /// edits of its contacts (see [`repo::accounts::delete`]). Its unsent
    /// messages become drafts of the account `owner_id` that opened it.
    async fn remove_unshared_mailbox(&self, mailbox: &AccountConfig, owner_id: i64) -> Result<()> {
        let account_id = mailbox.id;
        self.keep_unsent(mailbox, owner_id).await?;
        self.cal_tasks.stop(account_id).await;
        let withdrawn = self
            .calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::jmap_calendars::withdraw(&tx, account_id)?;
                repo::calendar::keep_on_device(&tx, account_id)?;
                tx.commit()?;
                Ok(())
            })
            .await;
        if let Err(error) = withdrawn {
            // The mailbox stays for now, and so do its workers.
            self.refresh_cal_task(account_id).await;
            self.restart_actor(account_id).await;
            return Err(error);
        }
        self.note_removals(vec![account_id]).await?;
        self.queue_scheduled_changes(vec![account_id]).await?;
        self.remove_from_stores(account_id).await?;
        self.bus
            .emit(crate::events::CoreEvent::SendPermissionsChanged);
        // The calendar shows them no longer, nor do reminders of them come.
        self.bus
            .emit(crate::events::CoreEvent::CalendarUpdated { account_id });
        self.bus
            .emit(crate::events::CoreEvent::ContactsUpdated { account_id });
        let server = std::slice::from_ref(&mailbox.jmap_url);
        self.find_shared_calendars(server).await;
        self.find_shared_contacts(server).await;
        if let Err(error) = self.finish_removal(account_id).await {
            tracing::warn!(account_id, %error, "something of an unshared mailbox stays for now");
        }
        Ok(())
    }

    /// Keep whether the user can send from the shared mailbox `shared`: from
    /// `addresses`, or not at all without any. One whose address isn't among
    /// them, as it had only its account's name or the server gave it another,
    /// takes the first, unless another account here has that. Whether anything
    /// changed.
    async fn follow_sending(&self, shared: &AccountConfig, addresses: &[String]) -> Result<bool> {
        let id = shared.id;
        let receives_only = addresses.is_empty();
        let named = addresses
            .iter()
            .any(|address| same_mailbox(address, &shared.email));
        let address = addresses.first().filter(|_| !named).cloned();
        if shared.settings.receives_only == receives_only && address.is_none() {
            return Ok(false);
        }
        let changed = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let Some(mut config) = repo::accounts::get_config(&tx, id)? else {
                    return Ok(false);
                };
                let mut changed = config.settings.receives_only != receives_only;
                if changed {
                    config.settings.receives_only = receives_only;
                    repo::accounts::set_settings(&tx, id, &config.settings)?;
                }
                if let Some(address) = address
                    && repo::accounts::find_by_mailbox(&tx, &address)?.is_none()
                {
                    repo::accounts::set_shared_address(&tx, id, &address)?;
                    changed = true;
                }
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        if !changed {
            return Ok(false);
        }
        tracing::info!(
            account_id = id,
            receives_only,
            "what a shared mailbox may send changed"
        );
        self.bus
            .emit(crate::events::CoreEvent::AutoReplyChanged { account_id: id });
        self.restart_actor(id).await;
        self.device_sync_now();
        Ok(true)
    }

    /// Remember that the user removed the shared mailbox `shared`, so that
    /// it isn't added again by itself while its server shares it.
    pub(crate) async fn decline_shared_mailbox(&self, shared: &AccountConfig) -> Result<()> {
        let Some(shared_id) = shared
            .jmap_shared_mailbox()
            .then(|| shared.jmap_account_id.clone())
            .flatten()
        else {
            return Ok(());
        };
        let config = shared.clone();
        let owner = self
            .db
            .read(move |conn| repo::accounts::sign_in_owner(conn, &config))
            .await;
        // Its account gone already, nothing adds it again.
        let Ok(Some(owner)) = owner else {
            return Ok(());
        };
        self.change_declined(owner.id, |declined| declined.insert(shared_id))
            .await
    }

    /// Forget that the user removed the shared mailbox of `shared_id`.
    async fn undecline_shared_account(&self, owner_id: i64, shared_id: &str) -> Result<()> {
        let shared_id = shared_id.to_owned();
        self.change_declined(owner_id, move |declined| declined.remove(&shared_id))
            .await
    }

    /// Change the shared accounts `owner_id` declined with `change`, which
    /// says whether it changed them, and tell its worker and other devices.
    async fn change_declined(
        &self,
        owner_id: i64,
        change: impl FnOnce(&mut std::collections::BTreeSet<String>) -> bool + Send + 'static,
    ) -> Result<()> {
        let changed = self
            .db
            .write(move |conn| {
                let Some(mut config) = repo::accounts::get_config(conn, owner_id)? else {
                    return Ok(None);
                };
                if !change(&mut config.settings.declined_shared_accounts) {
                    return Ok(None);
                }
                repo::accounts::set_settings(conn, owner_id, &config.settings)?;
                Ok(Some(config.settings))
            })
            .await?;
        if let Some(settings) = changed {
            if let Some(handle) = self.handles.read().await.get(&owner_id).cloned() {
                handle.update_settings(settings);
            }
            self.device_sync_now();
        }
        Ok(())
    }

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
        if !owner.opens_shared_mailboxes() || owner.provider != Provider::Microsoft {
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
                // Only a Microsoft 365 one moves, to an Outlook account that
                // reaches mail the same way.
                Some(_)
                    if account.provider == Provider::Microsoft
                        && account.mail_protocol == owner.mail_protocol =>
                {
                    Some(account)
                }
                _ => return Ok(Err(Refusal::OtherAccount)),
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
#[path = "shared_mailbox_live_tests.rs"]
mod live_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
    use crate::config::Paths;
    use base64::Engine as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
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
        core.add_shared_mailbox(owner, address).await.unwrap().err()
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
            granted: None,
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
    fn a_jmap_shared_mailbox_the_server_stopped_sharing_says_so() {
        let team = AccountConfig {
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Jmap,
            email: "team@example.test".into(),
            jmap_account_id: Some("t1".into()),
            ..shared(Some("me@example.test"))
        };
        let unshared = CoreError::Auth(crate::jmap::client::NO_LONGER_SHARED.into());
        assert!(
            sync_failure(&team, &unshared)
                .starts_with("The server no longer shares team@example.test with me@example.test")
        );
        // A refused password keeps the server's words, not Microsoft's.
        let refused =
            CoreError::Auth("JMAP rejected the password, app password, or API token".into());
        assert_eq!(sync_failure(&team, &refused), refused.to_string());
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
        // JMAP accounts open what their Session shares; IMAP ones don't.
        account.provider = Provider::Generic;
        account.auth_kind = AuthKind::Password;
        account.mail_protocol = MailProtocol::Jmap;
        account.email = "me@example.test".into();
        assert!(account.opens_shared_mailboxes());
        let mut team = account.clone();
        team.email = "team@example.test".into();
        team.settings.connection.oauth_login_email = Some("me@example.test".into());
        assert!(account.opens_shared_mailbox(&team));
        assert!(!team.opens_shared_mailboxes());
        // An Outlook account doesn't open a JMAP one, nor the other way.
        let outlook = shared(None);
        assert!(!outlook.opens_shared_mailbox(&AccountConfig {
            email: "team@contoso.test".into(),
            settings: shared(Some(&outlook.email)).settings,
            ..team.clone()
        }));
        assert!(!account.opens_shared_mailbox(&shared(Some("me@example.test"))));
        account.mail_protocol = MailProtocol::Imap;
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

    /// Neither the wait a server named nor the hour after a Send As refusal
    /// ends because the network came back, though the message couldn't reach
    /// the server before.
    #[tokio::test]
    async fn the_networks_return_hurries_no_mail_that_is_held() {
        for submission in [Submission::Throttled, Submission::SendAsDenied] {
            let directory = tempfile::tempdir().unwrap();
            let (core, owner) = outlook(&directory, 993).await;
            let (port, mut messages) = exchange_smtp(submission).await;
            let shared = shared_mailbox(&core, owner, port).await;
            let first = queue_message(&core, shared.id, "Monday plans").await;
            let second = queue_message(&core, shared.id, "Tuesday plans").await;
            let pace = core.pace.account(shared.id);
            pace.send_unreached(first);
            pace.send_unreached(second);
            let ctx = core.sync_ctx();
            let _ = crate::queue::execute_due_sends(&ctx, &shared).await;
            assert!(messages.try_recv().is_ok());
            let (_, _, held, _) = action(&core, second).await;
            assert!(held.unwrap() > now_ms() + 60_000);

            assert!(!core.expedite_unreached_sends(shared.id).await);
            assert_eq!(action(&core, second).await.2, held);
        }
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

    /// A JMAP Session at `origin` for me@example.test, whose own account is
    /// "a1". It shares "t1", team@example.test, "n1", named "IT team", "f1",
    /// folders@example.test, "c1", calendar@example.test, and "u1",
    /// unsure@example.test, and for reading only "r1", named "read".
    fn sharing_session(origin: &str) -> serde_json::Value {
        let mail = serde_json::json!({
            "maxMailboxesPerEmail": null,
            "maxMailboxDepth": 10,
            "maxSizeMailboxName": 255,
            "maxSizeAttachmentsPerEmail": 50_000_000,
            "emailQuerySortOptions": ["receivedAt"],
            "mayCreateTopLevelMailbox": true
        });
        let submission = serde_json::json!({ "maxDelayedSend": 0, "submissionExtensions": [] });
        let account = |name: &str, personal: bool, read_only: bool| {
            serde_json::json!({
                "name": name,
                "isPersonal": personal,
                "isReadOnly": read_only,
                "accountCapabilities": {
                    "urn:ietf:params:jmap:mail": mail.clone(),
                    "urn:ietf:params:jmap:submission": submission.clone(),
                },
            })
        };
        serde_json::json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": {
                    "maxSizeUpload": 50_000_000,
                    "maxConcurrentUpload": 4,
                    "maxSizeRequest": 10_000_000,
                    "maxConcurrentRequests": 4,
                    "maxCallsInRequest": 16,
                    "maxObjectsInGet": 500,
                    "maxObjectsInSet": 500,
                    "collationAlgorithms": []
                },
                "urn:ietf:params:jmap:mail": mail,
                "urn:ietf:params:jmap:submission": submission,
            },
            "accounts": {
                "a1": account("me@example.test", true, false),
                "t1": account("team@example.test", false, false),
                "n1": account("IT team", false, false),
                "f1": account("folders@example.test", false, false),
                "c1": account("calendar@example.test", false, false),
                "u1": account("unsure@example.test", false, false),
                "r1": account("read", false, true),
            },
            "primaryAccounts": {
                "urn:ietf:params:jmap:mail": "a1",
                "urn:ietf:params:jmap:submission": "a1",
            },
            "username": "me@example.test",
            "apiUrl": format!("{origin}/api"),
            "downloadUrl": format!("{origin}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
            "uploadUrl": format!("{origin}/upload/{{accountId}}"),
            "eventSourceUrl": format!("{origin}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
            "state": "session-1"
        })
    }

    /// A JMAP server with [`sharing_session`], which answers only
    /// [`sharing_access`], as the mail of the tests below isn't read.
    async fn sharing_server() -> String {
        sharing_server_with(Arc::new(AtomicBool::new(true))).await
    }

    /// [`sharing_server`], which lists "t1" only while `shares_team`.
    async fn sharing_server_with(shares_team: Arc<AtomicBool>) -> String {
        let origin = Arc::new(std::sync::Mutex::new(String::new()));
        let known = Arc::clone(&origin);
        let (address, _) = crate::auto_replies::tests::server(move |(method, _, body)| {
            if method == "GET" {
                let mut session = sharing_session(&known.lock().unwrap());
                if !shares_team.load(Ordering::SeqCst) {
                    session["accounts"].as_object_mut().unwrap().remove("t1");
                }
                return (200, session);
            }
            let request: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            let responses = request["methodCalls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(sharing_access)
                .collect::<Vec<_>>();
            (
                200,
                serde_json::json!({ "methodResponses": responses, "sessionState": "session-1" }),
            )
        })
        .await;
        *origin.lock().unwrap() = address.clone();
        address
    }

    /// The answer of [`sharing_server`] to `call`. "t1" sends from
    /// Team@example.test and sales@example.test, and "n1" from
    /// It@Example.test. "f1" and "r1" let the user read one of their folders,
    /// and "c1" none, as Stalwart answers for an account that shares a
    /// calendar. "u1" can't tell just now. Every other call is turned down.
    fn sharing_access(call: &serde_json::Value) -> serde_json::Value {
        let refused = |kind: &str| serde_json::json!(["error", { "type": kind }, call[2]]);
        let account = call[1]["accountId"].as_str().unwrap_or_default();
        let list = match (call[0].as_str(), account) {
            (_, "u1") => return refused("serverUnavailable"),
            (Some("Identity/get"), "t1") => vec![
                "sales@example.test",
                "Team@example.test",
                "sales@example.test",
            ],
            (Some("Identity/get"), "n1") => vec!["It@Example.test"],
            (Some("Identity/get"), _) => return refused("accountNotSupportedByMethod"),
            (Some("Mailbox/get"), "f1" | "r1" | "c1")
                if call[1]["properties"] == serde_json::json!(["myRights"]) =>
            {
                let readable = serde_json::json!({ "mayReadItems": account != "c1" });
                return serde_json::json!([
                    "Mailbox/get",
                    {
                        "accountId": account,
                        "list": [
                            { "id": "m1", "myRights": { "mayReadItems": false } },
                            { "id": "m2", "myRights": readable },
                        ],
                        "notFound": [],
                        "state": "1",
                    },
                    call[2]
                ]);
            }
            _ => return refused("unknownMethod"),
        };
        let list = list
            .iter()
            .enumerate()
            .map(|(index, email)| serde_json::json!({ "id": format!("i{index}"), "email": email }))
            .collect::<Vec<_>>();
        serde_json::json!([
            "Identity/get",
            { "list": list, "notFound": [], "state": "1" },
            call[2]
        ])
    }

    /// A core with the JMAP account me@example.test on the server at
    /// `origin`, with its password.
    async fn jmap_owner(directory: &tempfile::TempDir, origin: &str) -> (Core, i64) {
        jmap_account(
            directory,
            origin,
            ("me@example.test", "owner-secret"),
            Some("a1"),
        )
        .await
    }

    /// A core with the JMAP account `user`, with its password, on the server
    /// at `origin`, opening the server's account `account_id` if named.
    pub(super) async fn jmap_account(
        directory: &tempfile::TempDir,
        origin: &str,
        (user, password): (&str, &str),
        account_id: Option<&str>,
    ) -> (Core, i64) {
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
                .await
                .unwrap();
        let (origin, user, account_id) = (
            origin.to_owned(),
            user.to_owned(),
            account_id.map(str::to_owned),
        );
        let owner = core
            .db
            .write(move |conn| {
                repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: &user,
                        display_name: None,
                        avatar_url: None,
                        provider: Provider::Generic,
                        auth_kind: AuthKind::Password,
                        mail_protocol: MailProtocol::Jmap,
                        username: &user,
                        jmap_url: &origin,
                        jmap_account_id: account_id.as_deref(),
                        ews_url: "",
                        incoming_host: "",
                        incoming_port: 0,
                        smtp_host: "",
                        smtp_port: 0,
                    },
                    &AccountSettings::new(MailConnectionSettings::new(
                        ConnectionSecurity::Tls,
                        ConnectionSecurity::Tls,
                    )),
                )
            })
            .await
            .unwrap();
        credentials::store_async(
            core.credentials.clone(),
            owner,
            Slot::Password,
            password.into(),
        )
        .await
        .unwrap();
        (core, owner)
    }

    async fn config_of(core: &Core, id: i64) -> AccountConfig {
        core.db
            .read(move |conn| repo::accounts::get_config(conn, id))
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn a_jmap_shared_mailbox_opens_its_own_account_with_the_owners_password() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;

        // What the server doesn't share with the account, or shares none of
        // the mail of, isn't added, and the refusal names what it shares.
        use SharedMailboxRefusal::*;
        for address in ["nobody@example.test", "calendar@example.test"] {
            assert_eq!(
                refusal(&core, owner, address).await,
                Some(NotShared(vec![
                    "It@example.test".into(),
                    "folders@example.test".into(),
                    "read".into(),
                    "Team@example.test".into(),
                ])),
                "{address}"
            );
        }
        // One the server can't tell of just now is asked for again later.
        let unsure = core
            .add_shared_mailbox(owner, "unsure@example.test")
            .await
            .unwrap_err();
        assert!(unsure.to_string().contains("try again"), "{unsure}");
        assert_eq!(
            refusal(&core, owner, "Me@example.test").await,
            Some(OwnAddress)
        );

        let added = core
            .add_shared_mailbox(owner, " team@Example.test ")
            .await
            .unwrap()
            .unwrap();
        // Its address is spelled as the server's identity spells it.
        assert_eq!(added.email, "Team@example.test");
        let config = config_of(&core, added.id).await;
        assert!(config.jmap_shared_mailbox());
        assert_eq!(config.shared_mailbox_owner(), Some("me@example.test"));
        assert_eq!(config.jmap_account_id.as_deref(), Some("t1"));
        assert!(config_of(&core, owner).await.opens_shared_mailbox(&config));
        // It keeps no password, and opens its own account with the owner's.
        assert!(
            credentials::load_async(core.credentials.clone(), added.id, Slot::Password)
                .await
                .is_err()
        );
        assert!(config.sends_mail());
        let connected =
            crate::jmap::client::connect_signed_in(&core.db, &core.credentials, &config)
                .await
                .unwrap();
        assert_eq!(connected.account_id, "t1");
        assert!(connected.shared && connected.supports_submission);

        // Other devices and backups get its account, and need it: without,
        // the owner's own mail would open under its address.
        let portable = PortableAccountConfig::from(&config);
        assert_eq!(portable.jmap_account_id.as_deref(), Some("t1"));
        crate::validate_portable_account(&portable).unwrap();
        let unpinned = PortableAccountConfig {
            jmap_account_id: None,
            ..portable
        };
        assert!(crate::validate_portable_account(&unpinned).is_err());
        let owner_portable = PortableAccountConfig::from(&config_of(&core, owner).await);
        assert_eq!(owner_portable.jmap_account_id, None);

        // Each of its addresses finds it, and only one mailbox has it.
        for address in ["team@example.test", "sales@example.test"] {
            assert_eq!(
                refusal(&core, owner, address).await,
                Some(AlreadyAdded),
                "{address}"
            );
        }
        // One named without an address takes the address it sends from.
        let it = core
            .add_shared_mailbox(owner, "it@example.test")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(it.email, "It@example.test");
        assert_eq!(
            config_of(&core, it.id).await.jmap_account_id.as_deref(),
            Some("n1")
        );
        assert_eq!(
            refusal(&core, added.id, "other@example.test").await,
            Some(NotWorkAccount)
        );
        // One the user may only read opens too, but doesn't send. The server
        // names it by a login, which stands for its address.
        let read = core
            .add_shared_mailbox(owner, " Read ")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read.email, "read");
        let config = config_of(&core, read.id).await;
        assert_eq!(config.jmap_account_id.as_deref(), Some("r1"));
        assert!(!config.sends_mail());
        let connected =
            crate::jmap::client::connect_signed_in(&core.db, &core.credentials, &config)
                .await
                .unwrap();
        assert_eq!(connected.account_id, "r1");
        assert!(connected.shared && !connected.supports_submission);
        // So does one the server gives them no address to send from.
        let folders = core
            .add_shared_mailbox(owner, "folders@example.test")
            .await
            .unwrap()
            .unwrap();
        let connected = crate::jmap::client::connect_signed_in(
            &core.db,
            &core.credentials,
            &config_of(&core, folders.id).await,
        )
        .await
        .unwrap();
        assert_eq!(connected.account_id, "f1");
        assert!(connected.shared && !connected.supports_submission);
        let portable = PortableAccountConfig::from(&config);
        crate::validate_portable_account(&portable).unwrap();
        let mut unshared = portable;
        unshared.settings.connection.oauth_login_email = None;
        assert!(crate::validate_portable_account(&unshared).is_err());
        // Once the server doesn't list its account, its failure says so.
        let gone = AccountConfig {
            jmap_account_id: Some("r2".into()),
            ..config
        };
        let Err(error) =
            crate::jmap::client::connect_signed_in(&core.db, &core.credentials, &gone).await
        else {
            panic!("an account the server doesn't list opened");
        };
        assert!(
            sync_failure(&gone, &error)
                .starts_with("The server no longer shares read with me@example.test")
        );
        // Its own address can't sign in: it opens with the owner's sign-in.
        let edit = core
            .add_account_password(AddPasswordAccountArgs {
                email: "team@example.test".into(),
                display_name: None,
                username: "me@example.test".into(),
                password: "owner-secret".into(),
                mail_protocol: MailProtocol::Jmap,
                jmap_url: origin.clone(),
                ews_url: String::new(),
                incoming_host: String::new(),
                incoming_port: 0,
                smtp_host: String::new(),
                smtp_port: 0,
                smtp_password: None,
                connection: MailConnectionSettings::new(
                    ConnectionSecurity::Tls,
                    ConnectionSecurity::Tls,
                ),
            })
            .await
            .unwrap_err();
        assert!(
            edit.to_string()
                .contains("opens with the sign-in of me@example.test"),
            "{edit}"
        );
        assert_eq!(
            config_of(&core, added.id).await.jmap_account_id.as_deref(),
            Some("t1")
        );

        // An owner without its password signs in again first.
        credentials::delete_async(core.credentials.clone(), owner, Slot::Password)
            .await
            .unwrap();
        assert_eq!(
            refusal(&core, owner, "other@example.test").await,
            Some(NeedsSignIn)
        );

        // Removing the account removes the shared mailboxes it opens.
        core.remove_account(owner).await.unwrap();
        let left = core
            .db
            .read(|conn| repo::accounts::list(conn))
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    fn listed(id: &str, name: &str, personal: bool, access: Access) -> SessionMailAccount {
        SessionMailAccount {
            id: id.into(),
            name: name.into(),
            personal,
            access,
        }
    }

    fn sends(addresses: &[&str]) -> Access {
        Access::Sends(
            addresses
                .iter()
                .map(|address| (*address).to_owned())
                .collect(),
        )
    }

    pub(super) async fn shared_ids(core: &Core, owner: i64) -> Vec<(String, Option<String>)> {
        let owner = config_of(core, owner).await;
        core.db
            .read(move |conn| repo::accounts::shared_mailboxes_of(conn, &owner))
            .await
            .unwrap()
            .into_iter()
            .map(|config| (config.email, config.jmap_account_id))
            .collect()
    }

    #[tokio::test]
    async fn jmap_shared_mailboxes_come_and_go_as_the_server_shares_them() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let team = || {
            listed(
                "t1",
                "team@example.test",
                false,
                sends(&["team@example.test"]),
            )
        };
        let session = [
            team(),
            // Sharing none of its mail, not telling just now, or the user's
            // own: none gets a mailbox by itself.
            listed("c1", "calendar@example.test", false, Access::Nothing),
            listed("u1", "unsure@example.test", false, Access::Unknown),
            listed(
                "p1",
                "other@example.test",
                true,
                sends(&["other@example.test"]),
            ),
        ];

        assert!(
            core.follow_jmap_shared_accounts(owner, &session)
                .await
                .unwrap()
        );
        assert_eq!(
            shared_ids(&core, owner).await,
            [("team@example.test".to_owned(), Some("t1".to_owned()))]
        );
        // The same Session again changes nothing.
        assert!(
            !core
                .follow_jmap_shared_accounts(owner, &session)
                .await
                .unwrap()
        );

        // One the user removes stays removed, until added by hand.
        let team_id = core
            .db
            .read(|conn| repo::accounts::find_by_mailbox(conn, "team@example.test"))
            .await
            .unwrap()
            .unwrap()
            .id;
        core.remove_account(team_id).await.unwrap();
        assert!(
            config_of(&core, owner)
                .await
                .settings
                .declined_shared_accounts
                .contains("t1")
        );
        assert!(
            !core
                .follow_jmap_shared_accounts(owner, &session)
                .await
                .unwrap()
        );
        assert!(shared_ids(&core, owner).await.is_empty());
        core.add_shared_mailbox(owner, "team@example.test")
            .await
            .unwrap()
            .unwrap();
        assert!(
            config_of(&core, owner)
                .await
                .settings
                .declined_shared_accounts
                .is_empty()
        );

        // A new share comes, at the address it sends from rather than its
        // name, and one the server stopped sharing goes.
        let later = [listed(
            "t2",
            "Help desk",
            false,
            sends(&["help@example.test"]),
        )];
        assert!(
            core.follow_jmap_shared_accounts(owner, &later)
                .await
                .unwrap()
        );
        assert_eq!(
            shared_ids(&core, owner).await,
            [("help@example.test".to_owned(), Some("t2".to_owned()))]
        );
        assert!(
            core.db
                .read(|conn| repo::accounts::find_by_mailbox(conn, "team@example.test"))
                .await
                .unwrap()
                .is_none()
        );
        // Removing the account itself declines nothing.
        core.remove_account(owner).await.unwrap();
        assert!(
            core.db
                .read(|conn| repo::accounts::list(conn))
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// The mailbox of a team that the server of the account `owner` shares
    /// with it, once it is added.
    async fn team_mailbox(core: &Core, owner: i64) -> i64 {
        const TEAM: &str = "team@example.test";
        let shared = [listed("t1", TEAM, false, sends(&[TEAM]))];
        core.follow_jmap_shared_accounts(owner, &shared)
            .await
            .unwrap();
        core.db
            .read(|conn| repo::accounts::find_by_mailbox(conn, TEAM))
            .await
            .unwrap()
            .unwrap()
            .id
    }

    /// A CalDAV or CardDAV server of the account that opens a mailbox may
    /// have had the mailbox's calendars or contacts, which its own server
    /// brings back once that one is removed, or its account's calendars
    /// switch to JMAP.
    #[tokio::test]
    async fn a_mailbox_checks_its_server_when_a_dav_server_of_its_opener_goes() {
        use crate::sync::engine::{AccountHandle, SyncCmd};
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        let (tx, mut commands) = tokio::sync::mpsc::channel(4);
        core.handles
            .write()
            .await
            .insert(mailbox, AccountHandle::for_test(mailbox, tx));
        let mut checks = || matches!(commands.try_recv(), Ok(SyncCmd::SyncNow { complete: None }));
        core.disconnect_carddav(owner).await.unwrap();
        assert!(checks());
        core.calendar_db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO calendar_connections (id, account_id, kind, base_url, username)
                     VALUES (7, ?1, 'generic', 'https://dav.example.test/', 'me@example.test'),
                            (8, ?1, 'generic', ?2, 'me@example.test')",
                    rusqlite::params![owner, origin],
                )?;
                repo::jmap_calendars::stand_by(conn, owner, &origin, "a1")?;
                Ok(())
            })
            .await
            .unwrap();
        core.remove_calendar_connection(7).await.unwrap();
        assert!(checks());
        core.use_jmap_calendars(owner).await.unwrap();
        assert!(checks());
        assert!(!checks());
    }

    /// What someone shares comes to this device with their mailbox while that
    /// is open here. Once it goes, as they stop sharing it or as the user
    /// removes it, the account they share with looks for their calendars.
    #[tokio::test]
    async fn calendars_are_looked_for_once_their_mailbox_goes() {
        use crate::sync::engine::{AccountHandle, SyncCmd};
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let (tx, mut commands) = tokio::sync::mpsc::channel(16);
        core.handles
            .write()
            .await
            .insert(owner, AccountHandle::for_test(owner, tx));
        let mut looks = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|command| matches!(command, SyncCmd::RunActions))
                .count()
        };
        let offers = async |account_id: i64, base_url: &str, account: &'static str| {
            let base_url = base_url.to_owned();
            core.calendar_db
                .write(move |conn| {
                    repo::jmap_calendars::stand_by(conn, account_id, &base_url, account)
                })
                .await
                .unwrap();
        };
        let present = async || {
            let origin = origin.clone();
            core.calendar_db
                .read(move |conn| repo::jmap_calendars::present(conn, owner, &origin))
                .await
                .unwrap()
                .len()
        };
        for (server, removes, looked) in [
            // It offers no calendars, or the account is on another one.
            (None, false, 0),
            (Some("https://elsewhere.example.test"), false, 0),
            (Some(origin.as_str()), false, 1),
            (Some(origin.as_str()), true, 1),
        ] {
            if let Some(server) = server {
                offers(owner, server, "a1").await;
            }
            let mailbox = team_mailbox(&core, owner).await;
            core.stop_actor(mailbox).await;
            offers(mailbox, &origin, "t1").await;
            assert_eq!((present().await, looks()), (1, 0), "{server:?}");
            if removes {
                core.remove_account(mailbox).await.unwrap();
            } else {
                core.follow_jmap_shared_accounts(owner, &[]).await.unwrap();
            }
            assert_eq!((present().await, looks()), (0, looked), "{server:?}");
        }
    }

    /// The form of me@example.test, edited to sign in as `username` to the
    /// JMAP server at `jmap_url`.
    fn sign_in_at(jmap_url: &str, username: &str) -> AddPasswordAccountArgs {
        AddPasswordAccountArgs {
            email: "me@example.test".into(),
            display_name: None,
            username: username.into(),
            password: "owner-secret".into(),
            mail_protocol: MailProtocol::Jmap,
            jmap_url: jmap_url.into(),
            ews_url: String::new(),
            incoming_host: String::new(),
            incoming_port: 0,
            smtp_host: String::new(),
            smtp_port: 0,
            smtp_password: None,
            connection: MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            ),
        }
    }

    /// So they are once an account on the same server reads its mail another
    /// way: what its owner shares came with it until then.
    #[tokio::test]
    async fn calendars_are_looked_for_once_an_account_leaves_jmap() {
        use crate::sync::engine::{AccountHandle, SyncCmd};
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let other = owner + 1;
        let (tx, mut commands) = tokio::sync::mpsc::channel(16);
        core.handles
            .write()
            .await
            .insert(other, AccountHandle::for_test(other, tx));
        core.calendar_db
            .write(move |conn| {
                repo::jmap_calendars::offer(conn, owner, &origin, "a1")?;
                repo::jmap_calendars::stand_by(conn, other, &origin, "a2")
            })
            .await
            .unwrap();

        // An IMAP server without any mail.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let imap = tokio::spawn(async move {
            while let Ok((connection, _)) = listener.accept().await {
                let mut stream = BufReader::new(connection);
                let mut answer = "* OK ready\r\n".to_owned();
                while stream.write_all(answer.as_bytes()).await.is_ok() {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let tag = line.split_whitespace().next().unwrap_or_default();
                    let told = match line.contains("CAPABILITY") {
                        true => "* CAPABILITY IMAP4rev1\r\n",
                        false => "",
                    };
                    answer = format!("{told}{tag} OK done\r\n");
                }
            }
        });
        core.add_account_password(AddPasswordAccountArgs {
            mail_protocol: MailProtocol::Imap,
            incoming_host: "127.0.0.1".into(),
            incoming_port: port,
            connection: MailConnectionSettings::new(
                ConnectionSecurity::None,
                ConnectionSecurity::None,
            ),
            ..sign_in_at("", "me@example.test")
        })
        .await
        .unwrap();
        let looks = std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|command| matches!(command, SyncCmd::RunActions));
        assert_eq!(looks.count(), 1);
        core.remove_account(owner).await.unwrap();
        imap.abort();
    }

    /// Another user of a mailbox's server may see other calendars of it,
    /// which no change since tells of, also when their name came from another
    /// device, which leaves the account here the one of the user before.
    #[tokio::test]
    async fn a_mailboxs_calendars_list_again_for_another_user_of_its_server() {
        for (username, account_id) in [("me@example.test", "a1"), ("other@example.test", "a2")] {
            let directory = tempfile::tempdir().unwrap();
            let origin = sharing_server().await;
            let (core, owner) = jmap_owner(&directory, &origin).await;
            let mailbox = team_mailbox(&core, owner).await;
            for id in [owner, mailbox] {
                core.stop_actor(id).await;
            }
            core.db
                .write(move |conn| {
                    conn.execute(
                        "UPDATE accounts SET username = ?2, jmap_account_id = ?3 WHERE id = ?1",
                        rusqlite::params![owner, username, account_id],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let url = origin.clone();
            core.calendar_db
                .write(move |conn| {
                    repo::jmap_calendars::offer(conn, mailbox, &url, "t1")?;
                    conn.execute(
                        "UPDATE calendar_connections
                         SET calendar_state = 's1', event_state = 's2'",
                        [],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            core.add_account_password(sign_in_at(&origin, "other@example.test"))
                .await
                .unwrap();
            let listed: i64 = core
                .calendar_db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT count(*) FROM calendar_connections
                         WHERE calendar_state IS NOT NULL OR event_state IS NOT NULL",
                        [],
                        |row| row.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(listed, 0, "{username}");
            core.remove_account(owner).await.unwrap();
        }
    }

    /// A mailbox's worker signs in as the account that opens it, so one that
    /// ran before that account's server or password changed stops with the
    /// account's, and another starts with it. Agents then wait for a complete
    /// sync with the new server.
    #[tokio::test]
    async fn a_mailboxs_worker_starts_again_when_its_opener_is_edited() {
        use crate::sync::engine::AccountHandle;
        const WAIT: std::time::Duration = std::time::Duration::from_secs(20);
        let directory = tempfile::tempdir().unwrap();
        let (before, after) = (sharing_server().await, sharing_server().await);
        let (core, owner) = jmap_owner(&directory, &before).await;
        let mailbox = team_mailbox(&core, owner).await;
        core.stop_actor(mailbox).await;
        let (tx, mut commands) = tokio::sync::mpsc::channel(4);
        core.handles
            .write()
            .await
            .insert(mailbox, AccountHandle::for_test(mailbox, tx));
        assert_eq!(config_of(&core, mailbox).await.jmap_url, before);
        let synced_at = crate::models::now_ms();
        assert!(core.sync_baseline.of(mailbox) <= synced_at);
        // The edit is later than this sync.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        core.add_account_password(sign_in_at(&after, "me@example.test"))
            .await
            .unwrap();
        assert!(core.sync_baseline.of(mailbox) > synced_at);
        let stopped = async { while commands.recv().await.is_some() {} };
        tokio::time::timeout(WAIT, stopped)
            .await
            .expect("the worker of before still runs");
        let deadline = tokio::time::Instant::now() + WAIT;
        while config_of(&core, mailbox).await.jmap_url != after {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the mailbox still reads from the old server"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        core.remove_account(owner).await.unwrap();
    }

    /// Another device moved the account that opens a mailbox to another
    /// server. What either of them is sending may have gone out through the
    /// old one, so neither goes on (#1443). Agents wait for a complete sync of
    /// both with the new one.
    #[tokio::test]
    async fn a_mailboxs_sends_end_when_its_opener_moves_to_another_server() {
        use crate::device_sync::FollowUp;
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        for id in [owner, mailbox] {
            core.stop_actor(id).await;
        }
        let under_way = core.db.write(move |conn| {
            let payload = serde_json::json!({});
            let mut sends = Vec::new();
            for id in [owner, mailbox] {
                let send = repo::actions::enqueue(conn, id, "send", None, None, &payload, None)?;
                assert!(repo::actions::try_claim(conn, send)?);
                sends.push(send);
            }
            Ok(sends)
        });
        let sends = under_way.await.unwrap();
        let synced_at = crate::models::now_ms();
        // The change is later than this sync.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        core.follow_up(FollowUp::EndSends(owner)).await;
        for id in [owner, mailbox] {
            assert!(core.sync_baseline.of(id) > synced_at);
        }
        for send in sends {
            let ended = core.db.read(move |conn| repo::actions::get(conn, send));
            let ended = ended.await.unwrap().unwrap();
            assert_eq!(ended.state, "failed");
            assert_eq!(ended.payload["uncertain"], true);
        }
        core.remove_account(owner).await.unwrap();
    }

    /// The events of a mailbox that is no longer shared go with it, but for
    /// those its server never had, which stay on this device alone.
    #[tokio::test]
    async fn unsent_events_of_an_unshared_mailbox_stay_on_this_device() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        core.calendar_db
            .write(move |conn| {
                conn.execute_batch(&format!(
                    "INSERT INTO calendar_connections
                         (id, account_id, kind, base_url, remote_account_id)
                     VALUES (7, {mailbox}, 'jmap', 'https://jmap.test', 't1');
                     INSERT INTO calendars (id, account_id, connection_id, url, shared_in)
                     VALUES (7, {mailbox}, 7, 'b', 1);
                     INSERT INTO calendar_events
                         (account_id, message_id, calendar_id, caldav_href, ical_uid, summary,
                          starts_at, is_local, dirty, deleted)
                     VALUES ({mailbox}, NULL, 7, 'e1', 'u1', 'Standup', 1000, 0, 0, 0),
                            ({mailbox}, NULL, 7, 'e2', 'u2', 'Renamed here', 1000, 0, 1, 0),
                            ({mailbox}, NULL, 7, 'e3', 'u3', 'Deleted here', 1000, 0, 0, 1),
                            ({mailbox}, NULL, 7, NULL, 'u4', 'Made here', 1000, 1, 1, 0),
                            ({mailbox}, 40, NULL, NULL, 'u5', 'Invited', 1000, 0, 0, 0);"
                ))?;
                Ok(())
            })
            .await
            .unwrap();
        let mut events = core.bus.subscribe();
        core.follow_jmap_shared_accounts(owner, &[]).await.unwrap();
        assert!(shared_ids(&core, owner).await.is_empty());
        // What shows its events and contacts hears that they went.
        let (mut calendar, mut contacts) = (false, false);
        while let Ok(event) = events.try_recv() {
            use crate::events::CoreEvent;
            match event {
                CoreEvent::CalendarUpdated { account_id } => calendar |= account_id == mailbox,
                CoreEvent::ContactsUpdated { account_id } => contacts |= account_id == mailbox,
                _ => {}
            }
        }
        assert!(calendar && contacts);
        let left: Vec<(i64, Option<i64>, bool, String)> = core
            .calendar_db
            .read(|conn| {
                let events = conn
                    .prepare(
                        "SELECT account_id, calendar_id, is_local, summary
                         FROM calendar_events ORDER BY summary",
                    )?
                    .query_map([], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(events)
            })
            .await
            .unwrap();
        assert_eq!(
            left,
            [
                (0, None, true, "Made here".to_owned()),
                (0, None, true, "Renamed here".to_owned())
            ]
        );
    }

    /// What someone wrote in a mailbox that is no longer shared, and its server
    /// doesn't have, becomes drafts of the account that opened it. So does
    /// what waits to be sent, and nothing sends it any more (#1494).
    #[tokio::test]
    async fn unsent_messages_of_an_unshared_mailbox_move_to_its_opener() {
        let directory = tempfile::tempdir().unwrap();
        let shares_team = Arc::new(AtomicBool::new(true));
        let origin = sharing_server_with(Arc::clone(&shares_team)).await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        for id in [owner, mailbox] {
            core.stop_actor(id).await;
        }
        assert!(!core.has_unsent(owner).await.unwrap());
        let file = directory.path().join("menu.txt");
        std::fs::write(&file, "Soup").unwrap();
        let mut drafts = std::collections::BTreeMap::new();
        for subject in [
            "Never uploaded",
            "Edited since",
            "Save failed",
            "Scheduled",
            "Send failed",
            "Under way",
            "Up to date",
            "Sent",
            "Scheduled elsewhere",
        ] {
            let draft = crate::models::SaveDraftArgs {
                account_id: mailbox,
                to: vec![crate::models::Address {
                    name: None,
                    email: "ben@example.test".into(),
                }],
                subject: subject.into(),
                body_text: format!("{subject}, all of it"),
                attachments: vec![crate::models::DraftAttachmentIn {
                    file_path: file.to_str().unwrap().into(),
                    filename: "menu.txt".into(),
                    mime_type: None,
                }],
                in_reply_to_header: Some("question@example.test".into()),
                mode: "reply".into(),
                ..Default::default()
            };
            drafts.insert(subject, core.save_draft(draft).await.unwrap());
        }
        let ids = drafts.clone();
        let written = core.db.write(move |conn| {
            for (&subject, &id) in &ids {
                if subject == "Never uploaded" {
                    continue;
                }
                conn.execute(
                    "UPDATE messages SET jmap_id = ?2, message_id = ?2 || '@example.test'
                     WHERE id = ?1",
                    rusqlite::params![id, format!("E{id}")],
                )?;
                let save = match subject {
                    "Edited since" => "pending",
                    "Save failed" => "failed",
                    _ => "done",
                };
                conn.execute(
                    "UPDATE pending_actions SET state = ?2 WHERE message_id = ?1",
                    rusqlite::params![id, save],
                )?;
                let (state, payload) = match subject {
                    "Scheduled" => ("pending", serde_json::json!({"scheduled": true})),
                    "Send failed" => ("failed", serde_json::json!({})),
                    "Under way" => ("inflight", serde_json::json!({})),
                    "Sent" => (
                        "pending",
                        serde_json::json!({"jmapSubmissionAccepted": true}),
                    ),
                    "Scheduled elsewhere" => (
                        "pending",
                        serde_json::json!({"jmapHeld": {"submissionId": "S1"}}),
                    ),
                    _ => continue,
                };
                let send =
                    repo::actions::enqueue(conn, mailbox, "send", Some(id), None, &payload, None)?;
                repo::actions::set_state(conn, send, state, None)?;
            }
            Ok(())
        });
        written.await.unwrap();
        // Removing the account by hand would delete them with the mailbox.
        assert!(core.has_unsent(owner).await.unwrap());

        // One answer without the mailbox isn't enough to take them out of it.
        core.follow_jmap_shared_accounts(owner, &[]).await.unwrap();
        assert_eq!(shared_ids(&core, owner).await.len(), 1);
        assert!(core.moved_drafts().await.unwrap().is_empty());

        shares_team.store(false, Ordering::SeqCst);
        core.follow_jmap_shared_accounts(owner, &[]).await.unwrap();
        assert!(shared_ids(&core, owner).await.is_empty());
        let left: Vec<(i64, i64)> = core
            .db
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT id, account_id FROM messages ORDER BY id")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap();
        let moved = [
            "Never uploaded",
            "Edited since",
            "Save failed",
            "Scheduled",
            "Send failed",
            "Under way",
        ];
        assert_eq!(left, moved.map(|subject| (drafts[subject], owner)));
        for subject in moved {
            let id = drafts[subject];
            let draft = core.get_draft(id).await.unwrap();
            assert_eq!(draft.account_id, owner);
            assert_eq!(draft.from.unwrap().email, "me@example.test");
            assert_eq!(draft.body_text, format!("{subject}, all of it"));
            assert_eq!(draft.to[0].email, "ben@example.test");
            assert_eq!(draft.in_reply_to_header.unwrap(), "question@example.test");
            let copy = std::fs::read_to_string(&draft.attachments[0].file_path);
            assert_eq!(copy.unwrap(), "Soup");
            let queued: Vec<(String, String, i64)> = core
                .db
                .read(move |conn| {
                    Ok(conn
                        .prepare(
                            "SELECT kind, state, account_id FROM pending_actions
                             WHERE message_id = ?1",
                        )?
                        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                        .collect::<rusqlite::Result<_>>()?)
                })
                .await
                .unwrap();
            let save = ("save_draft".to_owned(), "pending".to_owned(), owner);
            assert_eq!(queued, [save], "{subject}");
        }
        let told = core.moved_drafts().await.unwrap();
        let expected = crate::unshared_drafts::MovedDrafts {
            mailbox: "team@example.test".into(),
            may_be_sent: true,
        };
        assert_eq!(told, std::slice::from_ref(&expected));
        core.told_of_moved_drafts(expected).await.unwrap();
        assert!(core.moved_drafts().await.unwrap().is_empty());
        core.remove_account(owner).await.unwrap();
    }

    /// A draft that was to be signed or encrypted never went to the mailbox's
    /// server, and doesn't go to that of an account without protection either.
    /// An earlier notice that a message may be out stays one that says so.
    #[tokio::test]
    async fn a_protected_draft_of_an_unshared_mailbox_stays_on_this_device() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        for id in [owner, mailbox] {
            core.stop_actor(id).await;
        }
        let protect = core.db.write(move |conn| {
            let mut settings = repo::accounts::get_config(conn, mailbox)?.unwrap().settings;
            settings.security.require_encryption = true;
            repo::accounts::set_settings(conn, mailbox, &settings)?;
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES ('unshared-drafts', ?1)",
                [r#"[{"mailbox":"team@example.test","mayBeSent":true}]"#],
            )?;
            Ok(())
        });
        protect.await.unwrap();
        let draft = crate::models::SaveDraftArgs {
            account_id: mailbox,
            subject: "Salaries".into(),
            body_text: "For you alone".into(),
            ..Default::default()
        };
        let draft = core.save_draft(draft).await.unwrap();

        let shared = config_of(&core, mailbox).await;
        core.keep_unsent(&shared, owner).await.unwrap();
        let moved = core.get_draft(draft).await.unwrap();
        assert_eq!(moved.account_id, owner);
        assert_eq!(moved.body_text, "For you alone");
        let saves: i64 = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT count(*) FROM pending_actions
                     WHERE message_id = ?1 AND state IN ('pending', 'inflight')",
                    [draft],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(saves, 0);
        let told = core.moved_drafts().await.unwrap();
        assert!(told.len() == 1 && told[0].may_be_sent);
        core.remove_account(owner).await.unwrap();
    }

    /// Nothing moves without the account that opened the mailbox: it stays with
    /// what is unsent in it, and its worker goes on. An account without a
    /// Drafts folder gets one for what moves to it.
    #[tokio::test]
    async fn a_mailbox_stays_until_its_unsent_messages_can_move() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        for id in [owner, mailbox] {
            core.stop_actor(id).await;
        }
        let draft = crate::models::SaveDraftArgs {
            account_id: mailbox,
            subject: "Menu".into(),
            ..Default::default()
        };
        let draft = core.save_draft(draft).await.unwrap();
        let shared = config_of(&core, mailbox).await;
        assert!(core.keep_unsent(&shared, 9_999).await.is_err());
        assert_eq!(core.get_draft(draft).await.unwrap().account_id, mailbox);
        assert!(core.handles.read().await.contains_key(&mailbox));

        let without = core.db.write(move |conn| {
            conn.execute(
                "DELETE FROM folders WHERE account_id = ?1 AND role = 'drafts'",
                [owner],
            )?;
            Ok(())
        });
        without.await.unwrap();
        core.keep_unsent(&shared, owner).await.unwrap();
        assert_eq!(core.get_draft(draft).await.unwrap().account_id, owner);
        let role: Option<String> = core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.id = ?1 AND f.account_id = ?2",
                    [draft, owner],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(role.as_deref(), Some("drafts"));
        core.remove_account(owner).await.unwrap();
    }

    /// A message being written goes on in the account that opened the mailbox.
    /// Nothing is told of when no draft moved.
    #[tokio::test]
    async fn a_message_being_written_moves_with_an_unshared_mailbox() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let mailbox = team_mailbox(&core, owner).await;
        for id in [owner, mailbox] {
            core.stop_actor(id).await;
        }
        let kept = core.db.write(move |conn| {
            conn.execute(
                "INSERT INTO open_messages (key, account_id, message_json)
                 VALUES ('k', ?1, json_object('draft', json_object('accountId', ?1)))",
                [mailbox],
            )?;
            Ok(())
        });
        kept.await.unwrap();
        core.follow_jmap_shared_accounts(owner, &[]).await.unwrap();
        let kept: (i64, i64) = core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT account_id, json_extract(message_json, '$.draft.accountId')
                     FROM open_messages",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(kept, (owner, owner));
        assert!(core.moved_drafts().await.unwrap().is_empty());
        core.remove_account(owner).await.unwrap();
    }

    /// A shared mailbox stays when the server lets the user send from it, or
    /// no longer does, and sends or not as it says. It goes once none of its
    /// mail is shared.
    #[tokio::test]
    async fn a_jmap_shared_mailbox_follows_whether_the_user_can_send_from_it() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        let follow = async |access: Access| {
            let changed = core
                .follow_jmap_shared_accounts(owner, &[listed("r1", "read", false, access)])
                .await
                .unwrap();
            let shared = core
                .db
                .read(|conn| repo::accounts::list_configs(conn))
                .await
                .unwrap()
                .into_iter()
                .find(|config| config.jmap_account_id.as_deref() == Some("r1"))
                .map(|config| (config.id, config.email.clone(), config.sends_mail()));
            (changed, shared)
        };

        let (changed, shared) = follow(Access::Reads).await;
        let (id, email, sends_mail) = shared.unwrap();
        assert!(changed && !sends_mail);
        assert_eq!(email, "read");
        let mailbox = |address: &str, sends_mail| Some((id, address.to_owned(), sends_mail));
        for access in [Access::Reads, Access::Unknown] {
            assert_eq!(follow(access).await, (false, mailbox("read", false)));
        }

        // It takes the address it sends from now, and keeps it.
        let sending = || sends(&["desk@example.test", "read@example.test"]);
        assert_eq!(
            follow(sending()).await,
            (true, mailbox("desk@example.test", true))
        );
        assert_eq!(
            follow(sending()).await,
            (false, mailbox("desk@example.test", true))
        );
        assert_eq!(
            follow(Access::Reads).await,
            (true, mailbox("desk@example.test", false))
        );
        assert_eq!(
            follow(sends(&["read@example.test", "Desk@example.test"])).await,
            (true, mailbox("desk@example.test", true))
        );
        // Renamed on the server, it takes the new address, but not one that
        // another account here has. What shows its address hears of it.
        let renamed = mailbox("help@example.test", true);
        let mut events = core.bus.subscribe();
        assert_eq!(
            follow(sends(&["help@example.test"])).await,
            (true, renamed.clone())
        );
        let told = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(
                event,
                crate::events::CoreEvent::AutoReplyChanged { account_id } if account_id == id
            )
        });
        assert!(told);
        assert_eq!(follow(sends(&["me@example.test"])).await, (false, renamed));

        assert_eq!(follow(Access::Nothing).await, (true, None));
    }

    /// The account's worker reads the Session, and the mailboxes it shares
    /// with the user are added without anyone asking.
    #[tokio::test]
    async fn a_jmap_accounts_worker_adds_what_its_session_shares() {
        let directory = tempfile::tempdir().unwrap();
        let origin = sharing_server().await;
        let (core, owner) = jmap_owner(&directory, &origin).await;
        core.resume_signed_in(owner).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let mut ids = shared_ids(&core, owner).await;
            ids.sort();
            if ids
                == [
                    ("It@example.test".to_owned(), Some("n1".to_owned())),
                    ("Team@example.test".to_owned(), Some("t1".to_owned())),
                    ("folders@example.test".to_owned(), Some("f1".to_owned())),
                    ("read".to_owned(), Some("r1".to_owned())),
                ]
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the shared mailbox wasn't added"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        core.remove_account(owner).await.unwrap();
    }

    /// Against a real Stalwart, the JMAP account of a group's member gets
    /// the group's mailbox by itself, at the address the group sends from,
    /// and mail that arrives there shows at once, pushed over the account's
    /// connection: its next check is minutes away. Opt-in: it needs a
    /// disposable server on loopback, named by FLECTAR_CONTACTS_TEST_URL,
    /// whose user FLECTAR_CONTACTS_TEST_USER, with the password
    /// FLECTAR_CONTACTS_TEST_PASSWORD, is a member of the group at
    /// FLECTAR_SHARED_MAILBOX_TEST_ADDRESS. Never point it at accounts whose
    /// mail matters.
    #[tokio::test]
    #[ignore = "needs a disposable Stalwart with a group on loopback"]
    async fn real_server_shares_a_groups_mailbox_and_pushes_its_mail() {
        let var = |name: &str| std::env::var(name).unwrap();
        let url = var("FLECTAR_CONTACTS_TEST_URL");
        assert!(
            url.starts_with("http://127.0.0.1:"),
            "Only a disposable loopback server is allowed"
        );
        let user = var("FLECTAR_CONTACTS_TEST_USER");
        let password = var("FLECTAR_CONTACTS_TEST_PASSWORD");
        let group = var("FLECTAR_SHARED_MAILBOX_TEST_ADDRESS");
        let directory = tempfile::tempdir().unwrap();
        let (core, owner) = jmap_account(&directory, &url, (&user, &password), None).await;
        core.resume_signed_in(owner).await.unwrap();

        let started = std::time::Instant::now();
        let (shared, shared_id) = loop {
            let ids = shared_ids(&core, owner).await;
            if let [(email, Some(id))] = &ids[..] {
                assert_eq!(*email, group);
                break (
                    core.db
                        .read({
                            let email = email.clone();
                            move |conn| repo::accounts::find_by_mailbox(conn, &email)
                        })
                        .await
                        .unwrap()
                        .unwrap()
                        .id,
                    id.clone(),
                );
            }
            assert!(ids.len() < 2, "{ids:?}");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(30),
                "the group's mailbox wasn't added"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        println!(
            "added {group} as account {shared_id} after {:?}",
            started.elapsed()
        );

        // Its first passes over, its next check is minutes away.
        let synced = || async {
            core.db
                .read(move |conn| {
                    let state: String = conn.query_row(
                        "SELECT sync_state FROM accounts WHERE id = ?1",
                        [shared],
                        |row| row.get(0),
                    )?;
                    let inboxes: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM folders WHERE account_id = ?1 AND role = 'inbox'",
                        [shared],
                        |row| row.get(0),
                    )?;
                    Ok(state == "idle" && inboxes == 1)
                })
                .await
                .unwrap()
        };
        while !synced().await {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "the group's mailbox didn't sync"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;

        // Mail arrives in the group's account.
        let server =
            crate::jmap::client::connect_with(&user, &user, &password, &url, Some(&shared_id))
                .await
                .unwrap();
        assert_eq!(server.account_id, shared_id);
        let using = ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"];
        let inbox = server
            .calls(
                &using,
                vec![(
                    "Mailbox/query",
                    serde_json::json!({ "accountId": shared_id, "filter": { "role": "inbox" } }),
                )],
            )
            .await
            .unwrap();
        let crate::jmap::client::Answer::Done(inbox) = &inbox[0] else {
            panic!("{inbox:?}");
        };
        let inbox = inbox["ids"][0].as_str().unwrap().to_owned();
        let subject = "Pushed to the team";
        let created = server
            .calls(
                &using,
                vec![(
                    "Email/set",
                    serde_json::json!({
                        "accountId": shared_id,
                        "create": { "m": {
                            "mailboxIds": { inbox: true },
                            "from": [{ "name": "Bob", "email": "bob@contacts.test" }],
                            "to": [{ "email": group }],
                            "subject": subject,
                            "bodyValues": { "b": { "value": "Hello team" } },
                            "textBody": [{ "partId": "b", "type": "text/plain" }],
                        } },
                    }),
                )],
            )
            .await
            .unwrap();
        let crate::jmap::client::Answer::Done(created) = &created[0] else {
            panic!("{created:?}");
        };
        assert!(created["created"]["m"]["id"].is_string(), "{created}");

        let arrived = std::time::Instant::now();
        let count = |account: i64| {
            let subject = subject.to_owned();
            let db = core.db.clone();
            async move {
                db.read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT COUNT(*) FROM messages WHERE account_id = ?1 AND subject = ?2",
                        rusqlite::params![account, subject],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap()
            }
        };
        while count(shared).await == 0 {
            assert!(
                arrived.elapsed() < std::time::Duration::from_secs(30),
                "the group's mail wasn't pushed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        println!("the group's mail showed after {:?}", arrived.elapsed());
        assert_eq!(count(owner).await, 0);
        core.remove_account(owner).await.unwrap();
    }
}
