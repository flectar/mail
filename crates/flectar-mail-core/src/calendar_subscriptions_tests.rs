use super::*;
use crate::accounts::credentials::CredentialStore;
use crate::config::Paths;
use crate::db::testutil::calendar_conn;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// What only someone who was given the address knows.
const SECRET: &str = "s3cret";
const HOUR: i64 = 60 * 60 * 1_000;

/// Passwords in memory, or a store that takes none.
#[derive(Default)]
struct Passwords {
    kept: Mutex<HashMap<(i64, Slot), String>>,
    broken: bool,
}

impl CredentialStore for Passwords {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
        if self.broken {
            return Err(CoreError::Auth("locked".into()));
        }
        let mut kept = self.kept.lock().unwrap();
        kept.insert((account_id, slot), secret.into());
        Ok(())
    }

    fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
        let kept = self.kept.lock().unwrap();
        kept.get(&(account_id, slot))
            .cloned()
            .ok_or_else(|| CoreError::Auth("no stored credential".into()))
    }

    fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
        self.kept.lock().unwrap().remove(&(account_id, slot));
        Ok(())
    }

    /// As the system's store, which can't list what it has.
    fn delete_all(&self, _account_id: i64) -> Result<()> {
        Ok(())
    }
}

fn game(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261101T080000Z\r\n\
         DTSTART:20270601T180000Z\r\nDTEND:20270601T200000Z\r\nSUMMARY:{summary}\r\n\
         BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT30M\r\nDESCRIPTION:{summary}\r\n\
         END:VALARM\r\nEND:VEVENT\r\n"
    )
}

fn calendar(refresh: &str, events: &[String]) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
         X-WR-CALNAME:Home games\r\n{refresh}{}END:VCALENDAR\r\n",
        events.concat()
    )
}

fn version(etag: &str) -> Version {
    Version {
        etag: Some(etag.into()),
        last_modified: None,
    }
}

fn summaries(conn: &Connection) -> Vec<(Option<i64>, String)> {
    conn.prepare("SELECT calendar_id, summary FROM calendar_events ORDER BY calendar_id, summary")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// How long the subscription's file is left from now, in hours.
fn hours_until_next_check(conn: &Connection, connection_id: i64) -> f64 {
    let at: i64 = conn
        .query_row(
            "SELECT next_check_at FROM calendar_subscriptions WHERE connection_id = ?1",
            [connection_id],
            |row| row.get(0),
        )
        .unwrap();
    (at - now_ms()) as f64 / HOUR as f64
}

#[test]
fn webcal_is_another_name_for_https() {
    let https = "https://league.example/s3cret/basic.ics";
    for typed in [
        https,
        "  webcal://league.example/s3cret/basic.ics\n",
        "WebCal://league.example/s3cret/basic.ics",
        "league.example/s3cret/basic.ics",
    ] {
        assert_eq!(published_at(typed).unwrap().as_str(), https, "{typed}");
    }
    for refused in [
        "http://league.example/s3cret",
        "webcal://192.168.1.1/s3cret",
        "webcal://league.example:80/s3cret",
        "file:///s3cret",
        "https://s3cret@league.example/",
        "https://league.example:s3cret/",
        "",
    ] {
        let error = published_at(refused).unwrap_err();
        assert!(!format!("{error} {error:?}").contains(SECRET), "{error:?}");
    }
}

/// Answers one request on this device with `response`, and gives the request.
async fn server(response: String) -> (Url, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = Url::parse(&format!("http://{address}/{SECRET}/basic.ics?key={SECRET}")).unwrap();
    let request = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        // The app hangs up on a file that is too large.
        let _ = stream.write_all(response.as_bytes()).await;
        String::from_utf8(request).unwrap()
    });
    (url, request)
}

fn client() -> reqwest::Client {
    crate::net::tls::client_builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_file_comes_only_when_it_changed() {
    let (url, request) = server(
        "HTTP/1.1 200 OK\r\nETag: \"two\"\r\nLast-Modified: Tue, 01 Dec 2026 08:00:00 GMT\r\n\
         Content-Length: 15\r\n\r\nBEGIN:VCALENDAR"
            .into(),
    )
    .await;
    let Answer::Sent(sent) = ask(&client(), url, &Version::default()).await.unwrap() else {
        panic!("no file");
    };
    assert_eq!(sent.text, "BEGIN:VCALENDAR");
    let request = request.await.unwrap().to_lowercase();
    assert!(!request.contains("if-"), "{request}");

    let (url, request) = server("HTTP/1.1 304 Not Modified\r\n\r\n".into()).await;
    let answer = ask(&client(), url, &sent.version).await.unwrap();
    assert!(matches!(answer, Answer::Unchanged));
    let request = request.await.unwrap().to_lowercase();
    assert!(request.contains("\r\nif-none-match: \"two\"\r\n"));
    assert!(request.contains("\r\nif-modified-since: tue, 01 dec 2026 08:00:00 gmt\r\n"));
}

#[tokio::test]
async fn a_redirect_leads_to_https_only() {
    let to = |target: &str| format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\n\r\n");
    let (url, _) = server(to("https://cdn.example/basic.ics")).await;
    let answer = ask(&client(), url, &Version::default()).await.unwrap();
    assert!(matches!(answer, Answer::Moved(target) if target.host_str() == Some("cdn.example")));
    for target in ["http://cdn.example/", "https://10.0.0.1/", "/elsewhere"] {
        let (url, _) = server(to(target)).await;
        assert!(
            ask(&client(), url, &Version::default()).await.is_err(),
            "{target}"
        );
    }
}

/// An error reaches the log and the interface, and whoever reads the address
/// there can read the calendar.
#[tokio::test]
async fn no_error_repeats_the_address() {
    let too_large = "x".repeat(MAX_FILE_BYTES + 1);
    let mut errors = Vec::new();
    for response in [
        String::new(),
        "HTTP/1.1 404 Not Found\r\n\r\n".into(),
        "HTTP/1.1 500 Internal Server Error\r\n\r\n".into(),
        "HTTP/1.1 302 Found\r\n\r\n".into(),
        format!("HTTP/1.1 302 Found\r\nLocation: http://league.example/{SECRET}\r\n\r\n"),
        format!("HTTP/1.1 302 Found\r\nLocation: https://127.0.0.1/{SECRET}\r\n\r\n"),
        "HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\nBEGIN:VCALENDAR".into(),
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nnone\r\n".into(),
        format!("HTTP/1.1 200 OK\r\n\r\n{too_large}"),
    ] {
        let (url, _) = server(response).await;
        let answer = ask(&client(), url, &Version::default()).await;
        errors.push(answer.err().expect("an error"));
    }
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/{SECRET}", nobody.local_addr().unwrap());
    drop(nobody);
    let answer = ask(&client(), Url::parse(&url).unwrap(), &Version::default()).await;
    errors.push(answer.err().expect("an error"));
    for error in &errors {
        let said = format!("{error} {error:?}");
        for part in [SECRET, "127.0.0.1", "league.example", "basic.ics"] {
            assert!(!said.contains(part), "{said}");
        }
    }
    assert!(matches!(errors[1], CoreError::NotACalendar));
    assert_eq!(errors[8].to_string(), "the calendar is too large");
    assert!(matches!(errors[9], CoreError::Offline));
}

#[test]
fn a_calendar_follows_its_file() {
    let mut conn = calendar_conn();
    // An event of the user's own, and one of another subscription, that have
    // the UID of an event in the file.
    let own = repo::calendar::insert_local(
        &conn,
        THIS_DEVICE,
        None,
        "final@league.example",
        "Final, bring snacks",
        None,
        None,
        None,
        None,
        "",
        &[],
        1_000,
        2_000,
        false,
    )
    .unwrap();
    let file = |events: &[String]| file::read(&calendar("", events)).unwrap();
    let first = file(&[
        game("final@league.example", "Final"),
        game("cup@league.example", "Cup"),
    ]);
    let other = add(&mut conn, "Other", &first, &version("1")).unwrap();
    let connection_id = add(&mut conn, " ", &first, &version("1")).unwrap();
    let calendars = repo::caldav::list_calendars(&conn, Some(THIS_DEVICE)).unwrap();
    let ids: HashMap<i64, i64> = calendars
        .iter()
        .map(|calendar| (calendar.connection_id, calendar.id))
        .collect();
    assert!(calendars.iter().all(|calendar| calendar.read_only));
    let names: Vec<_> = list(&conn)
        .unwrap()
        .into_iter()
        .map(|subscription| subscription.name.unwrap())
        .collect();
    assert_eq!(names, ["Other", "Home games"]);

    let same = keep(&conn, connection_id, Some(&first), &version("2")).unwrap();
    assert!(!same, "nothing in the file changed");
    let next = file(&[game("final@league.example", "Final, moved")]);
    assert!(keep(&conn, connection_id, Some(&next), &version("3")).unwrap());
    assert!(!keep(&conn, connection_id, None, &version("3")).unwrap());

    let (theirs, ours) = (Some(ids[&other]), Some(ids[&connection_id]));
    assert_eq!(
        summaries(&conn),
        [
            (None, "Final, bring snacks".to_owned()),
            (theirs, "Cup".to_owned()),
            (theirs, "Final".to_owned()),
            (ours, "Final, moved".to_owned()),
        ]
    );
    assert!(repo::calendar::get(&conn, own).unwrap().unwrap().is_local);

    // Removed while its file came.
    repo::caldav::remove_connection(&conn, connection_id).unwrap();
    assert!(!keep(&conn, connection_id, Some(&first), &version("4")).unwrap());
    assert_eq!(summaries(&conn).len(), 3);
}

#[test]
fn a_file_is_asked_for_as_often_as_it_says() {
    let mut conn = calendar_conn();
    let says = |refresh: &str| file::read(&calendar(refresh, &[])).unwrap();
    let connection_id = add(&mut conn, "", &says(""), &version("1")).unwrap();
    assert_eq!(due(&conn, connection_id, now_ms()).unwrap(), None);
    let mut hours = vec![hours_until_next_check(&conn, connection_id)];
    for refresh in [
        "REFRESH-INTERVAL;VALUE=DURATION:P1D\r\n",
        "REFRESH-INTERVAL;VALUE=DURATION:PT1S\r\n",
        "REFRESH-INTERVAL;VALUE=DURATION:P900D\r\n",
        "REFRESH-INTERVAL;VALUE=DURATION:-PT1H\r\n",
    ] {
        keep(&conn, connection_id, Some(&says(refresh)), &version("2")).unwrap();
        hours.push(hours_until_next_check(&conn, connection_id));
    }
    // A file that didn't change keeps what it said.
    keep(&conn, connection_id, None, &version("2")).unwrap();
    hours.push(hours_until_next_check(&conn, connection_id));
    for (left, expected) in hours.iter().zip([6.0, 24.0, 0.25, 7.0 * 24.0, 0.25, 0.25]) {
        assert!((left - expected).abs() < 0.01, "{hours:?}");
    }

    let later = now_ms() + HOUR;
    assert_eq!(
        due(&conn, connection_id, later).unwrap(),
        Some(version("2"))
    );
    // Nobody sees a hidden calendar.
    let calendar = repo::caldav::connection_calendars(&conn, connection_id).unwrap()[0].id;
    repo::caldav::set_calendar_enabled(&conn, calendar, false).unwrap();
    assert_eq!(due(&conn, connection_id, later).unwrap(), None);
}

#[test]
fn reminders_in_a_file_show_once_turned_on() {
    let mut conn = calendar_conn();
    let file = file::read(&calendar("", &[game("cup@league.example", "Cup")])).unwrap();
    let connection_id = add(&mut conn, "", &file, &version("1")).unwrap();
    let event: i64 = conn
        .query_row("SELECT id FROM calendar_events", [], |row| row.get(0))
        .unwrap();
    let alarms = |conn: &Connection| {
        let sources = repo::event_reminders::sources(conn, &[event]).unwrap();
        let raw = sources[&event].raw.as_ref();
        raw.map_or(0, |raw| raw.matches("BEGIN:VALARM").count())
    };
    assert_eq!(alarms(&conn), 0);
    set_reminders(&conn, connection_id, true).unwrap();
    assert_eq!(alarms(&conn), 1);
    assert!(list(&conn).unwrap()[0].reminders);
    set_reminders(&conn, connection_id, false).unwrap();
    assert_eq!(alarms(&conn), 0);
    assert!(set_reminders(&conn, connection_id + 1, true).is_err());
}

async fn core(root: &std::path::Path, passwords: &Arc<Passwords>) -> Core {
    let paths = Paths::for_tests(root);
    paths.ensure().unwrap();
    Core::start_mail_ui_with_credentials(paths, passwords.clone())
        .await
        .unwrap()
}

/// An address on this device, which no request goes to.
fn unreachable() -> Url {
    Url::parse(&format!("https://127.0.0.1/{SECRET}/basic.ics")).unwrap()
}

fn cup() -> Published {
    Published {
        text: calendar("", &[game("cup@league.example", "Cup")]),
        version: version("1"),
    }
}

/// Whether a file under `folder` has the secret in it.
fn written(folder: &std::path::Path) -> bool {
    std::fs::read_dir(folder).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            return written(&path);
        }
        let bytes = std::fs::read(&path).unwrap();
        bytes
            .windows(SECRET.len())
            .any(|part| part == SECRET.as_bytes())
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_address_stays_in_the_credential_store_and_goes_with_the_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let passwords = Arc::new(Passwords::default());
    let core = core(dir.path(), &passwords).await;
    for _ in 0..2 {
        core.keep_subscription(unreachable(), String::new(), cup())
            .await
            .unwrap();
    }
    let subscriptions = core.calendar_subscriptions().await.unwrap();
    let [first, second] = &subscriptions[..] else {
        panic!("{subscriptions:?}");
    };
    let slot =
        |of: &CalendarSubscription| (THIS_DEVICE, Slot::CalendarSubscription(of.connection_id));
    let kept = || passwords.kept.lock().unwrap().clone();
    assert_eq!(kept()[&slot(first)], unreachable().as_str());

    // A refresh asks at once, and what goes wrong doesn't tell the address.
    core.refresh_calendars().await.unwrap();
    let failed = core.calendar_subscriptions().await.unwrap();
    let error = failed[0].last_error.clone().expect("an error");
    assert!(error.contains("isn't on the public internet"), "{error}");
    assert!(!format!("{failed:?}").contains(SECRET));
    assert!(!written(dir.path()));

    core.remove_calendar_connection(first.connection_id)
        .await
        .unwrap();
    assert!(!kept().contains_key(&slot(first)));
    assert!(kept().contains_key(&slot(second)));
    core.delete_all_local_data().await.unwrap();
    assert!(!kept().contains_key(&slot(second)));
    assert!(core.calendar_subscriptions().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_subscription_whose_address_cannot_be_kept_goes_again() {
    let dir = tempfile::tempdir().unwrap();
    let passwords = Arc::new(Passwords {
        broken: true,
        ..Passwords::default()
    });
    let core = core(dir.path(), &passwords).await;
    let kept = core
        .keep_subscription(unreachable(), String::new(), cup())
        .await;
    assert!(kept.is_err());
    assert!(core.calendar_subscriptions().await.unwrap().is_empty());
    let events = core
        .calendar_db
        .read(|conn| Ok(summaries(conn)))
        .await
        .unwrap();
    assert!(events.is_empty());
}
