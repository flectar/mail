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
    sync::pacing::SOONEST,
    sync::server_wait::{Check, ListFailures, Reasons, ServerWait, next_check, now},
    waiting::large_step,
};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

const COLLECTION_REFRESH: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// The looks at which address books there are.
#[derive(Debug, Default)]
struct Looks {
    /// When the last was, by [`now`].
    last: Option<Instant>,
    /// The last didn't say what every home set has.
    failed: Option<ListFailures>,
    /// What the user reads of that until the next look, as the address books
    /// known sync all the same.
    said: Option<String>,
}

impl Looks {
    fn due(&self) -> bool {
        let wait = self.failed.map_or(COLLECTION_REFRESH, ListFailures::wait);
        self.last
            .is_none_or(|last| now().saturating_duration_since(last) >= wait)
    }

    /// Someone asks for a check: a look that failed is repeated in it, unless
    /// that was only just.
    fn asked(&mut self) {
        let over = |last: Instant| now().saturating_duration_since(last) >= SOONEST;
        if self.failed.is_some() && self.last.is_some_and(over) {
            self.last = None;
        }
    }

    /// Keep how a look went, and whether it was whole. One that ended the
    /// cycle is repeated with the next.
    fn went(&mut self, look: &Result<bool>) {
        let (failed, said) = match look {
            Ok(true) => (None, None),
            Ok(false) => (Some(ListFailures::after(self.failed)), None),
            Err(error) if ends_cycle(error) => return,
            Err(error) => (
                Some(ListFailures::after(self.failed)),
                Some(error.to_string()),
            ),
        };
        *self = Self {
            last: Some(now()),
            failed,
            said,
        };
    }
}

/// Whether nothing else would go through either.
fn ends_cycle(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::NeedsReauth | CoreError::Offline | CoreError::RateLimited { .. }
    )
}

#[derive(Clone)]
pub struct CardDavTaskHandle {
    pub account_id: i64,
    tx: mpsc::Sender<()>,
    reasons: Reasons,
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
    /// Have a cycle run now, as someone asked for it or did something that
    /// needs it.
    pub fn nudge(&self) {
        self.reasons.note_asked();
        let _ = self.tx.try_send(());
    }

    /// As [`Self::nudge`], as the network came back or changed.
    pub fn network_back(&self) {
        self.reasons.note_return();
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
    let reasons = Reasons::default();
    let handed = reasons.clone();
    let task = crate::tasks::spawn(async move {
        // The first cycle refreshes them: the app may not run for as long as
        // a refresh takes to come due.
        let mut looks = Looks::default();
        let mut last = Instant::now();
        let mut wait = ServerWait::default();
        let mut front = crate::foreground::watch();
        loop {
            let interval = crate::sync::engine::configured_sync_interval(&db).await;
            let (at, check) =
                next_check(last, interval, wait.again_at(), *front.borrow_and_update());
            let mut check = tokio::select! {
                biased;
                nudged = rx.recv() => match nudged {
                    Some(()) => reasons.take(Check::Woken),
                    None => break,
                },
                _ = tokio::time::sleep_until(at) => check,
                Ok(()) = front.changed() => continue,
            };
            while rx.try_recv().is_ok() {
                check = reasons.take(check);
            }
            last = Instant::now();
            cycles.send_modify(|cycles| cycles.started += 1);
            if wait.sits_out(check) {
                cycles.send_modify(|cycles| cycles.finished += 1);
                continue;
            }
            if check == Check::Asked {
                looks.asked();
            }
            let result = large_step(run_cycle(
                &db,
                &bus,
                credentials.clone(),
                &tokens,
                account_id,
                &mut looks,
            ))
            .await;
            wait.tried(&result);
            let error = result.err().map(|error| match error {
                CoreError::NeedsReauth => "needs_reauth".into(),
                other => {
                    tracing::warn!(account_id, %other, "contacts sync failed");
                    other.to_string()
                }
            });
            let error = error.or_else(|| looks.said.clone());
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
        }
    });
    CardDavTaskHandle {
        account_id,
        tx,
        reasons: handed,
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
    looks: &mut Looks,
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
    sync_books(db, bus, transport.as_ref(), config, looks).await
}

/// Sync the address books, after a look at which there are when that is due.
/// Without an answer to that, those known sync all the same.
async fn sync_books(
    db: &Db,
    bus: &EventBus,
    transport: &dyn Transport,
    config: repo::carddav::CardDavConfig,
    looks: &mut Looks,
) -> Result<()> {
    let account_id = config.account_id;
    let mut look = Ok(true);
    if looks.due() {
        look = refresh_books(db, bus, transport, config).await;
        looks.went(&look);
        if look.as_ref().is_err_and(ends_cycle) {
            return look.map(|_| ());
        }
    }
    sync_account(db, bus, transport, account_id).await?;
    look.map(|_| ())
}

/// Take up the address books the server has now. One it no longer lists
/// becomes unavailable, and keeps its contacts for when it is back. Whether
/// every home set said what it has.
async fn refresh_books(
    db: &Db,
    bus: &EventBus,
    transport: &dyn Transport,
    config: repo::carddav::CardDavConfig,
) -> Result<bool> {
    let account_id = config.account_id;
    let kept = Some(config.home_set_url.as_str());
    let discovered =
        super::discovery::discover_for(config.kind, transport, &config.base_url, kept).await?;
    let (books, unread) = (discovered.addressbooks, discovered.unread);
    let whole = unread.is_empty();
    let is_own = discovered.is_own;
    let own_failed = unread.contains(&discovered.home_set_url);
    let refreshed = repo::carddav::CardDavConfig {
        principal_url: discovered.principal_url,
        home_set_url: discovered.home_set_url,
        last_error: None,
        ..config
    };
    let changed = db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let before = repo::carddav::list_addressbooks(&tx, Some(account_id))?;
            repo::carddav::save_discovery(&tx, &refreshed, &books, &unread, is_own)?;
            let changed = before != repo::carddav::list_addressbooks(&tx, Some(account_id))?;
            tx.commit()?;
            Ok(changed)
        })
        .await?;
    if changed {
        bus.emit(crate::events::CoreEvent::ContactsUpdated { account_id });
    }
    if own_failed {
        return Err(super::err("the home set did not list its address books"));
    }
    Ok(whole)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::credentials::UnavailableCredentialStore;
    use crate::carddav::http::{DavResponse, MockTransport};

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

    /// A store that knows every password.
    struct Passwords;

    impl credentials::CredentialStore for Passwords {
        fn store(&self, _: i64, _: Slot, _: &str) -> Result<()> {
            Ok(())
        }

        fn load(&self, _: i64, _: Slot) -> Result<String> {
            Ok("secret".into())
        }

        fn delete(&self, _: i64, _: Slot) -> Result<()> {
            Ok(())
        }

        fn delete_all(&self, _: i64) -> Result<()> {
            Ok(())
        }
    }

    /// The task of an account whose contacts are at `base_url`.
    async fn contacts_at(base_url: String) -> (CardDavTaskHandle, Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let config = repo::carddav::CardDavConfig {
            account_id: 1,
            kind: CardDavKind::Generic,
            home_set_url: format!("{base_url}books/"),
            base_url,
            username: "me".into(),
            principal_url: None,
            enabled: true,
            last_error: None,
        };
        db.write(move |conn| {
            crate::db::testutil::seed_account(conn);
            repo::carddav::upsert_config(conn, &config)
        })
        .await
        .unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(Passwords);
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let task = spawn(db.clone(), EventBus::new(), credentials, tokens, 1);
        (task, db, dir)
    }

    #[tokio::test]
    async fn contacts_whose_server_was_not_reached_try_again_soon() {
        let (port, in_use) = crate::net::closed_loopback_port();
        let (task, _db, _dir) = contacts_at(format!("http://127.0.0.1:{port}/")).await;
        task.sync_now().await;
        drop(in_use);
        let back = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(60), back.accept())
            .await
            .expect("the contacts try again by themselves")
            .unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn contacts_leave_a_server_that_named_a_wait_alone() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let (task, _db, _dir) = contacts_at(format!("http://{address}/")).await;
        let answers = async {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            let answer = "HTTP/1.1 429 Slow down\r\nRetry-After: 600\r\n\
                          Content-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(answer.as_bytes()).await.unwrap();
        };
        tokio::join!(task.sync_now(), answers);
        // Asked again, it ends at once and the server hears nothing.
        let limit = std::time::Duration::from_secs(10);
        tokio::time::timeout(limit, task.sync_now()).await.unwrap();
        let quiet = std::time::Duration::from_millis(200);
        assert!(tokio::time::timeout(quiet, server.accept()).await.is_err());
        task.abort();
    }

    #[tokio::test]
    async fn a_refresh_follows_the_address_books_and_is_not_needed_to_sync() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let config = repo::carddav::CardDavConfig {
            account_id: 1,
            kind: CardDavKind::Generic,
            base_url: "https://dav.test/".into(),
            username: "me".into(),
            principal_url: None,
            home_set_url: "https://dav.test/books/".into(),
            enabled: true,
            last_error: None,
        };
        let stored = config.clone();
        db.write(move |conn| {
            crate::db::testutil::seed_account(conn);
            repo::carddav::upsert_config(conn, &stored)?;
            for name in ["work", "family"] {
                let url = format!("https://dav.test/books/{name}/");
                let id = repo::carddav::upsert_addressbook(conn, 1, &url, Some(name), false)?;
                conn.execute(
                    "UPDATE carddav_addressbooks SET ctag = '1' WHERE id = ?1",
                    [id],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let answer = |status, items: &[(&str, &str)]| {
            let items: String = items
                .iter()
                .map(|(path, props)| {
                    format!(
                        "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{props}</d:prop>\
                         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    )
                })
                .collect();
            DavResponse {
                status,
                body: format!(
                    "<d:multistatus xmlns:d=\"DAV:\" xmlns:s=\"http://calendarserver.org/ns/\" \
                     xmlns:c=\"urn:ietf:params:xml:ns:carddav\">{items}</d:multistatus>"
                ),
                etag: None,
                location: None,
            }
        };
        let unchanged = || answer(207, &[("/books/work/", "<s:getctag>1</s:getctag>")]);
        let bus = EventBus::new();
        let mut told = bus.subscribe();
        let books = || async {
            db.read(|conn| repo::carddav::list_addressbooks(conn, Some(1)))
                .await
                .unwrap()
                .into_iter()
                .filter(|book| book.enabled)
                .map(|book| book.url)
                .collect::<Vec<_>>()
        };

        let mut looks = Looks::default();
        // Without the list, the books known are looked at all the same.
        let t = MockTransport::new(vec![
            answer(500, &[]),
            answer(500, &[]),
            answer(500, &[]),
            unchanged(),
            unchanged(),
        ]);
        let failed = sync_books(&db, &bus, &t, config.clone(), &mut looks).await;
        let failed = failed.unwrap_err().to_string();
        assert!(failed.contains("principal"));
        // It shows until the next look, which is with the next check.
        assert_eq!(looks.said, Some(failed));
        assert!(looks.due());
        assert!(t.responses.lock().unwrap().is_empty());
        assert_eq!(books().await.len(), 2);
        assert!(told.try_recv().is_err());

        let principal =
            "<d:current-user-principal><d:href>/me/</d:href></d:current-user-principal>";
        let home = "<c:addressbook-home-set><d:href>/books/</d:href></c:addressbook-home-set>";
        let book = "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype>";
        let t = MockTransport::new(vec![
            answer(207, &[("/", "")]),
            answer(207, &[("/", principal)]),
            answer(207, &[("/me/", home)]),
            answer(207, &[("/books/work/", book)]),
            unchanged(),
        ]);
        sync_books(&db, &bus, &t, config, &mut looks).await.unwrap();
        assert!(t.responses.lock().unwrap().is_empty());
        assert_eq!(books().await, ["https://dav.test/books/work/"]);
        assert!(told.try_recv().is_ok(), "open windows hear of it");
        assert_eq!(looks.said, None);
        assert!(!looks.due());
    }

    /// A server may name one home set for each person who shares with the
    /// user. An account set up when only the last was read gets the others.
    #[tokio::test]
    async fn a_refresh_reads_every_home_set() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let config = repo::carddav::CardDavConfig {
            account_id: 1,
            kind: CardDavKind::Generic,
            base_url: "https://dav.test/".into(),
            username: "me".into(),
            principal_url: None,
            home_set_url: "https://dav.test/card/kim/".into(),
            enabled: true,
            last_error: None,
        };
        let stored = config.clone();
        db.write(move |conn| {
            crate::db::testutil::seed_account(conn);
            repo::carddav::upsert_config(conn, &stored)?;
            for name in ["team", "old"] {
                let url = format!("https://dav.test/card/kim/{name}/");
                repo::carddav::upsert_addressbook(conn, 1, &url, Some(name), true)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let answer = |status, items: &[(&str, &str)]| {
            let items: String = items
                .iter()
                .map(|(path, props)| {
                    format!(
                        "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{props}</d:prop>\
                         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    )
                })
                .collect();
            DavResponse {
                status,
                body: format!(
                    "<d:multistatus xmlns:d=\"DAV:\" \
                     xmlns:c=\"urn:ietf:params:xml:ns:carddav\">{items}</d:multistatus>"
                ),
                etag: None,
                location: None,
            }
        };
        let principal =
            "<d:current-user-principal><d:href>/me/</d:href></d:current-user-principal>";
        let homes = "<c:addressbook-home-set><d:href>/card/me/</d:href>\
                     <d:href>/card/kim/</d:href><d:href>/card/lee/</d:href>\
                     </c:addressbook-home-set>";
        let book = "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype>";
        let found = || {
            vec![
                answer(207, &[("/", "")]),
                answer(207, &[("/", principal)]),
                answer(207, &[("/me/", homes)]),
            ]
        };
        let refresh = async |answers| {
            let t = MockTransport::new(answers);
            refresh_books(&db, &EventBus::new(), &t, config.clone())
                .await
                .unwrap();
            assert!(t.responses.lock().unwrap().is_empty());
            db.read(|conn| {
                let home = repo::carddav::get_config(conn, 1)?.unwrap().home_set_url;
                let mut books: Vec<String> = repo::carddav::list_addressbooks(conn, Some(1))?
                    .into_iter()
                    .filter(|book| book.enabled)
                    .map(|book| book.url.replace("https://dav.test/card/", ""))
                    .collect();
                books.sort();
                Ok((home, books))
            })
            .await
            .unwrap()
        };

        // One that fails keeps its books, and hides none of the others'.
        let mut answers = found();
        answers.push(answer(403, &[]));
        answers.push(answer(207, &[("/card/me/own/", book)]));
        answers.push(answer(207, &[("/card/lee/club/", book)]));
        let (home, books) = refresh(answers).await;
        assert_eq!(home, "https://dav.test/card/me/");
        assert_eq!(books, ["kim/old/", "kim/team/", "lee/club/", "me/own/"]);

        // Once all are read, the books in none of them are gone. One that two
        // list counts once.
        let mut answers = found();
        answers.push(answer(207, &[("/card/kim/team/", book)]));
        answers.push(answer(207, &[("/card/me/own/", book)]));
        answers.push(answer(
            207,
            &[("/card/kim/team", book), ("/card/lee/club/", book)],
        ));
        let (_, books) = refresh(answers).await;
        assert_eq!(books, ["kim/team/", "lee/club/", "me/own/"]);
    }

    /// A server whose principal names the home sets of Kim and of the user,
    /// with what it answers for them by path.
    struct Homes(std::sync::Mutex<std::collections::HashMap<&'static str, (u16, String)>>);

    impl Homes {
        const OWN: &'static str = "<d:owner><d:href>/me/</d:href></d:owner>";
        const KIMS: &'static str = "<d:owner><d:href>/kim/</d:href></d:owner>";

        fn new() -> Self {
            let homes = Self(std::sync::Mutex::default());
            let principal =
                "<d:current-user-principal><d:href>/me/</d:href></d:current-user-principal>";
            homes.answers("/", 207, &[("/", principal)]);
            let named = "<c:addressbook-home-set><d:href>/card/kim/</d:href>\
                         <d:href>/card/me/</d:href></c:addressbook-home-set>";
            homes.answers("/me/", 207, &[("/me/", named)]);
            homes.has("/card/kim/", Self::KIMS, &["/card/kim/team/"]);
            homes.has("/card/me/", Self::OWN, &["/card/me/own/"]);
            for book in ["/card/kim/team/", "/card/me/own/"] {
                homes.answers(book, 207, &[]);
            }
            homes
        }

        fn has(&self, home: &'static str, owner: &str, books: &[&str]) {
            let book = "<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype>";
            let mut items = vec![(home, owner)];
            items.extend(books.iter().map(|path| (*path, book)));
            self.answers(home, 207, &items);
        }

        fn answers(&self, path: &'static str, status: u16, items: &[(&str, &str)]) {
            let items: String = items
                .iter()
                .map(|(path, props)| {
                    format!(
                        "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{props}</d:prop>\
                         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
                    )
                })
                .collect();
            let body = format!(
                "<d:multistatus xmlns:d=\"DAV:\" \
                 xmlns:c=\"urn:ietf:params:xml:ns:carddav\">{items}</d:multistatus>"
            );
            self.0.lock().unwrap().insert(path, (status, body));
        }
    }

    #[async_trait::async_trait]
    impl Transport for Homes {
        fn follow_home_set(&self, _home_set_url: &str) -> Result<()> {
            Ok(())
        }

        async fn request(
            &self,
            _method: &str,
            url: &str,
            _depth: Option<&str>,
            _headers: &[(&str, &str)],
            _content_type: Option<&str>,
            _body: Option<String>,
        ) -> Result<DavResponse> {
            let url = url::Url::parse(url).unwrap();
            let answer = self.0.lock().unwrap().get(url.path()).cloned();
            match answer.unwrap_or((404, String::new())) {
                (0, _) => Err(CoreError::Offline),
                (401, _) => Err(CoreError::NeedsReauth),
                (status, body) => Ok(DavResponse {
                    status,
                    body,
                    ..DavResponse::default()
                }),
            }
        }
    }

    /// The contacts of an account that keeps the home set at `home`.
    async fn contacts_in(home: &str) -> (Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let config = repo::carddav::CardDavConfig {
            account_id: 1,
            kind: CardDavKind::Generic,
            base_url: "https://dav.test/".into(),
            username: "me".into(),
            principal_url: None,
            home_set_url: format!("https://dav.test{home}"),
            enabled: true,
            last_error: None,
        };
        db.write(move |conn| {
            crate::db::testutil::seed_account(conn);
            repo::carddav::upsert_config(conn, &config)
        })
        .await
        .unwrap();
        (db, dir)
    }

    async fn refreshed(db: &Db, server: &Homes) -> Result<()> {
        let config = db
            .read(|conn| repo::carddav::get_config(conn, 1))
            .await?
            .unwrap();
        sync_books(db, &EventBus::new(), server, config, &mut Looks::default()).await
    }

    /// The default book and the one a new contact goes to, by path.
    async fn defaults(db: &Db) -> (Option<String>, Option<String>) {
        let path = |url: String| url.replace("https://dav.test/card/", "");
        db.read(move |conn| {
            let marked = repo::carddav::list_addressbooks(conn, Some(1))?
                .into_iter()
                .find(|book| book.is_default)
                .map(|book| path(book.url));
            let used = repo::carddav::new_contact_book(conn, 1)?.map(|(_, url, _)| path(url));
            Ok((marked, used))
        })
        .await
        .unwrap()
    }

    /// An account set up while only somebody else's home set was known has
    /// its new contacts go to the user's own book once that is, unless the
    /// user chooses otherwise after.
    #[tokio::test]
    async fn new_contacts_go_to_the_users_own_book_once_it_is_known() {
        let (db, _dir) = contacts_in("/card/kim/").await;
        let theirs = || {
            db.write(|conn| {
                Ok(conn.execute_batch(
                    "UPDATE carddav_addressbooks SET is_default = 0;
                     UPDATE carddav_addressbooks SET is_default = 1 WHERE url LIKE '%/kim/%'",
                )?)
            })
        };
        db.write(|conn| {
            let url = "https://dav.test/card/kim/team/";
            repo::carddav::upsert_addressbook(conn, 1, url, None, false)
        })
        .await
        .unwrap();
        theirs().await.unwrap();
        let server = Homes::new();
        refreshed(&db, &server).await.unwrap();
        let own = Some("me/own/".to_owned());
        assert_eq!(defaults(&db).await, (own.clone(), own));

        theirs().await.unwrap();
        refreshed(&db, &server).await.unwrap();
        let team = Some("kim/team/".to_owned());
        assert_eq!(defaults(&db).await, (team.clone(), team));
    }

    /// One error hides a further home set only until the next check.
    #[tokio::test]
    async fn a_further_home_set_that_failed_once_is_looked_at_again_soon() {
        let (db, _dir) = contacts_in("/card/me/").await;
        let server = Homes::new();
        let kims = server.0.lock().unwrap()["/card/kim/"].clone();
        server.answers("/card/kim/", 503, &[]);
        let mut looks = Looks::default();
        for (count, due) in [(1, true), (2, false)] {
            let config = db
                .read(|conn| repo::carddav::get_config(conn, 1))
                .await
                .unwrap()
                .unwrap();
            sync_books(&db, &EventBus::new(), &server, config, &mut looks)
                .await
                .unwrap();
            let books = db
                .read(|conn| repo::carddav::list_addressbooks(conn, Some(1)))
                .await
                .unwrap();
            assert_eq!((books.len(), looks.due()), (count, due));
            server.0.lock().unwrap().insert("/card/kim/", kims.clone());
        }
    }

    /// A server that never says which address books it has is asked no more
    /// than once an hour in the end.
    #[tokio::test(start_paused = true)]
    async fn looks_that_fail_come_less_and_less_often() {
        let refused: fn() -> Result<bool> = || Err(super::super::err("HTTP 403"));
        for look in [refused, || Ok(false)] {
            let mut looks = Looks::default();
            let mut hours = Vec::new();
            for _ in 0..5 {
                let mut asked = 0;
                for _ in 0..60 {
                    tokio::time::advance(std::time::Duration::from_secs(60)).await;
                    if looks.due() {
                        asked += 1;
                        looks.went(&look());
                    }
                }
                hours.push(asked);
            }
            assert!((3..=8).contains(&hours[0]), "{hours:?}");
            assert!(hours[1..].iter().all(|asked| *asked <= 1), "{hours:?}");
            assert!(hours[1..].iter().sum::<i32>() >= 3, "{hours:?}");
        }
        // Someone who asks gets one all the same, unless the last was only
        // just.
        let mut looks = Looks::default();
        for _ in 0..5 {
            looks.went(&refused());
        }
        looks.asked();
        assert!(!looks.due());
        tokio::time::advance(SOONEST).await;
        assert!(!looks.due());
        looks.asked();
        assert!(looks.due());
        looks.went(&Ok(true));
        tokio::time::advance(SOONEST).await;
        looks.asked();
        assert!(!looks.due(), "it didn't fail");

        let mut looks = Looks::default();
        looks.went(&Err(CoreError::Offline));
        assert!(looks.due(), "the server wasn't reached");
        looks.went(&Ok(true));
        assert!(!looks.due());
        tokio::time::advance(COLLECTION_REFRESH).await;
        assert!(looks.due());
    }

    /// The user's own home set lists nothing for a moment.
    #[tokio::test]
    async fn an_own_book_that_is_only_unavailable_stays_the_default() {
        let (db, _dir) = contacts_in("/card/me/").await;
        let server = Homes::new();
        refreshed(&db, &server).await.unwrap();
        let own = Some("me/own/".to_owned());
        assert_eq!(defaults(&db).await, (own.clone(), own.clone()));
        server.has("/card/me/", Homes::OWN, &[]);
        refreshed(&db, &server).await.unwrap();
        assert_eq!(defaults(&db).await, (own.clone(), None));
        server.has("/card/me/", Homes::OWN, &["/card/me/own/"]);
        refreshed(&db, &server).await.unwrap();
        assert_eq!(defaults(&db).await, (own.clone(), own));
    }

    /// Kim's home set hangs or refuses: the user's contacts sync, and theirs
    /// stay as they are. Theirs is no default while the user's own fails.
    #[tokio::test]
    async fn a_further_home_set_that_fails_stops_no_contacts() {
        for status in [0, 401] {
            let (db, _dir) = contacts_in("/card/me/").await;
            let server = Homes::new();
            refreshed(&db, &server).await.unwrap();
            server.answers("/card/kim/", status, &[]);
            server.answers("/card/kim/team/", status, &[]);
            server.has("/card/me/", Homes::OWN, &["/card/me/own/", "/card/me/new/"]);
            server.answers("/card/me/new/", 207, &[]);
            let failed = refreshed(&db, &server).await.unwrap_err();
            assert!(matches!(failed, CoreError::CardDav(_)), "{failed}");
            let there = db
                .read(|conn| repo::carddav::list_addressbooks(conn, Some(1)))
                .await
                .unwrap();
            assert_eq!(there.iter().filter(|book| book.enabled).count(), 3);

            let server = Homes::new();
            server.answers("/card/me/", status, &[]);
            let found = super::super::discovery::discover(&server, "https://dav.test/")
                .await
                .unwrap();
            assert_eq!(found.home_set_url, "https://dav.test/card/me/");
            assert_eq!(found.unread, ["https://dav.test/card/me/"]);
            assert!(found.addressbooks.iter().all(|book| book.shared));
        }
    }

    fn handle() -> (CardDavTaskHandle, mpsc::Receiver<()>, watch::Sender<Cycles>) {
        let (tx, rx) = mpsc::channel(1);
        let (cycles, seen) = watch::channel(Cycles::default());
        let handle = CardDavTaskHandle {
            account_id: 1,
            tx,
            reasons: Reasons::default(),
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

    /// The network's return isn't someone who asks, and hides none who does.
    #[tokio::test]
    async fn the_network_s_return_is_not_a_check_someone_asked_for() {
        let (handle, mut nudges, _cycles) = handle();
        handle.network_back();
        assert!(nudges.try_recv().is_ok(), "the task is nudged");
        assert_eq!(handle.reasons.take(Check::Woken), Check::Returned);
        handle.network_back();
        handle.nudge();
        assert!(nudges.try_recv().is_ok(), "the task is nudged");
        assert_eq!(handle.reasons.take(Check::Woken), Check::Asked);
    }

    #[tokio::test(start_paused = true)]
    async fn the_address_books_are_looked_at_again_after_a_night() {
        let mut looks = Looks::default();
        looks.went(&Ok(true));
        assert!(!looks.due());
        crate::net::sleep_for(COLLECTION_REFRESH);
        assert!(looks.due());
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
