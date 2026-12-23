//! Per-account address book polling task for CardDAV and Outlook contacts.

use super::{
    http::{DavAuth, HttpTransport, Transport},
    sync::sync_account,
};
use crate::{
    accounts::credentials::{self, CredentialStoreHandle, Slot},
    db::{Db, repo},
    error::{CoreError, Result},
    events::EventBus,
    models::{CardDavKind, Provider},
    net::proxy::Owner,
    oauth::tokens::TokenProvider,
    waiting::large_step,
};
use tokio::sync::{mpsc, watch};

const COLLECTION_REFRESH_SECS: i64 = 6 * 60 * 60;

#[derive(Clone)]
pub struct CardDavTaskHandle {
    pub account_id: i64,
    tx: mpsc::Sender<()>,
    abort: tokio::task::AbortHandle,
    cycles: watch::Receiver<Cycles>,
}

/// How many cycles a contacts task has started, and how many it finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cycles {
    started: u64,
    finished: u64,
}

impl CardDavTaskHandle {
    pub fn nudge(&self) {
        let _ = self.tx.try_send(());
    }

    /// Nudge, and return once a cycle that started after the nudge has
    /// finished, or the task has stopped.
    pub async fn sync_now(&self) {
        let mut cycles = self.cycles.clone();
        // A cycle running now may have started before the caller asked:
        // wait for the one after it.
        let next = cycles.borrow_and_update().started + 1;
        self.nudge();
        let _ = cycles.wait_for(|cycles| cycles.finished >= next).await;
    }

    pub fn abort(&self) {
        self.abort.abort();
    }
}

pub fn spawn(
    db: Db,
    bus: EventBus,
    credentials: CredentialStoreHandle,
    tokens: TokenProvider,
    account_id: i64,
) -> CardDavTaskHandle {
    let (tx, mut rx) = mpsc::channel(1);
    let (cycles, seen) = watch::channel(Cycles::default());
    let task = tokio::spawn(async move {
        // Connection setup has just discovered collections, and persisted
        // startup configurations are immediately usable. Refresh later
        // without delaying the first contact sync behind another discovery.
        let mut last_collection_refresh_ms = crate::models::now_ms();
        loop {
            let delay = crate::sync::engine::configured_sync_interval(&db).await;
            let alive = tokio::select! { message = rx.recv() => message.is_some(), _ = tokio::time::sleep(delay) => true };
            if !alive {
                break;
            }
            while rx.try_recv().is_ok() {}
            cycles.send_modify(|cycles| cycles.started += 1);
            let refresh_collections = crate::models::now_ms() - last_collection_refresh_ms
                >= COLLECTION_REFRESH_SECS * 1_000;
            let result = large_step(run_cycle(
                &db,
                &bus,
                credentials.clone(),
                &tokens,
                account_id,
                refresh_collections,
            ))
            .await;
            if result.is_ok() && refresh_collections {
                last_collection_refresh_ms = crate::models::now_ms();
            }
            let retry = match &result {
                Err(CoreError::RateLimited { retry_after, .. }) => {
                    Some(retry_after.unwrap_or(std::time::Duration::from_secs(60)))
                }
                _ => None,
            };
            let error = result.err().map(|error| match error {
                CoreError::NeedsReauth => "needs_reauth".into(),
                other => {
                    tracing::warn!(account_id, %other, "contacts sync failed");
                    other.to_string()
                }
            });
            let updated = db
                .write(move |conn| {
                    let Some(config) = repo::carddav::get_config(conn, account_id)? else {
                        return Ok(false);
                    };
                    if !config.enabled || config.last_error == error {
                        return Ok(false);
                    }
                    repo::carddav::set_error(conn, account_id, error.as_deref())?;
                    Ok(true)
                })
                .await;
            if matches!(updated, Ok(true)) {
                bus.emit(crate::events::CoreEvent::ContactsUpdated { account_id });
            }
            cycles.send_modify(|cycles| cycles.finished += 1);
            // Coalesce any nudges during Retry-After.
            if let Some(wait) = retry {
                tokio::time::sleep(wait).await;
            }
        }
    });
    CardDavTaskHandle {
        account_id,
        tx,
        abort: task.abort_handle(),
        cycles: seen,
    }
}

/// A transport signed in for one cycle: an app password for a CardDAV
/// server, or a fresh access token for Google Contacts.
async fn sign_in(
    config: &repo::carddav::CardDavConfig,
    credentials: CredentialStoreHandle,
    tokens: &TokenProvider,
) -> Result<Box<dyn Transport>> {
    let auth = match config.kind {
        CardDavKind::Microsoft => return Err(super::err("Outlook contacts use Microsoft Graph")),
        CardDavKind::Generic => DavAuth::Basic(
            config.username.clone(),
            credentials::load_async(credentials, config.account_id, Slot::CarddavPassword).await?,
        ),
        CardDavKind::Google => DavAuth::Bearer(
            tokens
                .access_token(config.account_id, Provider::Gmail)
                .await?,
        ),
    };
    let transport = saved_transport(config, auth)?;
    // Google's refusals read the same whichever way the connection signs in.
    Ok(if super::google::is_google(&config.base_url) {
        Box::new(super::google::transport(transport))
    } else {
        Box::new(transport)
    })
}

/// Requests of a saved connection. A CardDAV server's password also goes to
/// the home set discovery found there, a Google token only to its server.
fn saved_transport(config: &repo::carddav::CardDavConfig, auth: DavAuth) -> Result<HttpTransport> {
    let owner = Owner::Account(config.account_id);
    let transport = HttpTransport::new(owner, auth, &config.base_url)?;
    Ok(match config.kind {
        CardDavKind::Generic => transport.with_home_set(&config.home_set_url),
        CardDavKind::Google | CardDavKind::Microsoft => transport,
    })
}

async fn run_cycle(
    db: &Db,
    bus: &EventBus,
    credentials: CredentialStoreHandle,
    tokens: &TokenProvider,
    account_id: i64,
    refresh_collections: bool,
) -> Result<()> {
    let config = db
        .read(move |conn| repo::carddav::get_config(conn, account_id))
        .await?;
    let Some(config) = config.filter(|config| config.enabled) else {
        return Ok(());
    };
    if config.kind == CardDavKind::Microsoft {
        return crate::graph::contacts::sync(db, bus, tokens, account_id).await;
    }
    let transport = sign_in(&config, credentials, tokens).await?;
    if refresh_collections {
        let discovered =
            super::discovery::discover_for(config.kind, transport.as_ref(), &config.base_url)
                .await?;
        let books = discovered.addressbooks;
        let refreshed = repo::carddav::CardDavConfig {
            principal_url: discovered.principal_url,
            home_set_url: discovered.home_set_url,
            last_error: None,
            ..config
        };
        db.write(move |conn| {
            let tx = conn.transaction()?;
            repo::carddav::save_discovery(&tx, &refreshed, &books)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    }
    sync_account(db, bus, transport.as_ref(), account_id)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::credentials::UnavailableCredentialStore;

    #[test]
    fn a_saved_connection_reaches_its_server_and_home_set() {
        let principal = "https://contacts.icloud.com/123/principal/";
        let transport = |kind: CardDavKind, home_set: &str| {
            let config = repo::carddav::CardDavConfig {
                account_id: 1,
                kind,
                base_url: "https://contacts.icloud.com/".into(),
                username: "me".into(),
                principal_url: Some(principal.into()),
                home_set_url: home_set.into(),
                enabled: true,
                last_error: None,
            };
            saved_transport(&config, DavAuth::Basic("me".into(), "secret".into())).unwrap()
        };
        let home_set = "https://p52-contacts.icloud.com/123/carddavhome/";
        let book = "https://p52-contacts.icloud.com/123/carddavhome/card/";
        let saved = transport(CardDavKind::Generic, home_set);
        assert!(saved.reaches(book));
        assert!(saved.reaches(principal));

        let elsewhere = "https://contacts.example.com/123/carddavhome/";
        assert!(!transport(CardDavKind::Generic, elsewhere).reaches(elsewhere));
        assert!(!transport(CardDavKind::Google, home_set).reaches(book));
    }

    fn handle() -> (CardDavTaskHandle, mpsc::Receiver<()>, watch::Sender<Cycles>) {
        let (tx, rx) = mpsc::channel(1);
        let (cycles, seen) = watch::channel(Cycles::default());
        let handle = CardDavTaskHandle {
            account_id: 1,
            tx,
            abort: tokio::spawn(async {}).abort_handle(),
            cycles: seen,
        };
        (handle, rx, cycles)
    }

    /// A cycle running as the sync is asked for may have started before the
    /// caller asked: the sync waits for the next.
    #[tokio::test]
    async fn a_sync_now_waits_for_a_cycle_that_starts_after_it() {
        let (handle, mut nudges, cycles) = handle();
        cycles.send_modify(|cycles| cycles.started += 1);
        let mut sync = std::pin::pin!(handle.sync_now());
        assert!(futures::poll!(sync.as_mut()).is_pending());
        assert!(nudges.try_recv().is_ok(), "the task is nudged");

        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(sync.as_mut()).is_pending());
        cycles.send_modify(|cycles| cycles.started += 1);
        assert!(futures::poll!(sync.as_mut()).is_pending());
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(sync.as_mut()).is_ready());
    }

    #[tokio::test]
    async fn a_sync_now_ends_when_the_task_stops() {
        let (handle, _nudges, cycles) = handle();
        let mut sync = std::pin::pin!(handle.sync_now());
        assert!(futures::poll!(sync.as_mut()).is_pending());
        drop(cycles);
        assert!(futures::poll!(sync.as_mut()).is_ready());
    }

    /// An account without an address book connection finishes its cycles at
    /// once, and each sync waits for one of them.
    #[tokio::test]
    async fn the_task_counts_the_cycles_a_sync_now_waits_for() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(UnavailableCredentialStore);
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let handle = spawn(db, EventBus::new(), credentials, tokens, 1);
        let limit = std::time::Duration::from_secs(10);
        tokio::time::timeout(limit, handle.sync_now())
            .await
            .unwrap();
        tokio::time::timeout(limit, handle.sync_now())
            .await
            .unwrap();
        assert_eq!(
            *handle.cycles.borrow(),
            Cycles {
                started: 2,
                finished: 2
            }
        );
    }
}
