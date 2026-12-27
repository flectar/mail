//! Changes that waited for a connection and are resumed from Transfers, with a
//! small JMAP server that treats names as the file storage draft says.
use super::{
    CollisionPolicy, ConnectionSettings, jmap,
    service::{Entry, FilesService, Output, Status},
    store,
};
use crate::{
    Core,
    accounts::credentials::{DevelopmentFileCredentialStore, Slot},
    config::Paths,
    db::testutil,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Storage {
    account: &'static str,
    /// Another storage that the same person can use.
    team: Option<Box<Storage>>,
    /// Whether somebody has shared one more, which comes first in the list.
    shared: bool,
    /// Leaves out what the storage was like before a change.
    forgetful: bool,
    /// Makes a change and says that a part of it failed.
    partly: bool,
    /// Id, name, parent and content. An item without content is a folder.
    items: Vec<(String, String, Option<String>, Option<String>)>,
    state: u32,
    blobs: Vec<String>,
    /// What each change asked for.
    changes: Vec<Value>,
    /// What becomes of a request for a further page of a list.
    further: Further,
    /// The requests that never get an answer.
    silent: Vec<tokio::net::TcpStream>,
}

#[derive(Clone, Copy, Default)]
enum Further {
    #[default]
    Answered,
    Silent,
    Lost,
}

impl Storage {
    fn node(&self, id: &str) -> Option<Value> {
        let (id, name, parent, content) = self.items.iter().find(|item| item.0 == id)?;
        Some(json!({
            "id": id, "name": name, "parentId": parent, "blobId": content,
            "nodeType": if content.is_some() { "file" } else { "directory" },
            "myRights": {
                "mayRead": true, "mayAddChildren": true, "mayRename": true,
                "mayDelete": true, "mayModifyContent": true, "mayShare": true,
            },
        }))
    }

    /// Makes room for `name`, or says that it's taken.
    fn claim(&mut self, id: &str, parent: &Option<String>, name: &str, args: &Value) -> bool {
        let any_case = args["compareCaseInsensitively"] == true;
        let holder = self.items.iter().position(|item| {
            item.0 != id
                && item.2 == *parent
                && (item.1 == name || any_case && item.1.eq_ignore_ascii_case(name))
        });
        match (holder, args["onExists"].as_str()) {
            (None, _) => true,
            (Some(holder), Some("replace" | "newest")) => {
                self.items.remove(holder);
                true
            }
            _ => false,
        }
    }

    fn set(&mut self, args: &Value) -> Value {
        self.changes.push(args.clone());
        let old = format!("s{}", self.state);
        assert_eq!(args["ifInState"], old);
        let account = self.account;
        let refused = |list: &str, key: &str| {
            json!({
                "accountId": account, "oldState": old, "newState": old,
                list: {key: {"type": "alreadyExists"}},
            })
        };
        for (key, new) in args["create"].as_object().into_iter().flatten() {
            let parent = new["parentId"].as_str().map(str::to_owned);
            let name = new["name"].as_str().unwrap().to_owned();
            let answer = refused("notCreated", key);
            if !self.claim("", &parent, &name, args) {
                return answer;
            }
            let blob = new["blobId"].as_str().unwrap();
            let content = self.blobs[blob.parse::<usize>().unwrap()].clone();
            self.items
                .push((format!("created{blob}"), name, parent, Some(content)));
        }
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            let item = self.items.iter().find(|i| i.0 == *id).unwrap().clone();
            let name = patch["name"].as_str().unwrap_or(&item.1).to_owned();
            let content = match patch["blobId"].as_str() {
                Some(blob) => Some(self.blobs[blob.parse::<usize>().unwrap()].clone()),
                None => item.3,
            };
            let answer = refused("notUpdated", id);
            if !self.claim(id, &item.2, &name, args) {
                return answer;
            }
            let item = self.items.iter_mut().find(|i| i.0 == *id).unwrap();
            (item.1, item.3) = (name, content);
        }
        for id in args["destroy"].as_array().into_iter().flatten() {
            self.items
                .retain(|item| item.0 != *id && item.2.as_deref() != id.as_str());
        }
        self.state += 1;
        let mut answer = json!({
            "accountId": self.account, "oldState": old, "newState": format!("s{}", self.state),
        });
        if self.forgetful {
            answer.as_object_mut().unwrap().remove("oldState");
        }
        if self.partly {
            answer["notCreated"] = json!({"other": {"type": "overQuota"}});
        }
        answer
    }

    /// Takes an item from another storage.
    fn copy(&mut self, args: &Value) -> Value {
        let old = format!("s{}", self.state);
        assert_eq!(args["ifInState"], old);
        let (source, new) = args["create"].as_object().unwrap().iter().next().unwrap();
        let name = new["name"].as_str().unwrap().to_owned();
        assert!(self.claim("", &None, &name, args));
        self.state += 1;
        let id = format!("copied{}", self.state);
        self.items
            .push((id.clone(), name, None, Some(format!("copy of {source}"))));
        json!({
            "accountId": self.account, "fromAccountId": args["fromAccountId"],
            "oldState": old, "newState": format!("s{}", self.state),
            "created": {source: {"id": id}},
        })
    }

    fn answer(&mut self, path: &str, body: &str) -> Value {
        if path == "/.well-known/jmap" {
            let storage = |name: &str| {
                json!({"name": name, "isReadOnly": false, "accountCapabilities": {
                    jmap::CAPABILITY: {
                        "fileNodeQuerySortOptions": ["name", "nodeType"],
                        "mayCreateTopLevelFileNode": true,
                    },
                }})
            };
            let mut accounts = json!({"mine": storage("Mine"), "team": storage("Team")});
            if self.shared {
                accounts["club"] = storage("Club");
            }
            return json!({
                "capabilities": {"urn:ietf:params:jmap:core": {}, jmap::CAPABILITY: {}},
                "primaryAccounts": {jmap::CAPABILITY: "mine"},
                "accounts": accounts,
                "apiUrl": "/jmap", "uploadUrl": "/upload/{accountId}",
                "downloadUrl": "/download/{accountId}/{blobId}/{name}?type={type}",
            });
        }
        if let Some(account) = path.strip_prefix("/upload/") {
            if account != self.account {
                return self.team.as_mut().unwrap().answer(path, body);
            }
            self.blobs.push(body.into());
            let blob = (self.blobs.len() - 1).to_string();
            return json!({"accountId": account, "blobId": blob, "type": "text/plain"});
        }
        let request = serde_json::from_str::<Value>(body).unwrap();
        let call = &request["methodCalls"][0];
        let (method, args) = (call[0].as_str().unwrap(), &call[1]);
        if args["accountId"] != self.account {
            return self.team.as_mut().unwrap().answer(path, body);
        }
        let account = self.account;
        let state = format!("s{}", self.state);
        let result = match method {
            "FileNode/query" => {
                let parent = args["filter"]["parentId"].as_str();
                let mut found = self
                    .items
                    .iter()
                    .filter(|item| item.2.as_deref() == parent)
                    .collect::<Vec<_>>();
                found.sort_by(|one, other| one.1.cmp(&other.1));
                let total = found.len();
                let ids = found
                    .iter()
                    .skip(args["position"].as_u64().unwrap() as usize)
                    .take(args["limit"].as_u64().unwrap() as usize)
                    .map(|item| &item.0)
                    .collect::<Vec<_>>();
                // It moves on only when the folder itself has changed.
                let query = format!("q{total}");
                json!({"accountId": account, "ids": ids, "total": total, "queryState": query})
            }
            "FileNode/get" => {
                let ids = args["ids"].as_array().unwrap().iter();
                let list = ids
                    .filter_map(|id| self.node(id.as_str().unwrap()))
                    .collect::<Vec<_>>();
                json!({"accountId": account, "list": list, "state": state})
            }
            "FileNode/changes" => {
                assert_eq!(args["sinceState"], state);
                json!({"accountId": account, "newState": state, "created": [], "updated": [], "destroyed": []})
            }
            "FileNode/set" => self.set(args),
            "FileNode/copy" => self.copy(args),
            _ => panic!("unexpected {method}"),
        };
        json!({"methodResponses": [[method, result, "files"]]})
    }

    /// The files in the folder and what they hold.
    fn files(&self) -> Vec<(&str, &str)> {
        let mut files = self
            .items
            .iter()
            .filter_map(|item| Some((item.1.as_str(), item.3.as_deref()?)))
            .collect::<Vec<_>>();
        files.sort();
        files
    }
}

async fn serve(storage: Arc<Mutex<Storage>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut bytes = Vec::new();
            let (head, body) = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
                let text = String::from_utf8_lossy(&bytes).into_owned();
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
                    break (head.to_owned(), body.to_owned());
                }
            };
            let path = head.split(' ').nth(1).unwrap().to_owned();
            if body.contains("FileNode/query") && !body.contains("\"position\":0") {
                let mut storage = storage.lock().unwrap();
                let further = storage.further;
                match further {
                    Further::Answered => {}
                    Further::Silent => {
                        storage.silent.push(stream);
                        continue;
                    }
                    Further::Lost => continue,
                }
            }
            let answer = storage.lock().unwrap().answer(&path, &body).to_string();
            let length = answer.len();
            stream
                .write_all(
                    format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{answer}")
                        .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    base
}

struct Profile {
    core: Core,
    files: FilesService,
    storage: Arc<Mutex<Storage>>,
    directory: tempfile::TempDir,
}

impl Profile {
    /// A profile whose Files shows a folder with notes.txt and plan.txt in it,
    /// and lost the connection after "Replace existing" was chosen for a name.
    async fn offline() -> Self {
        let item = |id: &str, name: &str, parent: Option<&str>, content: Option<&str>| {
            (
                id.to_owned(),
                name.to_owned(),
                parent.map(str::to_owned),
                content.map(str::to_owned),
            )
        };
        let storage = Arc::new(Mutex::new(Storage {
            account: "mine",
            team: Some(Box::new(Storage {
                account: "team",
                ..Default::default()
            })),
            items: vec![
                item("docs", "Documents", None, None),
                item("notes", "notes.txt", Some("docs"), Some("notes")),
                item("plan", "plan.txt", Some("docs"), Some("theirs")),
            ],
            ..Default::default()
        }));
        let endpoint = serve(storage.clone()).await;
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
        core.save_file_connection_settings(
            1,
            ConnectionSettings {
                endpoint,
                webdav: false,
                onedrive: false,
            },
        )
        .await
        .unwrap();
        let mut profile = Self {
            core,
            files: FilesService::default(),
            storage,
            directory,
        };
        profile.run("account-id", "1", "storage").await.unwrap();
        profile.run("enter", "", "").await.unwrap();
        assert_eq!(profile.files.entries.len(), 2);
        profile.files.offline = true;
        profile.files.collision = CollisionPolicy::Replace;
        profile.files.case_insensitive = true;
        profile
    }

    /// Connected, with the first of more than two pages of files.
    async fn with_many_files() -> Self {
        let mut profile = Self::offline().await;
        profile.files.offline = false;
        for number in 0..250 {
            let id = format!("more{number:03}");
            let name = format!("{id}.txt");
            let item = (id, name, Some("docs".into()), Some("more".into()));
            profile.storage.lock().unwrap().items.push(item);
        }
        profile.run("refresh", "", "").await.unwrap();
        assert_eq!(profile.files.entries.len(), 100);
        profile
    }

    async fn run(&mut self, action: &str, a: &str, b: &str) -> Result<Output, String> {
        let first = self.files.selection(0);
        self.files
            .execute(&self.core, action, a, b, first.as_ref(), None, None)
            .await
    }

    /// Uploads a file, or puts it in place of the first one in the list.
    async fn send(&mut self, action: &str, name: &str, content: &str) -> Result<Output, String> {
        let path = self.directory.path().join(name);
        std::fs::write(&path, content).unwrap();
        let first = self.files.selection(0);
        self.files
            .execute(&self.core, action, "", "", first.as_ref(), Some(path), None)
            .await
    }

    async fn queue_upload(&mut self, name: &str) -> i64 {
        waiting(self.send("upload", name, "mine").await)
    }

    /// Whether it went through, or the reason its entry gives.
    async fn resume(&mut self, id: i64) -> Result<(), String> {
        let listed = self.run("retry-operation", &id.to_string(), "").await?;
        outcome(listed, id)
    }

    /// It counts as made for an older storage, and stays waiting.
    async fn assert_refused(&mut self, id: i64) {
        let error = self.resume(id).await.err().unwrap();
        assert!(error.contains("storage has changed"), "{error}");
        assert_eq!(self.state(id).await, "queued");
    }

    /// Queues a copy of the item in this row to the top of the other storage.
    async fn queue_copy(&mut self, row: usize, name: &str) -> i64 {
        store::space(&self.core.files_db, 1, "team".into(), "Team".into(), "jmap")
            .await
            .unwrap();
        // What the view shows without a connection.
        self.files.cached_spaces = vec![
            (1, "Mine".into(), "mine".into()),
            (2, "Team".into(), "team".into()),
        ];
        let item = self.files.selection(row);
        waiting(
            self.files
                .execute(
                    &self.core,
                    "copy-space",
                    name,
                    "1|",
                    item.as_ref(),
                    None,
                    None,
                )
                .await,
        )
    }

    /// Makes a waiting change one of the other storage.
    async fn move_to_team(&self, id: i64) {
        let team = store::space(&self.core.files_db, 1, "team".into(), "Team".into(), "jmap")
            .await
            .unwrap();
        self.core
            .files_db
            .write(move |c| {
                c.execute("UPDATE operations SET space_id=?2 WHERE id=?1", [id, team])?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn payload(&self, id: i64, change: Option<Value>) -> Value {
        self.core
            .files_db
            .write(move |c| {
                if let Some(payload) = change {
                    c.execute(
                        "UPDATE operations SET payload_json=?2 WHERE id=?1",
                        rusqlite::params![id, payload.to_string()],
                    )?;
                }
                let payload: String = c.query_row(
                    "SELECT payload_json FROM operations WHERE id=?1",
                    [id],
                    |row| row.get(0),
                )?;
                Ok(serde_json::from_str(&payload)?)
            })
            .await
            .unwrap()
    }

    async fn state(&self, id: i64) -> String {
        store::operations(&self.core.files_db, 1)
            .await
            .unwrap()
            .into_iter()
            .find(|operation| operation.id == id)
            .unwrap()
            .state
    }
}

fn outcome(listed: Output, id: i64) -> Result<(), String> {
    let Output::Operations(listed) = listed else {
        panic!("no list");
    };
    let entry = listed.into_iter().find(|entry| entry.id == id).unwrap();
    if entry.state == "completed" {
        assert_eq!(entry.error, "");
        return Ok(());
    }
    assert_ne!(entry.error, "");
    Err(entry.error)
}

fn waiting(result: Result<Output, String>) -> i64 {
    match result {
        Ok(Output::Status(Status::Queued(id))) => id,
        Ok(_) => panic!("it didn't wait"),
        Err(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn a_resumed_upload_never_replaces_a_file_that_has_its_name() {
    for choice in ["replace", "newest"] {
        let mut profile = Profile::offline().await;
        let id = profile.queue_upload("plan.txt").await;
        // What a version that kept the choice for uploads left behind.
        let mut payload = profile.payload(id, None).await;
        payload["collision"] = json!(choice);
        payload["caseInsensitive"] = json!(true);
        profile.payload(id, Some(payload)).await;

        let resumed = profile.resume(id).await;
        assert!(resumed.err().unwrap().contains("alreadyExists"));
        let storage = profile.storage.lock().unwrap();
        assert_eq!(
            storage.files(),
            [("notes.txt", "notes"), ("plan.txt", "theirs")]
        );
        assert_eq!(storage.changes.len(), 1);
        assert!(storage.changes[0].get("onExists").is_none());
    }
}

#[tokio::test]
async fn a_resumed_upload_with_a_name_of_its_own_arrives() {
    let mut profile = Profile::offline().await;
    // The choice to compare without case was for another dialog too.
    let id = profile.queue_upload("Plan.txt").await;
    profile.resume(id).await.unwrap();
    assert_eq!(profile.state(id).await, "completed");
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("Plan.txt", "mine"),
            ("notes.txt", "notes"),
            ("plan.txt", "theirs")
        ]
    );
}

#[tokio::test]
async fn a_resumed_rename_keeps_what_was_chosen_for_the_name() {
    let mut profile = Profile::offline().await;
    let id = waiting(profile.run("rename", "PLAN.txt", "").await);
    // The view's choice for the next change doesn't count for this one.
    profile.files.collision = CollisionPolicy::Reject;
    profile.files.case_insensitive = false;
    profile.resume(id).await.unwrap();
    assert_eq!(profile.state(id).await, "completed");
    let storage = profile.storage.lock().unwrap();
    assert_eq!(storage.files(), [("PLAN.txt", "notes")]);
    assert_eq!(storage.changes[0]["onExists"], "replace");
    assert_eq!(storage.changes[0]["compareCaseInsensitively"], true);
}

#[tokio::test]
async fn a_change_waits_when_nobody_knows_what_the_storage_was_like() {
    let mut profile = Profile::offline().await;
    let rename = waiting(profile.run("rename", "plan.txt", "").await);
    let upload = profile.queue_upload("new.txt").await;
    for id in [rename, upload] {
        let mut payload = profile.payload(id, None).await;
        assert_eq!(payload["state"], "s0");
        payload["state"] = Value::Null;
        profile.payload(id, Some(payload)).await;
    }
    let resumed = profile.resume(rename).await;
    assert!(resumed.err().unwrap().contains("storage has changed"));
    assert_eq!(profile.state(rename).await, "queued");
    assert!(profile.storage.lock().unwrap().changes.is_empty());

    // An upload touches nothing that is there.
    profile.resume(upload).await.unwrap();
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("new.txt", "mine"),
            ("notes.txt", "notes"),
            ("plan.txt", "theirs")
        ]
    );
}

#[tokio::test]
async fn changes_that_waited_together_go_through_one_after_the_other() {
    let mut profile = Profile::offline().await;
    profile.files.collision = CollisionPolicy::Reject;
    let first = profile.queue_upload("first.txt").await;
    let rename = waiting(profile.run("rename", "renamed.txt", "").await);
    let last = profile.queue_upload("last.txt").await;
    for id in [first, rename, last] {
        assert_eq!(profile.payload(id, None).await["state"], "s0");
    }
    for id in [first, rename, last] {
        profile.resume(id).await.unwrap();
        assert_eq!(profile.state(id).await, "completed");
    }
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("first.txt", "mine"),
            ("last.txt", "mine"),
            ("plan.txt", "theirs"),
            ("renamed.txt", "notes")
        ]
    );
}

#[tokio::test]
async fn a_waiting_change_is_refused_when_somebody_else_changed_the_storage() {
    let mut profile = Profile::offline().await;
    let first = profile.queue_upload("first.txt").await;
    let second = profile.queue_upload("second.txt").await;
    profile.resume(first).await.unwrap();
    profile.storage.lock().unwrap().state += 1;

    profile.assert_refused(second).await;
    assert_eq!(profile.storage.lock().unwrap().changes.len(), 1);
}

#[tokio::test]
async fn an_older_content_never_replaces_a_newer_one() {
    let mut profile = Profile::offline().await;
    let older = waiting(profile.send("replace", "one.txt", "older").await);
    let newer = waiting(profile.send("replace", "two.txt", "newer").await);
    let upload = profile.queue_upload("new.txt").await;
    profile.resume(newer).await.unwrap();
    profile.assert_refused(older).await;
    // The upload after it doesn't bring it back either.
    profile.resume(upload).await.unwrap();
    profile.assert_refused(older).await;
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("new.txt", "mine"),
            ("notes.txt", "newer"),
            ("plan.txt", "theirs")
        ]
    );
}

#[tokio::test]
async fn a_waiting_deletion_never_takes_a_file_that_came_later() {
    let mut profile = Profile::offline().await;
    profile.files.offline = false;
    profile.run("up", "", "").await.unwrap();
    profile.files.offline = true;
    let deletion = waiting(profile.run("delete", "", "").await);
    profile.files.offline = false;
    profile.run("enter", "", "").await.unwrap();
    profile.send("upload", "later.txt", "mine").await.unwrap();

    profile.assert_refused(deletion).await;
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("later.txt", "mine"),
            ("notes.txt", "notes"),
            ("plan.txt", "theirs")
        ]
    );
}

#[tokio::test]
async fn an_upload_still_goes_through_after_a_change_that_went_out_at_once() {
    let mut profile = Profile::offline().await;
    let waited = profile.queue_upload("waited.txt").await;
    profile.files.offline = false;
    profile.send("upload", "now.txt", "mine").await.unwrap();
    assert_eq!(profile.state(waited).await, "queued");

    profile.resume(waited).await.unwrap();
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("notes.txt", "notes"),
            ("now.txt", "mine"),
            ("plan.txt", "theirs"),
            ("waited.txt", "mine")
        ]
    );
}

#[tokio::test]
async fn a_change_moves_only_what_waits_for_its_own_storage() {
    let mut profile = Profile::offline().await;
    let here = profile.queue_upload("here.txt").await;
    let there = profile.queue_upload("there.txt").await;
    profile.move_to_team(there).await;
    profile.resume(here).await.unwrap();
    assert_eq!(profile.payload(there, None).await["state"], "s0");
}

#[tokio::test]
async fn a_copy_moves_what_waits_for_the_storage_it_went_to() {
    let mut profile = Profile::offline().await;
    let here = profile.queue_upload("here.txt").await;
    let there = profile.queue_upload("there.txt").await;
    profile.move_to_team(there).await;
    profile.files.offline = false;
    profile.run("copy-space", "notes.txt", "1|").await.unwrap();
    assert_eq!(
        profile
            .storage
            .lock()
            .unwrap()
            .team
            .as_ref()
            .unwrap()
            .files(),
        [("notes.txt", "copy of notes")]
    );
    assert_eq!(profile.payload(here, None).await["state"], "s0");
    assert_eq!(profile.payload(there, None).await["state"], "s1");
}

#[tokio::test]
async fn nothing_follows_an_answer_that_leaves_the_change_unclear() {
    // The server doesn't say what the storage was like before.
    let mut profile = Profile::offline().await;
    let first = profile.queue_upload("first.txt").await;
    let second = profile.queue_upload("second.txt").await;
    profile.storage.lock().unwrap().forgetful = true;
    profile.resume(first).await.unwrap();
    profile.assert_refused(second).await;

    // A part of the change failed.
    let mut profile = Profile::offline().await;
    let first = profile.queue_upload("first.txt").await;
    let second = profile.queue_upload("second.txt").await;
    profile.storage.lock().unwrap().partly = true;
    let error = profile.resume(first).await.err().unwrap();
    assert!(error.contains("overQuota"), "{error}");
    assert_eq!(profile.state(first).await, "uncertain");
    profile.assert_refused(second).await;
}

#[tokio::test]
async fn a_folder_that_is_not_there_leaves_the_list_as_old_as_it_was() {
    for (action, target) in [("move", "/Missing"), ("copy-space", "0|/Missing")] {
        let mut profile = Profile::offline().await;
        profile.files.offline = false;
        // Somebody else changes something after the list was loaded.
        profile.storage.lock().unwrap().state += 1;
        let error = profile.run(action, "notes.txt", target).await;
        assert!(error.err().unwrap().contains("was not found"));

        let error = profile.run("delete", "", "").await.err().unwrap();
        assert!(error.contains("Storage changed"), "{error}");
        assert!(profile.storage.lock().unwrap().changes.is_empty());
    }
}

#[tokio::test]
async fn a_waiting_copy_goes_to_the_storage_that_was_chosen() {
    let mut profile = Profile::offline().await;
    let copy = profile.queue_copy(0, "notes.txt").await;
    let payload = profile.payload(copy, None).await;
    assert_eq!(payload["b"], "team|");
    profile.storage.lock().unwrap().shared = true;

    // What a version that kept the place in the list left behind.
    let mut earlier = payload.clone();
    earlier["b"] = json!("1|");
    earlier.as_object_mut().unwrap().remove("storageById");
    profile.payload(copy, Some(earlier)).await;
    profile.assert_refused(copy).await;

    profile.payload(copy, Some(payload)).await;
    profile.resume(copy).await.unwrap();
    let storage = profile.storage.lock().unwrap();
    assert_eq!(
        storage.team.as_ref().unwrap().files(),
        [("notes.txt", "copy of notes")]
    );
    assert_eq!(
        storage.files(),
        [("notes.txt", "notes"), ("plan.txt", "theirs")]
    );
}

#[tokio::test]
async fn an_older_copy_never_replaces_a_newer_one_in_another_storage() {
    let mut profile = Profile::offline().await;
    let older = profile.queue_copy(0, "same.txt").await;
    let newer = profile.queue_copy(1, "same.txt").await;
    profile.resume(newer).await.unwrap();
    profile.assert_refused(older).await;
    let storage = profile.storage.lock().unwrap();
    assert_eq!(
        storage.team.as_ref().unwrap().files(),
        [("same.txt", "copy of plan")]
    );
}

#[tokio::test]
async fn a_waiting_copy_replaces_nothing_that_came_later() {
    for (choice, goes) in [
        (CollisionPolicy::Replace, false),
        (CollisionPolicy::Newest, false),
        (CollisionPolicy::Reject, true),
        (CollisionPolicy::Rename, true),
    ] {
        let mut profile = Profile::offline().await;
        profile.files.collision = choice;
        let copy = profile.queue_copy(0, "copy.txt").await;
        profile.files.offline = false;
        profile.run("space", "1", "").await.unwrap();
        profile.send("upload", "later.txt", "mine").await.unwrap();
        if goes {
            profile.resume(copy).await.unwrap();
        } else {
            profile.assert_refused(copy).await;
        }
        let storage = profile.storage.lock().unwrap();
        let files = storage.team.as_ref().unwrap().files();
        assert!(files.contains(&("later.txt", "mine")));
        assert_eq!(files.contains(&("copy.txt", "copy of notes")), goes);
    }
}

#[tokio::test]
async fn a_copy_out_of_a_storage_is_no_change_to_it() {
    let profile = Profile::offline().await;
    let db = &profile.core.files_db;
    let team = store::space(db, 1, "team".into(), "Team".into(), "jmap")
        .await
        .unwrap();
    for (action, to, changes) in [
        ("copy-space", "other|", false),
        ("copy-space", "team|", true),
        ("copy", "", true),
        ("upload", "", true),
    ] {
        let payload = json!({ "b": to }).to_string();
        let id = store::begin(db, 1, Some(team), action.into(), payload)
            .await
            .unwrap();
        store::finish(db, id, "completed", None).await.unwrap();
        let changed = store::changed_later(db, 1, id - 1, "team".into()).await;
        assert_eq!(changed.unwrap(), changes, "{action} to {to}");
    }
}

#[tokio::test]
async fn loading_more_leaves_the_list_as_old_as_it_was() {
    for same_folder in [true, false] {
        let mut profile = Profile::offline().await;
        profile.files.offline = false;
        let add = |storage: &mut Storage, id: String| {
            let name = format!("{id}.txt");
            storage
                .items
                .push((id, name, Some("docs".into()), Some("more".into())));
        };
        for number in 0..150 {
            add(
                &mut profile.storage.lock().unwrap(),
                format!("more{number:03}"),
            );
        }
        profile.run("refresh", "", "").await.unwrap();
        assert_eq!(profile.files.entries.len(), 100);

        // Somebody else changes something before the rest is loaded.
        {
            let mut storage = profile.storage.lock().unwrap();
            storage.state += 1;
            if same_folder {
                add(&mut storage, "theirs".into());
            }
        }
        let more = profile.run("more", "", "").await;
        assert_eq!(more.is_err(), same_folder);
        let shown = if same_folder { 100 } else { 152 };
        assert_eq!(profile.files.entries.len(), shown);

        let error = profile.run("delete", "", "").await.err().unwrap();
        assert!(error.contains("Storage changed"), "{error}");
        assert!(profile.storage.lock().unwrap().changes.is_empty());
    }
}

#[tokio::test]
async fn the_whole_list_is_counted_and_not_what_is_loaded() {
    let mut profile = Profile::offline().await;
    profile.files.offline = false;
    for number in 0..150 {
        let id = format!("more{number:03}");
        let name = format!("{id}.txt");
        let item = (id, name, Some("docs".into()), Some("more".into()));
        profile.storage.lock().unwrap().items.push(item);
    }
    for (action, loaded) in [
        ("refresh", 100),
        ("poll", 100),
        ("more", 152),
        ("poll", 152),
    ] {
        let Ok(Output::Status(status)) = profile.run(action, "", "").await else {
            panic!("no status after {action}");
        };
        assert_eq!(status, Status::Items(152), "{action}");
        assert_eq!(profile.files.entries.len(), loaded);
    }

    // Some of what the server found is left out here, so its number is wrong.
    let Ok(Output::Status(status)) = profile
        .run("filter", r#"{"sort":"name","maxSize":1000}"#, "")
        .await
    else {
        panic!("no status");
    };
    assert_eq!(status, Status::Quiet);
    assert!(profile.files.next.is_some());
}

/// The preview of a file far down the list would otherwise lose it.
#[tokio::test]
async fn a_change_leaves_as_much_of_the_list_as_was_loaded() {
    let mut profile = Profile::with_many_files().await;
    profile.run("rename", "first.txt", "").await.unwrap();
    assert_eq!(profile.files.entries.len(), 100);
    profile.run("more", "", "").await.unwrap();
    profile.run("rename", "second.txt", "").await.unwrap();
    assert_eq!(profile.files.entries.len(), 200);
    assert!(profile.files.next.is_some());
}

/// The server has confirmed it by then.
#[tokio::test]
async fn a_change_is_completed_before_the_list_is_loaded_on() {
    let mut profile = Profile::with_many_files().await;
    profile.run("more", "", "").await.unwrap();
    let storage = profile.storage.clone();
    storage.lock().unwrap().further = Further::Silent;
    let asked = async {
        while storage.lock().unwrap().silent.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    // As Cancel does, and closing the app.
    tokio::select! {
        _ = profile.run("rename", "first.txt", "") => panic!("the page came"),
        () = asked => {}
    }
    let Ok(Output::Operations(listed)) = profile.run("transfers", "", "").await else {
        panic!("no list");
    };
    let entry = (listed[0].state.as_str(), listed[0].error.as_str());
    assert_eq!(entry, ("completed", ""));
}

#[tokio::test]
async fn a_page_that_is_lost_after_a_change_leaves_the_list_as_it_is_now() {
    let mut profile = Profile::with_many_files().await;
    profile.run("more", "", "").await.unwrap();
    profile.storage.lock().unwrap().further = Further::Lost;
    profile.run("rename", "first.txt", "").await.unwrap();
    assert!(!profile.files.offline);
    assert_eq!(profile.files.entries.len(), 100);
    assert!(profile.files.next.is_some());
    let Entry::Remote(first) = &profile.files.entries[0] else {
        panic!("no file");
    };
    assert_eq!(first.name, "first.txt");

    // Scrolling goes on from there.
    profile.storage.lock().unwrap().further = Further::Answered;
    profile.run("more", "", "").await.unwrap();
    assert_eq!(profile.files.entries.len(), 200);
}

/// The server's search is wider than what was asked for.
#[tokio::test]
async fn the_list_goes_on_after_a_page_without_a_match() {
    let mut profile = Profile::offline().await;
    profile.files.offline = false;
    for number in 0..250 {
        let mark = if (50..200).contains(&number) {
            ""
        } else {
            "[x]"
        };
        let name = format!("{number:03}{mark}.txt");
        let item = (format!("top{number:03}"), name, None, Some("top".into()));
        profile.storage.lock().unwrap().items.push(item);
    }
    profile.run("search", "[x]", "").await.unwrap();
    assert_eq!(profile.files.entries.len(), 50);
    for loaded in [50, 100] {
        profile.run("more", "", "").await.unwrap();
        assert_eq!(profile.files.entries.len(), loaded);
    }
    profile.run("rename", "000[x] new.txt", "").await.unwrap();
    assert_eq!(profile.files.entries.len(), 100);
}

#[tokio::test]
async fn a_waiting_change_stays_in_the_list_behind_many_that_are_done() {
    let mut profile = Profile::offline().await;
    let waited = profile.queue_upload("waited.txt").await;
    let cut_off = profile.queue_upload("cut off.txt").await;
    store::finish(&profile.core.files_db, cut_off, "uncertain", None)
        .await
        .unwrap();
    profile
        .core
        .files_db
        .write(|c| {
            for _ in 0..120 {
                c.execute(
                    "INSERT INTO operations(account_id,action,payload_json,state,created_at,updated_at) VALUES(1,'folder','{}','completed',0,0)",
                    [],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let listed = store::operations(&profile.core.files_db, 1).await.unwrap();
    let last = listed.iter().rev().map(|entry| entry.id).take(2);
    assert_eq!(listed.len(), 100);
    assert_eq!(last.collect::<Vec<_>>(), [waited, cut_off]);
    assert!(listed.is_sorted_by(|a, b| a.id > b.id));
}

#[tokio::test]
async fn a_dismissed_change_keeps_its_place_in_the_list() {
    let mut profile = Profile::offline().await;
    let mut ids = Vec::new();
    for name in ["first.txt", "second.txt", "third.txt"] {
        ids.insert(0, profile.queue_upload(name).await);
    }
    let middle = ids[1].to_string();
    for action in ["transfers", "cancel-operation"] {
        let Ok(Output::Operations(listed)) = profile.run(action, &middle, "").await else {
            panic!("no list");
        };
        assert_eq!(listed.iter().map(|o| o.id).collect::<Vec<_>>(), ids);
    }
    assert_eq!(profile.state(ids[1]).await, "cancelled");
}

#[tokio::test]
async fn an_entry_keeps_why_its_resume_was_refused() {
    let mut profile = Profile::offline().await;
    let id = waiting(profile.run("rename", "final.txt", "").await);
    let entry = async |profile: &Profile| {
        let listed = store::operations(&profile.core.files_db, 1).await.unwrap();
        let entry = listed.into_iter().find(|entry| entry.id == id).unwrap();
        (entry.state, entry.error)
    };
    assert_eq!(entry(&profile).await, ("queued".into(), String::new()));

    // The server can't be reached.
    let settings = async |profile: &mut Profile, endpoint: &str| {
        profile.files.settings.endpoint = endpoint.into();
        let settings = serde_json::to_string(&profile.files.settings).unwrap();
        // Saved in Settings, another address would cancel what waits.
        let saved = profile.core.files_db.write(move |c| {
            c.execute("UPDATE connections SET settings_json=?1", [settings])?;
            Ok(())
        });
        saved.await.unwrap();
    };
    let endpoint = profile.files.settings.endpoint.clone();
    settings(&mut profile, "http://127.0.0.1:1").await;
    let unreachable = profile.resume(id).await.unwrap_err();
    assert_eq!(
        entry(&profile).await,
        ("queued".into(), unreachable.clone())
    );

    // Somebody else changed something. That is the reason from now on, also
    // after a restart.
    settings(&mut profile, &endpoint).await;
    profile.storage.lock().unwrap().state += 1;
    profile.assert_refused(id).await;
    let (_, changed) = entry(&profile).await;
    assert_ne!(changed, unreachable);
    profile.core.recover_files().await.unwrap();
    assert_eq!(entry(&profile).await, ("queued".into(), changed));

    // It goes once it fits again, and has nothing more to say.
    profile.storage.lock().unwrap().state -= 1;
    profile.resume(id).await.unwrap();
    assert_eq!(entry(&profile).await, ("completed".into(), String::new()));
}

#[tokio::test]
async fn an_entry_says_what_kept_it_from_an_answer() {
    let mut profile = Profile::offline().await;
    let id = waiting(profile.run("rename", "final.txt", "").await);
    let files_db = profile.core.files_db.clone();
    let reason = async || {
        let listed = store::operations(&files_db, 1).await.unwrap();
        (listed[0].state.clone(), listed[0].error.clone())
    };
    store::finish(&files_db, id, "running", None).await.unwrap();
    profile.core.recover_files().await.unwrap();
    let closed = "The app was closed before the server answered.";
    assert_eq!(reason().await, ("uncertain".into(), closed.into()));

    store::finish(&files_db, id, "running", None).await.unwrap();
    // Another choice of accounts makes the view start anew.
    profile.files = FilesService {
        account: profile.files.account,
        accounts: profile.files.accounts.clone(),
        ..Default::default()
    };
    profile.run("transfers", "", "").await.unwrap();
    let cancelled = "Cancelled before the server answered.";
    assert_eq!(reason().await, ("uncertain".into(), cancelled.into()));

    // Dismissed, it still says that it may have gone through.
    let entry = id.to_string();
    profile.run("cancel-operation", &entry, "").await.unwrap();
    assert_eq!(reason().await, ("cancelled".into(), cancelled.into()));
    store::finish(&files_db, id, "queued", Some("refused".into()))
        .await
        .unwrap();
    profile.run("cancel-operation", &entry, "").await.unwrap();
    assert_eq!(reason().await, ("cancelled".into(), String::new()));

    // The file wasn't kept yet, so there is nothing to send.
    let missing = "The upload was interrupted before it was sent. Choose the file again.";
    store::finish(&files_db, id, "preparing", None)
        .await
        .unwrap();
    profile.run("transfers", "", "").await.unwrap();
    assert_eq!(reason().await, ("failed".into(), missing.into()));
    store::finish(&files_db, id, "preparing", None)
        .await
        .unwrap();
    profile.core.recover_files().await.unwrap();
    assert_eq!(reason().await, ("failed".into(), missing.into()));
}

#[tokio::test]
async fn an_entry_names_its_file_and_its_folder() {
    let mut profile = Profile::offline().await;
    let id = profile.queue_upload("plan.txt").await;
    let mut payload = profile.payload(id, None).await;
    let place = async |profile: &Profile| {
        let listed = store::operations(&profile.core.files_db, 1).await.unwrap();
        (listed[0].folder.clone(), listed[0].name.clone())
    };
    assert_eq!(
        place(&profile).await,
        ("/Documents".into(), "plan.txt".into())
    );
    payload["history"] = json!([{"name": "Documents"}, {"name": "Old"}]);
    profile.payload(id, Some(payload.clone())).await;
    assert_eq!(place(&profile).await.0, "/Documents / Old");
    payload["history"] = json!([]);
    profile.payload(id, Some(payload.clone())).await;
    assert_eq!(place(&profile).await.0, "/");

    let is_folder = async |profile: &Profile| {
        let listed = store::operations(&profile.core.files_db, 1).await.unwrap();
        listed[0].directory
    };
    assert!(!is_folder(&profile).await);
    payload["node"] = json!({"id": "1", "name": "Plans 2.0", "nodeType": "directory"});
    profile.payload(id, Some(payload)).await;
    assert!(is_folder(&profile).await);
}
