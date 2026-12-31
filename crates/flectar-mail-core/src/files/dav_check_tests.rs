//! Checks of a WebDAV storage, with a small server that has a few folders
//! below each other.
use super::{
    ConnectionSettings,
    dav_check::{DavCheck, MINUTE},
    service::FilesService,
    store, sync, transport,
};
use crate::{
    Core,
    accounts::credentials::{DevelopmentFileCredentialStore, Slot},
    config::Paths,
    db::testutil,
    error::Result,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tags {
    /// Every folder above a change has a new one, as Nextcloud does it.
    ReachUp,
    /// The same, but something on the way here weakens them.
    Weak,
    /// A folder's says nothing of what is in it.
    Plain,
    /// The same, and each folder has a sync token for what is right in it.
    SyncTokens,
}

/// Holds one answer back until the test lets it go.
struct Held {
    path: &'static str,
    reached: Arc<Notify>,
    goes: Arc<Notify>,
}

struct Server {
    tags: Tags,
    /// Every path, a folder's with a slash at its end, and its version.
    items: BTreeMap<String, u64>,
    /// How often something right in a folder changed.
    tokens: HashMap<String, u64>,
    versions: u64,
    /// The folders that can't be listed, or "the tag" of the top one.
    refuses: HashMap<&'static str, u16>,
    held: Option<Held>,
    /// The method, the depth and the path of each request.
    asked: Vec<String>,
}

const TREE: [&str; 9] = [
    "/dav/",
    "/dav/top.txt",
    "/dav/a/",
    "/dav/a/b/",
    "/dav/a/b/c/",
    "/dav/a/b/c/deep.txt",
    "/dav/a/other/",
    "/dav/z/",
    "/dav/z/last.txt",
];

fn parent(path: &str) -> &str {
    let inside = path.trim_end_matches('/');
    &path[..=inside.rfind('/').unwrap()]
}

impl Server {
    fn new(tags: Tags) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            tags,
            items: TREE.iter().map(|path| ((*path).to_owned(), 0)).collect(),
            tokens: HashMap::new(),
            versions: 0,
            refuses: HashMap::new(),
            held: None,
            asked: Vec::new(),
        }))
    }

    /// What is right above `path` has something new in it.
    fn touch(&mut self, path: &str) {
        self.versions += 1;
        let mut above = parent(path);
        *self.tokens.entry(above.to_owned()).or_default() += 1;
        while matches!(self.tags, Tags::ReachUp | Tags::Weak) && above.starts_with("/dav/") {
            self.items.insert(above.to_owned(), self.versions);
            above = parent(above);
        }
    }

    fn put(&mut self, path: &str) {
        self.touch(path);
        self.items.insert(path.to_owned(), self.versions);
    }

    fn remove(&mut self, path: &str) {
        self.touch(path);
        self.items.retain(|item, _| !item.starts_with(path));
    }

    fn relocate(&mut self, from: &str, to: &str) {
        let moved = self.items.iter().filter(|(item, _)| item.starts_with(from));
        let moved: Vec<_> = moved
            .map(|(item, version)| (item.replacen(from, to, 1), *version))
            .collect();
        self.remove(from);
        self.touch(to);
        self.items.extend(moved);
    }

    fn describe(&self, body: &mut String, path: &str) {
        let version = self.items[path];
        let folder = path.ends_with('/');
        let mut about = match (folder, self.tags) {
            (true, Tags::ReachUp) => {
                format!("<d:getetag>\"{version}\"</d:getetag><o:id>7oc{version}</o:id>")
            }
            (true, Tags::Weak) => {
                format!("<d:getetag>W/\"{version}\"</d:getetag><o:id>7oc{version}</o:id>")
            }
            (true, _) => "<d:getetag>\"folder\"</d:getetag>".to_owned(),
            (false, _) => format!("<d:getetag>\"{version}\"</d:getetag>"),
        };
        if folder {
            about.push_str("<d:resourcetype><d:collection/></d:resourcetype>");
            if self.tags == Tags::SyncTokens {
                let token = self.tokens.get(path).copied().unwrap_or_default();
                write!(about, "<d:sync-token>{token}</d:sync-token>").unwrap();
            }
        }
        write!(body, "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{about}<d:current-user-privilege-set><d:privilege><d:all/></d:privilege></d:current-user-privilege-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>").unwrap();
    }

    fn answer(&mut self, head: &str, body: &str) -> (u16, String) {
        let mut words = head.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case(name).then(|| value.to_owned())
            })
        };
        let depth = header("depth").unwrap_or_default();
        self.asked.push(format!("{method} {depth} {path}"));
        let question = if depth == "0" { "the tag" } else { path };
        if method == "PROPFIND"
            && let Some(status) = self.refuses.get(question)
        {
            return (*status, String::new());
        }
        let listing = r#"<d:multistatus xmlns:d="DAV:" xmlns:o="http://owncloud.org/ns">"#;
        let mut answer = String::from(listing);
        match method {
            "OPTIONS" => return (200, String::new()),
            "MKCOL" => {
                self.put(path);
                return (201, String::new());
            }
            "DELETE" => {
                self.remove(path);
                return (204, String::new());
            }
            _ if !self.items.contains_key(path) => return (404, String::new()),
            "PROPFIND" if depth == "0" => self.describe(&mut answer, path),
            "PROPFIND" => {
                let below = self.items.keys().filter(|item| {
                    let inside = item.strip_prefix(path);
                    inside.is_some_and(|name| !name.trim_end_matches('/').contains('/'))
                });
                for item in below {
                    self.describe(&mut answer, item);
                }
            }
            "REPORT" => {
                let token = self.tokens.get(path).copied().unwrap_or_default();
                write!(answer, "<d:sync-token>{token}</d:sync-token>").unwrap();
                if !body.contains(&format!("<d:sync-token>{token}<")) {
                    self.describe(&mut answer, path);
                }
            }
            _ => return (501, String::new()),
        }
        (207, answer + "</d:multistatus>")
    }
}

async fn serve(server: Arc<Mutex<Server>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/dav/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer_one(server.clone(), stream));
        }
    });
    endpoint
}

async fn answer_one(server: Arc<Mutex<Server>>, mut stream: tokio::net::TcpStream) {
    let mut bytes = Vec::new();
    let (head, body) = loop {
        let mut chunk = [0; 4096];
        match stream.read(&mut chunk).await {
            Ok(count @ 1..) => bytes.extend_from_slice(&chunk[..count]),
            _ => return,
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head.lines().find_map(|line| {
            let line = line.to_lowercase();
            line.strip_prefix("content-length:")?.trim().parse().ok()
        });
        if body.len() >= length.unwrap_or(0_usize) {
            break (format!("{head}\r\n"), body.to_owned());
        }
    };
    let (status, body, held) = {
        let mut server = server.lock().unwrap();
        let (status, body) = server.answer(&head, &body);
        let asked = server.asked.last().cloned().unwrap();
        let holds = |held: &Held| asked == format!("PROPFIND 1 {}", held.path);
        let held = server.held.take_if(|held| holds(held));
        (status, body, held)
    };
    if let Some(held) = held {
        held.reached.notify_one();
        held.goes.notified().await;
    }
    let length = body.len();
    let answer = format!(
        "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
    );
    let _ = stream.write_all(answer.as_bytes()).await;
}

struct Profile {
    core: Core,
    server: Arc<Mutex<Server>>,
    check: DavCheck,
    _directory: tempfile::TempDir,
}

impl Profile {
    /// An account whose storage was looked through once.
    async fn new(tags: Tags) -> Self {
        let mut profile = Self::unread(tags).await;
        profile.look().await.unwrap();
        profile.assert_up_to_date("at first").await;
        profile
    }

    async fn unread(tags: Tags) -> Self {
        let server = Server::new(tags);
        let endpoint = serve(server.clone()).await;
        let directory = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let paths = Paths::for_tests(directory.path());
        let core = Core::start_mail_ui_with_credentials(paths, credentials);
        let core = core.await.unwrap();
        let seeded = core.db.write(|c| {
            testutil::seed_account(c);
            Ok(())
        });
        seeded.await.unwrap();
        core.credentials.store(1, Slot::Password, "secret").unwrap();
        let settings = ConnectionSettings {
            endpoint,
            webdav: true,
            onedrive: false,
        };
        let saved = core.save_file_connection_settings(1, settings);
        saved.await.unwrap();
        Self {
            core,
            server,
            check: DavCheck::default(),
            _directory: directory,
        }
    }

    fn server(&self) -> std::sync::MutexGuard<'_, Server> {
        self.server.lock().unwrap()
    }

    /// One check, to its end or to what stops it.
    async fn look(&mut self) -> Result<()> {
        self.server().asked.clear();
        self.check.check(&self.core, 1).await?;
        while self.check.goes_on() {
            self.check.check(&self.core, 1).await?;
        }
        Ok(())
    }

    fn asked(&self) -> Vec<String> {
        self.server().asked.clone()
    }

    /// The path and the version of all that is known here, and the folders
    /// that were looked into.
    async fn known(&self) -> (BTreeSet<(String, String)>, BTreeSet<String>) {
        let known = self.core.files_db.read(|c| {
            let sql =
                "SELECT remote_id,ifnull(parent_id,''),json_extract(node_json,'$.etag') FROM nodes";
            let mut items = c.prepare(sql)?;
            let items = items.query_map([], |r| {
                let (path, above): (String, String) = (r.get(0)?, r.get(1)?);
                let path = url::Url::parse(&path).unwrap().path().to_owned();
                if above.is_empty() {
                    assert_eq!(parent(&path), "/dav/");
                } else {
                    assert!(above.ends_with(parent(&path)), "{above} {path}");
                }
                Ok((path, r.get(2)?))
            })?;
            let items = items.collect::<rusqlite::Result<_>>()?;
            let mut folders = c.prepare("SELECT parent_id FROM collections WHERE complete=1")?;
            let folders = folders.query_map([], |r| {
                let folder: String = r.get(0)?;
                let url = url::Url::parse(&folder);
                Ok(url.map_or("/dav/".into(), |url| url.path().to_owned()))
            })?;
            Ok((items, folders.collect::<rusqlite::Result<_>>()?))
        });
        known.await.unwrap()
    }

    /// The same that looking into every folder of the server brings.
    async fn assert_up_to_date(&self, what: &str) {
        let (items, folders) = self.known().await;
        let server = self.server();
        let tag = |path: &str, version: u64| match (path.ends_with('/'), server.tags) {
            (true, Tags::Weak) => format!("W/\"{version}\""),
            (true, Tags::Plain | Tags::SyncTokens) => "\"folder\"".to_owned(),
            _ => format!("\"{version}\""),
        };
        let there = server.items.iter().filter(|(path, _)| *path != "/dav/");
        let there = there.map(|(path, version)| (path.clone(), tag(path, *version)));
        assert_eq!(items, there.collect(), "{what} {:?}", server.tags);
        let there = server.items.keys().filter(|path| path.ends_with('/'));
        assert_eq!(folders, there.cloned().collect(), "{what}");
    }

    /// How many rows were written since the store was opened.
    async fn written(&self) -> u64 {
        let written = self.core.files_db.write(|c| Ok(c.total_changes()));
        written.await.unwrap()
    }

    /// The view, in the top folder.
    async fn view(&self) -> FilesService {
        let mut files = FilesService::default();
        run(&mut files, &self.core, "account-id", "1", "storage").await;
        files
    }

    /// One check, while the server takes `time` for the listing of `path`.
    async fn look_slowly(&mut self, path: &'static str, time: Duration) -> Result<()> {
        let (reached, goes) = self.hold(path);
        let slowly = async {
            soon(reached.notified()).await;
            tokio::time::pause();
            tokio::time::advance(time).await;
            tokio::time::resume();
            // If the check gave up, it did so by now.
            tokio::time::sleep(Duration::from_millis(100)).await;
            goes.notify_one();
        };
        tokio::join!(self.look(), slowly).0
    }

    /// The last look into everything was a day earlier.
    async fn a_day_passes(&self) {
        let yesterday = self.core.files_db.write(|c| {
            let day = 24 * 60 * 60 * 1000;
            c.execute("UPDATE spaces SET last_synced_at=last_synced_at-?1", [day])?;
            Ok(())
        });
        yesterday.await.unwrap();
    }

    /// Waits until the worker brought `path`.
    async fn finds(&self, path: &str) {
        let found = async {
            while !self.known().await.0.iter().any(|(item, _)| item == path) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        soon(found).await;
    }

    /// Holds the listing of `path` back as it is now.
    fn hold(&self, path: &'static str) -> (Arc<Notify>, Arc<Notify>) {
        let (reached, goes) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.server().held = Some(Held {
            path,
            reached: reached.clone(),
            goes: goes.clone(),
        });
        (reached, goes)
    }
}

async fn run(files: &mut FilesService, core: &Core, action: &str, a: &str, b: &str) {
    let first = files.selection(0);
    let ran = files.execute(core, action, a, b, first.as_ref(), None, None);
    ran.await.unwrap();
}

/// What a test waits for, so that it fails instead of waiting for good.
async fn soon<T>(what: impl Future<Output = T>) -> T {
    let patience = Duration::from_secs(20);
    tokio::time::timeout(patience, what).await.unwrap()
}

const EVERY_KIND: [Tags; 4] = [Tags::ReachUp, Tags::Weak, Tags::Plain, Tags::SyncTokens];

#[tokio::test]
async fn a_check_without_changes_writes_nothing() {
    for tags in EVERY_KIND {
        let mut profile = Profile::new(tags).await;
        let written = profile.written().await;
        profile.look().await.unwrap();
        assert_eq!(profile.written().await, written, "{tags:?}");
        let asked = profile.asked();
        match tags {
            Tags::ReachUp => assert_eq!(asked, ["PROPFIND 0 /dav/"]),
            Tags::Weak | Tags::Plain => assert_eq!(asked.len(), 6),
            Tags::SyncTokens => {
                assert_eq!(asked.len(), 6);
                assert!(asked.iter().all(|ask| ask.starts_with("REPORT")));
            }
        }
        // Nor does the view, each time it shows a folder.
        let mut files = profile.view().await;
        let written = profile.written().await;
        run(&mut files, &profile.core, "poll", "", "").await;
        assert_eq!(profile.written().await, written, "{tags:?}");
    }
}

#[tokio::test]
async fn a_check_finds_what_changed_deep_down() {
    type Change = fn(&mut Server);
    let changes: [(&str, Change); 9] = [
        ("a new file", |s| s.put("/dav/a/b/c/new.txt")),
        ("a new version", |s| s.put("/dav/a/b/c/new.txt")),
        ("a new name", |s| {
            s.relocate("/dav/a/b/c/new.txt", "/dav/a/b/c/renamed.txt");
        }),
        ("a file less", |s| s.remove("/dav/a/b/c/renamed.txt")),
        ("a new folder", |s| s.put("/dav/a/b/c/d/")),
        ("a file in it", |s| s.put("/dav/a/b/c/d/first.txt")),
        ("a folder moved", |s| s.relocate("/dav/a/b/", "/dav/z/b/")),
        ("a folder renamed", |s| s.relocate("/dav/z/", "/dav/y/")),
        ("a folder less", |s| s.remove("/dav/y/")),
    ];
    for tags in EVERY_KIND {
        let mut profile = Profile::new(tags).await;
        for (what, change) in changes {
            change(&mut profile.server());
            profile.look().await.unwrap();
            profile.assert_up_to_date(what).await;
        }
    }
}

#[tokio::test]
async fn a_check_goes_only_where_the_tags_changed() {
    let mut profile = Profile::new(Tags::ReachUp).await;
    profile.server().put("/dav/a/b/c/new.txt");
    profile.look().await.unwrap();
    assert_eq!(
        profile.asked(),
        [
            "PROPFIND 0 /dav/",
            "PROPFIND 1 /dav/",
            "PROPFIND 1 /dav/a/",
            "PROPFIND 1 /dav/a/b/",
            "PROPFIND 1 /dav/a/b/c/",
        ]
    );
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
}

/// As a Nextcloud that is being updated answers. It has its tags afterwards.
#[tokio::test]
async fn an_error_says_nothing_of_the_tags() {
    for all in [true, false] {
        let mut profile = Profile::unread(Tags::ReachUp).await;
        profile.server().refuses.insert("the tag", 503);
        if all {
            profile.server().refuses.insert("/dav/", 503);
            profile.look().await.unwrap_err();
        } else {
            profile.look().await.unwrap();
            profile.assert_up_to_date("without a tag").await;
        }
        profile.server().refuses.clear();
        profile.look().await.unwrap();
        profile.assert_up_to_date("once it answers").await;
        profile.look().await.unwrap();
        assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
    }
}

/// The view writes the new tag of a folder into its row before anybody looked
/// into that folder.
#[tokio::test]
async fn a_folder_that_only_its_parent_showed_is_looked_into() {
    let mut profile = Profile::new(Tags::ReachUp).await;
    profile.server().put("/dav/a/b/c/new.txt");
    profile.view().await;
    profile.look().await.unwrap();
    profile.assert_up_to_date("after the view").await;
}

/// As in a storage of others that a Nextcloud shows.
#[tokio::test]
async fn a_change_that_no_tag_tells_of_is_found() {
    let mut profile = Profile::new(Tags::ReachUp).await;
    let quietly = |profile: &Profile, path: &str| {
        profile.server().items.insert(path.to_owned(), 0);
    };
    // The view comes across it, and the check goes on from there.
    quietly(&profile, "/dav/new/");
    quietly(&profile, "/dav/new/inside.txt");
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
    profile.view().await;
    profile.look().await.unwrap();
    profile.assert_up_to_date("found by the view").await;

    // Looking into everything finds it anywhere.
    quietly(&profile, "/dav/a/b/c/quiet.txt");
    profile.check.everything = true;
    profile.look().await.unwrap();
    profile.assert_up_to_date("everything").await;
    // Once a day it does so by itself.
    quietly(&profile, "/dav/a/b/c/quieter.txt");
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
    profile.a_day_passes().await;
    profile.look().await.unwrap();
    profile.assert_up_to_date("a day later").await;
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
}

#[tokio::test]
async fn a_change_does_not_wait_for_the_look_into_everything() {
    let mut profile = Profile::new(Tags::ReachUp).await;
    let tags_first = [
        "PROPFIND 0 /dav/",
        "PROPFIND 1 /dav/",
        "PROPFIND 1 /dav/z/",
        "PROPFIND 1 /dav/",
        "PROPFIND 1 /dav/a/",
        "PROPFIND 1 /dav/a/b/",
        "PROPFIND 1 /dav/a/b/c/",
        "PROPFIND 1 /dav/a/other/",
        "PROPFIND 1 /dav/z/",
    ];
    for fails_at_first in [false, true] {
        profile.a_day_passes().await;
        if fails_at_first {
            profile.server().refuses.insert("/dav/", 503);
            profile.look().await.unwrap_err();
            profile.server().refuses.clear();
        }
        profile.server().put("/dav/z/new.txt");
        // It also fails before it gets anywhere with the tags.
        if fails_at_first {
            profile.server().refuses.insert("/dav/", 503);
            profile.look().await.unwrap_err();
            profile.server().refuses.clear();
        }
        profile.look().await.unwrap();
        profile.assert_up_to_date("a day later").await;
        assert_eq!(profile.asked(), tags_first);
        profile.look().await.unwrap();
        assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
    }
}

/// Earlier versions kept the folders without their tags.
#[tokio::test]
async fn the_first_check_after_an_update_reads_each_folder_once() {
    let mut profile = Profile::new(Tags::ReachUp).await;
    profile.a_day_passes().await;
    let before = profile.core.files_db.write(|c| {
        c.execute("UPDATE collections SET etag=NULL", [])?;
        Ok(())
    });
    before.await.unwrap();
    profile.look().await.unwrap();
    // The tag, and the six folders.
    let asked = profile.asked();
    let once: BTreeSet<_> = asked.iter().collect();
    assert_eq!((asked.len(), once.len()), (7, 7), "{asked:?}");
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
}

/// What can't be tidied up now is there for the next time.
#[tokio::test]
async fn a_check_counts_when_the_kept_files_cannot_be_tidied() {
    let mut profile = Profile::unread(Tags::ReachUp).await;
    let folder = profile.core.paths.files_cache_dir(1);
    std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
    std::fs::write(&folder, "not a folder").unwrap();
    profile.look().await.unwrap();
    profile.assert_up_to_date("all the same").await;
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
}

/// Else nothing would ever tell that a day passed.
#[tokio::test]
async fn a_look_that_was_not_noted_is_noted_again() {
    let mut profile = Profile::new(Tags::ReachUp).await;
    let forgotten = profile.core.files_db.write(|c| {
        c.execute("UPDATE spaces SET last_synced_at=NULL", [])?;
        Ok(())
    });
    forgotten.await.unwrap();
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/", "PROPFIND 1 /dav/"]);
    profile.look().await.unwrap();
    assert_eq!(profile.asked(), ["PROPFIND 0 /dav/"]);
}

#[tokio::test]
async fn a_change_on_the_server_during_a_check_is_found() {
    for tags in EVERY_KIND {
        let mut profile = Profile::unread(tags).await;
        let server = profile.server.clone();
        let (reached, goes) = profile.hold("/dav/z/");
        let changed = async {
            reached.notified().await;
            server.lock().unwrap().put("/dav/a/b/c/new.txt");
            server.lock().unwrap().put("/dav/z/new.txt");
            goes.notify_one();
        };
        let (looked, ()) = soon(async { tokio::join!(profile.look(), changed) }).await;
        looked.unwrap();
        profile.look().await.unwrap();
        profile.assert_up_to_date("after the next check").await;
    }
}

#[tokio::test]
async fn a_check_goes_on_where_the_server_stopped_it() {
    for tags in EVERY_KIND {
        let mut profile = Profile::unread(tags).await;
        profile.server().refuses.insert("/dav/a/b/c/", 429);
        for _ in 0..3 {
            profile.look().await.unwrap_err();
            assert!(profile.check.goes_on());
        }
        let asked = ["PROPFIND 1 /dav/a/b/c/"];
        assert_eq!(profile.asked(), asked, "{tags:?}");
        profile.server().refuses.clear();
        profile.look().await.unwrap();
        let asked = profile.asked();
        assert!(!asked.contains(&"PROPFIND 1 /dav/a/b/".into()), "{asked:?}");
        profile.assert_up_to_date("after a rest").await;
    }
}

#[tokio::test]
async fn a_folder_that_cannot_be_read_does_not_keep_the_others_waiting() {
    for tags in EVERY_KIND {
        let mut profile = Profile::unread(tags).await;
        profile.server().refuses.insert("/dav/a/b/", 500);
        profile.look().await.unwrap_err();
        profile.look().await.unwrap_err();
        profile.look().await.unwrap();
        let (_, folders) = profile.known().await;
        let expected = ["/dav/", "/dav/a/", "/dav/a/other/", "/dav/z/"];
        assert_eq!(folders, expected.map(str::to_owned).into(), "{tags:?}");
        // No tag above it hides that it is still to be read.
        profile.server().refuses.clear();
        profile.look().await.unwrap();
        profile.assert_up_to_date("once it can be read").await;
    }
    // One that isn't for this account stops nothing.
    let mut profile = Profile::unread(Tags::ReachUp).await;
    profile.server().refuses.insert("/dav/a/", 403);
    profile.look().await.unwrap();
    let (_, folders) = profile.known().await;
    assert_eq!(folders, ["/dav/", "/dav/z/"].map(str::to_owned).into());
}

#[tokio::test]
async fn a_folder_that_takes_too_long_does_not_keep_the_others_waiting() {
    let too_long = Duration::from_secs(121);
    for tags in EVERY_KIND {
        let mut profile = Profile::unread(tags).await;
        for _ in 0..2 {
            let error = profile.look_slowly("/dav/a/b/", too_long).await;
            assert_eq!(error.unwrap_err().to_string(), transport::TIMED_OUT);
        }
        profile.look().await.unwrap();
        let (_, folders) = profile.known().await;
        let expected = ["/dav/", "/dav/a/", "/dav/a/other/", "/dav/z/"];
        assert_eq!(folders, expected.map(str::to_owned).into(), "{tags:?}");
        profile.look().await.unwrap();
        profile.assert_up_to_date("once it answers in time").await;
    }
}

/// The answer that the check waits for is older than what the user did.
#[tokio::test]
async fn a_change_made_here_during_a_check_stays() {
    for tags in EVERY_KIND {
        let mut profile = Profile::unread(tags).await;
        let mut files = profile.view().await;
        // The view has the top folder already, so there is something new.
        profile.server().put("/dav/new.txt");
        let (reached, goes) = profile.hold("/dav/");
        let core = profile.core.clone();
        let changed = async {
            reached.notified().await;
            // The view isn't held up by the check.
            run(&mut files, &core, "folder", "mine", "").await;
            run(&mut files, &core, "delete", "", "").await;
            goes.notify_one();
        };
        let (looked, ()) = soon(async { tokio::join!(profile.look(), changed) }).await;
        looked.unwrap();
        let items = profile.server().items.clone();
        assert!(items.contains_key("/dav/mine/"), "{tags:?}");
        assert!(!items.contains_key("/dav/a/"), "{tags:?}");
        profile.look().await.unwrap();
        profile.assert_up_to_date("after changes made here").await;
    }
}

#[tokio::test]
async fn a_check_writes_nothing_once_the_storage_is_disconnected() {
    for tags in EVERY_KIND {
        let mut profile = Profile::unread(tags).await;
        let (reached, goes) = profile.hold("/dav/a/");
        let core = profile.core.clone();
        let disconnected = async {
            reached.notified().await;
            core.disconnect_files(1).await.unwrap();
            goes.notify_one();
        };
        let (looked, ()) = soon(async { tokio::join!(profile.look(), disconnected) }).await;
        looked.unwrap();
        let (items, folders) = profile.known().await;
        assert!(items.is_empty() && folders.is_empty(), "{tags:?}");
        let asked = profile.asked();
        assert!(asked.last().unwrap().ends_with("/dav/a/"), "{asked:?}");
        profile.look().await.unwrap();
        assert!(profile.asked().is_empty());
    }
}

/// What the view shows tells the worker when to ask.
#[tokio::test]
async fn a_storage_is_asked_often_only_while_it_is_looked_at() {
    let quarter = Duration::from_secs(15 * 60);
    let mut reaching = Profile::new(Tags::ReachUp).await.check;
    let mut plain = Profile::new(Tags::Plain).await.check;
    let weak = Profile::new(Tags::Weak).await.check;
    tokio::time::pause();
    let in_time = |check: &DavCheck, looked_at, metered| {
        check.due(looked_at, metered) - tokio::time::Instant::now()
    };
    let near = |time: Duration, expected: Duration| {
        let most = expected + Duration::from_secs(1);
        time <= most && time + Duration::from_secs(30) >= expected
    };
    for metered in [false, true] {
        assert!(near(in_time(&reaching, true, metered), MINUTE));
        // Its few folders take a moment.
        assert!(near(in_time(&plain, true, metered), MINUTE));
    }
    assert!(near(in_time(&reaching, false, false), quarter));
    // One quarter of an hour for each of six folders and the first question.
    assert!(near(in_time(&weak, false, false), quarter * 7));
    assert!(near(in_time(&plain, false, false), quarter * 7));
    // On a metered connection nothing is asked, however long it was.
    tokio::time::advance(quarter * 30).await;
    assert_eq!(in_time(&plain, false, true), quarter);
    assert_eq!(in_time(&plain, false, false), Duration::ZERO);

    // The network came back.
    reaching.network_returned(false, false);
    assert!(!reaching.soon);
    reaching.network_returned(true, true);
    plain.network_returned(true, false);
    assert!(reaching.soon && plain.soon);
}

/// However slow the server is.
#[tokio::test]
async fn a_storage_is_not_asked_less_often_when_it_is_looked_at() {
    let mut profile = Profile::unread(Tags::Plain).await;
    let top = |path: &String, _: &mut u64| path == "/dav/";
    profile.server().items.retain(top);
    let slow = Duration::from_secs(110);
    profile.look_slowly("/dav/", slow).await.unwrap();
    tokio::time::pause();
    let due = |looked_at| profile.check.due(looked_at, false);
    assert_eq!(due(true), due(false));
    assert!(due(true) > tokio::time::Instant::now() + MINUTE);
}

#[tokio::test]
async fn a_worker_reads_a_storage_without_a_connection_to_wait_with() {
    let profile = Profile::unread(Tags::ReachUp).await;
    let worker = tokio::spawn(sync::run(profile.core.clone()));
    let read = async {
        while profile.known().await.1.len() < 6 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    soon(read).await;
    profile.assert_up_to_date("by the worker").await;
    let asked = profile.asked();
    assert!(!asked.iter().any(|ask| ask.starts_with("OPTIONS")));

    // The button to refresh has every folder read again, tags or not.
    let mut files = profile.view().await;
    let quiet = "/dav/a/b/c/quiet.txt";
    profile.server().items.insert(quiet.to_owned(), 0);
    run(&mut files, &profile.core, "refresh", "", "").await;
    profile.finds(quiet).await;
    worker.abort();
}

/// The view saves the address again each time.
#[tokio::test]
async fn the_view_at_work_does_not_start_a_check() {
    let profile = Profile::unread(Tags::Plain).await;
    let mut files = profile.view().await;
    let worker = tokio::spawn(sync::run(profile.core.clone()));
    profile.finds("/dav/z/last.txt").await;
    // The walk ends a moment after its last folder is in.
    tokio::time::sleep(Duration::from_millis(300)).await;
    profile.server().asked.clear();

    run(&mut files, &profile.core, "folder", "mine", "").await;
    run(&mut files, &profile.core, "account-id", "1", "storage").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = profile.asked();
    assert!(asked.contains(&"MKCOL  /dav/mine/".into()), "{asked:?}");
    assert!(asked.contains(&"PROPFIND 1 /dav/".into()), "{asked:?}");
    let closed = ["/dav/a/", "/dav/z/"].map(|folder| format!("PROPFIND 1 {folder}"));
    assert!(!asked.iter().any(|ask| closed.contains(ask)), "{asked:?}");
    worker.abort();
}

#[tokio::test]
async fn a_worker_asks_a_storage_at_once_that_is_connected_anew() {
    let mut profile = Profile::unread(Tags::ReachUp).await;
    let worker = tokio::spawn(sync::run(profile.core.clone()));
    profile.finds("/dav/z/last.txt").await;

    // Another address.
    let other = Server::new(Tags::ReachUp);
    other.lock().unwrap().put("/dav/z/other.txt");
    let settings = ConnectionSettings {
        endpoint: serve(other.clone()).await,
        webdav: true,
        onedrive: false,
    };
    profile.server = other;
    let saved = profile.core.save_file_connection_settings(1, settings);
    saved.await.unwrap();
    profile.finds("/dav/z/other.txt").await;
    // The walk ends a moment after its last folder is in.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The password is wrong for a while, and then there is a new one.
    profile.server().refuses.insert("the tag", 401);
    profile.server().asked.clear();
    profile.core.file_attention.want_everything(1);
    let refused = async {
        while profile.asked().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    soon(refused).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    profile.server().refuses.clear();
    profile.server().put("/dav/z/later.txt");
    profile.core.resume_signed_in(1).await.unwrap();
    profile.finds("/dav/z/later.txt").await;
    worker.abort();
}

/// Each visit to the Files view has a worker of its own.
#[tokio::test]
async fn a_worker_goes_on_where_the_one_before_was_stopped() {
    for tags in EVERY_KIND {
        let profile = Profile::unread(tags).await;
        let (reached, _goes) = profile.hold("/dav/a/b/");
        let worker = tokio::spawn(sync::run(profile.core.clone()));
        soon(reached.notified()).await;
        worker.abort();
        worker.await.unwrap_err();
        profile.server().asked.clear();

        let worker = tokio::spawn(sync::run(profile.core.clone()));
        let read = async {
            while profile.known().await.1.len() < 6 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        soon(read).await;
        profile.assert_up_to_date("by the second worker").await;
        let asked = profile.asked();
        assert_eq!(asked[0], "PROPFIND 1 /dav/a/b/", "{tags:?}");
        assert!(!asked.contains(&"PROPFIND 1 /dav/".into()), "{asked:?}");
        // The walk ends a moment after its last folder is in.
        tokio::time::sleep(Duration::from_millis(300)).await;
        worker.abort();
        worker.await.unwrap_err();
        profile.server().asked.clear();

        // Nothing is asked again right after a check.
        let worker = tokio::spawn(sync::run(profile.core.clone()));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(profile.asked().is_empty(), "{tags:?}");
        worker.abort();
    }
}

/// Without a complete list, a deletion made offline can't be told apart from
/// one of a folder with something new in it.
#[tokio::test]
async fn a_folder_is_known_to_its_end_after_a_check() {
    let profile = Profile::new(Tags::ReachUp).await;
    let space = store::selected_space(&profile.core.files_db, 1);
    assert_eq!(space.await.unwrap(), None);
    let files = profile.view().await;
    let space = files.cached_space.unwrap();
    let folder = format!("{}a/", files.settings.endpoint);
    let contents = store::contents(&profile.core.files_db, space, folder);
    assert!(contents.await.unwrap().is_some());
}
