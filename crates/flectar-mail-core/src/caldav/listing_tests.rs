//! Checks of a connection's calendars against a server scripted by address.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::caldav::http::DavResponse;
use crate::caldav::route::PendingPush;
use crate::caldav::sync::{Synced, sync_connection};
use crate::db::repo::caldav::{connection_calendars, list_calendars, upsert_calendar};
use crate::db::repo::sender_identities::OwnAddresses;
use crate::models::CalendarConnectionKind;

const MINUTE: i64 = 60_000;
const PRINCIPAL: &str = "/principal/";
const HOME: &str = "/home/";

/// A server with a principal, a home set and calendars in it, each with one
/// event.
#[derive(Default)]
pub(crate) struct Server {
    /// The paths of the calendars it has, and their names.
    calendars: Mutex<Vec<(String, String)>>,
    /// The home sets its principal names, only [`HOME`] while empty.
    homes: Mutex<Vec<&'static str>>,
    /// The principals its home sets name as their owners, by home set.
    owners: Mutex<HashMap<&'static str, &'static str>>,
    /// What it answers instead to a PROPFIND, by path. A calendar that isn't
    /// found has no events either.
    instead: Mutex<HashMap<String, (u16, String)>>,
    /// Properties its list leaves out.
    unlisted: Mutex<Vec<&'static str>>,
    /// Properties it doesn't have at all.
    unknown: Mutex<Vec<&'static str>>,
    seen: Mutex<Vec<String>>,
    /// What someone changed in its events, a text and what it is now.
    rewritten: Mutex<Option<(&'static str, &'static str)>>,
    /// How often someone did, which their version goes by.
    rewrites: Mutex<u32>,
    /// What was PUT.
    pub(crate) puts: Mutex<Vec<String>>,
    /// How long it takes over each answer, where it is served.
    pub(crate) takes: Mutex<std::time::Duration>,
    /// It asks everyone to wait for this many seconds, where it is served.
    pub(crate) asks_to_wait: Mutex<Option<u64>>,
    /// What it answers to every change, when it takes none.
    pub(crate) refuses: Mutex<Option<(u16, &'static str)>>,
    /// It holds back its answers to this method, where it is served, until a
    /// test ends that.
    pub(crate) holds: Mutex<Option<&'static str>>,
    /// Its next answer to this method is lost, where it is served.
    pub(crate) loses: Mutex<Option<&'static str>>,
    /// Someone deleted the events of all its calendars.
    pub(crate) emptied: Mutex<bool>,
    /// What it answers instead to a GET, as a network in between may.
    pub(crate) reads: Mutex<Option<(u16, &'static str)>>,
}

impl Server {
    pub(crate) fn with(calendars: &[&str]) -> Self {
        let server = Self::default();
        calendars.iter().for_each(|name| server.add(name));
        server
    }

    pub(crate) fn add(&self, name: &str) {
        self.calendars
            .lock()
            .unwrap()
            .push((format!("{HOME}{name}/"), name.to_owned()));
    }

    pub(crate) fn remove(&self, name: &str) {
        self.calendars
            .lock()
            .unwrap()
            .retain(|(_, there)| there != name);
    }

    /// Its calendar `name` moves to the address `to`.
    pub(crate) fn moves(&self, name: &str, to: &str) {
        let mut calendars = self.calendars.lock().unwrap();
        let calendar = calendars.iter_mut().find(|(_, there)| there == name);
        calendar.unwrap().0 = format!("{HOME}{to}/");
    }

    pub(crate) fn answer_instead(&self, path: &str, status: u16, body: &str) {
        self.instead
            .lock()
            .unwrap()
            .insert(path.to_owned(), (status, body.to_owned()));
    }

    pub(crate) fn answer_again(&self) {
        self.instead.lock().unwrap().clear();
    }

    /// The requests since the last look, as method and path.
    pub(crate) fn seen(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    /// Its lists leave out the property `tag`.
    pub(crate) fn leaves_out(&self, tag: &'static str) {
        self.unlisted.lock().unwrap().push(tag);
    }

    /// Someone changes `from` to `to` in the events of all its calendars,
    /// which every check looks through from then on.
    pub(crate) fn rewrite(&self, from: &'static str, to: &'static str) {
        *self.rewritten.lock().unwrap() = Some((from, to));
        *self.rewrites.lock().unwrap() += 1;
        self.unknown.lock().unwrap().extend(["ctag", "token"]);
    }

    /// How many requests came since the last look.
    pub(crate) fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn homes(&self) -> Vec<&'static str> {
        let homes = self.homes.lock().unwrap();
        if homes.is_empty() {
            vec![HOME]
        } else {
            homes.clone()
        }
    }

    /// Its principal names the home sets `homes`.
    fn names_homes(&self, homes: &[&'static str]) {
        *self.homes.lock().unwrap() = homes.to_vec();
    }

    /// The calendar `name` in the home set `home`.
    fn add_in(&self, home: &str, name: &str) {
        self.calendars
            .lock()
            .unwrap()
            .push((format!("{home}{name}/"), name.to_owned()));
    }

    /// The home set's list.
    fn list(&self) -> String {
        self.list_of(HOME)
    }

    fn list_of(&self, home: &str) -> String {
        let calendars = self.calendars.lock().unwrap();
        let entries: String = calendars
            .iter()
            .filter(|(path, _)| path.starts_with(home))
            .map(|(path, name)| self.calendar(path, name, true))
            .collect();
        let owner = self.owners.lock().unwrap().get(home).map(|owner| {
            format!("</d:resourcetype><d:owner><d:href>{owner}</d:href></d:owner><d:resourcetype>")
        });
        multistatus(&format!(
            "{}{entries}",
            collection(home, &owner.unwrap_or_default())
        ))
    }

    fn calendar(&self, path: &str, name: &str, listed: bool) -> String {
        let left_out = |tag: &str| {
            self.unknown.lock().unwrap().contains(&tag)
                || (listed && self.unlisted.lock().unwrap().contains(&tag))
        };
        let since = if *self.emptied.lock().unwrap() {
            "-emptied"
        } else {
            ""
        };
        let props: String = [
            ("ctag", format!("<cs:getctag>c-{name}{since}</cs:getctag>")),
            (
                "token",
                format!("<d:sync-token>t-{name}{since}</d:sync-token>"),
            ),
            (
                "rights",
                "<d:current-user-privilege-set><d:privilege><d:read/></d:privilege>\
                 <d:privilege><d:write/></d:privilege></d:current-user-privilege-set>"
                    .to_owned(),
            ),
            (
                "owner",
                format!("<d:owner><d:href>{PRINCIPAL}</d:href></d:owner>"),
            ),
        ]
        .into_iter()
        .filter(|(tag, _)| !left_out(tag))
        .map(|(_, prop)| prop)
        .collect();
        collection(
            path,
            &format!(
                "<c:calendar/></d:resourcetype><d:displayname>{name}</d:displayname>{props}<d:resourcetype>"
            ),
        )
    }

    /// Its answer. It takes a change only over the version that `over`
    /// names, the If-Match of the request.
    pub(crate) fn answer(
        &self,
        method: &str,
        path: &str,
        over: Option<&str>,
        body: &str,
    ) -> (u16, String) {
        self.seen.lock().unwrap().push(format!("{method} {path}"));
        if method == "PROPFIND" {
            if let Some(instead) = self.instead.lock().unwrap().get(path) {
                return instead.clone();
            }
            if path == PRINCIPAL {
                return (207, multistatus(&homes(&self.homes())));
            }
            if self.homes().contains(&path) {
                return (207, self.list_of(path));
            }
        }
        let calendars = self.calendars.lock().unwrap().clone();
        let Some((calendar, name)) = calendars
            .iter()
            .find(|(calendar, _)| path.starts_with(calendar.as_str()))
        else {
            return (404, String::new());
        };
        let rewritten = *self.rewritten.lock().unwrap();
        let version = 1 + *self.rewrites.lock().unwrap();
        let event = |data: &str| {
            multistatus(&format!(
                "<d:response><d:href>{calendar}a.ics</d:href><d:propstat><d:prop>\
                 <d:getetag>\"{version}\"</d:getetag>{data}</d:prop>\
                 <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
            ))
        };
        let emptied = *self.emptied.lock().unwrap();
        let text = || {
            let text = ics(&format!("{name}@server"));
            match rewritten {
                Some((from, to)) => text.replace(from, to),
                None => text,
            }
        };
        match method {
            "PROPFIND" => (207, multistatus(&self.calendar(calendar, name, false))),
            "GET" if let Some((status, body)) = *self.reads.lock().unwrap() => {
                (status, body.to_owned())
            }
            "GET" if !emptied => (200, text()),
            "PUT" | "DELETE" if emptied => (404, String::new()),
            "REPORT" if emptied && body.contains("sync-collection") => (
                207,
                multistatus(&format!(
                    "<d:response><d:href>{calendar}a.ics</d:href>\
                     <d:status>HTTP/1.1 404 Not Found</d:status></d:response>\
                     <d:sync-token>t-{name}-emptied</d:sync-token>"
                )),
            ),
            "REPORT" if emptied => (207, multistatus("")),
            "REPORT" if body.contains("calendar-multiget") => (
                207,
                event(&format!("<c:calendar-data>{}</c:calendar-data>", text())),
            ),
            "REPORT" => (207, event("")),
            "PUT" | "DELETE" => {
                if let Some((status, body)) = *self.refuses.lock().unwrap() {
                    return (status, body.to_owned());
                }
                if over.is_some_and(|over| over != format!("\"{version}\"")) {
                    return (412, String::new());
                }
                if method == "PUT" {
                    self.puts.lock().unwrap().push(body.to_owned());
                }
                let instead = self.instead.lock().unwrap();
                let away = instead
                    .get(calendar)
                    .is_some_and(|(status, _)| *status == 404);
                (if away { 404 } else { 204 }, String::new())
            }
            _ => (200, String::new()),
        }
    }
}

fn ics(uid: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:From the server\r\n\
         DTSTART:20270801T090000Z\r\nDTEND:20270801T100000Z\r\nRRULE:FREQ=DAILY;COUNT=5\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn multistatus(responses: &str) -> String {
    format!(
        "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\" \
         xmlns:cs=\"http://calendarserver.org/ns/\">{responses}</d:multistatus>"
    )
}

/// A collection whose resourcetype goes on with `more`.
fn collection(path: &str, more: &str) -> String {
    format!(
        "<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/>\
         {more}</d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

/// The answer at `path` that names the principal.
fn signed_in(path: &str) -> String {
    format!(
        "<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:current-user-principal>\
         <d:href>{PRINCIPAL}</d:href></d:current-user-principal></d:prop>\
         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

fn homes(paths: &[&str]) -> String {
    let hrefs: String = paths
        .iter()
        .map(|path| format!("<d:href>{path}</d:href>"))
        .collect();
    format!(
        "<d:response><d:href>{PRINCIPAL}</d:href><d:propstat><d:prop>\
         <c:calendar-home-set>{hrefs}</c:calendar-home-set></d:prop>\
         <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    )
}

#[async_trait::async_trait]
impl Transport for Server {
    fn follow_home_set(&self, _home_set_url: &str) -> Result<()> {
        Ok(())
    }

    async fn request(
        &self,
        method: &str,
        url: &str,
        _depth: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<DavResponse> {
        let url = url::Url::parse(url).unwrap();
        let path = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
        let over = extra
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("if-match"))
            .map(|(_, version)| *version);
        let (status, body) = self.answer(method, &path, over, &body.unwrap_or_default());
        match status {
            401 => Err(CoreError::NeedsReauth),
            0 => Err(CoreError::Offline),
            status => Ok(DavResponse {
                status,
                body,
                ..DavResponse::default()
            }),
        }
    }
}

/// Makes `known` look as it will `ms` later.
pub(crate) fn later(known: &mut Known, ms: i64) {
    known.missing.values_mut().for_each(|at| *at -= ms);
    if let Some(last) = &mut known.last {
        last.at -= ms;
    }
    if let Some(last) = &mut known.last_of_all {
        last.at -= ms;
    }
    if let Some((at, _)) = &mut known.unnamed {
        *at -= ms;
    }
}

/// An account whose connection, 1, keeps the home set at `base`.
pub(crate) async fn connected(db: &Db, base: &str) {
    let base = base.trim_end_matches('/').to_owned();
    db.write(move |conn| {
        repo::caldav::insert_connection(
            conn,
            &ConnectionConfig {
                id: 0,
                account_id: 1,
                kind: CalendarConnectionKind::Generic,
                base_url: format!("{base}/"),
                username: "me".into(),
                principal_url: Some(format!("{base}{PRINCIPAL}")),
                home_set_url: Some(format!("{base}{HOME}")),
                enabled: true,
                last_error: None,
            },
        )
    })
    .await
    .unwrap();
}

struct Device {
    db: Db,
    bus: EventBus,
    known: Known,
    metered: bool,
    further: bool,
    background: bool,
    _dir: tempfile::TempDir,
}

impl Device {
    /// One that synced the calendars of `server` before.
    async fn synced(server: &Server) -> Self {
        let mut device = Self::new().await;
        assert_eq!(device.check(server).await.calendar_error, None);
        server.seen();
        device
    }

    /// One with a connection that had no check yet.
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("t.db")).unwrap();
        connected(&db, "https://dav.example.com").await;
        Self {
            db,
            bus: EventBus::new(),
            known: Known::default(),
            metered: false,
            further: false,
            background: false,
            _dir: dir,
        }
    }

    async fn try_check(&mut self, server: &Server) -> Result<Synced> {
        let pushes: Vec<PendingPush> = self
            .db
            .read(|conn| crate::caldav::route::pending(conn, 1, &[], &OwnAddresses::default()))
            .await
            .unwrap()
            .pushes
            .into_values()
            .flatten()
            .collect();
        let check = ListCheck {
            known: &mut self.known,
            metered: self.metered,
            further: self.further,
            background: self.background,
        };
        sync_connection(
            &self.db,
            &self.bus,
            server,
            1,
            1,
            "me@test.dev",
            &pushes,
            Some(check),
        )
        .await
    }

    async fn check(&mut self, server: &Server) -> Synced {
        self.try_check(server).await.unwrap()
    }

    async fn check_later(&mut self, server: &Server, minutes: i64) -> Synced {
        later(&mut self.known, minutes * MINUTE);
        self.check(server).await
    }

    async fn calendars(&self) -> Vec<Calendar> {
        let mut calendars = self
            .db
            .read(|conn| connection_calendars(conn, 1))
            .await
            .unwrap();
        calendars.sort_by_key(|calendar| calendar.id);
        calendars
    }

    async fn names(&self) -> Vec<String> {
        self.calendars()
            .await
            .into_iter()
            .map(|calendar| calendar.display_name.unwrap_or_default())
            .collect()
    }

    /// The name of the calendar new events go to.
    async fn default(&self) -> Option<String> {
        self.db
            .read(|conn| repo::caldav::default_calendar(conn, 1))
            .await
            .unwrap()
            .and_then(|calendar| calendar.display_name)
    }

    /// The path of the home set the connection keeps.
    async fn kept(&self) -> String {
        self.db
            .read(|conn| repo::caldav::get_connection(conn, 1))
            .await
            .unwrap()
            .and_then(|connection| connection.home_set_url)
            .unwrap()
            .replace("https://dav.example.com", "")
    }

    async fn colors(&self) -> Vec<String> {
        self.calendars()
            .await
            .into_iter()
            .map(|calendar| calendar.color.unwrap_or_default())
            .collect()
    }

    async fn run(&self, sql: &'static str) {
        self.db
            .write(move |conn| Ok(conn.execute_batch(sql)?))
            .await
            .unwrap();
    }

    /// The events by UID, whether each is only here, and its title.
    async fn events(&self) -> Vec<(String, bool, String)> {
        self.db
            .read(|conn| {
                Ok(conn
                    .prepare(
                        "SELECT ical_uid, calendar_id IS NULL AND is_local = 1, summary
                         FROM calendar_events WHERE deleted = 0 ORDER BY ical_uid",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_new_calendar_shows_with_its_events_at_the_check_that_finds_it() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    let mut told = device.bus.subscribe();
    server.add("family");

    let synced = device.check(&server).await;

    assert!(synced.changed);
    assert_eq!(device.names().await, ["work", "family"]);
    let family = &device.calendars().await[1];
    assert!(family.enabled && !family.read_only && !family.shared_in);
    assert_eq!(device.events().await.len(), 2);
    assert!(matches!(
        told.try_recv(),
        Ok(CoreEvent::CalendarUpdated { account_id: 1 })
    ));
    // The list said how each calendar stands: only the new one was read.
    assert_eq!(
        server.seen(),
        [
            "PROPFIND /home/",
            "REPORT /home/family/",
            "REPORT /home/family/"
        ]
    );
    // Nothing changed since.
    assert!(!device.check(&server).await.changed);
    assert_eq!(server.seen(), ["PROPFIND /home/"]);
    assert!(told.try_recv().is_err());
}

#[tokio::test]
async fn windows_hear_of_a_new_calendar_though_the_check_fails_after() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    let mut told = device.bus.subscribe();
    server.add("family");
    server.unlisted.lock().unwrap().push("ctag");
    server.answer_instead("/home/family/", 0, "");
    server.answer_instead("/home/work/", 0, "");
    assert!(matches!(
        device.try_check(&server).await,
        Err(CoreError::Offline)
    ));
    assert_eq!(device.names().await, ["work", "family"]);
    assert!(told.try_recv().is_ok());
}

#[tokio::test]
async fn a_deleted_calendar_goes_at_a_second_check_without_an_error() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendars SET is_default = (display_name = 'family')")
        .await;
    server.remove("family");

    for minutes in [0, 5, 4] {
        let synced = device.check_later(&server, minutes).await;
        assert_eq!(synced.calendar_error, None);
        assert_eq!(device.names().await, ["work", "family"]);
    }
    let mut told = device.bus.subscribe();
    let synced = device.check_later(&server, 2).await;
    assert!(synced.changed && synced.calendar_error.is_none());
    assert_eq!(device.names().await, ["work"]);
    assert!(told.try_recv().is_ok());
    // New events have a calendar to go to.
    assert!(device.calendars().await[0].is_default);
    assert_eq!(device.events().await.len(), 1);
}

/// The first color a calendar had stayed for good (#602).
#[tokio::test]
async fn a_color_changed_on_the_server_is_taken_over() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendars SET enabled = 0 WHERE display_name = 'family'")
        .await;
    let colored = |answer: String, color: &str| {
        answer.replace(
            "</d:displayname>",
            &format!("</d:displayname><a:calendar-color>{color}</a:calendar-color>"),
        )
    };
    let mut told = device.bus.subscribe();
    for (there, here) in [("#3478F6FF", "#3478f6"), ("#E87924", "#e87924")] {
        server.answer_instead(HOME, 207, &colored(server.list(), there));
        device.check(&server).await;
        assert!(told.try_recv().is_ok());
        assert_eq!(device.colors().await, [here, here]);
    }
    // One chosen here that the server couldn't keep stays.
    device
        .run("UPDATE calendars SET own_color = '#112233' WHERE display_name = 'work'")
        .await;
    server.answer_instead(HOME, 207, &colored(server.list(), "#26a269"));
    device.check(&server).await;
    assert_eq!(device.colors().await, ["#112233", "#26a269"]);
    // A calendar that is in no list says its color itself.
    device
        .run(
            "UPDATE calendar_connections SET principal_url = NULL, home_set_url = NULL;
             UPDATE calendars SET enabled = 1",
        )
        .await;
    let itself = multistatus(&server.calendar("/home/family/", "family", false));
    server.answer_instead("/home/family/", 207, &colored(itself, "#8b5cf6"));
    assert!(device.check(&server).await.changed);
    assert_eq!(device.colors().await, ["#112233", "#8b5cf6"]);
}

#[tokio::test]
async fn a_calendar_lost_for_a_moment_keeps_what_was_chosen_for_it() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device
        .run(
            "UPDATE calendars SET color = '#112233', enabled = 0, is_default = 0
             WHERE display_name = 'family'",
        )
        .await;
    let before = device.calendars().await;
    server.remove("family");
    device.check(&server).await;
    server.add("family");
    device.check_later(&server, 20).await;
    // Missing again later is found for the first time.
    server.remove("family");
    device.check_later(&server, 20).await;
    let after = device.calendars().await;
    assert_eq!(after.len(), 2);
    assert_eq!(after[1].id, before[1].id);
    assert_eq!(after[1].color.as_deref(), Some("#112233"));
    assert!(!after[1].enabled);
    // It is hidden, and goes all the same once it stays away.
    device.check_later(&server, 20).await;
    assert_eq!(device.names().await, ["work"]);
}

#[tokio::test]
async fn an_answer_that_is_no_whole_list_removes_nothing() {
    let whole = Server::with(&["work"]).list();
    let cut = whole.replace("</d:multistatus>", "");
    let failed = |status: &str| {
        whole.replace(
            "</d:multistatus>",
            &format!(
                "<d:response><d:href>/home/other/</d:href>\
                 <d:status>HTTP/1.1 {status}</d:status></d:response></d:multistatus>"
            ),
        )
    };
    let without_home = whole.replace(&collection(HOME, ""), "");
    assert_ne!(whole, without_home);
    let sign_in = "<html><body><form>Sign in</form></body></html>";
    for (case, status, body) in [
        ("an error", 500, String::new()),
        ("not allowed", 403, String::new()),
        ("moved", 404, String::new()),
        ("moved for good", 410, String::new()),
        ("a sign-in page", 200, sign_in.to_owned()),
        ("a sign-in page as a list", 207, sign_in.to_owned()),
        ("half a list", 207, cut),
        ("too much to list", 207, failed("507 Insufficient Storage")),
        (
            "an entry that failed",
            207,
            failed("503 Service Unavailable"),
        ),
        ("no home set in it", 207, without_home),
        ("an empty list", 207, multistatus(&collection(HOME, ""))),
        ("nothing", 207, multistatus("")),
        ("an unreachable list", 0, String::new()),
    ] {
        let server = Server::with(&["work", "family"]);
        let mut device = Device::synced(&server).await;
        server.remove("family");
        server.answer_instead(HOME, status, &body);
        for _ in 0..3 {
            let synced = device.check_later(&server, 90).await;
            assert_eq!(
                synced.calendar_error.as_deref(),
                Some("family: caldav error: calendar-query: HTTP 404"),
                "{case}"
            );
        }
        assert_eq!(device.names().await, ["work", "family"], "{case}");
        assert_eq!(device.events().await.len(), 2, "{case}");
    }
}

#[tokio::test]
async fn a_calendar_goes_only_when_its_own_address_says_so() {
    for (status, error) in [
        (403, Some("family: caldav error: calendar-query: HTTP 404")),
        (503, Some("family: caldav error: calendar-query: HTTP 404")),
        (401, None),
    ] {
        let server = Server::with(&["work", "family"]);
        let mut device = Device::synced(&server).await;
        server.remove("family");
        server.answer_instead("/home/family/", status, "");
        for _ in 0..3 {
            later(&mut device.known, 20 * MINUTE);
            match device.try_check(&server).await {
                Ok(synced) => assert_eq!(synced.calendar_error.as_deref(), error),
                Err(error) => assert!(matches!(error, CoreError::NeedsReauth) && status == 401),
            }
        }
        assert_eq!(device.names().await, ["work", "family"], "{status}");
    }
    // Still there, though the list doesn't have it.
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    server.answer_instead(HOME, 207, &Server::with(&["work"]).list());
    for _ in 0..3 {
        assert_eq!(device.check_later(&server, 20).await.calendar_error, None);
    }
    assert_eq!(device.names().await, ["work", "family"]);
}

#[tokio::test]
async fn a_refused_sign_in_removes_nothing() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    server.answer_instead(HOME, 401, "");
    assert!(matches!(
        device.try_check(&server).await,
        Err(CoreError::NeedsReauth)
    ));
    assert_eq!(device.names().await, ["work", "family"]);
}

#[tokio::test]
async fn the_last_calendar_stays_with_its_error() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    server.remove("work");
    for _ in 0..3 {
        let synced = device.check_later(&server, 20).await;
        assert!(synced.calendar_error.unwrap().contains("HTTP 404"));
    }
    assert_eq!(device.names().await, ["work"]);
}

#[tokio::test]
async fn unsent_changes_outlive_their_calendar() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device
        .run(
            "UPDATE calendar_events SET summary = 'Mine', dirty = 1
             WHERE ical_uid = 'family@server';
             INSERT INTO calendar_events
                 (account_id, ical_uid, summary, starts_at, calendar_id, dirty, is_local)
             SELECT 1, 'new', 'New', 1000, id, 1, 1 FROM calendars WHERE display_name = 'family';
             INSERT INTO calendar_events
                 (account_id, ical_uid, summary, starts_at, calendar_id, caldav_href, deleted)
             SELECT 1, 'deleted', 'Deleted', 1000, id, '/home/family/d.ics', 1
             FROM calendars WHERE display_name = 'family';
             INSERT INTO calendar_events (account_id, ical_uid, summary, starts_at, is_local)
             VALUES (1, 'here', 'Only here', 1000, 1);",
        )
        .await;
    server.remove("family");
    device.check(&server).await;
    // Nothing went up to a calendar that may be back, where the deletion
    // would have counted as done.
    assert!(
        server
            .seen()
            .iter()
            .all(|request| request.starts_with("PROPFIND"))
    );
    let waiting = device
        .db
        .read(|conn| repo::calendar::dirty_rows(conn, 1))
        .await
        .unwrap();
    assert_eq!(waiting.len(), 3);

    device.check_later(&server, 20).await;

    let only_here = |uid: &str, title: &str| (uid.to_owned(), true, title.to_owned());
    assert_eq!(
        device.events().await,
        [
            only_here("family@server", "Mine"),
            only_here("here", "Only here"),
            only_here("new", "New"),
            (
                "work@server".to_owned(),
                false,
                "From the server".to_owned()
            ),
        ]
    );
    // They don't turn up in another calendar.
    server.seen();
    device.check(&server).await;
    assert_eq!(server.seen(), ["PROPFIND /home/"]);

    // Back after all, it brings the server's copy, and the change stays.
    server.add("family");
    device.check(&server).await;
    let mut titles: Vec<(bool, String)> = device
        .events()
        .await
        .into_iter()
        .filter(|(uid, ..)| uid.starts_with("family@server"))
        .map(|(_, here, title)| (here, title))
        .collect();
    titles.sort();
    let theirs = "From the server".to_owned();
    let mine = "Mine (conflict copy)".to_owned();
    assert_eq!(titles, [(false, theirs), (true, mine)]);
}

/// An event kept as its calendar went is like any other that only this
/// device has: no edit of it goes to another calendar.
#[tokio::test]
async fn an_event_that_outlived_its_calendar_stays_on_this_device() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device
        .run(
            "UPDATE calendar_events SET summary = 'Mine', dirty = 1
             WHERE ical_uid = 'family@server';
             INSERT INTO calendar_events
                 (account_id, ical_uid, summary, starts_at, calendar_id, dirty, is_local)
             SELECT 1, 'new', 'New', 1000, id, 1, 1 FROM calendars WHERE display_name = 'family';",
        )
        .await;
    server.remove("family");
    device.check(&server).await;
    device.check_later(&server, 20).await;
    let accounts: Vec<i64> = device
        .db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT account_id FROM calendar_events WHERE calendar_id IS NULL")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(accounts, [0, 0], "as one made without an account");

    // Edited once more, with a calendar left that new events go to.
    assert!(device.default().await.is_some());
    device
        .run("UPDATE calendar_events SET dirty = 1 WHERE calendar_id IS NULL")
        .await;
    server.seen();
    device.check(&server).await;
    assert_eq!(server.seen(), ["PROPFIND /home/"]);

    // The calendar is back, and its event doesn't pass for the edited one.
    server.add("family");
    device.check(&server).await;
    let titles: Vec<String> = device
        .events()
        .await
        .into_iter()
        .map(|(_, _, title)| title)
        .collect();
    assert!(titles.contains(&"Mine (conflict copy)".to_owned()));
    assert!(!titles.contains(&"Mine".to_owned()));
}

/// Nothing goes up while the server finds nothing at all, as during an
/// update: it would take a deletion as done.
#[tokio::test]
async fn a_deletion_waits_while_nothing_is_found() {
    for one_calendar in [false, true] {
        let server = Server::with(&["work"]);
        let mut device = Device::synced(&server).await;
        if one_calendar {
            device
                .run("UPDATE calendar_connections SET principal_url = NULL")
                .await;
        }
        device.run("UPDATE calendar_events SET deleted = 1").await;
        server.remove("work");
        server.answer_instead(HOME, 404, "");
        for _ in 0..3 {
            let synced = device.check_later(&server, 20).await;
            assert!(synced.calendar_error.unwrap().contains("HTTP 404"));
        }
        assert!(
            !server
                .seen()
                .iter()
                .any(|request| request.starts_with("DELETE"))
        );
        server.answer_again();
        server.add("work");
        device.check(&server).await;
        let deletion = "DELETE /home/work/a.ics".to_owned();
        assert!(server.seen().contains(&deletion), "{one_calendar}");
    }
}

/// The list may have a calendar that isn't found itself.
#[tokio::test]
async fn a_deletion_waits_while_a_listed_calendar_is_not_found() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device.run("UPDATE calendar_events SET deleted = 1").await;
    server.answer_instead("/home/work/", 404, "");
    let deletion = "DELETE /home/work/a.ics".to_owned();
    for _ in 0..2 {
        let synced = device.check(&server).await;
        assert!(synced.calendar_error.unwrap().contains("HTTP 404"));
        assert!(server.seen().contains(&deletion));
    }
    server.answer_again();
    assert_eq!(device.check(&server).await.calendar_error, None);
    assert!(server.seen().contains(&deletion));
    device.check(&server).await;
    assert!(!server.seen().contains(&deletion));
}

#[tokio::test]
async fn a_hidden_calendar_that_refuses_is_no_error() {
    for status in [401, 0, 500] {
        let server = Server::with(&["work", "family"]);
        let mut device = Device::synced(&server).await;
        device
            .run("UPDATE calendars SET enabled = 0 WHERE display_name = 'family'")
            .await;
        server.remove("family");
        server.answer_instead("/home/family/", status, "");
        server.add("new");
        let synced = device.check(&server).await;
        assert!(
            synced.changed && synced.calendar_error.is_none(),
            "{status}"
        );
        assert_eq!(device.names().await, ["work", "family", "new"], "{status}");
    }
}

/// As when a provider moves an account to another host: the event an
/// invitation left isn't kept beside the one at the new address.
#[tokio::test]
async fn an_invitation_moves_along_with_its_calendar() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device
        .run(
            "UPDATE calendar_events
             SET message_id = 5, rsvp_status = 'ACCEPTED', chosen_reminders = '[10]'",
        )
        .await;
    server.moves("work", "moved");
    device.check(&server).await;
    assert_eq!(device.events().await.len(), 2);
    device.check_later(&server, 20).await;
    let left: Vec<(String, i64, String, String, bool)> = device
        .db
        .read(|conn| {
            Ok(conn
                .prepare(
                    "SELECT c.url, e.message_id, e.rsvp_status, e.chosen_reminders,
                            EXISTS (SELECT 1 FROM pending_actions
                                    WHERE kind = 'cal_reminders'
                                      AND json_extract(payload, '$.eventId') = e.id)
                     FROM calendar_events e LEFT JOIN calendars c ON c.id = e.calendar_id",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    let moved = "https://dav.example.com/home/moved/".to_owned();
    let (answer, reminders) = ("ACCEPTED".to_owned(), "[10]".to_owned());
    assert_eq!(left, [(moved, 5, answer, reminders, true)]);
}

#[tokio::test]
async fn an_unsent_change_stays_apart_from_its_event_at_the_new_address() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendar_events SET summary = 'Mine', dirty = 1, edited_fields = 1")
        .await;
    server.moves("work", "moved");
    device.check(&server).await;
    device.check_later(&server, 20).await;
    let events = device.events().await;
    let (uid, here, title) = &events[0];
    assert_eq!(
        (uid.as_str(), *here, title.as_str()),
        ("work@server", false, "From the server")
    );
    let (uid, here, title) = &events[1];
    assert!(uid.starts_with("work@server-conflict-") && *here, "{uid}");
    assert_eq!((title.as_str(), events.len()), ("Mine (conflict copy)", 2));

    // Edited again, it goes nowhere.
    device
        .run("UPDATE calendar_events SET dirty = 1 WHERE calendar_id IS NULL")
        .await;
    server.seen();
    device.check(&server).await;
    assert_eq!(server.seen(), ["PROPFIND /home/"]);
}

#[tokio::test]
async fn changes_wait_for_a_calendar_that_is_back_soon() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendar_events SET deleted = 1 WHERE ical_uid = 'family@server'")
        .await;
    server.remove("family");
    device.check(&server).await;
    server.add("family");
    server.seen();
    device.check(&server).await;
    assert_eq!(
        server.seen(),
        [
            "PROPFIND /home/",
            "DELETE /home/family/a.ics",
            // Asked itself, as the list is older than the deletion.
            "PROPFIND /home/family/"
        ]
    );
}

#[tokio::test]
async fn a_calendar_the_list_says_less_of_is_asked_itself() {
    for property in ["ctag", "token", "rights", "owner"] {
        let server = Server::with(&["work"]);
        server.unlisted.lock().unwrap().push(property);
        let mut device = Device::synced(&server).await;
        device.check(&server).await;
        assert_eq!(
            server.seen(),
            ["PROPFIND /home/", "PROPFIND /home/work/"],
            "{property}"
        );
        // One the calendar doesn't have either is no reason to ask it.
        let server = Server::with(&["work"]);
        server.unknown.lock().unwrap().push(property);
        let mut device = Device::synced(&server).await;
        device.check(&server).await;
        let seen = server.seen();
        assert_eq!(seen[0], "PROPFIND /home/", "{property}");
        assert!(
            !seen.contains(&"PROPFIND /home/work/".to_owned()),
            "{property}"
        );
    }
}

#[tokio::test]
async fn a_large_list_is_read_once_an_hour() {
    let server = Server::with(&["work"]);
    for shared in 0..200 {
        server.add(&format!("shared-{shared}"));
    }
    assert!(server.list().len() > LARGE_LIST);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendars SET enabled = (display_name = 'work')")
        .await;
    server.add("another");
    device.check_later(&server, 30).await;
    assert_eq!(server.seen(), ["PROPFIND /home/work/"]);
    device.check_later(&server, 31).await;
    assert_eq!(server.seen()[0], "PROPFIND /home/");
    assert!(device.names().await.contains(&"another".to_owned()));
    // A calendar that isn't found has it read at once.
    server.remove("work");
    let synced = device.check(&server).await;
    assert_eq!(synced.calendar_error, None);
    assert!(server.seen().contains(&"PROPFIND /home/".to_owned()));
}

#[tokio::test]
async fn a_metered_connection_reads_a_list_that_saves_requests() {
    for (calendars, every_check) in [(&["work"][..], false), (&["work", "family"][..], true)] {
        let server = Server::with(calendars);
        let mut device = Device::synced(&server).await;
        device.metered = true;
        // What the list saves is known from the last one.
        device.check_later(&server, 61).await;
        server.seen();
        device.check(&server).await;
        let listed = server.seen() == ["PROPFIND /home/"];
        assert_eq!(listed, every_check, "{calendars:?}");
        device.check_later(&server, 61).await;
        assert_eq!(server.seen(), ["PROPFIND /home/"], "{calendars:?}");
    }
}

#[tokio::test]
async fn a_list_that_fails_leaves_the_calendars_syncing() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    server.answer_instead(HOME, 500, "");
    let asked = ["PROPFIND /home/work/", "PROPFIND /home/family/"];
    for _ in 0..2 {
        device.check(&server).await;
        assert_eq!(server.seen()[1..], asked);
    }
    device.check(&server).await;
    assert_eq!(server.seen(), asked);
    server.answer_again();
    device.check_later(&server, 1).await;
    assert_eq!(server.seen(), ["PROPFIND /home/"]);
}

/// A server that is busy for some minutes has its list read again soon
/// after: a calendar that is new, one with another name and one that is
/// gone show without a restart.
#[tokio::test]
async fn a_list_that_failed_for_some_checks_is_read_again_soon() {
    for (status, checks) in [(503, 1), (503, 3), (0, 1)] {
        let server = Server::with(&["work", "family", "trips"]);
        let mut device = Device::synced(&server).await;
        server.answer_instead(HOME, status, "");
        for _ in 0..checks {
            device.check_later(&server, 1).await;
        }
        server.answer_again();
        server.add("club");
        server.remove("trips");
        server.calendars.lock().unwrap()[1].1 = "relatives".to_owned();
        for _ in 0..2 {
            device.check_later(&server, 1).await;
        }
        assert_eq!(
            device.names().await,
            ["work", "relatives", "trips", "club"],
            "{status} for {checks}"
        );
        device.check_later(&server, 11).await;
        assert_eq!(
            device.names().await,
            ["work", "relatives", "club"],
            "{status} for {checks}"
        );
        // The next failure is the first again.
        server.answer_instead(HOME, status, "");
        device.check_later(&server, 1).await;
        server.answer_again();
        server.seen();
        device.check(&server).await;
        assert_eq!(server.seen(), ["PROPFIND /home/"], "{status}");
    }
}

/// So are the principal and a further home set. A calendar that isn't found
/// has the failing list asked for no more often.
#[tokio::test]
async fn a_list_that_always_fails_is_asked_for_once_an_hour_in_the_end() {
    for (path, gone) in [
        (HOME, false),
        (HOME, true),
        (PRINCIPAL, false),
        ("/kim/", false),
    ] {
        let server = Server::with(&["work", "family"]);
        let mut device = Device::synced(&server).await;
        if path == "/kim/" {
            server.names_homes(&[HOME, path]);
        }
        server.answer_instead(path, 403, "");
        if gone {
            server.remove("family");
        }
        device.further = path != HOME;
        let mut hours = Vec::new();
        for _ in 0..5 {
            for _ in 0..60 {
                device.check_later(&server, 1).await;
                device.further = false;
            }
            let seen = server.seen();
            let request = format!("PROPFIND {path}");
            hours.push(seen.iter().filter(|one| **one == request).count());
        }
        assert!((3..=8).contains(&hours[0]), "{path}: {hours:?}");
        assert!(
            hours[1..].iter().all(|asked| *asked <= 1),
            "{path}: {hours:?}"
        );
        assert!(hours[1..].iter().sum::<usize>() >= 3, "{path}: {hours:?}");
    }
}

/// With no calendar shown nothing else says that the server is away. The
/// list is no failure then.
#[tokio::test]
async fn a_list_is_read_at_once_when_the_connection_is_back() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device.run("UPDATE calendars SET enabled = 0").await;
    server.answer_instead(HOME, 0, "");
    server.answer_instead("/home/work/", 0, "");
    for _ in 0..5 {
        device.check_later(&server, 1).await;
    }
    server.answer_again();
    server.add("family");
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family"]);

    // Nor was the principal asked then, though it was time to.
    device.run("UPDATE calendars SET enabled = 0").await;
    for path in [PRINCIPAL, HOME, "/home/work/", "/home/family/"] {
        server.answer_instead(path, 0, "");
    }
    device.further = true;
    device.check(&server).await;
    device.further = false;
    for _ in 0..5 {
        device.check_later(&server, 1).await;
    }
    server.answer_again();
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family", "plans"]);

    // Nor are the others when it is time to look at all home sets.
    device.run("UPDATE calendars SET enabled = 0").await;
    let away = [
        PRINCIPAL,
        HOME,
        "/kim/",
        "/home/work/",
        "/home/family/",
        "/kim/plans/",
    ];
    for path in away {
        server.answer_instead(path, 0, "");
    }
    device.further = true;
    server.seen();
    for _ in 0..5 {
        device.check_later(&server, 1).await;
    }
    assert!(!server.seen().contains(&"PROPFIND /kim/".to_owned()));
    server.answer_again();
    server.add("new");
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family", "plans", "new"]);
}

/// Whoever asks for a check gets what failed read again, unless that was
/// only just.
#[tokio::test]
async fn a_failed_list_is_read_again_for_someone_who_asks() {
    for path in [HOME, PRINCIPAL, "/kim/"] {
        let server = Server::with(&["work"]);
        server.names_homes(&[HOME, "/kim/"]);
        let mut device = Device::synced(&server).await;
        server.answer_instead(path, 503, "");
        device.further = path != HOME;
        for _ in 0..30 {
            device.check_later(&server, 1).await;
            device.further = false;
        }
        server.answer_again();
        server.seen();
        let request = format!("PROPFIND {path}");
        // Fails once more, so that the last try is a moment ago.
        server.answer_instead(path, 503, "");
        device.check_later(&server, 60).await;
        assert!(server.seen().contains(&request), "{path}");
        server.answer_again();
        for (ms, asks, read) in [(0, true, false), (6_000, false, false), (0, true, true)] {
            later(&mut device.known, ms);
            if asks {
                device.known.asked();
            }
            device.check(&server).await;
            assert_eq!(server.seen().contains(&request), read, "{path} {ms} {asks}");
        }
    }
}

/// A failed list is asked for again where each costs. Once it came, the
/// next is an hour away.
#[tokio::test]
async fn a_metered_connection_asks_again_for_a_list_that_failed() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device.metered = true;
    device.check_later(&server, 61).await;
    server.answer_instead(HOME, 503, "");
    device.check_later(&server, 61).await;
    server.answer_again();
    server.seen();
    device.check(&server).await;
    assert_eq!(server.seen(), ["PROPFIND /home/"]);
    device.check_later(&server, 30).await;
    assert_eq!(server.seen(), ["PROPFIND /home/work/"]);
}

/// One error of the server neither hides the calendars others share until
/// the next refresh nor keeps one that is gone.
#[tokio::test]
async fn home_sets_that_failed_once_are_read_again_soon() {
    let server = Server::with(&["work", "family"]);
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    let mut device = Device::synced(&server).await;
    server.answer_instead(PRINCIPAL, 503, "");
    device.further = true;
    device.check(&server).await;
    device.further = false;
    assert_eq!(device.names().await, ["work", "family"]);
    server.answer_again();
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family", "plans"]);

    // The same for a home set that didn't list its calendars.
    server.names_homes(&[HOME, "/kim/", "/lee/"]);
    server.add_in("/lee/", "trips");
    server.answer_instead("/lee/", 503, "");
    device.further = true;
    device.check(&server).await;
    device.further = false;
    assert_eq!(device.names().await, ["work", "family", "plans"]);
    server.answer_again();
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family", "plans", "trips"]);

    // Nothing shown is in Kim's home set, so only a calendar that is missing
    // has it read.
    device
        .run("UPDATE calendars SET enabled = 0 WHERE display_name IN ('plans', 'trips')")
        .await;
    server.remove("family");
    server.answer_instead("/kim/", 503, "");
    device.check(&server).await;
    server.answer_again();
    device.check(&server).await;
    device.check_later(&server, 11).await;
    assert_eq!(device.names().await, ["work", "plans", "trips"]);
}

#[tokio::test]
async fn further_home_sets_add_their_calendars() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device.further = true;
    let elsewhere = "https://calendars.example.net/me/";
    server.answer_instead(
        PRINCIPAL,
        207,
        &multistatus(&homes(&[HOME, "/team/", elsewhere])),
    );
    let team = "/team/plans/";
    server
        .calendars
        .lock()
        .unwrap()
        .push((team.into(), "plans".into()));
    server.answer_instead(
        "/team/",
        207,
        &multistatus(&format!(
            "{}{}",
            collection("/team/", ""),
            server.calendar(team, "plans", true)
        )),
    );
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "plans"]);
    assert_eq!(device.events().await.len(), 2);
    // The list of the first doesn't have it, which is no reason to go.
    device.further = false;
    for _ in 0..3 {
        device.check_later(&server, 20).await;
    }
    assert_eq!(device.names().await, ["work", "plans"]);
    assert!(
        !server
            .seen()
            .iter()
            .any(|request| request.ends_with("/me/"))
    );
}

/// An account set up when only the last home set was read keeps the user's
/// own from now on, and each check reads all of them.
#[tokio::test]
async fn the_users_own_home_set_joins_one_that_was_kept_alone() {
    let server = Server::with(&["shared"]);
    let mut device = Device::synced(&server).await;
    server.names_homes(&["/me/", HOME]);
    server.add_in("/me/", "work");
    device.further = true;
    device.check(&server).await;
    assert_eq!(device.names().await, ["shared", "work"]);
    let kept = device
        .db
        .read(|conn| repo::caldav::get_connection(conn, 1))
        .await
        .unwrap()
        .unwrap()
        .home_set_url;
    assert_eq!(kept.as_deref(), Some("https://dav.example.com/me/"));
    // The lists say what each calendar would.
    device.further = false;
    server.seen();
    device.check(&server).await;
    assert_eq!(server.seen(), ["PROPFIND /me/", "PROPFIND /home/"]);
}

/// The home set to keep is the one the server calls the user's own, in
/// whatever order the principal names them.
#[tokio::test]
async fn the_kept_home_set_is_the_users_own() {
    let server = Server::with(&["work"]);
    server.names_homes(&["/kim/", "/lee/", HOME]);
    server.owners.lock().unwrap().extend([
        ("/kim/", "/kims-principal/"),
        ("/lee/", "/lees-principal/"),
        (HOME, PRINCIPAL),
    ]);
    server.add_in("/kim/", "plans");
    server.answer_instead("/", 207, &multistatus(&signed_in("/")));
    let found = discovery::discover(&server, "https://dav.example.com/")
        .await
        .unwrap();
    assert_eq!(found.home_set_url, "https://dav.example.com/home/");
    assert_eq!(found.calendars[0].url, "https://dav.example.com/home/work/");

    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendar_connections SET home_set_url = 'https://dav.example.com/lee/'")
        .await;
    device.further = true;
    device.check(&server).await;
    let kept = device
        .db
        .read(|conn| repo::caldav::get_connection(conn, 1))
        .await
        .unwrap()
        .unwrap()
        .home_set_url;
    assert_eq!(kept.as_deref(), Some("https://dav.example.com/home/"));
}

/// Whoever shares nothing that is shown here costs no request at each
/// check.
#[tokio::test]
async fn a_check_reads_the_home_sets_with_a_calendar_that_is_shown() {
    let server = Server::with(&["work"]);
    server.names_homes(&[HOME, "/kim/", "/lee/"]);
    server.add_in("/kim/", "plans");
    server.add_in("/kim/", "chores");
    server.add_in("/lee/", "trips");
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "plans", "chores", "trips"]);
    device.further = false;
    device
        .run("UPDATE calendars SET enabled = 0 WHERE display_name = 'trips'")
        .await;
    server.seen();
    device.check(&server).await;
    assert_eq!(server.seen(), ["PROPFIND /home/", "PROPFIND /kim/"]);

    // A calendar that is missing has them all read, which moved it may be.
    server.remove("plans");
    server.add_in("/lee/", "visits");
    device.check(&server).await;
    let seen = server.seen();
    let asked = |home: &str| seen.iter().filter(|request| *request == home).count();
    assert_eq!(asked("PROPFIND /home/"), 1, "{seen:?}");
    assert_eq!(asked("PROPFIND /lee/"), 1, "{seen:?}");
    assert_eq!(
        device.names().await,
        ["work", "plans", "chores", "trips", "visits"]
    );
    device.check_later(&server, 20).await;
    assert_eq!(device.names().await, ["work", "chores", "trips", "visits"]);
}

/// A calendar that refuses the user goes when its home set is no longer
/// named, at the second check that finds so. One in a home set that is
/// named only refuses.
#[tokio::test]
async fn a_calendar_that_is_no_longer_shared_goes() {
    let server = Server::with(&["work"]);
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    device.further = false;
    server.answer_instead("/kim/", 403, "");
    server.answer_instead("/kim/plans/", 403, "");
    for _ in 0..3 {
        device.check_later(&server, 70).await;
        assert_eq!(device.names().await, ["work", "plans"]);
    }

    server.names_homes(&[HOME]);
    // Not while the others can't be read.
    server.answer_instead(HOME, 500, "");
    for _ in 0..3 {
        device.check_later(&server, 70).await;
        assert_eq!(device.names().await, ["work", "plans"]);
    }
    server.instead.lock().unwrap().remove(HOME);
    device.check_later(&server, 70).await;
    assert_eq!(device.names().await, ["work", "plans"]);
    device.check_later(&server, 5).await;
    assert_eq!(device.names().await, ["work", "plans"]);
    let synced = device.check_later(&server, 10).await;
    assert_eq!(device.names().await, ["work"]);
    assert_eq!(synced.calendar_error, None);

    // Shared again, it is back with the next list of every home set.
    server.answer_again();
    server.names_homes(&[HOME, "/kim/"]);
    device.further = true;
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "plans"]);
}

#[tokio::test]
async fn a_calendar_goes_only_once_every_home_set_was_read() {
    let server = Server::with(&["work"]);
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    server.add_in("/kim/", "chores");
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "plans", "chores"]);
    device.further = false;

    server.remove("plans");
    for status in [403, 500, 0] {
        server.answer_instead("/kim/", status, "");
        for _ in 0..3 {
            device.check_later(&server, 20).await;
        }
        assert_eq!(
            device.names().await,
            ["work", "plans", "chores"],
            "{status}"
        );
    }
    // Nor while the principal doesn't say which there are.
    server.answer_again();
    server.answer_instead(PRINCIPAL, 500, "");
    for _ in 0..3 {
        device.check_later(&server, 70).await;
    }
    assert_eq!(device.names().await, ["work", "plans", "chores"]);
    // A new calendar shows though another home set fails.
    server.answer_again();
    server.answer_instead("/kim/", 403, "");
    server.add("family");
    device.check_later(&server, 70).await;
    assert_eq!(device.names().await, ["work", "plans", "chores", "family"]);

    server.answer_again();
    device.check_later(&server, 70).await;
    assert_eq!(device.names().await, ["work", "plans", "chores", "family"]);
    device.check_later(&server, 20).await;
    assert_eq!(device.names().await, ["work", "chores", "family"]);
}

/// Someone stops sharing: their home set is no longer named, and the user's
/// own calendars stay as they are.
#[tokio::test]
async fn a_home_set_that_is_no_longer_named_takes_its_calendars_along() {
    let server = Server::with(&["work"]);
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    device.further = false;
    server.names_homes(&[HOME]);
    server.remove("plans");
    device.check_later(&server, 20).await;
    assert_eq!(device.names().await, ["work", "plans"]);
    device.check_later(&server, 20).await;
    assert_eq!(device.names().await, ["work"]);
}

#[tokio::test]
async fn a_calendar_in_two_home_sets_counts_once() {
    let server = Server::with(&["work"]);
    server.names_homes(&[HOME, "/kim/"]);
    let both = |path: &str| {
        multistatus(&format!(
            "{}{}",
            collection(path, ""),
            server.calendar("/home/work/", "work", true)
        ))
    };
    server.answer_instead("/kim/", 207, &both("/kim/"));
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    assert_eq!(device.names().await, ["work"]);
    assert_eq!(device.events().await.len(), 1);
}

/// Connecting again takes up what the home sets list that answer, and
/// leaves the calendars of one that fails.
#[tokio::test]
async fn connecting_again_keeps_the_calendars_of_a_home_set_that_fails() {
    let server = Server::with(&["work", "old"]);
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    server.remove("old");
    server.answer_instead("/", 207, &multistatus(&signed_in("/")));
    server.answer_instead("/kim/", 403, "");
    let found = discovery::discover(&server, "https://dav.example.com/")
        .await
        .unwrap();
    assert_eq!(found.unread, ["https://dav.example.com/kim/"]);
    device
        .db
        .write(move |conn| {
            let connection = repo::caldav::get_connection(conn, 1)?.unwrap();
            crate::store_discovered_calendars(conn, &connection, &found.calendars, &found.unread)
        })
        .await
        .unwrap();
    assert_eq!(device.names().await, ["work", "plans"]);

    // Without the user's own there is nothing to go by.
    server.answer_instead(HOME, 403, "");
    let failed = discovery::discover(&server, "https://dav.example.com/").await;
    assert!(failed.is_err());
}

/// An account set up while only somebody else's home set was known has its
/// new events go to the user's own calendar once that is, unless the user
/// chooses otherwise after.
#[tokio::test]
async fn new_events_go_to_the_users_own_calendar_once_it_is_known() {
    let server = Server::with(&["shared"]);
    server.unknown.lock().unwrap().push("owner");
    server
        .owners
        .lock()
        .unwrap()
        .extend([(HOME, "/kims-principal/"), ("/me/", PRINCIPAL)]);
    let mut device = Device::synced(&server).await;
    // Of these, the app chose none, and an earlier version the first.
    assert_eq!(device.default().await, None);
    device.run("UPDATE calendars SET is_default = 1").await;
    server.names_homes(&[HOME, "/me/"]);
    server.add_in("/me/", "work");
    device.further = true;
    device.check(&server).await;
    assert_eq!(device.kept().await, "/me/");
    assert_eq!(device.default().await.as_deref(), Some("work"));

    device
        .run(
            "UPDATE calendars SET is_default = 0;
             UPDATE calendars SET is_default = 1 WHERE display_name = 'shared'",
        )
        .await;
    device.check(&server).await;
    assert_eq!(device.default().await.as_deref(), Some("shared"));
}

/// The home set kept from before is somebody else's and no longer answers,
/// which doesn't keep the user's own from being found.
#[tokio::test]
async fn the_users_own_home_set_is_found_though_the_one_kept_fails() {
    for status in [0, 401] {
        let server = Server::with(&["shared"]);
        let mut device = Device::synced(&server).await;
        server
            .owners
            .lock()
            .unwrap()
            .extend([("/lee/", "/lees-principal/"), ("/me/", PRINCIPAL)]);
        server.names_homes(&[HOME, "/lee/", "/me/"]);
        server.add_in("/me/", "work");
        server.answer_instead(HOME, status, "");
        server.answer_instead("/home/shared/", status, "");
        device.further = true;
        let synced = device.check(&server).await;
        assert_eq!(device.kept().await, "/me/", "{status}");
        assert_eq!(device.names().await, ["shared", "work"], "{status}");
        assert_eq!(device.default().await.as_deref(), Some("work"), "{status}");
        assert!(synced.calendar_error.unwrap().starts_with("shared: "));
    }
}

/// Somebody else's home set that hangs or refuses is left out with its
/// calendars, and the user's own sync.
#[tokio::test]
async fn a_further_home_set_that_fails_stops_nothing() {
    for status in [0, 401] {
        let server = Server::with(&["work"]);
        server.names_homes(&[HOME, "/kim/"]);
        server.add_in("/kim/", "plans");
        server.add_in("/kim/", "chores");
        let mut device = Device::synced(&server).await;
        device.further = true;
        device.check(&server).await;
        device.further = false;
        for path in ["/kim/", "/kim/plans/", "/kim/chores/"] {
            server.answer_instead(path, status, "");
        }
        server.add("family");
        server.seen();
        let synced = device.check(&server).await;
        assert!(device.names().await.contains(&"family".to_owned()));
        assert_eq!(device.events().await.len(), 4, "{status}");
        assert!(synced.calendar_error.unwrap().starts_with("chores: "));
        let asked = |seen: &[String]| seen.iter().filter(|one| one.contains("/kim/")).count();
        assert_eq!(asked(&server.seen()), 1, "{status}");
        // The same where no list is read.
        device.metered = true;
        device.known.last.as_mut().unwrap().replaced = 0;
        assert!(device.check(&server).await.calendar_error.is_some());
        let seen = server.seen();
        assert_eq!(asked(&seen), 1, "{seen:?}");
        assert!(seen.last().unwrap().contains("/kim/"), "{seen:?}");

        // Without the user's own, nothing says that only theirs fails.
        server.answer_instead(HOME, status, "");
        server.answer_instead("/home/work/", status, "");
        server.answer_instead("/home/family/", status, "");
        device.metered = false;
        assert!(device.try_check(&server).await.is_err());
    }
}

/// The user's own calendars sync before home sets that nothing shown is in
/// are read. The first of those that hangs is the last one asked, and in the
/// background none is.
#[tokio::test]
async fn the_users_own_calendars_come_before_the_other_home_sets() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    server.names_homes(&[HOME, "/kim/", "/lee/", "/pat/"]);
    for home in ["/kim/", "/lee/", "/pat/"] {
        server.add_in(home, home.trim_matches('/'));
    }
    server.add("family");
    server.answer_instead("/lee/", 0, "");
    device.further = true;
    device.background = true;
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family"]);
    let seen = server.seen();
    assert_eq!(seen[..2], ["PROPFIND /principal/", "PROPFIND /home/"]);
    assert!(!seen.iter().any(|one| one.contains("/kim/")), "{seen:?}");

    server.add("club");
    device.background = false;
    device.check(&server).await;
    assert_eq!(device.names().await, ["work", "family", "club", "kim"]);
    let seen = server.seen();
    let at = |request: &str| seen.iter().position(|one| one == request);
    assert!(at("REPORT /home/club/") < at("PROPFIND /kim/"), "{seen:?}");
    assert!(at("PROPFIND /lee/").is_some(), "{seen:?}");
    assert_eq!(at("PROPFIND /pat/"), None, "{seen:?}");
}

/// A calendar that the check in the background can't look for everywhere
/// neither goes nor shows an error.
#[tokio::test]
async fn a_calendar_missing_in_the_background_waits_for_a_whole_look() {
    let server = Server::with(&["work", "family"]);
    server.names_homes(&[HOME, "/kim/"]);
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    device.further = false;
    server.remove("family");
    device.background = true;
    for _ in 0..3 {
        let synced = device.check_later(&server, 20).await;
        assert_eq!(synced.calendar_error, None);
        assert_eq!(device.names().await, ["work", "family"]);
    }
    device.background = false;
    device.check(&server).await;
    device.check_later(&server, 20).await;
    assert_eq!(device.names().await, ["work"]);
}

/// The user's own home set lists nothing, as after its server lost its data,
/// and somebody else's lists theirs.
#[tokio::test]
async fn an_empty_home_set_loses_no_calendar_though_another_has_some() {
    let server = Server::with(&["work", "hidden"]);
    server.names_homes(&[HOME, "/kim/"]);
    server.add_in("/kim/", "plans");
    let mut device = Device::synced(&server).await;
    device.further = true;
    device.check(&server).await;
    device
        .run("UPDATE calendars SET enabled = 0 WHERE display_name = 'hidden'")
        .await;
    server.remove("work");
    server.remove("hidden");
    for _ in 0..4 {
        device.check_later(&server, 20).await;
        assert_eq!(device.names().await, ["work", "hidden", "plans"]);
    }
}

/// The principal's answer doesn't come to its end, or names a home set
/// where the password doesn't go: a calendar that refuses may be in one that
/// isn't known.
#[tokio::test]
async fn a_calendar_stays_while_not_every_home_set_is_known() {
    let named = multistatus(&homes(&[HOME]));
    let cut_off = named.strip_suffix("</d:multistatus>").unwrap().to_owned();
    let elsewhere = multistatus(&homes(&[HOME, "https://calendars.example.net/me/"]));
    for (answer, goes) in [(cut_off, false), (elsewhere, false), (named, true)] {
        let server = Server::with(&["work"]);
        server.names_homes(&[HOME, "/kim/"]);
        server.add_in("/kim/", "plans");
        let mut device = Device::synced(&server).await;
        device.further = true;
        device.check(&server).await;
        device.further = false;
        server.answer_instead("/kim/", 403, "");
        server.answer_instead("/kim/plans/", 403, "");
        server.answer_instead(PRINCIPAL, 207, &answer);
        for _ in 0..4 {
            device.check_later(&server, 70).await;
        }
        assert_eq!(
            device.names().await.len(),
            if goes { 1 } else { 2 },
            "{answer}"
        );
    }
}

/// The user's own home set is the one that doesn't answer when the server
/// says that the others aren't: what answers is set up, without a default.
#[tokio::test]
async fn connecting_while_the_users_own_home_set_fails_chooses_no_default() {
    for status in [0, 401, 500] {
        let server = Server::with(&[]);
        server.unknown.lock().unwrap().push("owner");
        server
            .owners
            .lock()
            .unwrap()
            .extend([("/kim/", "/kims-principal/"), (HOME, PRINCIPAL)]);
        server.names_homes(&["/kim/", HOME]);
        server.add_in("/kim/", "plans");
        server.answer_instead("/", 207, &multistatus(&signed_in("/")));
        server.answer_instead(HOME, status, "");
        let found = discovery::discover(&server, "https://dav.example.com/")
            .await
            .unwrap();
        assert_eq!(found.home_set_url, "https://dav.example.com/home/");
        assert_eq!(found.unread, ["https://dav.example.com/home/"]);
        assert_eq!(found.calendars.len(), 1);

        let mut device = Device::new().await;
        device
            .db
            .write(move |conn| {
                let connection = repo::caldav::get_connection(conn, 1)?.unwrap();
                crate::store_discovered_calendars(
                    conn,
                    &connection,
                    &found.calendars,
                    &found.unread,
                )
            })
            .await
            .unwrap();
        assert_eq!(device.names().await, ["plans"]);
        assert_eq!(device.default().await, None);
        server.answer_again();
        server.add("work");
        device.further = true;
        device.check(&server).await;
        assert_eq!(device.default().await.as_deref(), Some("work"));
    }
}

#[tokio::test]
async fn a_home_set_that_moved_changes_nothing() {
    let server = Server::with(&["work", "family"]);
    let mut device = Device::synced(&server).await;
    device.further = true;
    server.answer_instead(PRINCIPAL, 207, &multistatus(&homes(&["/moved/"])));
    server.answer_instead(HOME, 404, "");
    server.calendars.lock().unwrap().clear();
    for _ in 0..3 {
        device.check_later(&server, 20).await;
    }
    assert_eq!(device.names().await, ["work", "family"]);
    assert!(!server.seen().contains(&"PROPFIND /moved/".to_owned()));
}

#[tokio::test]
async fn only_calendars_for_events_are_added_and_each_once() {
    let server = Server::with(&["my work"]);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendars SET display_name = 'Renamed there', color = '#112233'")
        .await;
    device
        .db
        .write(|conn| {
            let other =
                repo::caldav::tests::add_connection(conn, 1, CalendarConnectionKind::Generic);
            let taken = "https://dav.example.com/home/taken/";
            upsert_calendar(conn, &other, taken, None, None, false)
        })
        .await
        .unwrap();
    server.add("taken");
    let tasks = "<c:calendar/></d:resourcetype><c:supported-calendar-component-set>\
                 <c:comp name=\"VTODO\"/></c:supported-calendar-component-set><d:resourcetype>";
    let list = server
        .list()
        // The same address, spelled in another way.
        .replace("/home/my work/", "/home/my%20work")
        .replace(
            "</d:multistatus>",
            &format!(
                "{}{}</d:multistatus>",
                collection("/home/tasks/", tasks),
                collection("/home/feed/", "<cs:subscribed/>")
            ),
        );
    server.answer_instead(HOME, 207, &list);
    device.check(&server).await;
    assert_eq!(device.names().await, ["my work"]);
    let calendar = &device.calendars().await[0];
    assert_eq!(calendar.color.as_deref(), Some("#112233"));
    let all = device
        .db
        .read(|conn| list_calendars(conn, Some(1)))
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn the_address_of_one_calendar_is_never_listed() {
    let server = Server::with(&["work"]);
    let mut device = Device::synced(&server).await;
    device
        .run("UPDATE calendar_connections SET principal_url = NULL")
        .await;
    server.add("family");
    server.remove("work");
    for _ in 0..3 {
        let synced = device.check_later(&server, 20).await;
        assert!(synced.calendar_error.unwrap().contains("HTTP 404"));
    }
    assert_eq!(device.names().await, ["work"]);
    assert!(!server.seen().contains(&"PROPFIND /home/".to_owned()));
}

#[tokio::test]
async fn a_connection_edited_meanwhile_keeps_its_new_calendars() {
    let server = Server::with(&["work", "family"]);
    let device = Device::synced(&server).await;
    let changed = device
        .db
        .write(|conn| {
            let before = repo::caldav::get_connection(conn, 1)?.unwrap();
            let gone: Vec<i64> = connection_calendars(conn, 1)?
                .into_iter()
                .map(|calendar| calendar.id)
                .collect();
            conn.execute(
                "UPDATE calendar_connections SET home_set_url = 'https://dav.example.com/new/'",
                [],
            )?;
            repo::caldav::forget_gone_calendars(conn, &before, &gone)
        })
        .await
        .unwrap();
    assert!(!changed);
    assert_eq!(device.names().await.len(), 2);
}

/// `server` over HTTP, and its address.
pub(crate) async fn serve(server: Arc<Server>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    serve_on(listener, server)
}

pub(crate) fn serve_on(listener: tokio::net::TcpListener, server: Arc<Server>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let (head, body, length) = loop {
                let mut chunk = [0; 4096];
                let read = stream.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..read]);
                let Some(end) = request.windows(4).position(|end| end == b"\r\n\r\n") else {
                    assert!(read > 0, "the request ended early");
                    continue;
                };
                let head = String::from_utf8(request[..end].to_vec()).unwrap();
                let length = head
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map_or(0, |(_, length)| length.trim().parse().unwrap());
                break (head, end + 4, end + 4 + length);
            };
            while request.len() < length {
                let mut chunk = [0; 4096];
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the body ended early");
                request.extend_from_slice(&chunk[..read]);
            }
            let mut words = head.split(' ');
            let (method, path) = (words.next().unwrap(), words.next().unwrap());
            let sent = String::from_utf8_lossy(&request[body..]);
            let over = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("if-match"))
                .map(|(_, version)| version.trim());
            let (mut status, body) = server.answer(method, path, over, &sent);
            let takes = *server.takes.lock().unwrap();
            tokio::time::sleep(takes).await;
            while server
                .holds
                .lock()
                .unwrap()
                .is_some_and(|held| held == method)
            {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            let lost = (server.loses.lock().unwrap()).take_if(|lost| *lost == method);
            if lost.is_some() {
                continue;
            }
            let mut wait = String::new();
            if let Some(seconds) = *server.asks_to_wait.lock().unwrap() {
                status = 429;
                wait = format!("Retry-After: {seconds}\r\n");
            }
            let answer = format!(
                "HTTP/1.1 {status} Answer\r\n{wait}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    base
}
