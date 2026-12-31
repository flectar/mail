//! Settings → Network: the proxy connections go through (#250).
//!
//! The app's choice is kept in Settings and each account's in its connection
//! settings, with passwords in the keyring. They're handed to `net::proxy`,
//! which every connection asks as it opens, so a change applies to the next
//! connection; open ones are closed and opened again.

use crate::Core;
use crate::accounts::credentials::{self, Slot};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{AccountConfig, ConnectionSecurity, MailProtocol};
use crate::net::proxy::{
    self, AccountOverride, AccountProxy, AppProxy, Bypass, Manual, ManualProxy, Owner, ProxyError,
    ProxyKind, ProxyMode, ProxySettings,
};
use std::collections::HashMap;
use std::sync::PoisonError;
use std::time::Duration;

/// The keyring owner of the app's own secrets.
const APP: i64 = 0;

/// One account's proxy choice, as its settings show it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountNetwork {
    pub proxy: AccountProxy,
    /// A password is saved for the account's own proxy.
    pub password_saved: bool,
}

/// What trying the route of an account's mail came to.
#[derive(Debug)]
pub enum NetworkCheck {
    /// This server answered through the route.
    Answered(String),
    /// No account has a server to try.
    NoServer,
    /// The proxy failed, and said why.
    Proxy(ProxyError),
    /// The connection failed past the proxy, or without one.
    Failed(String),
}

/// How long a check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the keyring may take to give a password before it counts as asking
/// the user, which can last.
const KEYRING_ANSWERS: Duration = Duration::from_millis(500);

/// What is chosen apart from the others, and can be chosen anew while an
/// earlier choice still waits for the keyring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Choice {
    AppMode,
    AppProxy,
    Account(i64),
}

/// The latest choices, and the turn to put a proxy in force.
#[derive(Debug, Default)]
pub(crate) struct ProxyChoices {
    /// Held from reading what is stored until that is in force, so that an
    /// older choice never comes after a newer one.
    turn: tokio::sync::Mutex<()>,
    latest: std::sync::Mutex<HashMap<Choice, u64>>,
}

impl ProxyChoices {
    /// The user chooses anew: the number of this choice.
    fn choose(&self, choice: Choice) -> u64 {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let number = latest.entry(choice).or_default();
        *number += 1;
        *number
    }

    fn is_latest(&self, choice: Choice, number: u64) -> bool {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest.get(&choice) == Some(&number)
    }
}

/// What to do with a saved proxy password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyPassword {
    /// Keep the one saved, if any.
    Keep,
    /// Save this one in its place.
    Set(String),
    /// Forget the one saved.
    Remove,
}

impl Core {
    /// The app's proxy settings, without asking the keyring.
    pub async fn network_settings(&self) -> Result<ProxySettings> {
        self.db
            .read(|conn| Ok(repo::settings::get(conn)?.proxy))
            .await
    }

    /// Whether a password is saved for the app's manual proxy. Fails while the
    /// keyring can't be read.
    pub async fn network_password_saved(&self) -> Result<bool> {
        Ok(self.saved_proxy_password(APP).await?.is_some())
    }

    /// Save how the app's connections reach their servers. Connections of
    /// the app, and of the accounts that follow it, open again through the
    /// new route.
    pub async fn set_network_settings(
        &self,
        proxy: ProxySettings,
        password: ProxyPassword,
    ) -> Result<()> {
        self.credentials.ask_again();
        let proxy = checked_settings(proxy)?;
        // The keyring can wait for the user, who chooses anew meanwhile.
        let choices = self.proxy_choices.clone();
        let mode_choice = choices.choose(Choice::AppMode);
        let proxy_choice = choices.choose(Choice::AppProxy);
        self.store_proxy_password(APP, &proxy.manual, password)
            .await?;
        // Saving asks to try the proxy now, even one that turned the sign-in
        // down a moment ago.
        proxy::try_refused_proxies_again();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut settings = repo::settings::get(&tx)?;
                if choices.is_latest(Choice::AppMode, mode_choice) {
                    settings.proxy.mode = proxy.mode;
                }
                if choices.is_latest(Choice::AppProxy, proxy_choice) {
                    settings.proxy.manual = proxy.manual;
                }
                repo::settings::set(&tx, &settings)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.use_proxy(APP, true).await
    }

    /// Choose how the app's connections reach their servers, and leave the
    /// manual proxy as it is.
    pub async fn set_proxy_mode(&self, mode: ProxyMode) -> Result<()> {
        self.credentials.ask_again();
        self.proxy_choices.choose(Choice::AppMode);
        proxy::try_refused_proxies_again();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut settings = repo::settings::get(&tx)?;
                settings.proxy.mode = mode;
                settings.proxy = checked_settings(settings.proxy)?;
                repo::settings::set(&tx, &settings)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.use_proxy(APP, true).await
    }

    /// Forget the password of the app's manual proxy.
    pub async fn remove_proxy_password(&self) -> Result<()> {
        self.credentials.ask_again();
        self.forget_proxy_password(APP).await?;
        proxy::try_refused_proxies_again();
        self.use_proxy(APP, true).await
    }

    /// Hand the stored proxy of the app or an account to the connections: at
    /// once, so that none goes around it, and with its password once the
    /// keyring gave that. With `reopen`, those that take another route now
    /// open again.
    async fn use_proxy(&self, owner: i64, reopen: bool) -> Result<()> {
        let mut before = proxy::generation();
        let mut asks = self.put_in_force(owner, None).await?;
        while let Some(manual) = asks {
            let password = self.saved_proxy_password(owner);
            tokio::pin!(password);
            let answered = tokio::time::timeout(KEYRING_ANSWERS, &mut password).await;
            let password = match answered {
                Ok(password) => password,
                Err(_) => {
                    if reopen {
                        // The end opens them again only for a later change.
                        let now = proxy::generation();
                        match self.reopen_after(owner, before).await {
                            Ok(()) => before = now,
                            Err(error) => {
                                tracing::warn!(owner, %error, "could not open the connections again");
                            }
                        }
                    }
                    password.await
                }
            };
            if let Err(error) = &password {
                tracing::warn!(owner, %error, "could not read the proxy password");
            }
            // The user may have chosen another proxy meanwhile.
            asks = self.put_in_force(owner, Some((manual, password))).await?;
        }
        if reopen {
            self.reopen_after(owner, before).await?;
        }
        Ok(())
    }

    /// Put what is stored for the app or an account in force. `known` is what
    /// the keyring said of a proxy's password. Returns the proxy whose password
    /// is still to be asked for.
    async fn put_in_force(
        &self,
        owner: i64,
        known: Option<(ManualProxy, Result<Option<String>>)>,
    ) -> Result<Option<ManualProxy>> {
        let _turn = self.proxy_choices.turn.lock().await;
        let manual = if owner == APP {
            let settings = self.network_settings().await?;
            match settings.mode {
                ProxyMode::System => {
                    proxy::set_app(AppProxy::System);
                    return Ok(None);
                }
                ProxyMode::Direct => {
                    proxy::set_app(AppProxy::Direct);
                    return Ok(None);
                }
                ProxyMode::Manual => settings.manual,
            }
        } else {
            let config = self
                .db
                .read(move |conn| repo::accounts::get_config(conn, owner))
                .await?;
            match config.map(|config| config.settings.connection.proxy) {
                // Also an account that was removed meanwhile.
                None | Some(AccountProxy::App) => {
                    proxy::set_account(owner, None);
                    return Ok(None);
                }
                Some(AccountProxy::Direct) => {
                    proxy::set_account(owner, Some(AccountOverride::Direct));
                    return Ok(None);
                }
                Some(AccountProxy::Own(manual)) => manual,
            }
        };
        let known = known.filter(|(of, _)| *of == manual);
        let answered = known.is_some();
        let password = known.and_then(|(_, password)| password.ok());
        let unknown = password.is_none() && !manual.user.trim().is_empty();
        let next = Manual::new(&manual, password.flatten());
        match (owner, unknown) {
            (APP, true) => proxy::set_app_without_password(AppProxy::Manual(next)),
            (APP, false) => proxy::set_app(AppProxy::Manual(next)),
            (_, true) => proxy::set_account_without_password(owner, next),
            (_, false) => proxy::set_account(owner, Some(AccountOverride::Own(next))),
        }
        Ok((unknown && !answered).then_some(manual))
    }

    /// Open the connections of the app or an account again if the proxies in
    /// force changed since `before`.
    async fn reopen_after(&self, owner: i64, before: u64) -> Result<()> {
        if proxy::generation() == before {
            return Ok(());
        }
        if owner != APP {
            self.reopen_connections(&[owner]).await;
            return Ok(());
        }
        let following = self
            .list_account_configs()
            .await?
            .into_iter()
            .filter(|config| config.settings.connection.proxy == AccountProxy::App)
            .map(|config| config.id)
            .collect::<Vec<_>>();
        self.reopen_connections(&following).await;
        Ok(())
    }

    /// One account's proxy choice.
    pub async fn account_network(&self, account_id: i64) -> Result<AccountNetwork> {
        let config = self.account_config(account_id).await?;
        let password_saved = matches!(config.settings.connection.proxy, AccountProxy::Own(_))
            && self.saved_proxy_password(account_id).await?.is_some();
        Ok(AccountNetwork {
            proxy: config.settings.connection.proxy,
            password_saved,
        })
    }

    /// Choose whether an account follows the app's proxy, connects without
    /// one, or has its own. Its connections open again through the new route.
    pub async fn set_account_network(
        &self,
        account_id: i64,
        proxy: AccountProxy,
        password: ProxyPassword,
    ) -> Result<()> {
        self.credentials.ask_again();
        let proxy = match proxy {
            AccountProxy::Own(manual) => AccountProxy::Own(checked_manual(manual)?),
            other => other,
        };
        let choices = self.proxy_choices.clone();
        let choice = choices.choose(Choice::Account(account_id));
        proxy::try_refused_proxies_again();
        match &proxy {
            AccountProxy::Own(manual) => {
                self.store_proxy_password(account_id, manual, password)
                    .await?;
            }
            // Its password has no use any more.
            AccountProxy::App | AccountProxy::Direct => {
                self.forget_proxy_password(account_id).await?;
            }
        }
        self.db
            .write(move |conn| {
                // Another one was chosen while the keyring asked.
                if !choices.is_latest(Choice::Account(account_id), choice) {
                    return Ok(());
                }
                let tx = conn.transaction()?;
                let mut config = repo::accounts::get_config(&tx, account_id)?
                    .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
                config.settings.connection.proxy = proxy;
                repo::accounts::set_settings(&tx, account_id, &config.settings)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        self.use_proxy(account_id, true).await
    }

    /// Hand the saved proxy settings to the connections, before the first
    /// one opens.
    pub(crate) async fn load_proxy_settings(&self) -> Result<()> {
        self.use_proxy(APP, false).await?;
        for config in self.list_account_configs().await? {
            self.use_proxy(config.id, false).await?;
        }
        Ok(())
    }

    /// Try the route an account's mail takes now: open a connection to its
    /// incoming server, through the proxy if it has one, without signing in.
    /// `account_id` names the account; without it, the first account that
    /// follows the app's proxy is tried. Fails while the proxy turns the
    /// sign-in down, or breaks it off, because the keyring can't be read.
    pub async fn check_network(&self, account_id: Option<i64>) -> Result<NetworkCheck> {
        let configs = self.list_account_configs().await?;
        let config = match account_id {
            Some(id) => configs.into_iter().find(|config| config.id == id),
            None => configs
                .into_iter()
                .find(|config| config.settings.connection.proxy == AccountProxy::App),
        };
        let Some((scheme, host, port)) = config.as_ref().and_then(incoming_server) else {
            return Ok(NetworkCheck::NoServer);
        };
        let choice = config
            .as_ref()
            .map(|config| (config.id, config.settings.connection.proxy.clone()));
        let owner = config.map_or(Owner::App, |config| config.proxy_owner());
        let connected = tokio::time::timeout(
            CHECK_TIMEOUT,
            proxy::connect_for(owner, scheme, &host, port),
        )
        .await;
        Ok(match connected {
            Ok(Ok(_stream)) => NetworkCheck::Answered(host),
            Ok(Err(error)) => {
                let message = error.to_string();
                match error
                    .into_inner()
                    .map(|inner| inner.downcast::<ProxyError>())
                {
                    Some(Ok(proxy_error)) => {
                        if matches!(
                            *proxy_error,
                            ProxyError::CredentialsNeeded { .. }
                                | ProxyError::CredentialsRejected { .. }
                                | ProxyError::Protocol { .. }
                                | ProxyError::Io { .. }
                        ) {
                            // It went without its password if the keyring is
                            // closed, which is then what to tell. Some proxies
                            // break off the connection over that.
                            self.proxy_password_readable(choice).await?;
                        }
                        NetworkCheck::Proxy(*proxy_error)
                    }
                    _ => NetworkCheck::Failed(message),
                }
            }
            Err(_) => NetworkCheck::Failed(format!("{host} didn't answer in time")),
        })
    }

    /// Stop using a removed account's proxy.
    pub(crate) fn forget_account_proxy(account_id: i64) {
        proxy::set_account(account_id, None);
    }

    /// Put the new account `to` on the proxy it was saved with, `from`'s, and
    /// keep `from`'s password for it under `to` as well, as a shared mailbox
    /// takes its Outlook account's. A password that can't be read or kept is
    /// left out, so the proxy asks for one.
    pub(crate) async fn copy_account_proxy(
        &self,
        from: i64,
        to: i64,
        choice: &AccountProxy,
    ) -> Result<()> {
        if let AccountProxy::Own(manual) = choice
            && !manual.user.trim().is_empty()
        {
            let kept = match self.saved_proxy_password(from).await {
                Ok(Some(password)) => {
                    self.store_proxy_password(to, manual, ProxyPassword::Set(password))
                        .await
                }
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            if let Err(error) = kept {
                tracing::warn!(to, %error, "could not keep the proxy password");
            }
        }
        self.use_proxy(to, false).await
    }

    /// Fails while the keyring can't give the password of the proxy that the
    /// account of `choice` goes through, or the app without one, if that takes
    /// a password.
    async fn proxy_password_readable(&self, choice: Option<(i64, AccountProxy)>) -> Result<()> {
        let (owner, manual) = match choice {
            Some((_, AccountProxy::Direct)) => return Ok(()),
            Some((account_id, AccountProxy::Own(manual))) => (account_id, manual),
            None | Some((_, AccountProxy::App)) => {
                let settings = self.network_settings().await?;
                if settings.mode != ProxyMode::Manual {
                    return Ok(());
                }
                (APP, settings.manual)
            }
        };
        if !manual.user.trim().is_empty() {
            self.saved_proxy_password(owner).await?;
        }
        Ok(())
    }

    async fn saved_proxy_password(&self, owner: i64) -> Result<Option<String>> {
        match credentials::load_async(self.credentials.clone(), owner, Slot::ProxyPassword).await {
            Ok(password) if !password.is_empty() => Ok(Some(password)),
            Ok(_) => Ok(None),
            Err(CoreError::CredentialStoreUnavailable(message)) => {
                Err(CoreError::CredentialStoreUnavailable(message))
            }
            Err(_) => Ok(None),
        }
    }

    async fn store_proxy_password(
        &self,
        owner: i64,
        manual: &ManualProxy,
        password: ProxyPassword,
    ) -> Result<()> {
        // A proxy without a user name takes no password.
        if manual.user.trim().is_empty() {
            return self.forget_proxy_password(owner).await;
        }
        match password {
            ProxyPassword::Keep => Ok(()),
            ProxyPassword::Remove => self.forget_proxy_password(owner).await,
            ProxyPassword::Set(password) if password.is_empty() => {
                self.forget_proxy_password(owner).await
            }
            ProxyPassword::Set(password) => {
                if manual.kind == ProxyKind::Socks5 && password.len() > 255 {
                    return Err(CoreError::Other(
                        "The password is longer than a SOCKS5 proxy accepts.".into(),
                    ));
                }
                credentials::store_async(
                    self.credentials.clone(),
                    owner,
                    Slot::ProxyPassword,
                    password,
                )
                .await
            }
        }
    }

    async fn forget_proxy_password(&self, owner: i64) -> Result<()> {
        match credentials::delete_async(self.credentials.clone(), owner, Slot::ProxyPassword).await
        {
            Ok(()) => Ok(()),
            Err(CoreError::CredentialStoreUnavailable(message)) => {
                Err(CoreError::CredentialStoreUnavailable(message))
            }
            // Nothing was saved.
            Err(_) => Ok(()),
        }
    }

    async fn account_config(&self, account_id: i64) -> Result<AccountConfig> {
        self.db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))
    }

    /// Close and reopen the connections of these accounts, so they take the
    /// route chosen now. HTTP clients shared between requests are built again
    /// on their next request.
    async fn reopen_connections(&self, accounts: &[i64]) {
        for &account_id in accounts {
            self.restart_actor(account_id).await;
        }
        for &account_id in accounts {
            self.cal_tasks.nudge(Some(account_id)).await;
        }
        for (account_id, handle) in self.card_handles.read().await.iter() {
            if accounts.contains(account_id) {
                handle.nudge();
            }
        }
    }
}

/// Where an account's mail comes from, as a connection opens it: the
/// scheme the system's settings know it by, the server and the port.
fn incoming_server(config: &AccountConfig) -> Option<(&'static str, String, u16)> {
    let encrypted = config.settings.connection.incoming_security == ConnectionSecurity::Tls;
    match config.mail_protocol {
        MailProtocol::Imap => Some((
            if encrypted { "imaps" } else { "imap" },
            config.incoming_host.clone(),
            config.incoming_port,
        )),
        MailProtocol::Pop3 => Some((
            if encrypted { "pop3s" } else { "pop3" },
            config.incoming_host.clone(),
            config.incoming_port,
        )),
        MailProtocol::Jmap | MailProtocol::Exchange => {
            let url = if config.mail_protocol == MailProtocol::Jmap {
                &config.jmap_url
            } else {
                &config.ews_url
            };
            let url = url::Url::parse(url).ok()?;
            Some((
                "https",
                url.host_str()?.to_owned(),
                url.port_or_known_default()?,
            ))
        }
        MailProtocol::Graph => Some(("https", "graph.microsoft.com".into(), 443)),
        MailProtocol::Gmail => Some(("https", "gmail.googleapis.com".into(), 443)),
        MailProtocol::Local => None,
    }
}

/// The settings with a manual proxy that can be used, or why not.
fn checked_settings(mut settings: ProxySettings) -> Result<ProxySettings> {
    let manual = std::mem::take(&mut settings.manual);
    settings.manual = if settings.mode == ProxyMode::Manual {
        checked_manual(manual)?
    } else {
        // Kept for later, as typed, when it's not in use.
        manual
    };
    Ok(settings)
}

fn checked_manual(mut manual: ManualProxy) -> Result<ManualProxy> {
    let host = manual.host.trim();
    // An IPv6 address may come in brackets, as in a URL.
    manual.host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
        .to_owned();
    manual.user = manual.user.trim().to_owned();
    manual.bypass = manual.bypass.trim().to_owned();
    if manual.host.is_empty() || manual.port == 0 {
        return Err(CoreError::Other(
            "Enter the proxy's server and port.".into(),
        ));
    }
    proxy::check_server_name(&manual.host).map_err(|_| {
        CoreError::Other(format!("{} isn't a server name or address.", manual.host))
    })?;
    if manual.kind == ProxyKind::Socks4a {
        return Err(CoreError::Other("Choose a SOCKS5 or HTTP proxy.".into()));
    }
    if manual.kind == ProxyKind::Socks5 && manual.user.len() > 255 {
        return Err(CoreError::Other(
            "The user name is longer than a SOCKS5 proxy accepts.".into(),
        ));
    }
    let unreadable = Bypass::unreadable(&manual.bypass);
    if !unreadable.is_empty() {
        return Err(CoreError::Other(format!(
            "{} can't be read as server names or addresses.",
            unreadable.join(", ")
        )));
    }
    Ok(manual)
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
