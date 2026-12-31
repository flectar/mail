//! Deletions of WebDAV folders that waited for a connection, with a small
//! server that lists one level at a time.
use super::{
    CollisionPolicy, ConnectionSettings, FileNode,
    dav::Contents,
    service::{Entry, FilesService, Output, Status},
    store, sync,
};
use crate::{
    Core,
    accounts::credentials::{DevelopmentFileCredentialStore, Slot},
    config::Paths,
    db::testutil,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the server says of a file besides its name.
#[derive(Clone, Copy, PartialEq)]
enum Says {
    Tag,
    WeakTag,
    SizeAndDate,
    Nothing,
}

type Later = fn(&mut Server);

struct Server {
    says: Says,
    /// A folder nobody may list.
    closed: Option<&'static str>,
    /// Writes addresses with small letters, `%c3` for `%C3`.
    small_letters: bool,
    /// Every path as it is in an address. A folder ends with a slash, and a
    /// file has the number of its version.
    items: BTreeMap<String, u32>,
    listed: Vec<String>,
}

const REPORTS: &str = "/dav/J%C3%BCrgen%20Reports/";

impl Server {
    fn put(&mut self, path: &str, version: u32) {
        self.items.insert(format!("{REPORTS}{path}"), version);
    }

    fn has_reports(&self) -> bool {
        self.items.keys().any(|path| path.starts_with(REPORTS))
    }

    fn answer(&mut self, head: &str) -> (u16, String) {
        let mut words = head.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        match method {
            "OPTIONS" => (200, String::new()),
            "DELETE" => {
                self.items.retain(|item, _| !item.starts_with(path));
                (204, String::new())
            }
            "MOVE" | "COPY" => {
                let to = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(": ")?;
                    let url = name.eq_ignore_ascii_case("destination").then_some(value)?;
                    Some(url::Url::parse(url).unwrap().path().to_owned())
                });
                let version = self.items[path];
                if method == "MOVE" {
                    self.items.remove(path);
                }
                self.items.insert(to.unwrap(), version);
                (201, String::new())
            }
            "PROPFIND" if self.closed == Some(path) => (403, String::new()),
            // The check of the storage asks for the top folder alone first.
            "PROPFIND" if head.to_lowercase().contains("\r\ndepth: 0\r\n") => {
                let mut body = String::from(r#"<d:multistatus xmlns:d="DAV:">"#);
                self.describe(&mut body, path, 0);
                (207, body + "</d:multistatus>")
            }
            "PROPFIND" => {
                assert!(head.to_lowercase().contains("\r\ndepth: 1\r\n"), "{head}");
                self.listed.push(path.to_owned());
                let mut body = String::from(r#"<d:multistatus xmlns:d="DAV:">"#);
                for (item, version) in &self.items {
                    let Some(inside) = item.strip_prefix(path) else {
                        continue;
                    };
                    if !inside.trim_end_matches('/').contains('/') {
                        self.describe(&mut body, item, *version);
                    }
                }
                (207, body + "</d:multistatus>")
            }
            _ => (501, String::new()),
        }
    }

    fn describe(&self, body: &mut String, path: &str, version: u32) {
        let about = if path.ends_with('/') {
            // They say nothing of what is in the folder.
            "<d:resourcetype><d:collection/></d:resourcetype><d:getetag>\"folder\"</d:getetag>"
                .to_owned()
        } else {
            match self.says {
                Says::Tag => format!("<d:getetag>\"v{version}\"</d:getetag>"),
                Says::WeakTag => format!("<d:getetag>W/\"v{version}\"</d:getetag>"),
                Says::SizeAndDate => format!(
                    "<d:getcontentlength>4</d:getcontentlength><d:getlastmodified>Fri, 02 Oct 2026 12:00:{version:02} GMT</d:getlastmodified>"
                ),
                Says::Nothing => String::new(),
            }
        };
        let path = match self.small_letters {
            true => path.replace("%C3%BC", "%c3%bc"),
            false => path.to_owned(),
        };
        write!(
            body,
            "<d:response><d:href>{path}</d:href><d:propstat><d:prop>{about}<d:current-user-privilege-set><d:privilege><d:all/></d:privilege></d:current-user-privilege-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
        )
        .unwrap();
    }
}

async fn serve(server: Arc<Mutex<Server>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/dav/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut bytes = Vec::new();
            let head = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
                let text = String::from_utf8_lossy(&bytes);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| {
                        let line = line.to_lowercase();
                        line.strip_prefix("content-length:")?.trim().parse().ok()
                    })
                    .unwrap_or(0_usize);
                if body.len() >= length {
                    break format!("{head}\r\n");
                }
            };
            let (status, body) = server.lock().unwrap().answer(&head);
            let length = body.len();
            stream
                .write_all(
                    format!("HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}")
                        .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    endpoint
}

struct Profile {
    core: Core,
    files: FilesService,
    server: Arc<Mutex<Server>>,
    _directory: tempfile::TempDir,
}

impl Profile {
    /// A profile that knows a storage with one folder at the top, which has
    /// `items` in it.
    async fn new(says: Says, items: &[&str]) -> Self {
        let mut server = Server {
            says,
            closed: None,
            small_letters: false,
            items: BTreeMap::from([("/dav/".to_owned(), 0)]),
            listed: Vec::new(),
        };
        server.put("", 0);
        for item in items {
            server.put(item, 1);
        }
        let server = Arc::new(Mutex::new(server));
        let endpoint = serve(server.clone()).await;
        let directory = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
                .await
                .unwrap();
        core.db
            .write(|c| {
                testutil::seed_account(c);
                Ok(())
            })
            .await
            .unwrap();
        core.credentials.store(1, Slot::Password, "secret").unwrap();
        let settings = ConnectionSettings {
            endpoint,
            webdav: true,
            onedrive: false,
        };
        core.save_file_connection_settings(1, settings)
            .await
            .unwrap();
        let mut profile = Self {
            core,
            files: FilesService::default(),
            server,
            _directory: directory,
        };
        profile.run("account-id", "1", "storage").await.unwrap();
        profile
    }

    async fn run(&mut self, action: &str, a: &str, b: &str) -> Result<Output, String> {
        let first = self.files.selection(0);
        self.files
            .execute(&self.core, action, a, b, first.as_ref(), None, None)
            .await
    }

    /// Deletes the folder without a connection.
    async fn delete(&mut self) -> i64 {
        assert_eq!(self.files.entries.len(), 1);
        self.files.offline = true;
        match self.run("delete", "", "").await {
            Ok(Output::Status(Status::Queued(id))) => id,
            Ok(_) => panic!("it didn't wait"),
            Err(error) => panic!("{error}"),
        }
    }

    /// The same, after the regular look at the whole storage.
    async fn known_and_deleted(&mut self) -> i64 {
        sync::account(&self.core, 1).await.unwrap();
        self.delete().await
    }

    async fn assert_gone(&mut self, id: i64) {
        self.run("retry-operation", &id.to_string(), "")
            .await
            .unwrap();
        assert!(!self.server.lock().unwrap().has_reports());
        assert_eq!(self.entry(id).await, ("completed".into(), String::new()));
    }

    async fn assert_kept(&mut self, id: i64, reason: &str) {
        let before = self.server.lock().unwrap().items.clone();
        self.run("retry-operation", &id.to_string(), "")
            .await
            .unwrap();
        let (state, error) = self.entry(id).await;
        assert!(error.contains(reason), "{error}");
        assert_eq!(self.server.lock().unwrap().items, before);
        assert_eq!(state, "queued");
    }

    /// Where it stands and why.
    async fn entry(&self, id: i64) -> (String, String) {
        let listed = store::operations(&self.core.files_db, 1).await.unwrap();
        let mut listed = listed.into_iter();
        let entry = listed.find(|operation| operation.id == id).unwrap();
        (entry.state, entry.error)
    }
}

const CHANGED: &str = "storage has changed";
const UNKNOWN: &str = "couldn't check";
const ITEMS: [&str; 5] = [
    "a%20plan.txt",
    "Old/",
    "Old/M%C3%A4rz/",
    "Old/M%C3%A4rz/sum.txt",
    "Empty/",
];

#[tokio::test]
async fn a_waiting_deletion_takes_an_unchanged_webdav_folder() {
    for says in [Says::Tag, Says::WeakTag, Says::SizeAndDate] {
        let mut profile = Profile::new(says, &ITEMS).await;
        let id = profile.known_and_deleted().await;
        profile.assert_gone(id).await;
    }
}

#[tokio::test]
async fn a_waiting_deletion_takes_an_empty_webdav_folder_that_is_still_empty() {
    let mut profile = Profile::new(Says::Nothing, &[]).await;
    let id = profile.known_and_deleted().await;
    profile.assert_gone(id).await;

    let mut profile = Profile::new(Says::Nothing, &[]).await;
    let id = profile.known_and_deleted().await;
    profile.server.lock().unwrap().put("later.txt", 1);
    profile.assert_kept(id, CHANGED).await;
}

#[tokio::test]
async fn a_waiting_deletion_keeps_a_webdav_folder_that_changed() {
    let later: [(&str, Later); 6] = [
        ("a file", |server| server.put("later.txt", 1)),
        ("two levels down", |server| {
            server.put("Old/M%C3%A4rz/later.txt", 1);
        }),
        ("a folder", |server| server.put("Later/", 1)),
        ("another content", |server| {
            server.put("Old/M%C3%A4rz/sum.txt", 2);
        }),
        ("another name", |server| {
            server.items.remove(&format!("{REPORTS}a%20plan.txt"));
            server.put("the%20plan.txt", 1);
        }),
        ("a file in a folder's place", |server| {
            server.items.remove(&format!("{REPORTS}Empty/"));
            server.put("Empty", 1);
        }),
    ];
    for says in [Says::Tag, Says::SizeAndDate] {
        for (what, change) in later {
            let mut profile = Profile::new(says, &ITEMS).await;
            let id = profile.known_and_deleted().await;
            change(&mut profile.server.lock().unwrap());
            println!("{what}");
            profile.assert_kept(id, CHANGED).await;
            // So that another try goes by what is there now.
            assert!(profile.core.file_attention.take_everything(1), "{what}");
        }
    }
}

#[tokio::test]
async fn a_webdav_folder_is_the_same_in_another_spelling() {
    let mut profile = Profile::new(Says::WeakTag, &ITEMS).await;
    let id = profile.known_and_deleted().await;
    {
        let mut server = profile.server.lock().unwrap();
        // A tag that was weak only while the file was new.
        server.says = Says::Tag;
        server.small_letters = true;
    }
    profile.assert_gone(id).await;

    let folder = |id: &str| FileNode {
        id: id.into(),
        node_type: Some("directory".into()),
        ..Default::default()
    };
    let known = Contents::of(&[folder("https://files.example/dav/a/")]);
    assert_eq!(
        known,
        Contents::of(&[folder("https://files.example/dav/a")])
    );
}

#[tokio::test]
async fn a_waiting_deletion_keeps_what_nobody_can_tell_of() {
    // The server tells no version of a file from another.
    let mut profile = Profile::new(Says::Nothing, &ITEMS).await;
    let id = profile.known_and_deleted().await;
    profile.assert_kept(id, UNKNOWN).await;

    // It told them before, and no longer does.
    let mut profile = Profile::new(Says::Tag, &ITEMS).await;
    let id = profile.known_and_deleted().await;
    profile.server.lock().unwrap().says = Says::Nothing;
    profile.assert_kept(id, UNKNOWN).await;

    // Nobody has looked into the folder yet.
    let mut profile = Profile::new(Says::Tag, &ITEMS).await;
    let id = profile.delete().await;
    profile.assert_kept(id, UNKNOWN).await;

    // A folder in it can't be listed any more.
    let mut profile = Profile::new(Says::Tag, &ITEMS).await;
    let id = profile.known_and_deleted().await;
    profile.server.lock().unwrap().closed = Some("/dav/J%C3%BCrgen%20Reports/Old/");
    profile.assert_kept(id, "permission").await;

    // An earlier version left the deletion waiting.
    let mut profile = Profile::new(Says::Tag, &ITEMS).await;
    let id = profile.known_and_deleted().await;
    profile
        .core
        .files_db
        .write(move |c| {
            c.execute(
                "UPDATE operations SET payload_json=json_remove(payload_json,'$.contents') WHERE id=?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    profile.assert_kept(id, UNKNOWN).await;
}

#[tokio::test]
async fn a_folder_that_grew_is_not_listed_to_its_end() {
    let mut profile = Profile::new(Says::Tag, &["a.txt"]).await;
    let id = profile.known_and_deleted().await;
    {
        let mut server = profile.server.lock().unwrap();
        for number in 0..40 {
            server.put(&format!("Later%20{number}/"), 1);
        }
        server.listed.clear();
    }
    profile.assert_kept(id, CHANGED).await;
    assert_eq!(profile.server.lock().unwrap().listed, [REPORTS]);
}

#[tokio::test]
async fn a_webdav_file_is_followed_to_its_new_name() {
    let mut profile = Profile::new(Says::Tag, &["a.txt"]).await;
    profile.run("enter", "", "").await.unwrap();
    let first = |profile: &Profile| profile.files.selection(0).unwrap().identity;
    let names = |profile: &Profile| {
        let entries = profile.files.entries.iter();
        let names = entries.map(|entry| match entry {
            Entry::Remote(node) => node.name.clone(),
            Entry::Attachment(_) => panic!("an attachment"),
        });
        names.collect::<Vec<_>>()
    };
    let was = first(&profile);
    profile.run("rename", "a plan.txt", "").await.unwrap();
    assert_eq!(names(&profile), ["a plan.txt"]);
    assert_ne!(first(&profile), was);
    assert_eq!(profile.files.moved, Some((was, first(&profile))));

    // With both files kept it has another name than the one asked for.
    profile.server.lock().unwrap().put("b.txt", 1);
    let was = first(&profile);
    profile.files.collision = CollisionPolicy::Rename;
    profile.run("rename", "b.txt", "").await.unwrap();
    assert_eq!(names(&profile), ["b (1).txt", "b.txt"]);
    assert_eq!(profile.files.moved, Some((was, first(&profile))));

    // A copy leaves it where it is.
    profile.run("copy", "c.txt", "").await.unwrap();
    assert_eq!(names(&profile).len(), 3);
    assert_eq!(profile.files.moved, None);
}

#[tokio::test]
async fn a_large_webdav_folder_is_counted_to_its_end() {
    let mut profile = Profile::new(Says::Tag, &[]).await;
    for number in 0..150 {
        let name = format!("{number}.txt");
        profile.server.lock().unwrap().put(&name, 1);
    }
    let Ok(Output::Status(status)) = profile.run("enter", "", "").await else {
        panic!("no status");
    };
    assert_eq!(status, Status::FolderItems(150));
    assert_eq!(profile.files.entries.len(), 150);
}

#[tokio::test]
async fn attachments_are_counted_once_all_are_listed() {
    let mut profile = Profile::new(Says::Tag, &[]).await;
    let write = profile.core.db.write(|c| {
        let (_, message) = testutil::seed_message(c, "maria@example.com", "Forecast", false);
        for number in 0..150 {
            c.execute(
                "INSERT INTO attachments(message_id,filename) VALUES (?1,?2)",
                rusqlite::params![message, format!("{number}.pdf")],
            )?;
        }
        Ok(())
    });
    write.await.unwrap();
    for (action, loaded, says) in [
        ("account-id", 100, Status::Quiet),
        ("more", 150, Status::Attachments(150)),
    ] {
        let Ok(Output::Status(status)) = profile.run(action, "1", "attachments").await else {
            panic!("no status after {action}");
        };
        assert_eq!(status, says);
        assert_eq!(profile.files.entries.len(), loaded);
    }
}
