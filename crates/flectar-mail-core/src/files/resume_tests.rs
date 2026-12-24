//! Changes that waited for a connection and are resumed from Transfers, with a
//! small JMAP server that treats names as the file storage draft says.
use super::{
    CollisionPolicy, ConnectionSettings, jmap,
    service::{FilesService, Output, Status},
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
    /// Id, name, parent and content. An item without content is a folder.
    items: Vec<(String, String, Option<String>, Option<String>)>,
    state: u32,
    blobs: Vec<String>,
    /// What each change asked for.
    changes: Vec<Value>,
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
        assert_eq!(args["ifInState"], format!("s{}", self.state));
        let taken = json!({"type": "alreadyExists"});
        for (key, new) in args["create"].as_object().into_iter().flatten() {
            let parent = new["parentId"].as_str().map(str::to_owned);
            let name = new["name"].as_str().unwrap().to_owned();
            if !self.claim("", &parent, &name, args) {
                return json!({"accountId": "mine", "notCreated": {key: taken}});
            }
            let blob = new["blobId"].as_str().unwrap();
            let content = self.blobs[blob.parse::<usize>().unwrap()].clone();
            self.items
                .push(("created".into(), name, parent, Some(content)));
        }
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            let name = patch["name"].as_str().unwrap().to_owned();
            let parent = self.items.iter().find(|i| i.0 == *id).unwrap().2.clone();
            if !self.claim(id, &parent, &name, args) {
                return json!({"accountId": "mine", "notUpdated": {id: taken}});
            }
            self.items.iter_mut().find(|i| i.0 == *id).unwrap().1 = name;
        }
        self.state += 1;
        json!({"accountId": "mine", "newState": format!("s{}", self.state)})
    }

    fn answer(&mut self, path: &str, body: &str) -> Value {
        if path == "/.well-known/jmap" {
            return json!({
                "capabilities": {"urn:ietf:params:jmap:core": {}, jmap::CAPABILITY: {}},
                "primaryAccounts": {jmap::CAPABILITY: "mine"},
                "accounts": {"mine": {"name": "Mine", "isReadOnly": false, "accountCapabilities": {
                    jmap::CAPABILITY: {
                        "fileNodeQuerySortOptions": ["name", "nodeType"],
                        "mayCreateTopLevelFileNode": true,
                    },
                }}},
                "apiUrl": "/jmap", "uploadUrl": "/upload/{accountId}",
                "downloadUrl": "/download/{accountId}/{blobId}/{name}?type={type}",
            });
        }
        if path == "/upload/mine" {
            self.blobs.push(body.into());
            let blob = (self.blobs.len() - 1).to_string();
            return json!({"accountId": "mine", "blobId": blob, "type": "text/plain"});
        }
        let request = serde_json::from_str::<Value>(body).unwrap();
        let call = &request["methodCalls"][0];
        let (method, args) = (call[0].as_str().unwrap(), &call[1]);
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
                let ids = found.iter().map(|item| &item.0).collect::<Vec<_>>();
                json!({"accountId": "mine", "ids": ids, "total": ids.len(), "queryState": state})
            }
            "FileNode/get" => {
                let ids = args["ids"].as_array().unwrap().iter();
                let list = ids
                    .filter_map(|id| self.node(id.as_str().unwrap()))
                    .collect::<Vec<_>>();
                json!({"accountId": "mine", "list": list, "state": state})
            }
            "FileNode/set" => self.set(args),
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

    async fn run(&mut self, action: &str, a: &str, b: &str) -> Result<Output, String> {
        self.files
            .execute(&self.core, action, a, b, 0, None, None)
            .await
    }

    async fn queue_upload(&mut self, name: &str) -> i64 {
        let path = self.directory.path().join(name);
        std::fs::write(&path, "mine").unwrap();
        let queued = self
            .files
            .execute(&self.core, "upload", "", "", 0, Some(path), None)
            .await;
        waiting(queued)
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

        let resumed = profile.run("retry-operation", &id.to_string(), "").await;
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
    profile
        .run("retry-operation", &id.to_string(), "")
        .await
        .unwrap();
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
    profile
        .run("retry-operation", &id.to_string(), "")
        .await
        .unwrap();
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
    let resumed = profile
        .run("retry-operation", &rename.to_string(), "")
        .await;
    assert!(resumed.err().unwrap().contains("Storage changed"));
    assert_eq!(profile.state(rename).await, "queued");
    assert!(profile.storage.lock().unwrap().changes.is_empty());

    // An upload touches nothing that is there.
    profile
        .run("retry-operation", &upload.to_string(), "")
        .await
        .unwrap();
    assert_eq!(
        profile.storage.lock().unwrap().files(),
        [
            ("new.txt", "mine"),
            ("notes.txt", "notes"),
            ("plan.txt", "theirs")
        ]
    );
}
