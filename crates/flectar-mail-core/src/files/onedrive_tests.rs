//! OneDrive in Files against a small server that keeps to what Microsoft
//! documents for driveItem, upload sessions, delta and sharing.

use super::onedrive::{Access, OneDriveClient, same_contents};
use super::service::{Entry, FilesService, Output, Status};
use super::{
    CollisionPolicy, ConnectionSettings, DriveContents, FileClient, FileNode, store, sync,
};
use crate::Core;
use crate::accounts::credentials::{DevelopmentFileCredentialStore, Slot};
use crate::config::Paths;
use crate::graph::test_server::grant;
use crate::models::{AuthKind, MailProtocol, Provider};
use crate::net::proxy::Owner;
use crate::oauth::providers::MS_FILES_SCOPE;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static ROUTES: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Mutex::default);

/// The server that stands in for Graph for the profile at `paths`.
pub(super) fn routed(paths: &Paths) -> Option<String> {
    ROUTES.lock().unwrap().get(&paths.data_dir).cloned()
}

#[derive(Clone, Debug)]
struct Request {
    method: String,
    path: String,
    query: String,
    headers: String,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

#[derive(Clone, Debug)]
struct Reply {
    /// 0 closes the connection without an answer.
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: body.to_string().into_bytes(),
    }
}

fn refusal(status: u16, code: &str) -> Reply {
    reply(status, json!({"error": {"code": code, "message": code}}))
}

fn silence() -> Reply {
    reply(0, Value::Null)
}

impl Reply {
    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

#[derive(Clone, Debug)]
struct Item {
    drive: &'static str,
    parent: String,
    name: String,
    content: Option<Vec<u8>>,
    /// Raised with every change, for the eTag.
    version: u32,
    /// Raised with the content alone, for the cTag.
    content_version: u32,
    extra: Value,
}

struct Session {
    parent: String,
    name: String,
    replaces: Option<String>,
    received: Vec<u8>,
}

/// What a test has the server do instead for the next request that starts
/// with `line`. `kept` still takes the request in before.
struct Scripted {
    line: &'static str,
    reply: Reply,
    kept: bool,
}

#[derive(Default)]
struct Drive {
    base: String,
    items: BTreeMap<String, Item>,
    sessions: BTreeMap<String, Session>,
    scripted: VecDeque<Scripted>,
    requests: Vec<Request>,
    /// The only token taken, when there is one.
    token: Option<&'static str>,
    made: u32,
    left: u64,
    /// Gives folders a cTag, as a personal OneDrive does.
    folder_tags: bool,
    /// The file somebody else saves once the next upload has started.
    saved_meanwhile: Option<&'static str>,
}

const OWN: &str = "OWN-DRIVE";
const OTHER: &str = "other-drive";

impl Drive {
    fn add(&mut self, id: &str, parent: &str, name: &str, content: Option<&[u8]>) {
        self.add_in(OWN, id, parent, name, content, json!({}));
    }

    fn add_in(
        &mut self,
        drive: &'static str,
        id: &str,
        parent: &str,
        name: &str,
        content: Option<&[u8]>,
        extra: Value,
    ) {
        self.items.insert(
            id.into(),
            Item {
                drive,
                parent: parent.into(),
                name: name.into(),
                content: content.map(<[u8]>::to_vec),
                version: 1,
                content_version: 1,
                extra,
            },
        );
    }

    fn script(&mut self, line: &'static str, reply: Reply) {
        self.scripted.push_back(Scripted {
            line,
            reply,
            kept: false,
        });
    }

    fn script_after(&mut self, line: &'static str, reply: Reply) {
        self.scripted.push_back(Scripted {
            line,
            reply,
            kept: true,
        });
    }

    fn lines(&self) -> Vec<String> {
        self.requests.iter().map(Request::line).collect()
    }

    fn find(&self, parent: &str, name: &str) -> Option<String> {
        self.items
            .iter()
            .find(|(_, item)| item.parent == parent && item.name.eq_ignore_ascii_case(name))
            .map(|(id, _)| id.clone())
    }

    fn content(&self, parent: &str, name: &str) -> Option<Vec<u8>> {
        self.items[&self.find(parent, name)?].content.clone()
    }

    /// The size, the number and the versions of all that is in a folder.
    fn within(&self, id: &str) -> (usize, usize, u32) {
        let mut sum = (0, 0, 0);
        for (id, item) in self.items.iter().filter(|(_, item)| item.parent == id) {
            let deeper = self.within(id);
            sum.0 += item.content.as_ref().map_or(deeper.0, Vec::len);
            sum.1 += 1;
            sum.2 += item.version + deeper.2;
        }
        sum
    }

    fn json(&self, id: &str) -> Value {
        let item = &self.items[id];
        let mut value = json!({
            "id": id,
            "name": item.name,
            "eTag": format!("e{}", item.version),
            // Graph doesn't always write a drive's id in the same case.
            "parentReference": {"id": item.parent, "driveId": item.drive.to_lowercase()},
            "lastModifiedDateTime": "2026-10-02T12:00:00Z",
        });
        match &item.content {
            Some(content) => {
                value["file"] = json!({"mimeType": "text/plain"});
                value["size"] = json!(content.len());
                value["cTag"] = json!(format!("c{}", item.content_version));
            }
            None => {
                let (size, count, versions) = self.within(id);
                value["folder"] = json!({"childCount": count});
                value["size"] = json!(size);
                value["lastModifiedDateTime"] = json!(format!("2026-10-02T12:00:{versions:02}Z"));
                if self.folder_tags {
                    value["cTag"] = json!(format!("c{versions}"));
                }
            }
        }
        for (key, extra) in item.extra.as_object().unwrap() {
            if key == "remoteItem" {
                value.as_object_mut().unwrap().remove("folder");
            }
            value[key] = extra.clone();
        }
        value
    }

    fn put(&mut self, parent: &str, name: &str, content: Vec<u8>, replaces: Option<&str>) -> Reply {
        let taken = replaces
            .map(str::to_owned)
            .or_else(|| self.find(parent, name));
        let id = taken.unwrap_or_else(|| {
            self.made += 1;
            format!("new-{}", self.made)
        });
        let drive = self.items.get(parent).map_or(OWN, |parent| parent.drive);
        let item = self.items.entry(id.clone()).or_insert(Item {
            drive,
            parent: parent.into(),
            name: name.into(),
            content: None,
            version: 0,
            content_version: 0,
            extra: json!({}),
        });
        item.content = Some(content);
        item.version += 1;
        item.content_version += 1;
        reply(201, self.json(&id))
    }

    fn handle(&mut self, request: &Request) -> Reply {
        let line = request.line();
        let scripted = self
            .scripted
            .iter()
            .position(|scripted| line.starts_with(scripted.line));
        match scripted.and_then(|at| self.scripted.remove(at)) {
            Some(scripted) => {
                if scripted.kept {
                    self.answer(request);
                }
                scripted.reply
            }
            None => self.answer(request),
        }
    }

    fn answer(&mut self, request: &Request) -> Reply {
        let method = request.method.as_str();
        if let Some(session) = request.path.strip_prefix("/upload/") {
            return self.upload(session, request);
        }
        if request.path.starts_with("/blob/") {
            let id = request.path.trim_start_matches("/blob/");
            let mut blob = reply(200, Value::Null);
            blob.body = self.items[id].content.clone().unwrap_or_default();
            return blob;
        }
        if let Some(token) = self.token
            && request.header("authorization") != Some(&format!("Bearer {token}"))
        {
            return refusal(401, "InvalidAuthenticationToken");
        }
        let (own, rest) = match request.path.strip_prefix("/me/drive") {
            Some(rest) => (true, rest),
            None => (
                false,
                request
                    .path
                    .strip_prefix(&format!("/drives/{OTHER}"))
                    .unwrap_or_else(|| panic!("unexpected {request:?}")),
            ),
        };
        let segments = rest
            .split('/')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        match (method, segments.as_slice()) {
            ("GET", []) => {
                return reply(
                    200,
                    json!({"id": OWN, "name": "OneDrive", "driveType": "personal", "quota": {"used": 2048, "total": 10_240, "remaining": self.left}}),
                );
            }
            ("GET", ["root"]) => return reply(200, json!({"id": "root"})),
            ("GET", ["root:", path @ ..]) => {
                let mut at = Some("root".to_owned());
                for name in path {
                    at = at.and_then(|parent| self.find(&parent, name));
                }
                return match at {
                    Some(id) => reply(200, self.json(&id)),
                    None => refusal(404, "itemNotFound"),
                };
            }
            _ => {}
        }
        let (id, action) = match segments.as_slice() {
            ["root", action @ ..] => ("root", action),
            ["items", id, action @ ..] => (*id, action),
            _ => panic!("unexpected {request:?}"),
        };
        if let Some(parent) = id.strip_suffix(':') {
            let name = action[0].trim_end_matches(':');
            return self.child(parent, name, action[1], request);
        }
        if id != "root" {
            let Some(item) = self.items.get(id) else {
                return refusal(404, "itemNotFound");
            };
            assert_eq!(own, item.drive == OWN, "the wrong drive for {request:?}");
            let (whole, content) = (item.version, item.content_version);
            if request
                .header("if-match")
                .is_some_and(|tag| tag != format!("c{content}") && tag != format!("e{whole}"))
            {
                return refusal(412, "resourceModified");
            }
        }
        match (method, action) {
            ("GET", [search]) if search.starts_with("search(") => reply(200, json!({"value": []})),
            ("GET", ["children"]) => {
                let children = self
                    .items
                    .iter()
                    .filter(|(_, item)| item.parent == id)
                    .map(|(id, _)| self.json(id))
                    .collect::<Vec<_>>();
                reply(200, json!({ "value": children }))
            }
            ("GET", []) => reply(200, self.json(id)),
            ("GET", ["content"]) => {
                reply(302, Value::Null).with("Location", format!("{}blob/{id}", self.base))
            }
            ("PUT", ["content"]) => self.put("", "", request.body.clone(), Some(id)),
            ("POST", ["createUploadSession"]) => {
                let session = self.session("", "", Some(id));
                if let Some(saved) = self.saved_meanwhile.take() {
                    self.put("", "", b"newer".to_vec(), Some(saved));
                }
                session
            }
            ("DELETE", []) => {
                self.items.remove(id);
                reply(204, Value::Null)
            }
            ("PATCH", []) => {
                let change = request.json();
                let name = change["name"].as_str().unwrap().to_owned();
                let parent = change["parentReference"]["id"]
                    .as_str()
                    .unwrap_or(&self.items[id].parent)
                    .to_owned();
                if self.find(&parent, &name).is_some_and(|taken| taken != id) {
                    return refusal(409, "nameAlreadyExists");
                }
                let item = self.items.get_mut(id).unwrap();
                item.name = name;
                item.parent = parent;
                item.version += 1;
                reply(200, self.json(id))
            }
            ("POST", ["children"]) => {
                let folder = request.json();
                let name = folder["name"].as_str().unwrap();
                if self.find(id, name).is_some()
                    && folder["@microsoft.graph.conflictBehavior"] != "rename"
                {
                    return refusal(409, "nameAlreadyExists");
                }
                self.made += 1;
                let made = format!("new-{}", self.made);
                self.add(&made, id, name, None);
                reply(201, self.json(&made))
            }
            ("POST", ["copy"]) => {
                let copy = request.json();
                let parent = copy["parentReference"]["id"].as_str().unwrap();
                let name = copy["name"].as_str().unwrap();
                if self.find(parent, name).is_some() {
                    return refusal(409, "nameAlreadyExists");
                }
                let content = self.items[id].content.clone().unwrap_or_default();
                self.put(parent, name, content, None);
                reply(202, Value::Null).with("Location", format!("{}monitor", self.base))
            }
            _ => panic!("unexpected {request:?}"),
        }
    }

    fn child(&mut self, parent: &str, name: &str, action: &str, request: &Request) -> Reply {
        match action {
            "content" => {
                // "The default for PUT is replace."
                if request.query.contains("conflictBehavior=fail")
                    && self.find(parent, name).is_some()
                {
                    return refusal(409, "nameAlreadyExists");
                }
                self.put(parent, name, request.body.clone(), None)
            }
            "createUploadSession" => {
                let behavior = &request.json()["item"]["@microsoft.graph.conflictBehavior"];
                if self.find(parent, name).is_some() && behavior != "replace" {
                    return refusal(409, "nameAlreadyExists");
                }
                self.session(parent, name, None)
            }
            _ => panic!("unexpected {request:?}"),
        }
    }

    fn session(&mut self, parent: &str, name: &str, replaces: Option<&str>) -> Reply {
        self.made += 1;
        let id = format!("session-{}", self.made);
        let url = format!("{}upload/{id}", self.base);
        self.sessions.insert(
            id,
            Session {
                parent: parent.into(),
                name: name.into(),
                replaces: replaces.map(Into::into),
                received: Vec::new(),
            },
        );
        reply(200, json!({ "uploadUrl": url }))
    }

    fn upload(&mut self, id: &str, request: &Request) -> Reply {
        assert_eq!(request.header("authorization"), None);
        let Some(session) = self.sessions.get_mut(id) else {
            return refusal(404, "itemNotFound");
        };
        match request.method.as_str() {
            "DELETE" => {
                self.sessions.remove(id);
                return reply(204, Value::Null);
            }
            "PUT" => {
                let range = request.header("content-range").unwrap();
                let (range, size) = range
                    .strip_prefix("bytes ")
                    .and_then(|range| range.split_once('/'))
                    .unwrap();
                let start: usize = range.split_once('-').unwrap().0.parse().unwrap();
                if start != session.received.len() {
                    return refusal(416, "invalidRange");
                }
                session.received.extend_from_slice(&request.body);
                if session.received.len() == size.parse::<usize>().unwrap() {
                    let done = self.sessions.remove(id).unwrap();
                    return self.put(
                        &done.parent,
                        &done.name,
                        done.received,
                        done.replaces.as_deref(),
                    );
                }
            }
            _ => {}
        }
        let status = if request.method == "PUT" { 202 } else { 200 };
        let next = self.sessions[id].received.len();
        reply(
            status,
            json!({ "nextExpectedRanges": [format!("{next}-")] }),
        )
    }
}

type Shared = Arc<Mutex<Drive>>;
type Later = fn(&mut Drive);

/// Starts a drive that has `fill` in it.
async fn drive(fill: impl FnOnce(&mut Drive)) -> Shared {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut state = Drive {
        base: format!("http://{}/", listener.local_addr().unwrap()),
        left: 8192,
        ..Default::default()
    };
    fill(&mut state);
    let state = Arc::new(Mutex::new(state));
    let served = state.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let Some(request) = read(&mut stream).await else {
                continue;
            };
            let reply = {
                let mut drive = served.lock().unwrap();
                drive.requests.push(request.clone());
                drive.handle(&request)
            };
            if reply.status == 0 {
                continue;
            }
            let mut head = format!(
                "HTTP/1.1 {} Test\r\nConnection: close\r\nContent-Length: {}\r\n",
                reply.status,
                if reply.status == 204 {
                    0
                } else {
                    reply.body.len()
                }
            );
            for (name, value) in &reply.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
            if reply.status != 204 {
                let _ = stream.write_all(&reply.body).await;
            }
            let _ = stream.shutdown().await;
        }
    });
    state
}

async fn read(stream: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 256 * 1024];
    let mut needed = None;
    while needed.is_none_or(|needed| bytes.len() < needed) {
        let count = stream.read(&mut chunk).await.ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if needed.is_none()
            && let Some(at) = bytes.windows(4).position(|part| part == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&bytes[..at]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |length| length.trim().parse::<usize>().unwrap());
            needed = Some(at + 4 + length);
        }
    }
    let at = bytes.windows(4).position(|part| part == b"\r\n\r\n")?;
    let headers = String::from_utf8_lossy(&bytes[..at]).into_owned();
    let mut first = headers.lines().next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8_lossy()
            .into_owned()
    };
    Some(Request {
        method,
        path: decode(path),
        query: decode(query),
        headers,
        body: bytes[at + 4..].to_vec(),
    })
}

async fn client(drive: &Shared) -> OneDriveClient {
    let base = drive.lock().unwrap().base.clone();
    OneDriveClient::connect_as(Owner::App, &base, Access::Token("secret".into()))
        .await
        .unwrap()
}

async fn listed(client: &OneDriveClient, parent: Option<&str>, name: &str) -> FileNode {
    client
        .list(parent, "", None)
        .await
        .unwrap()
        .nodes
        .into_iter()
        .find(|node| node.name == name)
        .unwrap()
}

fn local(content: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("local");
    std::fs::write(&path, content).unwrap();
    (directory, path)
}

#[tokio::test]
async fn an_upload_never_replaces_a_file_that_has_the_name() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"theirs"))).await;
    let mut client = client(&drive).await;
    for content in [&b"mine"[..], b""] {
        let (_directory, path) = local(content);
        for collision in [
            CollisionPolicy::Reject,
            CollisionPolicy::Replace,
            CollisionPolicy::Newest,
        ] {
            client.collision = collision;
            let error = client
                .upload(None, "plan.txt", &path, None)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("already exists"), "{error}");
        }
    }
    assert_eq!(
        drive.lock().unwrap().content("root", "plan.txt").unwrap(),
        b"theirs"
    );
}

#[tokio::test]
async fn uploads_make_new_files_with_names_onedrive_takes() {
    let drive = drive(|drive| drive.add("folder", "root", "Reports", None)).await;
    let mut client = client(&drive).await;
    let (_directory, path) = local(b"numbers");
    let made = client
        .upload(Some("folder"), "Q3: plan?.txt", &path, None)
        .await
        .unwrap();
    assert_eq!(made.name, "Q3_ plan_.txt");
    let (_directory, path) = local(b"");
    client.upload(None, "empty.txt", &path, None).await.unwrap();
    let drive = drive.lock().unwrap();
    assert_eq!(
        drive.content("folder", "Q3_ plan_.txt").unwrap(),
        b"numbers"
    );
    assert_eq!(drive.content("root", "empty.txt").unwrap(), b"");
}

#[tokio::test]
async fn nothing_is_done_to_an_item_that_changed_in_the_meantime() {
    let drive = drive(|drive| {
        drive.add("a", "root", "plan.txt", Some(b"old"));
        drive.add("folder", "root", "Reports", None);
    })
    .await;
    let mut client = client(&drive).await;
    let node = listed(&client, None, "plan.txt").await;
    {
        let mut drive = drive.lock().unwrap();
        let item = drive.items.get_mut("a").unwrap();
        item.content = Some(b"newer".to_vec());
        item.version += 1;
        item.content_version += 1;
    }
    let (_directory, path) = local(b"mine");
    let (_other, empty) = local(b"");
    let failures = [
        client.upload(None, "", &path, Some(&node)).await.err(),
        client.upload(None, "", &empty, Some(&node)).await.err(),
        client.rename(&node, "other.txt").await.err(),
        client
            .move_item(&node, Some("folder"), "plan.txt")
            .await
            .err(),
        client.delete(&node).await.err(),
    ];
    for failure in failures {
        let error = failure.expect("the change was made").to_string();
        assert!(error.contains("in the meantime"), "{error}");
    }
    assert_eq!(
        drive.lock().unwrap().content("root", "plan.txt").unwrap(),
        b"newer"
    );
    let node = listed(&client, None, "plan.txt").await;
    client.upload(None, "", &path, Some(&node)).await.unwrap();
    let node = listed(&client, None, "plan.txt").await;
    client.upload(None, "", &empty, Some(&node)).await.unwrap();
    assert_eq!(
        drive.lock().unwrap().content("root", "plan.txt").unwrap(),
        b""
    );
}

#[tokio::test]
async fn a_folder_whose_tag_alone_is_new_can_be_changed() {
    let drive = drive(|drive| {
        for id in ["deleted", "renamed", "moved", "theirs", "gone"] {
            drive.add(id, "root", id, None);
        }
    })
    .await;
    let client = client(&drive).await;
    let nodes = client.list(None, "", None).await.unwrap().nodes;
    let node = |name: &str| nodes.iter().find(|node| node.name == name).unwrap();
    {
        let mut drive = drive.lock().unwrap();
        for item in drive.items.values_mut() {
            item.version += 1;
        }
        // Somebody renamed one and moved another.
        drive.items.get_mut("theirs").unwrap().name = "Taxes".into();
        drive.items.get_mut("gone").unwrap().parent = "renamed".into();
    }
    client.delete(node("deleted")).await.unwrap();
    client.rename(node("renamed"), "Reports").await.unwrap();
    let moved = client.move_item(node("moved"), Some("renamed"), "moved");
    moved.await.unwrap();
    for name in ["theirs", "gone"] {
        let error = client.delete(node(name)).await.unwrap_err().to_string();
        assert!(error.contains("in the meantime"), "{error}");
    }
    let drive = drive.lock().unwrap();
    assert!(!drive.items.contains_key("deleted"));
    assert_eq!(drive.items["renamed"].name, "Reports");
    assert_eq!(drive.items["moved"].parent, "renamed");
    assert!(drive.items.contains_key("theirs") && drive.items.contains_key("gone"));
    let changing = drive.requests.iter().filter(|r| r.method != "GET");
    assert!(changing.into_iter().all(|r| r.header("if-match").is_some()));
}

#[tokio::test]
async fn an_item_without_a_tag_is_read_before_it_is_changed() {
    let drive = drive(|drive| {
        drive.add("a", "root", "a.txt", Some(b"a"));
        drive.add("b", "root", "b.txt", Some(b"b"));
    })
    .await;
    let client = client(&drive).await;
    let untagged = async |name: &str| {
        let mut node = listed(&client, None, name).await;
        node.blob_id = None;
        node.etag = None;
        node
    };
    let a = untagged("a.txt").await;
    client.delete(&a).await.unwrap();
    {
        let drive = drive.lock().unwrap();
        assert_eq!(
            drive.requests.last().unwrap().header("if-match"),
            Some("c1")
        );
        assert!(!drive.items.contains_key("a"));
    }
    // It is another version, or nobody can tell.
    let b = untagged("b.txt").await;
    drive
        .lock()
        .unwrap()
        .put("", "", b"longer".to_vec(), Some("b"));
    assert!(client.rename(&b, "c.txt").await.is_err());
    let b = untagged("b.txt").await;
    let mut now = drive.lock().unwrap().json("b");
    now.as_object_mut()
        .unwrap()
        .retain(|key, _| !key.ends_with("Tag"));
    drive
        .lock()
        .unwrap()
        .script("GET /me/drive/items/b", reply(200, now));
    assert!(client.delete(&b).await.is_err());
    let drive = drive.lock().unwrap();
    assert_eq!(drive.items["b"].name, "b.txt");
    let changing = drive.requests.iter().filter(|r| r.method != "GET");
    assert_eq!(changing.count(), 1);
}

#[tokio::test]
async fn an_upload_that_ends_as_another_file_is_told() {
    let elsewhere = json!({"id": "x", "name": "v2.0.0", "file": {}, "size": 7});
    let shorter = json!({"id": "x", "name": "v1.0.0", "file": {}, "size": 3});
    for (kind, made, fine) in [
        ("personal", &elsewhere, false),
        ("business", &elsewhere, false),
        ("personal", &shorter, false),
        // OneDrive for work writes properties into some files.
        ("business", &shorter, true),
    ] {
        let drive = drive(|drive| {
            drive.script(
                "GET /me/drive",
                reply(200, json!({"id": OWN, "driveType": kind})),
            );
            drive.script("PUT /upload/", reply(201, made.clone()));
        })
        .await;
        let mut client = client(&drive).await;
        let (_directory, path) = local(b"numbers");
        let made = client.upload(None, "v1.0.0", &path, None).await;
        assert_eq!(made.is_ok(), fine, "{kind}");
        if let Err(error) = made {
            assert!(error.to_string().contains("look for it"), "{error}");
        }
    }
}

#[tokio::test]
async fn a_piece_that_is_refused_ends_the_upload_or_is_sent_again() {
    for (status, code, words) in [
        (409, "nameAlreadyExists", Some("already exists")),
        (412, "resourceModified", Some("changed in OneDrive")),
        (507, "insufficientStorage", Some("no room left")),
        (416, "invalidRange", None),
        (429, "activityLimitReached", None),
    ] {
        let drive = drive(|drive| drive.script("PUT /upload/", refusal(status, code))).await;
        let mut client = client(&drive).await;
        let (_directory, path) = local(b"numbers");
        let made = client.upload(None, "plan.txt", &path, None).await;
        let drive = drive.lock().unwrap();
        match words {
            Some(words) => {
                let error = made.unwrap_err().to_string();
                assert!(error.contains(words), "{status} {error}");
                assert!(drive.find("root", "plan.txt").is_none());
                assert!(drive.sessions.is_empty());
            }
            None => assert_eq!(drive.content("root", "plan.txt").unwrap(), b"numbers"),
        }
    }
}

#[tokio::test]
async fn what_graph_says_of_an_error_is_not_shown() {
    let refused = json!({"error": {"code": "generalException", "message": "Budget.xlsx of ana"}});
    let drive = drive(|drive| {
        drive.add("a", "root", "a.txt", Some(b"a"));
        drive.script("DELETE /me/drive/items/a", reply(400, refused));
    })
    .await;
    let client = client(&drive).await;
    let node = listed(&client, None, "a.txt").await;
    let error = client.delete(&node).await.unwrap_err().to_string();
    assert!(error.contains("generalException"), "{error}");
    assert!(!error.contains("Budget"), "{error}");
}

#[tokio::test]
async fn what_is_gone_from_a_shared_folder_is_not_called_deleted() {
    let drive = drive(|_| {}).await;
    let client = client(&drive).await;
    let node = |id: &str| FileNode {
        id: id.into(),
        name: "note.txt".into(),
        etag: Some("e1".into()),
        ..Default::default()
    };
    client.delete(&node("note")).await.unwrap();
    assert!(client.still_fits("delete", &node("note")).await.unwrap());
    let foreign = node("drive:other-drive:note");
    assert!(!client.still_fits("delete", &foreign).await.unwrap());
    let error = client
        .delete(&node("drive:other-drive:note"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no longer shared"), "{error}");
}

#[tokio::test]
async fn a_shared_file_keeps_its_place_when_a_zero_is_left_out() {
    let drive = drive(|drive| {
        drive.script(
            "GET /drives/other-drive/items/note",
            reply(
                200,
                json!({
                    "id": "note", "name": "note.txt", "file": {},
                    "parentReference": {"driveId": OTHER, "id": "24470056F5C3E43!s9"},
                }),
            ),
        );
    })
    .await;
    let client = client(&drive).await;
    let node = FileNode {
        id: "drive:other-drive:note".into(),
        name: "note.txt".into(),
        parent_id: Some("drive:other-drive:024470056F5C3E43!s9".into()),
        ..Default::default()
    };
    assert!(client.still_fits("rename", &node).await.unwrap());
}

/// More than one piece of an upload.
fn large() -> Vec<u8> {
    (0..25 * 1024 * 1024_u32).map(|n| (n / 7) as u8).collect()
}

#[tokio::test]
async fn an_interrupted_upload_goes_on_where_it_stopped() {
    let content = large();
    let drive = drive(|drive| {
        drive.left = 1 << 40;
        // One piece never arrives, one arrives without an answer, and then
        // the service is unavailable for a moment.
        drive.script("PUT /upload/", silence());
        drive.script_after("PUT /upload/", silence());
        drive.script("PUT /upload/", refusal(503, "serviceNotAvailable"));
    })
    .await;
    let mut client = client(&drive).await;
    let (_directory, path) = local(&content);
    client.upload(None, "film.bin", &path, None).await.unwrap();
    let drive = drive.lock().unwrap();
    assert!(drive.content("root", "film.bin").unwrap() == content);
    let starts = drive
        .requests
        .iter()
        .filter(|request| request.method == "PUT")
        .map(|request| request.header("content-range").unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        starts,
        [
            "bytes 0-10485759/26214400",
            "bytes 0-10485759/26214400",
            "bytes 10485760-20971519/26214400",
            "bytes 10485760-20971519/26214400",
            "bytes 20971520-26214399/26214400",
        ]
    );
}

#[tokio::test]
async fn an_upload_whose_last_answer_is_lost_is_not_called_failed() {
    let drive = drive(|drive| drive.script_after("PUT /upload/", silence())).await;
    let mut client = client(&drive).await;
    let (_directory, path) = local(b"numbers");
    let error = client
        .upload(None, "plan.txt", &path, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("look for it"), "{error}");
    assert_eq!(
        drive.lock().unwrap().content("root", "plan.txt").unwrap(),
        b"numbers"
    );
}

#[tokio::test]
async fn a_replacement_does_not_overwrite_what_was_saved_meanwhile() {
    for (content, pieces) in [(large(), 3), (b"numbers".to_vec(), 1)] {
        let drive = drive(|drive| {
            drive.left = 1 << 40;
            drive.add("a", "root", "plan.txt", Some(b"old"));
        })
        .await;
        let mut client = client(&drive).await;
        let node = listed(&client, None, "plan.txt").await;
        let (_directory, path) = local(&content);
        // Somebody saves as soon as the upload has started.
        drive.lock().unwrap().saved_meanwhile = Some("a");
        let error = client
            .upload(None, "plan.txt", &path, Some(&node))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("changed in OneDrive"), "{error}");
        let drive = drive.lock().unwrap();
        assert_eq!(drive.content("root", "plan.txt").unwrap(), b"newer");
        assert!(drive.sessions.is_empty());
        let puts = drive.requests.iter().filter(|r| r.method == "PUT");
        assert_eq!(puts.count(), pieces - 1);
    }
}

#[tokio::test]
async fn a_replacement_whose_last_answer_is_lost_is_not_called_changed() {
    let drive = drive(|drive| {
        drive.add("a", "root", "plan.txt", Some(b"old"));
        drive.script_after("PUT /upload/", silence());
        // The session doesn't say either.
        drive.script("GET /upload/", silence());
    })
    .await;
    let mut client = client(&drive).await;
    let node = listed(&client, None, "plan.txt").await;
    let (_directory, path) = local(b"numbers");
    let error = client
        .upload(None, "plan.txt", &path, Some(&node))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("look for it"), "{error}");
    assert_eq!(
        drive.lock().unwrap().content("root", "plan.txt").unwrap(),
        b"numbers"
    );
}

#[tokio::test]
async fn a_full_drive_is_told_before_a_large_upload_starts() {
    let drive = drive(|_| {}).await;
    let mut client = client(&drive).await;
    let (_directory, path) = local(&large());
    let error = client
        .upload(None, "film.bin", &path, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no room left"), "{error}");
    assert!(
        drive
            .lock()
            .unwrap()
            .requests
            .iter()
            .all(|request| request.method == "GET")
    );
}

#[tokio::test]
async fn requests_wait_as_long_as_graph_asks() {
    let drive = drive(|_| {}).await;
    let client = client(&drive).await;
    drive.lock().unwrap().script(
        "GET /me/drive/root/children",
        refusal(429, "activityLimitReached").with("Retry-After", "1"),
    );
    let started = std::time::Instant::now();
    client.list(None, "", None).await.unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(990));

    drive.lock().unwrap().script(
        "GET /me/drive/root/children",
        refusal(429, "activityLimitReached").with("Retry-After", "600"),
    );
    assert!(
        client
            .list(None, "", None)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("busy")
    );
    // The sync worker's client keeps to it as well, without asking.
    let asked = drive.lock().unwrap().requests.len();
    let base = drive.lock().unwrap().base.clone();
    let other = OneDriveClient::connect_as(Owner::App, &base, Access::Token("secret".into())).await;
    assert!(other.err().unwrap().to_string().contains("busy"));
    assert_eq!(drive.lock().unwrap().requests.len(), asked);
}

#[tokio::test]
async fn a_shortcut_opens_the_shared_folder_and_is_deleted_without_it() {
    let drive = drive(|drive| {
        drive.add_in(
            OWN,
            "shortcut",
            "root",
            "Team",
            None,
            json!({"remoteItem": {"id": "team", "folder": {}, "parentReference": {"driveId": OTHER, "id": "their-root"}}}),
        );
        drive.add_in(OTHER, "team", "their-root", "Team", None, json!({}));
        drive.add_in(OTHER, "sub", "team", "Minutes", None, json!({}));
        drive.add_in(OTHER, "note", "sub", "note.txt", Some(b"shared"), json!({}));
        drive.add("mine", "root", "mine.txt", Some(b"mine"));
    })
    .await;
    let mut client = client(&drive).await;
    let shortcut = listed(&client, None, "Team").await;
    // The permission may not reach other people's folders on a work account.
    drive.lock().unwrap().script(
        "GET /drives/other-drive/items/team",
        refusal(403, "accessDenied"),
    );
    let refused = client.list(Some(shortcut.place()), "", None).await;
    let refused = refused.err().unwrap().to_string();
    assert!(refused.contains("doesn't let you"), "{refused}");
    assert!(shortcut.is_directory());
    assert_eq!(shortcut.id, "shortcut");
    assert!(!shortcut.my_rights.may_share);
    let folder = listed(&client, Some(shortcut.place()), "Minutes").await;
    assert_eq!(folder.id, "drive:other-drive:sub");
    let note = listed(&client, Some(folder.place()), "note.txt").await;
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("note.txt");
    client.download_to(&note, &saved).await.unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), b"shared");
    let (_directory, path) = local(b"added");
    client
        .upload(Some(folder.place()), "added.txt", &path, None)
        .await
        .unwrap();
    assert_eq!(
        drive.lock().unwrap().content("sub", "added.txt").unwrap(),
        b"added"
    );
    // Items can't move from one drive to another.
    let mine = listed(&client, None, "mine.txt").await;
    let error = client
        .move_item(&mine, Some(folder.place()), "mine.txt")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Copy them instead"), "{error}");

    client.delete(&shortcut).await.unwrap();
    let drive = drive.lock().unwrap();
    assert!(!drive.items.contains_key("shortcut"));
    assert!(drive.items.contains_key("team") && drive.items.contains_key("note"));
}

#[tokio::test]
async fn a_copy_is_waited_for_and_keeps_both_files() {
    let drive = drive(|drive| {
        drive.add("a", "root", "plan.txt", Some(b"plan"));
        drive.script("GET /monitor", reply(202, json!({"status": "notStarted"})));
        drive.script("GET /monitor", reply(202, json!({"status": "inProgress"})));
        drive.script("GET /monitor", reply(200, json!({"status": "completed"})));
        drive.script(
            "GET /monitor",
            reply(
                200,
                json!({"status": "failed", "error": {"code": "nameAlreadyExists"}}),
            ),
        );
    })
    .await;
    let mut client = client(&drive).await;
    let node = listed(&client, None, "plan.txt").await;
    let error = client.copy(&node, None, "plan.txt").await.unwrap_err();
    assert!(error.to_string().contains("already exists"));
    client.copy(&node, None, "copy.txt").await.unwrap();
    assert!(drive.lock().unwrap().scripted.len() == 1);
    let error = client.copy(&node, None, "second.txt").await.unwrap_err();
    assert!(error.to_string().contains("already exists"));

    client.collision = CollisionPolicy::Rename;
    for _ in 0..2 {
        drive.lock().unwrap().script(
            "GET /monitor",
            reply(303, Value::Null).with("Location", "/done"),
        );
    }
    client.copy(&node, None, "plan.txt").await.unwrap();
    client.copy(&node, None, "plan.txt").await.unwrap();
    let renamed = client
        .rename(&listed(&client, None, "copy.txt").await, "plan.txt")
        .await
        .unwrap();
    assert_eq!(renamed.name, "plan 3.txt");
    let drive = drive.lock().unwrap();
    for name in ["plan.txt", "plan 1.txt", "plan 2.txt"] {
        assert_eq!(drive.content("root", name).unwrap(), b"plan", "{name}");
    }
    assert!(
        drive
            .requests
            .iter()
            .filter(|request| request.path == "/monitor")
            .all(|request| request.header("authorization").is_none())
    );
}

#[tokio::test]
async fn a_copy_nobody_answers_for_is_not_called_done() {
    let drive = drive(|drive| {
        drive.add("a", "root", "plan.txt", Some(b"plan"));
        for _ in 0..5 {
            drive.script("GET /monitor", refusal(500, "generalException"));
        }
    })
    .await;
    let client = client(&drive).await;
    let node = listed(&client, None, "plan.txt").await;
    let error = client.copy(&node, None, "copy.txt").await.unwrap_err();
    assert!(error.to_string().contains("look for it"));
}

#[tokio::test]
async fn removing_access_leaves_the_owner_and_everyone_else() {
    let permissions = json!({"value": [
        {"id": "owner", "roles": ["owner"], "grantedToV2": {"user": {"email": "ana@example.org"}}},
        {"id": "direct", "roles": ["read"], "grantedToV2": {"user": {"email": "Ben@example.org"}}},
        {"id": "link", "roles": ["write"], "link": {"scope": "users"}, "grantedToIdentitiesV2": [
            {"user": {"email": "ben@example.org"}}, {"siteUser": {"email": "eva@example.org"}}]},
        {"id": "public", "roles": ["read"], "link": {"scope": "anonymous"}},
    ]});
    let drive = drive(|drive| {
        drive.add("a", "root", "plan.txt", Some(b"plan"));
        for _ in 0..3 {
            drive.script("GET /me/drive/items/a/permissions", reply(200, permissions.clone()));
        }
        drive.script("DELETE /me/drive/items/a/permissions/", reply(204, Value::Null));
        drive.script("POST /me/drive/items/a/permissions/link/revokeGrants", reply(200, json!({})));
        drive.script("DELETE /me/drive/items/a/permissions/", reply(204, Value::Null));
        drive.script("GET /me/drive/items/a/permissions", reply(200, json!({"value": [
            {"id": "above", "roles": ["read"], "inheritedFrom": {"id": "root"}, "grantedToV2": {"user": {"email": "ben@example.org"}}},
        ]})));
    })
    .await;
    let client = client(&drive).await;
    client.unshare("a", "ben@example.org").await.unwrap();
    assert!(client.unshare("a", "ana@example.org").await.is_err());
    client.unshare("a", "").await.unwrap();
    let error = client.unshare("a", "ben@example.org").await.unwrap_err();
    assert!(error.to_string().contains("sharing of that folder"));
    let drive = drive.lock().unwrap();
    let changes = drive
        .requests
        .iter()
        .filter(|request| request.method != "GET")
        .collect::<Vec<_>>();
    assert_eq!(
        changes
            .iter()
            .map(|request| request.line())
            .collect::<Vec<_>>(),
        [
            "DELETE /me/drive/items/a/permissions/direct",
            "POST /me/drive/items/a/permissions/link/revokeGrants",
            "DELETE /me/drive/items/a/permissions/public",
        ]
    );
    assert_eq!(
        changes[1].json(),
        json!({"grantees": [{"email": "ben@example.org"}]})
    );
}

#[tokio::test]
async fn sharing_invites_a_person_or_makes_a_link() {
    let drive = drive(|drive| {
        drive.add("a", "root", "plan.txt", Some(b"plan"));
        drive.script(
            "POST /me/drive/items/a/invite",
            reply(200, json!({"value": []})),
        );
        drive.script(
            "POST /me/drive/items/a/createLink",
            reply(201, json!({"link": {"webUrl": "https://1drv.ms/t/s!abc"}})),
        );
        drive.script(
            "POST /me/drive/items/a/createLink",
            refusal(403, "accessDenied"),
        );
    })
    .await;
    let client = client(&drive).await;
    client.invite("a", " ben@example.org ", true).await.unwrap();
    assert!(client.invite("a", "ben", true).await.is_err());
    assert_eq!(
        client.create_link("a", false).await.unwrap(),
        "https://1drv.ms/t/s!abc"
    );
    let error = client.create_link("a", false).await.unwrap_err();
    assert!(error.to_string().contains("Your organization"));
    let drive = drive.lock().unwrap();
    let bodies = drive
        .requests
        .iter()
        .filter(|request| request.method == "POST")
        .map(Request::json)
        .collect::<Vec<_>>();
    assert_eq!(
        bodies[0]["recipients"],
        json!([{"email": "ben@example.org"}])
    );
    assert_eq!(bodies[0]["requireSignIn"], true);
    assert_eq!(bodies[1], json!({"type": "view", "scope": "anonymous"}));
}

#[tokio::test]
async fn the_token_goes_to_graph_alone() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let client = client(&drive).await;
    for link in ["https://graph.example.net/v1.0/next", "not a link"] {
        assert!(client.list(None, "", Some(link)).await.is_err());
        assert!(client.delta_page(Some(link)).await.is_err());
    }
    let node = listed(&client, None, "plan.txt").await;
    let directory = tempfile::tempdir().unwrap();
    client
        .download_to(&node, &directory.path().join("plan.txt"))
        .await
        .unwrap();
    assert!(
        client
            .list(None, "o'reilly", None)
            .await
            .unwrap()
            .nodes
            .is_empty()
    );
    let drive = drive.lock().unwrap();
    let with_token = |line: &str| {
        let request = drive.requests.iter().find(|r| r.line() == line).unwrap();
        request.header("authorization").is_some()
    };
    assert!(with_token("GET /me/drive/items/a/content"));
    assert!(!with_token("GET /blob/a"));
}

struct Profile {
    core: Core,
    account: i64,
    refresh: String,
    _directory: tempfile::TempDir,
}

/// A profile with a Microsoft account whose OneDrive is `drive`.
async fn profile(drive: &Shared) -> Profile {
    let directory = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(directory.path());
    ROUTES
        .lock()
        .unwrap()
        .insert(paths.data_dir.clone(), drive.lock().unwrap().base.clone());
    let core = Core::start_mail_ui_with_credentials(
        paths,
        Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        )),
    )
    .await
    .unwrap();
    let account = core
        .db
        .write(|conn| {
            crate::db::repo::accounts::insert(
                conn,
                &crate::db::repo::accounts::NewAccount {
                    email: "ana@outlook.com",
                    display_name: None,
                    avatar_url: None,
                    provider: Provider::Microsoft,
                    auth_kind: AuthKind::Oauth2,
                    mail_protocol: MailProtocol::Imap,
                    username: "ana@outlook.com",
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: "",
                    incoming_host: "imap.example.com",
                    incoming_port: 993,
                    smtp_host: "smtp.example.com",
                    smtp_port: 465,
                },
                &crate::db::testutil::account_settings(),
            )
        })
        .await
        .unwrap();
    let refresh = format!("files-{}", drive.lock().unwrap().base);
    core.tokens
        .store_initial(
            account,
            "mail".into(),
            Some(3600),
            Some(refresh.clone()),
            "client".into(),
            None,
        )
        .await
        .unwrap();
    grant(&refresh, MS_FILES_SCOPE, Some("files"));
    Profile {
        core,
        account,
        refresh,
        _directory: directory,
    }
}

impl Profile {
    async fn run(
        &self,
        files: &mut FilesService,
        action: &str,
        a: &str,
        b: &str,
    ) -> Result<Status, String> {
        match files
            .execute(&self.core, action, a, b, None, None, None)
            .await?
        {
            Output::Status(status) => Ok(status),
            _ => panic!("no status"),
        }
    }

    async fn open(&self) -> FilesService {
        let mut files = FilesService::default();
        self.run(&mut files, "load", "", "").await.ok();
        self.run(
            &mut files,
            "account-id",
            &self.account.to_string(),
            "storage",
        )
        .await
        .unwrap();
        files
    }

    async fn connected(&self) -> FilesService {
        let mut files = self.open().await;
        self.run(&mut files, "connect", "", "onedrive")
            .await
            .unwrap();
        files
    }

    /// Makes a change of the file or folder `name` that waits for a connection.
    async fn queue(
        &self,
        files: &mut FilesService,
        action: &str,
        name: &str,
        (a, b): (&str, &str),
    ) -> i64 {
        let row = names(files).iter().position(|listed| *listed == name);
        let chosen = files.selection(row.unwrap());
        files.offline = true;
        let queued = files
            .execute(&self.core, action, a, b, chosen.as_ref(), None, None)
            .await;
        let Ok(Output::Status(Status::Queued(id))) = queued else {
            panic!("not queued");
        };
        id
    }

    /// Whether it went through, or the reason its entry gives.
    async fn resume(&self, files: &mut FilesService, id: i64) -> Result<(), String> {
        let row = id.to_string();
        files
            .execute(&self.core, "retry-operation", &row, "", None, None, None)
            .await?;
        let listed = store::operations(&self.core.files_db, self.account).await;
        let mut listed = listed.unwrap().into_iter();
        let entry = listed.find(|operation| operation.id == id).unwrap();
        if entry.state == "completed" {
            return Ok(());
        }
        Err(entry.error)
    }

    /// It was made for something else by now, and stays waiting.
    async fn assert_refused(&self, files: &mut FilesService, id: i64) {
        let error = self.resume(files, id).await.err().unwrap();
        assert!(error.contains("storage has changed"), "{error}");
        assert_eq!(self.state(id).await, "queued");
    }

    async fn state(&self, id: i64) -> String {
        let listed = store::operations(&self.core.files_db, self.account).await;
        let mut listed = listed.unwrap().into_iter();
        listed.find(|operation| operation.id == id).unwrap().state
    }

    async fn cached(&self, files: &FilesService, parent: Option<&str>) -> Vec<String> {
        store::cached(
            &self.core.files_db,
            files.cached_space.unwrap(),
            parent.map(str::to_owned),
            String::new(),
        )
        .await
        .unwrap()
        .into_iter()
        .map(|node| node.name)
        .collect()
    }
}

fn names(files: &FilesService) -> Vec<&str> {
    files
        .entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Remote(node) => Some(node.name.as_str()),
            Entry::Attachment(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn nothing_is_asked_of_onedrive_until_the_user_connects_it() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.open().await;
    assert!(files.account_is_microsoft && !files.settings.onedrive);
    assert!(files.client.is_none() && !files.can_create);
    for action in ["refresh", "poll", "search"] {
        assert_eq!(
            profile.run(&mut files, action, "", "").await.unwrap(),
            Status::Quiet
        );
    }
    sync::account(&profile.core, profile.account).await.ok();
    assert!(drive.lock().unwrap().requests.is_empty());

    profile
        .run(&mut files, "connect", "", "onedrive")
        .await
        .unwrap();
    assert_eq!(names(&files), ["plan.txt"]);
    let settings = profile
        .core
        .file_connection_settings(profile.account)
        .await
        .unwrap();
    assert!(settings.onedrive);

    profile.run(&mut files, "disconnect", "", "").await.unwrap();
    assert!(files.entries.is_empty() && files.client.is_none());
    assert_eq!(
        profile
            .core
            .file_connection_settings(profile.account)
            .await
            .unwrap(),
        ConnectionSettings::default()
    );
    assert!(drive.lock().unwrap().items.contains_key("a"));
}

#[tokio::test]
async fn waiting_changes_are_dropped_only_when_the_user_says_so() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    let deletion = profile
        .queue(&mut files, "delete", "plan.txt", ("", ""))
        .await;
    let asked = files
        .execute(&profile.core, "disconnect", "", "", None, None, None)
        .await;
    assert!(matches!(asked, Ok(Output::Waiting(1))));
    assert_eq!(profile.state(deletion).await, "queued");
    assert!(files.settings.onedrive);

    profile
        .run(&mut files, "disconnect", "anyway", "")
        .await
        .unwrap();
    let left = store::operations(&profile.core.files_db, profile.account).await;
    assert!(left.unwrap().is_empty());
    assert!(!files.settings.onedrive);
    assert!(drive.lock().unwrap().items.contains_key("a"));
}

#[tokio::test]
async fn a_refusal_that_consent_cannot_lift_does_not_ask_for_it() {
    let drive = drive(|drive| drive.script("GET /me/drive", refusal(403, "accessDenied"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.open().await;
    let error = profile
        .run(&mut files, "connect", "", "onedrive")
        .await
        .err()
        .unwrap();
    assert!(error.contains("organization"), "{error}");
    assert!(!error.contains("Connect OneDrive again"), "{error}");
}

#[tokio::test]
async fn declining_leaves_the_account_as_it_was() {
    let drive = drive(|_| {}).await;
    let profile = profile(&drive).await;
    grant(&profile.refresh, MS_FILES_SCOPE, None);
    let _registration = crate::oauth::providers::TestRegistration::new();
    let error = profile
        .core
        .authorize_onedrive_files(profile.account, |page| {
            // The browser comes back with what Microsoft answers for "Cancel".
            let page = url::Url::parse(&page).unwrap();
            let value = |name: &str| {
                let mut pairs = page.query_pairs();
                pairs.find(|(key, _)| key == name).unwrap().1.into_owned()
            };
            let back = url::Url::parse(&value("redirect_uri")).unwrap();
            let port = back.port().unwrap();
            let state = value("state");
            tokio::spawn(async move {
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                let request = format!(
                    "GET /?error=access_denied&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n"
                );
                stream.write_all(request.as_bytes()).await.unwrap();
                stream.read_to_end(&mut Vec::new()).await.ok();
            });
            Ok(())
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.ends_with("access_denied"), "{error}");
    let mail = profile
        .core
        .tokens
        .access_token(profile.account, Provider::Microsoft)
        .await
        .unwrap();
    assert_eq!(mail, "mail");
    let settings = profile
        .core
        .file_connection_settings(profile.account)
        .await
        .unwrap();
    assert_eq!(settings, ConnectionSettings::default());
    assert!(drive.lock().unwrap().requests.is_empty());
}

#[tokio::test]
async fn a_cancelled_sign_in_connects_nothing() {
    let drive = drive(|_| {}).await;
    let profile = profile(&drive).await;
    grant(&profile.refresh, MS_FILES_SCOPE, None);
    let _registration = crate::oauth::providers::TestRegistration::new();
    let core = profile.core.clone();
    let error = profile
        .core
        .authorize_onedrive_files(profile.account, |_| {
            tokio::spawn(async move {
                // Once the app waits for the browser.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                core.cancel_oauth();
            });
            Ok(())
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.ends_with("sign-in cancelled"), "{error}");
    let settings = profile
        .core
        .file_connection_settings(profile.account)
        .await
        .unwrap();
    assert_eq!(settings, ConnectionSettings::default());
    assert!(drive.lock().unwrap().requests.is_empty());
}

#[tokio::test]
async fn a_lost_sign_in_leads_to_a_new_one() {
    let drive = drive(|_| {}).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    profile
        .core
        .credentials
        .delete(profile.account, Slot::OAuthBundle)
        .unwrap();
    profile
        .core
        .tokens
        .forget_graph_files(profile.account)
        .await;
    // The view offers to connect it again.
    let error = profile
        .run(&mut files, "refresh", "", "")
        .await
        .unwrap_err();
    assert_eq!(error, super::onedrive::RECONNECT);
    assert!(files.client.is_none());

    let _registration = crate::oauth::providers::TestRegistration::new();
    let opened = Arc::new(Mutex::new(false));
    let (core, page) = (profile.core.clone(), opened.clone());
    let error = profile
        .core
        .authorize_onedrive_files(profile.account, move |_| {
            *page.lock().unwrap() = true;
            tokio::spawn(async move {
                // Once the app waits for the browser.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                core.cancel_oauth();
            });
            Ok(())
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.ends_with("sign-in cancelled"), "{error}");
    assert!(*opened.lock().unwrap());
}

#[tokio::test]
async fn a_change_that_was_made_is_not_called_failed() {
    let drive = drive(|drive| {
        drive.add("a", "root", "a.txt", Some(b"a"));
        drive.add("b", "root", "b.txt", Some(b"b"));
    })
    .await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    drive.lock().unwrap().script(
        "GET /me/drive/root/children",
        refusal(500, "generalException"),
    );
    let chosen = files.selection(0);
    let deleted = files
        .execute(&profile.core, "delete", "", "", chosen.as_ref(), None, None)
        .await;
    assert!(matches!(deleted, Ok(Output::Status(Status::ListNotRead))));
    assert_eq!(names(&files), ["a.txt", "b.txt"]);
    let operations = store::operations(&profile.core.files_db, profile.account)
        .await
        .unwrap();
    assert_eq!(operations[0].state, "completed");
    profile.run(&mut files, "refresh", "", "").await.unwrap();
    assert_eq!(names(&files), ["b.txt"]);
}

#[tokio::test]
async fn a_shortcut_to_a_file_opens_what_the_file_holds_now() {
    let drive = drive(|drive| {
        drive.add_in(
            OWN,
            "shortcut",
            "root",
            "note.txt",
            Some(b""),
            json!({"remoteItem": {"id": "note", "file": {}, "size": 3, "parentReference": {"driveId": OTHER, "id": "their-root"}}}),
        );
        drive.add_in(OTHER, "note", "their-root", "note.txt", Some(b"old"), json!({}));
    })
    .await;
    let profile = profile(&drive).await;
    let files = profile.connected().await;
    let Entry::Remote(shortcut) = &files.entries[0] else {
        panic!("no shortcut");
    };
    let read = async |offline: bool| {
        let path = super::cache::content(
            &profile.core,
            profile.account,
            files.cached_space.unwrap(),
            shortcut,
            files.client.as_ref().filter(|_| !offline),
            offline,
        )
        .await?;
        Ok::<_, crate::error::CoreError>(std::fs::read(path).unwrap())
    };
    assert_eq!(read(false).await.unwrap(), b"old");
    drive
        .lock()
        .unwrap()
        .put("", "", b"new".to_vec(), Some("note"));
    assert_eq!(read(false).await.unwrap(), b"new");
    // A download that fails leaves the copy that is there.
    drive
        .lock()
        .unwrap()
        .script("GET /drives/other-drive/items/note", silence());
    assert!(read(false).await.is_err());
    assert_eq!(read(true).await.unwrap(), b"new");
}

#[tokio::test]
async fn an_id_is_the_same_in_small_and_capital_letters() {
    let drive = drive(|_| {}).await;
    let profile = profile(&drive).await;
    let files = profile.connected().await;
    changes(
        &drive,
        vec![
            folder("D8EBBD13A0551216!sf1", "root"),
            file("D8EBBD13A0551216!sa1", "d8ebbd13a0551216!sf1"),
            file("d8ebbd13a0551216!sa1", "D8EBBD13A0551216!sf1"),
            file("d8ebbd13a0551216!sb2", "d8ebbd13a0551216!sf1"),
            // Work ids look different, and their case counts.
            file("b!a", "root"),
            file("B!a", "root"),
        ],
        DELTA,
        "token=1",
    );
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(profile.cached(&files, None).await.len(), 3);
    let folder = Some("D8EBBD13A0551216!sf1");
    assert_eq!(profile.cached(&files, folder).await.len(), 2);
    changes(&drive, vec![gone("D8EBBD13A0551216!sb2")], DELTA, "token=2");
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(
        profile.cached(&files, folder).await,
        ["d8ebbd13a0551216!sa1"]
    );
}

#[tokio::test]
async fn a_drive_id_without_its_leading_zero_is_the_same_drive() {
    let item = json!({
        "id": "24470056F5C3E43!s1", "name": "plan.txt", "eTag": "e1", "file": {}, "size": 1,
        "parentReference": {"driveId": "24470056f5c3e43", "id": "24470056f5c3e43!sroot"},
    });
    let drive = drive(|drive| {
        drive.script(
            "GET /me/drive",
            reply(
                200,
                json!({"id": "024470056F5C3E43", "driveType": "personal"}),
            ),
        );
        drive.script(
            "GET /me/drive/root",
            reply(200, json!({"id": "024470056F5C3E43!sroot"})),
        );
        drive.script(
            "GET /me/drive/root/children",
            reply(200, json!({"value": [item.clone()]})),
        );
        drive.script("PATCH /me/drive/items/", reply(200, item.clone()));
        let work = json!({"value": [{
            "id": "01ABC", "name": "work.txt", "file": {},
            "parentReference": {"driveId": "b!0aF", "id": "01DEF"},
        }]});
        drive.script("GET /me/drive/root/children", reply(200, work));
    })
    .await;
    let client = client(&drive).await;
    let node = listed(&client, None, "plan.txt").await;
    assert_eq!(node.id, "24470056F5C3E43!s1");
    assert_eq!(node.parent_id, None);
    assert!(node.my_rights.may_share && !node.is_foreign());
    client.move_item(&node, None, "plan.txt").await.unwrap();
    changes(&drive, vec![gone("24470056f5c3e43!s1")], DELTA, "token=1");
    let page = client.delta_page(None).await.unwrap().unwrap();
    assert!(matches!(&page.changes[..], [super::onedrive::Change::Gone(id)] if *id == node.id));
    let node = listed(&client, None, "work.txt").await;
    assert_eq!(node.id, "drive:b!0aF:01ABC");
}

/// A OneDrive for work names only the item's tag among its changes, and a
/// folder's list has the content's as well.
#[tokio::test]
async fn a_file_kept_offline_opens_after_the_changes_were_read() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    let chosen = files.selection(0);
    files
        .execute(
            &profile.core,
            "keep-offline",
            "",
            "",
            chosen.as_ref(),
            None,
            None,
        )
        .await
        .unwrap();
    let space = files.cached_space.unwrap();
    let open = async || {
        let nodes = store::cached(&profile.core.files_db, space, None, String::new())
            .await
            .unwrap();
        let path =
            super::cache::content(&profile.core, profile.account, space, &nodes[0], None, true)
                .await?;
        Ok::<_, crate::error::CoreError>(std::fs::read(path).unwrap())
    };
    let mut change = file("a", "root");
    change["name"] = json!("plan.txt");
    changes(&drive, vec![change.clone()], DELTA, "token=1");
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(open().await.unwrap(), b"plan");

    // The item got another tag, and what is in it is the same.
    let now = |etag: &str, ctag: &str| {
        let mut now = change.clone();
        now["eTag"] = json!(etag);
        now["cTag"] = json!(ctag);
        reply(200, now)
    };
    let mut told = change.clone();
    told["eTag"] = json!("e2");
    // It can't be reached, or refuses the token and the renewed one.
    let refused = || refusal(401, "InvalidAuthenticationToken");
    for answers in [vec![silence()], vec![refused(), refused()]] {
        for answer in answers {
            drive
                .lock()
                .unwrap()
                .script("GET /me/drive/items/a", answer);
        }
        changes(&drive, vec![told.clone()], DELTA, "token=2");
        assert!(sync::account(&profile.core, profile.account).await.is_err());
        assert_eq!(open().await.unwrap(), b"plan");
    }
    // The changes that broke off are read once more.
    drive
        .lock()
        .unwrap()
        .script("GET /me/drive/items/a", now("e2", "c1"));
    changes(&drive, vec![told.clone()], DELTA, "token=2");
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(open().await.unwrap(), b"plan");
    // Told once more, it isn't asked for again.
    let asked = drive.lock().unwrap().requests.len();
    changes(&drive, vec![told.clone()], DELTA, "token=3");
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(open().await.unwrap(), b"plan");
    let asked = drive.lock().unwrap().requests[asked..]
        .iter()
        .any(|request| request.path == "/me/drive/items/a");
    assert!(!asked);

    // Another version is not the one that was kept.
    told["eTag"] = json!("e3");
    drive
        .lock()
        .unwrap()
        .script("GET /me/drive/items/a", now("e3", "c2"));
    changes(&drive, vec![told], DELTA, "token=4");
    sync::account(&profile.core, profile.account).await.unwrap();
    assert!(open().await.is_err());
}

#[tokio::test]
async fn a_token_is_kept_and_renewed_when_graph_refuses_it() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    // The kept token stays in use, whatever a new one would be.
    grant(&profile.refresh, MS_FILES_SCOPE, Some("renewed"));
    profile.run(&mut files, "refresh", "", "").await.unwrap();
    let last = |drive: &Shared| {
        let drive = drive.lock().unwrap();
        drive
            .requests
            .last()
            .unwrap()
            .header("authorization")
            .unwrap()
            .to_owned()
    };
    assert_eq!(last(&drive), "Bearer files");
    drive.lock().unwrap().token = Some("renewed");
    profile.run(&mut files, "refresh", "", "").await.unwrap();
    assert_eq!(last(&drive), "Bearer renewed");

    // The user took the permission back.
    drive.lock().unwrap().token = Some("another");
    grant(&profile.refresh, MS_FILES_SCOPE, None);
    let error = profile
        .run(&mut files, "refresh", "", "")
        .await
        .unwrap_err();
    assert!(error.contains("Connect OneDrive again"), "{error}");
    assert!(files.client.is_none() && files.cached_space.is_none());
}

#[tokio::test]
async fn the_kept_list_shows_while_onedrive_cannot_be_reached() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    drive
        .lock()
        .unwrap()
        .script("GET /me/drive/root/children", silence());
    profile.run(&mut files, "refresh", "", "").await.unwrap();
    assert!(files.offline);
    assert_eq!(names(&files), ["plan.txt"]);
}

#[tokio::test]
async fn pages_are_ordered_together_and_end() {
    let drive = drive(|drive| {
        let next = format!("{}me/drive/root/children?$skiptoken=2", drive.base);
        drive.script(
            "GET /me/drive/root/children",
            reply(
                200,
                json!({"@odata.nextLink": next, "value": [
                {"id": "b", "name": "b.txt", "file": {}, "size": 1},
                {"id": "d", "name": "d.txt", "file": {}, "size": 1}]}),
            ),
        );
        drive.script(
            "GET /me/drive/root/children",
            reply(
                200,
                json!({"value": [
                {"id": "a", "name": "a.txt", "file": {}, "size": 1},
                {"id": "n", "name": "Notebook", "package": {"type": "oneNote"}}]}),
            ),
        );
    })
    .await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    assert_eq!(names(&files), ["b.txt", "d.txt"]);
    profile.run(&mut files, "more", "", "").await.unwrap();
    assert_eq!(names(&files), ["a.txt", "b.txt", "d.txt", "Notebook"]);
    let asked = drive.lock().unwrap().requests.len();
    profile.run(&mut files, "more", "", "").await.unwrap();
    assert_eq!(names(&files).len(), 4);
    assert_eq!(drive.lock().unwrap().requests.len(), asked);
    let Entry::Remote(notebook) = &files.entries[3] else {
        panic!("no notebook");
    };
    assert!(!notebook.is_directory() && !notebook.my_rights.may_read);
    assert!(!notebook.my_rights.modify());
}

#[tokio::test]
async fn an_action_goes_to_the_chosen_file_or_to_none() {
    let drive = drive(|drive| {
        for (id, name) in [("a", "a.txt"), ("b", "b.txt"), ("d", "d.txt")] {
            drive.add(id, "root", name, Some(b"x"));
        }
        let next = format!("{}me/drive/root/children?$skiptoken=2", drive.base);
        let row = |id: &str| json!({"id": id, "eTag": "e1", "name": format!("{id}.txt"), "file": {}, "size": 1});
        drive.script(
            "GET /me/drive/root/children",
            reply(
                200,
                json!({"@odata.nextLink": next, "value": [row("b"), row("d")]}),
            ),
        );
        drive.script(
            "GET /me/drive/root/children",
            reply(200, json!({"value": [row("a")]})),
        );
    })
    .await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    let chosen = files.selection(0).unwrap();
    profile.run(&mut files, "more", "", "").await.unwrap();
    assert_eq!(names(&files), ["a.txt", "b.txt", "d.txt"]);

    // The row now holds a.txt, so nothing is done.
    for action in ["delete", "rename", "move", "share", "copy"] {
        let refused = files
            .execute(&profile.core, action, "x", "", Some(&chosen), None, None)
            .await;
        assert!(refused.is_err(), "{action}");
    }
    let Ok(Output::Operations(operations)) = files
        .execute(&profile.core, "transfers", "", "", None, None, None)
        .await
    else {
        panic!("no operations");
    };
    assert!(operations.is_empty());

    let moved = files.selection(1).unwrap();
    assert_eq!(moved.identity, chosen.identity);
    files
        .execute(&profile.core, "delete", "", "", Some(&moved), None, None)
        .await
        .unwrap();
    let drive = drive.lock().unwrap();
    let left = drive.items.keys().map(String::as_str).collect::<Vec<_>>();
    assert!(!left.contains(&"b"));
    assert!(left.contains(&"a") && left.contains(&"d"));
    assert!(drive.requests.iter().all(|request| {
        request.method == "GET" || request.line() == "DELETE /me/drive/items/b"
    }));
}

fn changes(drive: &Shared, page: Vec<Value>, link: &'static str, to: &str) {
    let mut drive = drive.lock().unwrap();
    let to = format!("{}me/drive/root/delta?{to}", drive.base);
    drive.script(
        "GET /me/drive/root/delta",
        reply(200, json!({"value": page, link: to})),
    );
}

/// A changed file, without the cTag that a OneDrive for work leaves out.
fn file(id: &str, parent: &str) -> Value {
    json!({"id": id, "name": id, "size": 1, "file": {}, "eTag": "e1", "parentReference": {"id": parent, "driveId": OWN}})
}

fn folder(id: &str, parent: &str) -> Value {
    json!({"id": id, "name": id, "folder": {}, "parentReference": {"id": parent, "driveId": OWN}})
}

fn gone(id: &str) -> Value {
    json!({"id": id, "deleted": {"state": "deleted"}})
}

const NEXT: &str = "@odata.nextLink";
const DELTA: &str = "@odata.deltaLink";

#[tokio::test]
async fn changes_are_put_in_as_onedrive_tells_them() {
    let drive = drive(|_| {}).await;
    let profile = profile(&drive).await;
    let files = profile.connected().await;
    let root = json!({"id": "root", "name": "root", "root": {}, "folder": {}});
    changes(
        &drive,
        vec![
            root,
            folder("old", "root"),
            file("kept", "old"),
            file("lost", "old"),
        ],
        NEXT,
        "page=2",
    );
    changes(
        &drive,
        vec![
            folder("inner", "old"),
            file("deep", "inner"),
            file("twice", "root"),
        ],
        DELTA,
        "token=1",
    );
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(profile.cached(&files, None).await, ["old", "twice"]);
    assert_eq!(
        profile.cached(&files, Some("old")).await,
        ["inner", "kept", "lost"]
    );

    // The folder goes, what moved out of it stays, and the last word on an
    // item counts.
    changes(
        &drive,
        vec![
            gone("old"),
            file("kept", "root"),
            gone("twice"),
            file("back", "root"),
        ],
        NEXT,
        "page=3",
    );
    changes(
        &drive,
        vec![file("twice", "root"), gone("back")],
        DELTA,
        "token=2",
    );
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(profile.cached(&files, None).await, ["kept", "twice"]);
    for parent in ["old", "inner"] {
        assert!(profile.cached(&files, Some(parent)).await.is_empty());
    }
    let queries = drive
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/delta"))
        .map(|request| request.query.clone())
        .collect::<Vec<_>>();
    assert_eq!(queries[1..], ["page=2", "token=1", "page=3"]);

    // An answer that doesn't say how to go on changes nothing.
    drive.lock().unwrap().script(
        "GET /me/drive/root/delta",
        reply(200, json!({"value": [gone("kept")]})),
    );
    assert!(sync::account(&profile.core, profile.account).await.is_err());
    assert_eq!(profile.cached(&files, None).await, ["kept", "twice"]);
}

#[tokio::test]
async fn an_expired_cursor_reads_the_drive_again() {
    let drive = drive(|drive| {
        drive.add_in(
            OWN,
            "shortcut",
            "root",
            "Team",
            None,
            json!({"remoteItem": {"id": "team", "folder": {}, "parentReference": {"driveId": OTHER, "id": "their-root"}}}),
        );
        drive.add_in(OTHER, "team", "their-root", "Team", None, json!({}));
        drive.add_in(OTHER, "note", "team", "note.txt", Some(b"shared"), json!({}));
    })
    .await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    let shortcut = drive.lock().unwrap().json("shortcut");
    changes(
        &drive,
        vec![shortcut.clone(), file("stale", "root")],
        DELTA,
        "token=1",
    );
    sync::account(&profile.core, profile.account).await.unwrap();
    // Opening the shared folder keeps its list as well.
    let chosen = files.selection(0);
    files
        .execute(&profile.core, "enter", "", "", chosen.as_ref(), None, None)
        .await
        .unwrap();
    assert_eq!(names(&files), ["note.txt"]);
    let team = Some("drive:other-drive:team");
    assert_eq!(profile.cached(&files, team).await, ["note.txt"]);

    drive
        .lock()
        .unwrap()
        .script("GET /me/drive/root/delta", refusal(410, "resyncRequired"));
    changes(
        &drive,
        vec![shortcut, file("fresh", "root")],
        DELTA,
        "token=2",
    );
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(profile.cached(&files, None).await, ["Team", "fresh"]);
    assert_eq!(profile.cached(&files, team).await, ["note.txt"]);

    changes(&drive, vec![gone("shortcut")], DELTA, "token=3");
    sync::account(&profile.core, profile.account).await.unwrap();
    assert_eq!(profile.cached(&files, None).await, ["fresh"]);
    assert!(profile.cached(&files, team).await.is_empty());
}

#[tokio::test]
async fn a_resumed_upload_replaces_nothing() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"theirs"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    files.offline = true;
    files.collision = CollisionPolicy::Replace;
    let (_directory, path) = local(b"mine");
    let queued = files
        .execute(
            &profile.core,
            "upload",
            "",
            "",
            None,
            Some(path),
            Some("plan.txt"),
        )
        .await;
    let Ok(Output::Status(Status::Queued(id))) = queued else {
        panic!("not queued");
    };
    let error = profile.resume(&mut files, id).await.err().unwrap();
    assert!(error.contains("already exists"), "{error}");
    assert!(
        drive
            .lock()
            .unwrap()
            .lines()
            .contains(&"POST /me/drive/items/root:/plan.txt:/createUploadSession".to_owned())
    );
    assert_eq!(
        drive.lock().unwrap().content("root", "plan.txt").unwrap(),
        b"theirs"
    );
    assert!(matches!(files.client, Some(FileClient::OneDrive(_))));
}

#[tokio::test]
async fn a_waiting_change_never_undoes_a_later_name_or_place() {
    let later: [(&str, Later); 3] = [
        ("nothing", |_| {}),
        ("a name", |drive| {
            let item = drive.items.get_mut("a").unwrap();
            item.name = "newer.txt".into();
            item.version += 1;
        }),
        ("a place", |drive| {
            let item = drive.items.get_mut("a").unwrap();
            item.parent = "newer".into();
            item.version += 1;
        }),
    ];
    for (action, target) in [
        ("rename", ("other.txt", "")),
        ("move", ("plan.txt", "/Older")),
        ("delete", ("", "")),
    ] {
        for (what, change) in later {
            let drive = drive(|drive| {
                drive.add("a", "root", "plan.txt", Some(b"plan"));
                drive.add("older", "root", "Older", None);
                drive.add("newer", "root", "Newer", None);
            })
            .await;
            let profile = profile(&drive).await;
            let mut files = profile.connected().await;
            let waited = profile.queue(&mut files, action, "plan.txt", target).await;
            change(&mut drive.lock().unwrap());
            if what == "nothing" {
                profile.resume(&mut files, waited).await.unwrap();
                assert_eq!(profile.state(waited).await, "completed", "{action}");
                continue;
            }
            profile.assert_refused(&mut files, waited).await;
            let drive = drive.lock().unwrap();
            let (parent, name) = match what {
                "a name" => ("root", "newer.txt"),
                _ => ("newer", "plan.txt"),
            };
            let kept = drive.content(parent, name);
            assert_eq!(kept.as_deref(), Some(&b"plan"[..]), "{action} after {what}");
        }
    }
}

#[tokio::test]
async fn a_waiting_deletion_of_what_is_gone_is_done() {
    for (action, name) in [("rename", "other.txt"), ("delete", "")] {
        let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
        let profile = profile(&drive).await;
        let mut files = profile.connected().await;
        let waited = profile
            .queue(&mut files, action, "plan.txt", (name, ""))
            .await;
        drive.lock().unwrap().items.remove("a");
        if action == "delete" {
            profile.resume(&mut files, waited).await.unwrap();
        } else {
            profile.assert_refused(&mut files, waited).await;
        }
    }
}

#[tokio::test]
async fn a_waiting_deletion_of_a_folder_never_takes_what_came_later() {
    let later: [(&str, bool, Later); 5] = [
        ("nothing", true, |_| {}),
        ("a tag of its own", true, |drive| {
            drive.items.get_mut("reports").unwrap().version += 1;
        }),
        ("a file", false, |drive| {
            drive.add("later", "reports", "later.txt", Some(b"mine"));
        }),
        ("a file further down", false, |drive| {
            drive.add("later", "old", "later.txt", Some(b""));
        }),
        ("another content", false, |drive| {
            drive.put("old", "sum.txt", b"2".to_vec(), None);
        }),
    ];
    for folder_tags in [true, false] {
        for (what, goes, change) in later {
            let drive = drive(|drive| {
                drive.folder_tags = folder_tags;
                drive.add("reports", "root", "Reports", None);
                drive.add("old", "reports", "Old", None);
                drive.add("sum", "old", "sum.txt", Some(b"1"));
            })
            .await;
            let profile = profile(&drive).await;
            let mut files = profile.connected().await;
            let waited = profile
                .queue(&mut files, "delete", "Reports", ("", ""))
                .await;
            change(&mut drive.lock().unwrap());
            if goes {
                profile.resume(&mut files, waited).await.unwrap();
            } else {
                profile.assert_refused(&mut files, waited).await;
            }
            let there = drive.lock().unwrap().items.contains_key("reports");
            assert_eq!(there, !goes, "{what}, {folder_tags}");
        }
    }
}

#[test]
fn a_folder_nobody_can_tell_of_counts_as_changed() {
    let whole = FileNode {
        modified: Some("2026-10-02T12:00:00Z".into()),
        drive_contents: Some(DriveContents {
            tag: None,
            size: Some(1),
            children: Some(1),
        }),
        ..Default::default()
    };
    assert!(same_contents(&whole, &whole));
    let mut unclear = [whole.clone(), whole.clone(), whole.clone(), whole.clone()];
    unclear[0].modified = None;
    unclear[1].drive_contents = None;
    unclear[2].drive_contents.as_mut().unwrap().size = None;
    unclear[3].drive_contents.as_mut().unwrap().children = None;
    for node in unclear {
        assert!(!same_contents(&node, &node));
    }
}

#[tokio::test]
async fn a_waiting_change_goes_to_no_other_drive() {
    let drive = drive(|drive| drive.add("a", "root", "plan.txt", Some(b"plan"))).await;
    let profile = profile(&drive).await;
    let mut files = profile.connected().await;
    let folder = profile
        .queue(&mut files, "folder", "plan.txt", ("Reports", ""))
        .await;
    let deletion = profile
        .queue(&mut files, "delete", "plan.txt", ("", ""))
        .await;
    profile
        .core
        .files_db
        .write(|c| {
            c.execute("UPDATE spaces SET remote_id='EARLIER-DRIVE'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    for waited in [folder, deletion] {
        profile.assert_refused(&mut files, waited).await;
    }
    let drive = drive.lock().unwrap();
    assert_eq!(drive.items.keys().collect::<Vec<_>>(), ["a"]);
}
