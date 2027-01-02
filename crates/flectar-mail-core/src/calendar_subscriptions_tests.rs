use super::*;
use crate::accounts::credentials::CredentialStore;
use crate::config::Paths;
use crate::db::testutil::calendar_conn;
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// It deletes nothing now.
    locked: AtomicBool,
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
        if self.locked.load(Ordering::SeqCst) {
            return Err(CoreError::CredentialStoreUnavailable("locked".into()));
        }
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

fn address(url: &str) -> Address {
    Address::of(url, None, false).unwrap_or_else(|error| panic!("{error}"))
}

/// Answers one request on this device with `response`, and gives the request.
async fn server(response: impl Into<Vec<u8>>) -> (Url, JoinHandle<String>) {
    let response = response.into();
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
        let _ = stream.write_all(&response).await;
        String::from_utf8(request).unwrap()
    });
    (url, request)
}

/// Answers one request after another with `responses`, and gives how many
/// came.
async fn answers(responses: [String; 2]) -> (Url, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = Url::parse(&format!("http://{address}/{SECRET}.ics")).unwrap();
    let requests = tokio::spawn(async move {
        let mut count = 0;
        for response in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(response.as_bytes()).await.unwrap();
            count += 1;
        }
        count
    });
    (url, requests)
}

fn client() -> reqwest::Client {
    crate::net::tls::client_builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// The answer to a request for `url`, whose address is on this device.
async fn answer(url: Url, version: &Version) -> Result<Answer> {
    ask(&client(), &address(url.as_str()), url, version).await
}

#[tokio::test]
async fn a_file_comes_only_when_it_changed() {
    let (url, request) = server(
        "HTTP/1.1 200 OK\r\nETag: \"two\"\r\nLast-Modified: Tue, 01 Dec 2026 08:00:00 GMT\r\n\
         Content-Length: 15\r\n\r\nBEGIN:VCALENDAR",
    )
    .await;
    let Answer::Sent(sent) = answer(url, &Version::default()).await.unwrap() else {
        panic!("no file");
    };
    assert_eq!(sent.text, "BEGIN:VCALENDAR");
    let request = request.await.unwrap().to_lowercase();
    assert!(!request.contains("if-"), "{request}");

    let (url, request) = server("HTTP/1.1 304 Not Modified\r\n\r\n").await;
    let answer = answer(url, &sent.version).await.unwrap();
    assert!(matches!(answer, Answer::Unchanged));
    let request = request.await.unwrap().to_lowercase();
    assert!(request.contains("\r\nif-none-match: \"two\"\r\n"));
    assert!(request.contains("\r\nif-modified-since: tue, 01 dec 2026 08:00:00 gmt\r\n"));
}

#[tokio::test]
async fn a_server_may_ask_for_a_password_or_to_wait() {
    let (url, _) = server("HTTP/1.1 401 Unauthorized\r\n\r\n").await;
    let refused = answer(url, &Version::default()).await.err();
    assert!(matches!(refused, Some(CoreError::NeedsReauth)));

    let (url, request) = server("HTTP/1.1 200 OK\r\n\r\nBEGIN:VCALENDAR").await;
    let login = Login {
        username: "ann".into(),
        password: SECRET.into(),
    };
    let address = Address::of(url.as_str(), Some(login), false).unwrap_or_else(|_| panic!());
    ask(&client(), &address, url, &Version::default())
        .await
        .unwrap();
    let request = request.await.unwrap();
    assert!(request.contains("Basic YW5uOnMzY3JldA=="), "{request}");

    let (url, _) = server("HTTP/1.1 503 Busy\r\nRetry-After: 7200\r\n\r\n").await;
    let busy = answer(url, &Version::default()).await.err();
    let Some(CoreError::CalendarNotSent { retry_after, .. }) = busy else {
        panic!("{busy:?}");
    };
    assert_eq!(retry_after, Some(Duration::from_secs(7_200)));
}

#[tokio::test]
async fn a_file_in_an_older_encoding_is_read() {
    for (charset, bytes) in [
        ("", b"SUMMARY:Caf\xe9"),
        ("; charset=iso-8859-7", b"SUMMARY:Caf\xdd"),
    ] {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/calendar{charset}\r\n\r\n");
        let (url, _) = server([head.as_bytes(), bytes].concat()).await;
        let Ok(Answer::Sent(sent)) = answer(url, &Version::default()).await else {
            panic!("no file");
        };
        let last = sent.text.chars().last();
        assert_eq!(last, Some(if charset.is_empty() { 'é' } else { 'έ' }));
    }
}

#[tokio::test]
async fn a_server_without_https_is_told_from_one_that_is_away() {
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = nobody.local_addr().unwrap().port();
    drop(nobody);
    let url = Url::parse(&format!("https://127.0.0.1:{port}/a.ics")).unwrap();
    for (made_secure, code) in [(false, "offline"), (true, "no_secure_connection")] {
        let mut address = address(url.as_str());
        address.made_secure = made_secure;
        let answer = ask(&client(), &address, url.clone(), &Version::default()).await;
        assert_eq!(answer.err().unwrap().code(), code);
    }
}

/// Only the server a login was entered for gets it.
#[tokio::test]
async fn a_file_is_followed_to_another_server_without_the_login() {
    let (target, second) = server(format!(
        "HTTP/1.1 200 OK\r\nETag: \"two\"\r\n\r\n{}",
        calendar("", &[])
    ))
    .await;
    let redirect = format!("HTTP/1.1 302 Found\r\nLocation: {target}#games\r\n\r\n");
    let (url, first) = server(redirect.clone()).await;
    let login = Login {
        username: "ann".into(),
        password: SECRET.into(),
    };
    let address = Address::of(url.as_str(), Some(login), false).unwrap_or_else(|_| panic!());
    let sent = fetch(&address, &version("one")).await.unwrap().unwrap();
    assert!(file::read(&sent.text).unwrap().events.is_empty());
    assert_eq!(sent.version, version("\"two\""));
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    assert!(first.contains("Basic YW5uOnMzY3JldA=="), "{first}");
    // A packed file could unpack to any size, so none is asked for.
    assert!(!first.to_lowercase().contains("accept-encoding"));
    assert!(!second.contains("Basic"), "{second}");
    assert!(second.starts_with("GET /s3cret/basic.ics?key=s3cret HTTP"));

    let (url, _) = server(redirect).await;
    let Ok(Answer::Moved { target, from }) = answer(url, &Version::default()).await else {
        panic!("no redirect");
    };
    assert_eq!(target.fragment(), None);
    assert_eq!(from, Some(IpAddr::from([127, 0, 0, 1])));
}

/// What a server doesn't send reads the same, whatever it says.
#[tokio::test]
async fn a_server_that_sends_no_calendar_is_told_from_one_that_is_away() {
    for (response, code) in [
        ("403 Forbidden\r\n\r\n", "calendar_not_sent"),
        (
            "429 Slow down\r\nRetry-After: 9\r\n\r\n",
            "calendar_not_sent",
        ),
        ("500 Internal Server Error\r\n\r\n", "calendar_not_sent"),
        ("302 Found\r\n\r\n", "calendar_not_sent"),
        (
            "302 Found\r\nLocation: http://club.example/a.ics\r\n\r\n",
            "no_secure_connection",
        ),
        ("404 Not Found\r\n\r\n", "not_a_calendar"),
    ] {
        let (url, _) = server(format!("HTTP/1.1 {response}")).await;
        let sent = fetch(&address(url.as_str()), &Version::default()).await;
        let error = sent.err().expect("an error");
        assert_eq!(error.code(), code, "{response}");
        assert_eq!(crate::caldav::task::error_text(&error), code);
    }

    // The login isn't for the server that refuses, so another won't help.
    let (other, _) = server("HTTP/1.1 401 Unauthorized\r\n\r\n").await;
    let (url, _) = server(format!("HTTP/1.1 302 Found\r\nLocation: {other}\r\n\r\n")).await;
    let sent = fetch(&address(url.as_str()), &Version::default()).await;
    assert_eq!(sent.err().expect("an error").code(), "calendar_not_sent");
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
        "HTTP/1.1 401 Unauthorized\r\n\r\n".into(),
        "HTTP/1.1 429 Slow down\r\nRetry-After: 9\r\n\r\n".into(),
        "HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\nBEGIN:VCALENDAR".into(),
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nnone\r\n".into(),
        format!("HTTP/1.1 200 OK\r\n\r\n{too_large}"),
    ] {
        let (url, _) = server(response).await;
        let answer = answer(url, &Version::default()).await;
        errors.push(answer.err().expect("an error"));
    }
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/{SECRET}", nobody.local_addr().unwrap());
    drop(nobody);
    let answer = answer(Url::parse(&url).unwrap(), &Version::default()).await;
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
    let other = add(&mut conn, "Other", &first, &version("1"), false).unwrap();
    let connection_id = add(&mut conn, " ", &first, &version("1"), false).unwrap();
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
    let connection_id = add(&mut conn, "", &says(""), &version("1"), false).unwrap();
    let due = |conn: &Connection, now| due(conn, connection_id, now, false).unwrap();
    assert_eq!(due(&conn, now_ms()), None);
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
    assert_eq!(due(&conn, later), Some(version("2")));
    // The clock was years ahead when it was read, and is right again.
    let years_ago = now_ms() - 1_000 * 24 * HOUR;
    assert_eq!(due(&conn, years_ago), Some(version("2")));
    // Nobody sees a hidden calendar.
    let calendar = repo::caldav::connection_calendars(&conn, connection_id).unwrap()[0].id;
    repo::caldav::set_calendar_enabled(&conn, calendar, false).unwrap();
    assert_eq!(due(&conn, later), None);
}

#[test]
fn a_file_that_cannot_be_read_is_asked_for_less_and_less() {
    let mut conn = calendar_conn();
    let file = file::read(&calendar("", &[])).unwrap();
    let id = add(&mut conn, "", &file, &version("1"), true).unwrap();
    let due = |conn: &Connection, returned| due(conn, id, now_ms(), returned).unwrap().is_some();
    assert!(!due(&conn, true), "it was read just now");
    let mut hours = Vec::new();
    for _ in 0..9 {
        failed(&conn, id, now_ms(), None).unwrap();
        hours.push(hours_until_next_check(&conn, id));
    }
    let expected = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 24.0, 24.0];
    for (left, expected) in hours.iter().zip(expected) {
        assert!((left - expected).abs() < 0.01, "{hours:?}");
    }
    // The network is back.
    assert!(!due(&conn, false));
    assert!(due(&conn, true));

    // Its server said how long to wait, which counts for everyone.
    failed(&conn, id, now_ms(), Some(Duration::from_secs(48 * 60 * 60))).unwrap();
    assert!((hours_until_next_check(&conn, id) - 24.0).abs() < 0.01);
    conn.execute("UPDATE calendar_subscriptions SET next_check_at = 0", [])
        .unwrap();
    assert!(!due(&conn, false) && !due(&conn, true));

    keep(&conn, id, None, &version("1")).unwrap();
    assert!((hours_until_next_check(&conn, id) - 6.0).abs() < 0.01);
    failed(&conn, id, now_ms(), None).unwrap();
    assert!((hours_until_next_check(&conn, id) - 0.25).abs() < 0.01);
}

fn game_id(conn: &Connection, summary: &str) -> i64 {
    conn.query_row(
        "SELECT id FROM calendar_events WHERE summary = ?1",
        [summary],
        |row| row.get(0),
    )
    .unwrap()
}

fn dismiss_game(conn: &Connection, event_id: i64) -> repo::event_reminders::ReminderState {
    let event = repo::calendar::get(conn, event_id).unwrap().unwrap();
    let due = event.starts_at - 1_800_000;
    let state = repo::event_reminders::ReminderState {
        event_id,
        occurrence: 0,
        account_id: THIS_DEVICE,
        due_at: due,
        ends_at: event.ends_at.unwrap(),
        shown_at: Some(due),
        next_at: None,
        dismissed_at: Some(due + 1),
        withdrawn_at: Some(due + 1),
    };
    repo::event_reminders::record(conn, &state).unwrap();
    state
}

#[test]
fn a_game_keeps_its_dismissal_as_others_with_its_uid_come_and_go() {
    let mut conn = calendar_conn();
    let uid = "team/games@league.example";
    let first = game(uid, "First");
    let last = game(uid, "Last").replace("20270601", "20270615");
    let middle = game(uid, "Middle").replace("20270601", "20270608");
    let three = file::read(&calendar("", &[first, middle.clone(), last.clone()])).unwrap();
    let two = file::read(&calendar("", &[middle, last.clone()])).unwrap();
    let one = file::read(&calendar("", &[last.replace("Last", "Final")])).unwrap();
    let id = add(&mut conn, "Games", &three, &version("1"), false).unwrap();
    set_reminders(&conn, id, true).unwrap();
    let first = game_id(&conn, "First");
    let middle = game_id(&conn, "Middle");
    let last = game_id(&conn, "Last");
    let state = dismiss_game(&conn, last);
    assert!(keep(&conn, id, Some(&two), &version("2")).unwrap());
    assert!(repo::calendar::get(&conn, first).unwrap().is_none());
    assert_eq!(game_id(&conn, "Middle"), middle);
    for (file, title) in [(&one, "Final"), (&two, "Last")] {
        assert!(keep(&conn, id, Some(file), &version(title)).unwrap());
        assert!(!keep(&conn, id, Some(file), &version(title)).unwrap());
        assert_eq!(summaries(&conn).len(), file.events.len());
        assert_eq!(game_id(&conn, title), last);
        assert_eq!(
            repo::event_reminders::get(&conn, last, 0).unwrap().as_ref(),
            Some(&state)
        );
    }
}

#[test]
fn a_single_game_can_move_but_an_unrelated_start_cannot_take_its_place() {
    let mut conn = calendar_conn();
    let uid = "games@league.example";
    let game_on = |day: &str| game(uid, day).replace("20270601", day);
    let initial = file::read(&calendar("", &[game_on("20270601")])).unwrap();
    let id = add(&mut conn, "", &initial, &version("1"), false).unwrap();
    let original = game_id(&conn, "20270601");
    let moved = file::read(&calendar("", &[game_on("20270608")])).unwrap();
    keep(&conn, id, Some(&moved), &version("2")).unwrap();
    assert_eq!(game_id(&conn, "20270608"), original);
    let others = file::read(&calendar("", &[game_on("20270601"), game_on("20270615")])).unwrap();
    keep(&conn, id, Some(&others), &version("3")).unwrap();
    assert!(repo::calendar::get(&conn, original).unwrap().is_none());
}

fn moved_occurrence() -> String {
    game("team/game", "Moved")
        .replace("20270601", "20270608")
        .replace(
            "DTSTART:",
            "SEQUENCE:1\r\nRECURRENCE-ID:20270601T180000Z\r\nDTSTART:",
        )
}

#[test]
fn a_detached_occurrence_keeps_its_dismissal_beside_a_colliding_master() {
    let mut conn = calendar_conn();
    let moved = moved_occurrence();
    let earlier = moved
        .replace("SEQUENCE:1", "SEQUENCE:0")
        .replace("Moved", "Planned");
    let only = file::read(&calendar("", std::slice::from_ref(&moved))).unwrap();
    let id = add(&mut conn, "", &only, &version("1"), false).unwrap();
    let survivor = game_id(&conn, "Moved");
    let state = dismiss_game(&conn, survivor);
    let master = |uid| game(uid, "Master").replace("DTSTART:", "SEQUENCE:2\r\nDTSTART:");
    let literal = file::read(&calendar(
        "",
        &[
            master("team/game/20270601T180000Z"),
            moved.clone(),
            earlier.clone(),
        ],
    ))
    .unwrap();
    let shared = file::read(&calendar(
        "",
        &[
            moved,
            master("team/game"),
            game("team/game", "Other").replace("20270601", "20270615"),
            earlier,
        ],
    ))
    .unwrap();
    for (next, count) in [(&literal, 2), (&shared, 3), (&only, 1)] {
        assert!(keep(&conn, id, Some(next), &version("2")).unwrap());
        assert_eq!(summaries(&conn).len(), count);
        assert_eq!(game_id(&conn, "Moved"), survivor);
        assert_eq!(
            repo::event_reminders::get(&conn, survivor, 0)
                .unwrap()
                .as_ref(),
            Some(&state)
        );
        if count > 1 {
            assert_ne!(game_id(&conn, "Master"), survivor);
        }
        assert!(!keep(&conn, id, Some(next), &version("2")).unwrap());
    }
}

#[test]
fn literal_and_generated_uids_cannot_take_each_others_reminders() {
    let literal = game("team/game/20270601T180000Z", "Literal");
    let first = game("team/game", "First");
    let second = game("team/game", "Second").replace("20270601", "20270608");
    let single = file::read(&calendar("", &[literal])).unwrap();
    let shared = file::read(&calendar("", &[first, second])).unwrap();
    let detached = file::read(&calendar("", &[moved_occurrence()])).unwrap();
    for (before, after, old, new) in [
        (&detached, &single, "Moved", "Literal"),
        (&single, &detached, "Literal", "Moved"),
        (&single, &shared, "Literal", "First"),
        (&shared, &single, "First", "Literal"),
    ] {
        for legacy in [false, true] {
            let mut conn = calendar_conn();
            let id = add(&mut conn, "", before, &version("1"), false).unwrap();
            if legacy {
                conn.execute("UPDATE calendar_events SET caldav_href = ical_uid", [])
                    .unwrap();
            }
            let previous = game_id(&conn, old);
            dismiss_game(&conn, previous);
            assert!(keep(&conn, id, Some(after), &version("2")).unwrap());
            let next = game_id(&conn, new);
            assert_ne!(next, previous);
            assert!(
                repo::event_reminders::get(&conn, next, 0)
                    .unwrap()
                    .is_none()
            );
            assert!(repo::calendar::get(&conn, previous).unwrap().is_none());
            assert!(!keep(&conn, id, Some(after), &version("2")).unwrap());
        }
    }
}

#[test]
fn a_literal_uid_can_coexist_with_the_game_whose_uid_it_resembles() {
    let literal = game("team/game/20270601T180000Z", "Literal");
    let first = game("team/game", "First");
    let second = game("team/game", "Second").replace("20270601", "20270608");
    let shared = file::read(&calendar("", &[first.clone(), second.clone()])).unwrap();
    for mut games in [
        vec![literal.clone(), first.clone()],
        vec![first.clone(), literal.clone()],
    ] {
        let mut conn = calendar_conn();
        let id = add(&mut conn, "", &shared, &version("1"), false).unwrap();
        let survivor = game_id(&conn, "First");
        let state = dismiss_game(&conn, survivor);
        let pair = file::read(&calendar("", &games)).unwrap();
        games.push(second.clone());
        let all = file::read(&calendar("", &games)).unwrap();
        for (next, count) in [(&pair, 2), (&all, 3), (&shared, 2)] {
            assert!(keep(&conn, id, Some(next), &version("2")).unwrap());
            assert_eq!(summaries(&conn).len(), count);
            assert_eq!(game_id(&conn, "First"), survivor);
            assert_eq!(
                repo::event_reminders::get(&conn, survivor, 0)
                    .unwrap()
                    .as_ref(),
                Some(&state)
            );
            if count == 3 {
                assert_ne!(game_id(&conn, "Literal"), survivor);
            }
            assert!(!keep(&conn, id, Some(next), &version("2")).unwrap());
        }
    }
}

#[test]
fn a_series_keeps_its_changed_occurrence_when_a_game_joins_it() {
    let mut conn = calendar_conn();
    let uid = "games@league.example";
    let series = game(uid, "Practice").replace("DTSTART:", "RRULE:FREQ=WEEKLY\r\nDTSTART:");
    let changed = game(uid, "Later")
        .replace("20270601", "20270608")
        .replace("DTSTART:", "RECURRENCE-ID:20270608T180000Z\r\nDTSTART:");
    let one = file::read(&calendar("", &[series.clone(), changed.clone()])).unwrap();
    let id = add(&mut conn, "", &one, &version("1"), false).unwrap();
    let practice = game_id(&conn, "Practice");
    let other = game(uid, "Game").replace("20270601", "20270602");
    let both = file::read(&calendar("", &[other, series, changed])).unwrap();
    for file in [&both, &one] {
        assert!(keep(&conn, id, Some(file), &version("2")).unwrap());
        let row = repo::calendar::sync_row_for(&conn, practice)
            .unwrap()
            .unwrap();
        let events = crate::calendar::parse_ics(&row.ical_raw.unwrap());
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| event.uid == row.ical_uid));
        assert!(events[1].recurrence_id_ms.is_some());
    }
}

/// Give the rows the address that they had before they got keys.
fn as_stored_before(conn: &Connection) {
    conn.execute("UPDATE calendar_events SET caldav_href = ical_uid", [])
        .unwrap();
}

#[test]
fn an_event_with_two_uids_leaves_the_others_alone() {
    let mut conn = calendar_conn();
    // Its second UID is that of another game.
    let odd = game("odd@league.example\r\nUID:cup@league.example", "Odd");
    let file = file::read(&calendar("", &[odd, game("cup@league.example", "Cup")])).unwrap();
    let id = add(&mut conn, "", &file, &version("1"), false).unwrap();
    let both = [game_id(&conn, "Odd"), game_id(&conn, "Cup")];
    for refresh in ["2", "3"] {
        assert!(!keep(&conn, id, Some(&file), &version(refresh)).unwrap());
        assert_eq!(summaries(&conn).len(), 2);
        assert_eq!([game_id(&conn, "Odd"), game_id(&conn, "Cup")], both);
    }
}

#[test]
fn a_row_stored_before_keeps_its_dismissal_while_its_text_stays() {
    let literal = game("team/game/20270601T180000Z", "Game");
    let first = game("team/game", "Game");
    let second = game("team/game", "Second").replace("20270601", "20270608");
    let detached = moved_occurrence().replace("Moved", "Game");
    for games in [vec![literal], vec![first, second], vec![detached]] {
        let mut conn = calendar_conn();
        let file = file::read(&calendar("", &games)).unwrap();
        let id = add(&mut conn, "", &file, &version("1"), false).unwrap();
        as_stored_before(&conn);
        let row = game_id(&conn, "Game");
        let state = dismiss_game(&conn, row);
        for refresh in ["2", "3"] {
            assert!(!keep(&conn, id, Some(&file), &version(refresh)).unwrap());
            assert_eq!(game_id(&conn, "Game"), row);
            let kept = repo::event_reminders::get(&conn, row, 0).unwrap();
            assert_eq!(kept.as_ref(), Some(&state));
        }
    }
}

#[test]
fn a_game_stored_before_keeps_its_dismissal_when_another_joins_it() {
    let mut conn = calendar_conn();
    let uid = "games@league.example";
    let first = game(uid, "First");
    let second = game(uid, "Second").replace("20270601", "20270608");
    let one = file::read(&calendar("", std::slice::from_ref(&first))).unwrap();
    let two = file::read(&calendar("", &[second, first])).unwrap();
    let id = add(&mut conn, "", &one, &version("1"), false).unwrap();
    as_stored_before(&conn);
    let row = game_id(&conn, "First");
    let state = dismiss_game(&conn, row);
    assert!(keep(&conn, id, Some(&two), &version("2")).unwrap());
    assert_eq!(summaries(&conn).len(), 2);
    assert_eq!(game_id(&conn, "First"), row);
    let kept = repo::event_reminders::get(&conn, row, 0).unwrap();
    assert_eq!(kept.as_ref(), Some(&state));
}

#[test]
fn two_rows_stored_before_can_come_to_one_event() {
    let mut conn = calendar_conn();
    let first = game("team/game", "Game");
    let alike = game("team/game/20270601T180000Z", "Game");
    let second = game("team/game", "Second").replace("20270601", "20270608");
    let old = file::read(&calendar("", &[first.clone(), alike])).unwrap();
    let new = file::read(&calendar("", &[first, second])).unwrap();
    let id = add(&mut conn, "", &old, &version("1"), false).unwrap();
    as_stored_before(&conn);
    for (refresh, changes) in [("2", true), ("3", false)] {
        assert_eq!(
            keep(&conn, id, Some(&new), &version(refresh)).unwrap(),
            changes
        );
        let shown: Vec<String> = summaries(&conn).into_iter().map(|(_, name)| name).collect();
        assert_eq!(shown, ["Game", "Second"]);
    }
}

fn in_zone(event: &str, zone: &str) -> String {
    ["DTSTART", "DTEND", "RECURRENCE-ID"]
        .iter()
        .fold(event.to_owned(), |event, name| {
            event.replace(&format!("{name}:"), &format!("{name};TZID={zone}:"))
        })
        .replace("0000Z\r\nDTEND", "0000\r\nDTEND")
        .replace("0000Z\r\nSUMMARY", "0000\r\nSUMMARY")
        .replace("0000Z\r\nDTSTART", "0000\r\nDTSTART")
}

/// Give the rows the keys that they had before those named a time zone.
fn without_zones(conn: &Connection) {
    for zone in ["Europe/Madrid", "America/New_York"] {
        conn.execute(
            "UPDATE calendar_events SET caldav_href = replace(caldav_href, char(10) || ?1, '')",
            [zone],
        )
        .unwrap();
    }
}

#[test]
fn games_at_one_hour_in_two_time_zones_are_two() {
    let uid = "games@league.example";
    let whole = [
        in_zone(&game(uid, "Madrid"), "Europe/Madrid"),
        in_zone(&game(uid, "New York"), "America/New_York"),
    ];
    let lone = [
        ("Madrid", "Europe/Madrid"),
        ("New York", "America/New_York"),
    ]
    .map(|(name, zone)| in_zone(&moved_occurrence().replace("Moved", name), zone));
    for [madrid, york] in [whole, lone] {
        let read = |games: &[&String]| {
            let games: Vec<String> = games.iter().copied().cloned().collect();
            file::read(&calendar("", &games)).unwrap()
        };
        let both = read(&[&madrid, &york]);
        let starts: Vec<i64> = both.events.iter().map(|(e, _)| e.starts_at_ms).collect();
        assert_eq!(starts[1] - starts[0], 6 * HOUR);
        let turned = read(&[&york, &madrid]);
        for (here, name) in [(&madrid, "Madrid"), (&york, "New York")] {
            for before in [false, true] {
                let mut conn = calendar_conn();
                let alone = read(&[here]);
                let id = add(&mut conn, "", &alone, &version("1"), false).unwrap();
                if before {
                    without_zones(&conn);
                }
                let row = game_id(&conn, name);
                let state = dismiss_game(&conn, row);
                // The same file changes nothing, and the other game joins,
                // trades places and leaves.
                for (next, count) in [(&alone, 1), (&both, 2), (&turned, 2), (&alone, 1)] {
                    keep(&conn, id, Some(next), &version("2")).unwrap();
                    assert_eq!(summaries(&conn).len(), count);
                    assert_eq!(game_id(&conn, name), row);
                    let kept = repo::event_reminders::get(&conn, row, 0).unwrap();
                    assert_eq!(kept.as_ref(), Some(&state));
                    assert!(!keep(&conn, id, Some(next), &version("2")).unwrap());
                }
            }
        }
    }
}

#[test]
fn games_that_shared_a_uid_before_keys_named_a_time_zone_keep_their_dismissals() {
    let uid = "games@league.example";
    let first = in_zone(&game(uid, "First"), "Europe/Madrid");
    let second = first
        .replace("First", "Second")
        .replace("20270601", "20270608");
    let away = in_zone(&game(uid, "Away"), "America/New_York");
    let old = file::read(&calendar("", &[first.clone(), second.clone()])).unwrap();
    let new = file::read(&calendar("", &[away, second, first])).unwrap();
    let mut conn = calendar_conn();
    let id = add(&mut conn, "", &old, &version("1"), false).unwrap();
    without_zones(&conn);
    let rows = ["First", "Second"].map(|name| (name, game_id(&conn, name)));
    let states = rows.map(|(_, row)| dismiss_game(&conn, row));
    assert!(!keep(&conn, id, Some(&old), &version("2")).unwrap());
    assert!(keep(&conn, id, Some(&new), &version("3")).unwrap());
    assert_eq!(summaries(&conn).len(), 3);
    for ((name, row), state) in rows.into_iter().zip(states) {
        assert_eq!(game_id(&conn, name), row);
        let kept = repo::event_reminders::get(&conn, row, 0).unwrap();
        assert_eq!(kept.as_ref(), Some(&state));
    }
    let away = game_id(&conn, "Away");
    let none = repo::event_reminders::get(&conn, away, 0).unwrap();
    assert!(none.is_none());
}

#[test]
fn reminders_in_a_file_show_once_turned_on() {
    let mut conn = calendar_conn();
    let file = file::read(&calendar("", &[game("cup@league.example", "Cup")])).unwrap();
    let connection_id = add(&mut conn, "", &file, &version("1"), false).unwrap();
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

/// An address of a server that isn't there.
fn unreachable(name: &str) -> Address {
    address(&format!("https://127.0.0.1:1/{SECRET}/{name}.ics"))
}

fn cup() -> Published {
    Published {
        text: calendar("", &[game("cup@league.example", "Cup")]),
        version: version("1"),
    }
}

/// Where the credential store has the subscription's address.
async fn slot_of(core: &Core, subscription: &CalendarSubscription) -> (i64, Slot) {
    let id = subscription.connection_id;
    let slot = core.calendar_db.read(move |conn| slot(conn, id)).await;
    (THIS_DEVICE, slot.unwrap())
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
    for name in ["first", "second"] {
        core.keep_subscription(unreachable(name), String::new(), cup())
            .await
            .unwrap();
    }
    let subscriptions = core.calendar_subscriptions().await.unwrap();
    let [first, second] = &subscriptions[..] else {
        panic!("{subscriptions:?}");
    };
    let first_slot = slot_of(&core, first).await;
    let second_slot = slot_of(&core, second).await;
    let kept = || passwords.kept.lock().unwrap().clone();
    assert_eq!(kept()[&first_slot], unreachable("first").secret());
    assert!(
        core.cal_tasks.is_running(THIS_DEVICE).await,
        "the files are read again"
    );
    let again = unreachable("second").secret();
    let twice = core
        .subscribe_to_calendar(&again, None, String::new(), false)
        .await;
    assert!(matches!(twice, Err(CoreError::AlreadySubscribed)));

    // A refresh asks at once, and what goes wrong doesn't tell the address.
    core.refresh_calendars().await.unwrap();
    let failed = core.calendar_subscriptions().await.unwrap();
    assert_eq!(failed[0].last_error.as_deref(), Some("offline"));
    assert!(!format!("{failed:?}").contains(SECRET));
    assert!(!written(dir.path()));

    core.remove_calendar_connection(first.connection_id)
        .await
        .unwrap();
    assert!(!kept().contains_key(&first_slot));
    assert!(kept().contains_key(&second_slot));
    // A locked keyring stops nothing: what is left there goes next time.
    passwords.locked.store(true, Ordering::SeqCst);
    assert!(core.delete_all_local_data().await.unwrap().is_some());
    assert!(core.calendar_subscriptions().await.unwrap().is_empty());
    assert!(kept().contains_key(&second_slot));
    passwords.locked.store(false, Ordering::SeqCst);
    assert!(core.finish_removals().await.unwrap().is_none());
    assert!(!kept().contains_key(&second_slot));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_without_its_address_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let passwords = Arc::new(Passwords::default());
    let core = core(dir.path(), &passwords).await;
    core.keep_subscription(unreachable("cup"), String::new(), cup())
        .await
        .unwrap();
    passwords.kept.lock().unwrap().clear();
    core.refresh_calendars().await.unwrap();
    let subscriptions = core.calendar_subscriptions().await.unwrap();
    let error = subscriptions[0].last_error.as_deref();
    assert_eq!(error, Some("no_stored_address"));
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
        .keep_subscription(unreachable("cup"), String::new(), cup())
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

/// A calendar in a restored backup has the number of its connection, which
/// another subscription may have had since.
#[tokio::test]
async fn a_number_that_comes_again_finds_no_address_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let passwords = Arc::new(Passwords::default());
    let core = core(dir.path(), &passwords).await;
    let mut seen = Vec::new();
    for name in ["first", "second"] {
        core.keep_subscription(unreachable(name), String::new(), cup())
            .await
            .unwrap();
        let subscription = core.calendar_subscriptions().await.unwrap().remove(0);
        let id = subscription.connection_id;
        seen.push((id, slot_of(&core, &subscription).await));
        core.remove_calendar_connection(id).await.unwrap();
        // The backup counts on from where it was.
        core.calendar_db
            .write(|conn| Ok(conn.execute("DELETE FROM sqlite_sequence", [])?))
            .await
            .unwrap();
    }
    assert_eq!(seen[0].0, seen[1].0);
    assert_ne!(seen[0].1, seen[1].1);
    // A login that was taken while the subscription went is not kept.
    let (_, gone) = seen[1].1;
    core.store_address(gone, &unreachable("second"))
        .await
        .unwrap();
    assert!(passwords.kept.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn another_login_is_kept_once_the_server_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let passwords = Arc::new(Passwords::default());
    let core = core(dir.path(), &passwords).await;
    let login = |password: &str| Login {
        username: "ann".into(),
        password: password.into(),
    };
    let refuses = "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n".to_owned();
    let takes = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}",
        calendar("", &[game("cup@league.example", "Cup, moved")])
    );
    let (url, requests) = answers([refuses, takes]).await;
    let old = Address::of(url.as_str(), Some(login("old")), false).unwrap_or_else(|_| panic!());
    core.keep_subscription(old, String::new(), cup())
        .await
        .unwrap();
    let subscription = core.calendar_subscriptions().await.unwrap().remove(0);
    let (id, slot) = (
        subscription.connection_id,
        slot_of(&core, &subscription).await,
    );
    let kept = || passwords.kept.lock().unwrap()[&slot].clone();
    core.calendar_db
        .write(move |conn| repo::caldav::set_connection_error(conn, id, Some("needs_reauth")))
        .await
        .unwrap();

    let refused = core.sign_in_to_subscription(id, login("wrong")).await;
    assert!(matches!(refused, Err(CoreError::NeedsReauth)));
    assert!(kept().contains("ann:old@"));
    core.sign_in_to_subscription(id, login("new"))
        .await
        .unwrap();
    assert!(kept().contains("ann:new@"));
    assert_eq!(requests.await.unwrap(), 2);
    let subscription = core.calendar_subscriptions().await.unwrap().remove(0);
    assert_eq!(subscription.last_error, None);
    let events = core
        .calendar_db
        .read(|conn| Ok(summaries(conn)))
        .await
        .unwrap();
    assert_eq!(events[0].1, "Cup, moved");
}
