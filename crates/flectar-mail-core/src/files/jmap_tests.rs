//! JMAP storage on servers from before and after version 15 of the draft, which
//! gave the properties of a node other names.
use super::{
    CollisionPolicy, FileNode,
    jmap::{BrowseOptions, CAPABILITY, FileClient},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A server that takes nothing it doesn't know, as the real ones do.
#[derive(Default)]
struct Server {
    /// It speaks version 15 or a later one.
    typed: bool,
    /// It speaks version 19 or a later one, which has no "newest".
    late: bool,
    /// It copies what is in a folder along with it, as version 20 says.
    deep: bool,
    mine: Storage,
    team: Storage,
    calls: Vec<(String, Value)>,
}

#[derive(Default)]
struct Storage {
    nodes: BTreeMap<String, Map<String, Value>>,
    state: u32,
}

const OWNED: &str = "2026-12-01T10:00:00Z";

impl Server {
    fn file_type(&self) -> &'static str {
        if self.typed { "mediaType" } else { "type" }
    }

    fn is_folder(&self, node: &Map<String, Value>) -> bool {
        match self.typed {
            true => node["@type"] == "Directory",
            false => node["nodeType"] == "directory",
        }
    }

    fn storage(&mut self, account: &str) -> &mut Storage {
        match account {
            "mine" => &mut self.mine,
            _ => &mut self.team,
        }
    }

    /// The new node, or why it can't be one.
    fn create(&self, new: &Value) -> Result<Map<String, Value>, String> {
        let mut node = new.as_object().unwrap().clone();
        let kind = if self.typed {
            node.get("@type").ok_or("@type")?.clone()
        } else {
            let folder = node.get("blobId").is_none_or(Value::is_null);
            let kind = if folder { "directory" } else { "file" };
            node.entry("nodeType").or_insert(json!(kind)).clone()
        };
        let mut known = vec!["name", "parentId", "created", "modified", "accessed"];
        known.push(if self.typed { "@type" } else { "nodeType" });
        match kind.as_str().unwrap() {
            "File" => known.extend(["blobId", "executable", "mediaType"]),
            "Directory" => {}
            "SymLink" => known.push("target"),
            "file" | "directory" | "symlink" => {
                known.extend(["blobId", "executable", "type", "target"]);
            }
            _ => return Err("the type".into()),
        }
        if let Some(other) = node
            .iter()
            .find(|(key, value)| !known.contains(&key.as_str()) && !value.is_null())
        {
            return Err(other.0.clone());
        }
        if self.typed {
            node.retain(|key, _| known.contains(&key.as_str()));
        }
        node.entry("modified").or_insert(json!(OWNED));
        Ok(node)
    }

    fn set(&mut self, account: &str, args: &Value) -> Value {
        if self.late && args["onExists"] == "newest" {
            return json!({"error": "invalidArguments"});
        }
        let mut answer = json!({});
        let mut ids = BTreeMap::new();
        for (key, new) in args["create"].as_object().into_iter().flatten() {
            let mut node = match self.create(new) {
                Ok(node) => node,
                Err(property) => {
                    answer["notCreated"][key] =
                        json!({"type": "invalidProperties", "properties": [property]});
                    continue;
                }
            };
            if let Some(made) = node["parentId"].as_str().and_then(|p| p.strip_prefix('#')) {
                node["parentId"] = json!(ids[made]);
            }
            let Some(id) = self.put(account, node, args) else {
                answer["notCreated"][key] = json!({"type": "alreadyExists"});
                continue;
            };
            ids.insert(key.clone(), id.clone());
            answer["created"][key] = json!({"id": id});
        }
        let file_type = self.file_type();
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            let mut moved = self.storage(account).nodes[id].clone();
            moved.extend(patch.as_object().unwrap().clone());
            if !self.claim(account, &moved, args, Some(id)) {
                answer["notUpdated"][id] = json!({"type": "alreadyExists"});
                continue;
            }
            let node = self.storage(account).nodes.get_mut(id).unwrap();
            for (key, value) in patch.as_object().unwrap() {
                if !["name", "parentId", "blobId", "modified", file_type].contains(&key.as_str()) {
                    answer["notUpdated"][id] = json!({"type": "invalidProperties"});
                    break;
                }
                node.insert(key.clone(), value.clone());
            }
        }
        for id in args["destroy"].as_array().into_iter().flatten() {
            let nodes = &mut self.storage(account).nodes;
            nodes.retain(|key, node| *id != **key && node["parentId"] != *id);
        }
        answer
    }

    /// Makes room for the node, which is there already as `own`, or says that
    /// its name is taken.
    fn claim(
        &mut self,
        account: &str,
        node: &Map<String, Value>,
        args: &Value,
        own: Option<&str>,
    ) -> bool {
        let same = |one: &Value, other: &Value| {
            // A server folds the case, which is more than small letters.
            let folded = |name: &Value| {
                let name = name.as_str().unwrap().to_lowercase();
                name.replace('\u{df}', "ss")
            };
            one == other || args["compareCaseInsensitively"] == true && folded(one) == folded(other)
        };
        let storage = self.storage(account);
        let taken = storage
            .nodes
            .iter()
            .find(|(id, other)| {
                own != Some(id.as_str())
                    && other["parentId"] == node["parentId"]
                    && same(&other["name"], &node["name"])
            })
            .map(|(id, other)| (id.clone(), other["modified"].clone()));
        if let Some((id, modified)) = taken {
            let replaced = match args["onExists"].as_str() {
                Some("replace") => true,
                Some("newest") => node["modified"].as_str() > modified.as_str(),
                _ => false,
            };
            if !replaced {
                return false;
            }
            storage.nodes.remove(&id);
        }
        true
    }

    fn put(&mut self, account: &str, node: Map<String, Value>, args: &Value) -> Option<String> {
        if !self.claim(account, &node, args, None) {
            return None;
        }
        let storage = self.storage(account);
        storage.state += 1;
        let id = format!("n{}", storage.state);
        storage.nodes.insert(id.clone(), node);
        Some(id)
    }

    fn copy(&mut self, account: &str, args: &Value) -> Value {
        if self.late && args["onExists"] == "newest" {
            return json!({"error": "invalidArguments"});
        }
        let from = args["fromAccountId"].as_str().unwrap();
        let (key, new) = args["create"].as_object().unwrap().iter().next().unwrap();
        // The early ones know the file by the key and refuse an id beside it.
        let id = match (self.typed, new["id"].as_str()) {
            (true, Some(id)) => id,
            (false, None) => key.as_str(),
            _ => return json!({"notCreated": {key: {"type": "invalidProperties"}}}),
        };
        let mut node = self.storage(from).nodes[id].clone();
        node["name"] = new["name"].clone();
        node["parentId"] = new["parentId"].clone();
        let Some(copied) = self.put(account, node, args) else {
            return json!({"notCreated": {key: {"type": "alreadyExists"}}});
        };
        if self.deep {
            let mut inside = self.storage(from).nodes.clone();
            inside.retain(|_, node| node["parentId"] == id);
            for mut node in inside.into_values() {
                node["parentId"] = json!(copied);
                self.put(account, node, &json!({}));
            }
        }
        json!({"created": {key: {"id": copied}}})
    }

    fn found(&mut self, account: &str, filter: &Value) -> Option<Vec<String>> {
        let (typed, file_type) = (self.typed, self.file_type());
        let kind = if typed { "@type" } else { "nodeType" };
        let mut found = Vec::new();
        for (id, node) in &self.storage(account).nodes {
            let mut fits = true;
            for (key, value) in filter.as_object().unwrap() {
                fits &= match key.as_str() {
                    "parentId" => node["parentId"] == *value,
                    "isTopLevel" => node["parentId"].is_null() == (*value == true),
                    "nodeType" => node[kind] == *value,
                    // Brackets stand for themselves, on both kinds of servers.
                    "nameMatch" => glob(value.as_str().unwrap(), node["name"].as_str().unwrap()),
                    "maxSize" => {
                        let size = node.get("blobId").and_then(Value::as_str).map(str::len);
                        let limit = value.as_u64().unwrap() as usize;
                        size.is_some_and(|size| size < limit || !typed && size == limit)
                    }
                    key if key == file_type => node.get(file_type) == Some(value),
                    _ => return None,
                };
            }
            if fits {
                found.push(id.clone());
            }
        }
        Some(found)
    }

    fn answer(&mut self, path: &str, body: &str) -> Value {
        if path == "/.well-known/jmap" {
            let mut capability = json!({
                "fileNodeQuerySortOptions": ["name", "size", "nodeType"],
                "mayCreateTopLevelFileNode": true, "forbiddenNameChars": "/",
            });
            if self.typed {
                capability["supportedNodeTypes"] = json!(["Directory", "File", "SymLink"]);
            }
            if !self.late {
                capability["forbiddenNodeNames"] = json!(["CON"]);
            }
            let storage = |name: &str| {
                json!({"name": name, "isReadOnly": false,
                    "accountCapabilities": {CAPABILITY: capability}})
            };
            return json!({
                "capabilities": {"urn:ietf:params:jmap:core": {}, CAPABILITY: {}},
                "primaryAccounts": {CAPABILITY: "mine"},
                "accounts": {"mine": storage("Mine"), "team": storage("Team")},
                "apiUrl": "/jmap", "uploadUrl": "/upload/{accountId}",
                "downloadUrl": "/download/{accountId}/{blobId}/{name}?type={type}",
            });
        }
        if let Some(account) = path.strip_prefix("/upload/") {
            // The content is its own blob, which keeps the tests short.
            return json!({"accountId": account, "blobId": body, "type": "text/plain"});
        }
        let request = serde_json::from_str::<Value>(body).unwrap();
        let call = &request["methodCalls"][0];
        let (method, args) = (call[0].as_str().unwrap(), &call[1]);
        self.calls.push((method.into(), args.clone()));
        let account = args["accountId"].as_str().unwrap();
        let old = format!("s{}", self.storage(account).state);
        let mut result = match method {
            "FileNode/query" => match self.found(account, &args["filter"]) {
                Some(ids) => json!({"total": ids.len(), "ids": ids, "queryState": old}),
                None => json!({"error": "unsupportedFilter"}),
            },
            "FileNode/get" => {
                let rights = json!({"mayRead": true, "mayAddChildren": true, "mayRename": true,
                    "mayDelete": true, "mayModifyContent": true, "mayShare": true});
                let typed = self.typed;
                let mut list = Vec::new();
                for id in args["ids"].as_array().unwrap() {
                    let nodes = &self.storage(account).nodes;
                    let Some(node) = nodes.get(id.as_str().unwrap()) else {
                        continue;
                    };
                    let mut shown = node.clone();
                    shown.insert("id".into(), id.clone());
                    if let Some(content) = node.get("blobId").and_then(Value::as_str) {
                        shown.insert("size".into(), json!(content.len()));
                    }
                    if !typed || self.is_folder(&self.nodes(account)[id.as_str().unwrap()]) {
                        shown.insert("myRights".into(), rights.clone());
                    }
                    list.push(shown);
                }
                json!({"list": list, "state": old})
            }
            "FileNode/set" => self.set(account, args),
            "FileNode/copy" => self.copy(account, args),
            _ => panic!("unexpected {method}"),
        };
        if let Some(error) = result.get("error") {
            return json!({"methodResponses": [["error", {"type": error}, "files"]]});
        }
        if method == "FileNode/set" || method == "FileNode/copy" {
            self.storage(account).state += 1;
            result["oldState"] = json!(old);
            result["newState"] = json!(format!("s{}", self.storage(account).state));
        }
        result["accountId"] = json!(account);
        json!({"methodResponses": [[method, result, "files"]]})
    }

    fn nodes(&self, account: &str) -> &BTreeMap<String, Map<String, Value>> {
        match account {
            "mine" => &self.mine.nodes,
            _ => &self.team.nodes,
        }
    }

    /// Every path in a storage and what is there.
    fn tree(&self, account: &str) -> Vec<String> {
        let nodes = self.nodes(account);
        let mut tree = Vec::new();
        for node in nodes.values() {
            let mut path = node["name"].as_str().unwrap().to_owned();
            let mut parent = node["parentId"].as_str();
            while let Some(id) = parent {
                path = format!("{}/{path}", nodes[id]["name"].as_str().unwrap());
                parent = nodes[id]["parentId"].as_str();
            }
            if let Some(content) = node.get("blobId").and_then(Value::as_str) {
                path = format!("{path}={content}");
            } else if node.get("target").is_some_and(Value::is_array) {
                path += "@";
            }
            tree.push(path);
        }
        tree.sort();
        tree
    }
}

/// Whether `name` fits a pattern of `*` and `?`, in any case.
fn glob(pattern: &str, name: &str) -> bool {
    fn fits(pattern: &[char], name: &[char]) -> bool {
        match (pattern.first(), name.first()) {
            (None, None) => true,
            (Some('*'), _) => {
                fits(&pattern[1..], name) || !name.is_empty() && fits(pattern, &name[1..])
            }
            (Some('?'), Some(_)) => fits(&pattern[1..], &name[1..]),
            (Some(one), Some(other)) if one == other => fits(&pattern[1..], &name[1..]),
            _ => false,
        }
    }
    let letters = |text: &str| text.to_lowercase().chars().collect::<Vec<_>>();
    fits(&letters(pattern), &letters(name))
}

async fn connected(server: Server) -> (Arc<Mutex<Server>>, FileClient) {
    let server = Arc::new(Mutex::new(server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let answering = server.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut bytes = Vec::new();
            let (path, body) = loop {
                let mut chunk = [0; 4096];
                let count = stream.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
                let text = String::from_utf8_lossy(&bytes);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let head = head.to_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok());
                if body.len() >= length.unwrap_or(0_usize) {
                    break (head.split(' ').nth(1).unwrap().to_owned(), body.to_owned());
                }
            };
            let answer = answering.lock().unwrap().answer(&path, &body).to_string();
            let length = answer.len();
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
            );
            stream.write_all((head + &answer).as_bytes()).await.unwrap();
        }
    });
    let mut client = FileClient::connect(&base, "user", "secret", None)
        .await
        .unwrap();
    client.list(None, "", 0).await.unwrap();
    (server, client)
}

fn servers() -> [Server; 3] {
    [(false, false), (true, false), (true, true)].map(|(typed, late)| Server {
        typed,
        late,
        deep: late,
        ..Default::default()
    })
}

async fn upload(
    client: &mut FileClient,
    parent: Option<&str>,
    name: &str,
    content: &str,
    replace: Option<&str>,
) -> crate::error::Result<String> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("file");
    std::fs::write(&path, content).unwrap();
    let result = client.upload(parent, name, &path, replace).await?;
    Ok(result["created"]["new"]["id"]
        .as_str()
        .unwrap_or_default()
        .into())
}

async fn folder(client: &mut FileClient, parent: Option<&str>, name: &str) -> String {
    let made = client.create_folder(parent, name).await.unwrap();
    made["created"]["new"]["id"].as_str().unwrap().into()
}

async fn listed(client: &mut FileClient, parent: Option<&str>) -> Vec<FileNode> {
    client.list(parent, "", 0).await.unwrap().nodes
}

#[tokio::test]
async fn files_and_folders_are_made_in_the_words_of_the_server() {
    for server in servers() {
        let (server, mut client) = connected(server).await;
        let docs = folder(&mut client, None, "Docs").await;
        let id = upload(&mut client, Some(&docs), "a.txt", "one", None)
            .await
            .unwrap();
        upload(&mut client, None, "top.txt", "top", None)
            .await
            .unwrap();
        upload(&mut client, Some(&docs), "a.txt", "two", Some(&id))
            .await
            .unwrap();
        // macOS writes an umlaut as two characters, and a server wants one.
        client
            .update(&id, json!({"name": "u\u{308}.txt"}))
            .await
            .unwrap();
        assert_eq!(
            server.lock().unwrap().tree("mine"),
            ["Docs", "Docs/\u{fc}.txt=two", "top.txt=top"]
        );

        let top = listed(&mut client, None).await;
        let docs_node = top.iter().find(|node| node.name == "Docs").unwrap();
        assert!(docs_node.is_directory());
        let file = top.iter().find(|node| node.name == "top.txt").unwrap();
        assert!(!file.is_directory());
        assert_eq!(file.media_type.as_deref(), Some("text/plain"));
        assert!(file.my_rights.rename() && file.my_rights.delete() && file.my_rights.modify());
        let inside = listed(&mut client, Some(&docs)).await;
        assert!(inside[0].my_rights.delete());
        assert!(docs_node.my_rights.may_share);
        let typed = server.lock().unwrap().typed;
        assert_eq!(inside[0].my_rights.may_share, !typed);
        let shared = json!({"shareWith/someone": {"mayRead": true}});
        if typed {
            let refused = client.update(&id, shared).await.unwrap_err().to_string();
            assert!(refused.contains("do not have permission"), "{refused}");
        }
        // As macOS writes it this has 360 bytes, more than a name may have.
        // Composed it has 240.
        let long = "u\u{308}".repeat(120);
        client.update(&id, json!({"name": long})).await.unwrap();

        client.delete(&docs, true).await.unwrap();
        assert_eq!(server.lock().unwrap().tree("mine"), ["top.txt=top"]);
    }
}

#[tokio::test]
async fn a_folder_is_copied_with_all_that_is_in_it() {
    for server in servers() {
        let (server, mut client) = connected(server).await;
        let docs = folder(&mut client, None, "Docs").await;
        let old = folder(&mut client, Some(&docs), "Old").await;
        upload(&mut client, Some(&old), "deep.txt", "deep", None)
            .await
            .unwrap();
        {
            let mut server = server.lock().unwrap();
            let (key, kind) = match server.typed {
                true => ("@type", "SymLink"),
                false => ("nodeType", "symlink"),
            };
            let link = json!({key: kind, "name": "link", "parentId": docs,
                "target": ["Old", "deep.txt"], "modified": OWNED});
            let link = link.as_object().unwrap().clone();
            server.put("mine", link, &json!({}));
        }
        let page = client.list(None, "", 0).await.unwrap();
        let expected = |name: &str| {
            ["", "/Old", "/Old/deep.txt=deep", "/link@"].map(|path| format!("{name}{path}"))
        };

        client.copy(&docs, None, "Within").await.unwrap();
        let tree = server.lock().unwrap().tree("mine");
        assert_eq!(tree[..4], expected("Docs"));
        assert_eq!(tree[4..], expected("Within"));

        let state = client.list(None, "", 0).await.unwrap().state;
        assert_ne!(state, page.state);
        client.select_account("team").unwrap();
        client.list(None, "", 0).await.unwrap();
        client
            .copy_from_account("mine", &state, &docs, None, "Across")
            .await
            .unwrap();
        assert_eq!(server.lock().unwrap().tree("team"), expected("Across"));
    }
}

#[tokio::test]
async fn filters_ask_in_the_words_of_the_server() {
    for server in servers() {
        let (_server, mut client) = connected(server).await;
        folder(&mut client, None, "Docs [1]").await;
        upload(&mut client, None, "a [1].txt", "four", None)
            .await
            .unwrap();
        upload(&mut client, None, "a (1).txt", "fives", None)
            .await
            .unwrap();
        upload(&mut client, None, "\u{fc}.txt", "longer", None)
            .await
            .unwrap();
        for (kind, max_size, text, expected) in [
            (Some("directory"), None, "", vec!["Docs [1]"]),
            (Some("file"), Some(5), "", vec!["a (1).txt", "a [1].txt"]),
            (Some("file"), Some(4), "", vec!["a [1].txt"]),
            (None, None, "A [1", vec!["a [1].txt"]),
            (None, None, "u\u{308}", vec!["\u{fc}.txt"]),
            (None, None, "*", vec![]),
        ] {
            let options = BrowseOptions {
                node_type: kind.map(str::to_owned),
                max_size,
                ..Default::default()
            };
            let page = client.list_options(None, text, 0, &options).await.unwrap();
            let mut names = page.nodes.into_iter().map(|n| n.name).collect::<Vec<_>>();
            names.sort();
            assert_eq!(names, expected);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Way {
    Copied,
    Moved,
    FromAnotherStorage,
}

/// Brings Docs/`name` to the top level, where `there` is from the year `year`.
/// Gives what the top level holds afterwards, if the server took the change.
async fn brought(
    server: Server,
    way: Way,
    name: &str,
    there: &str,
    year: u32,
) -> (bool, Vec<String>) {
    let (server, mut client) = connected(server).await;
    let docs = folder(&mut client, None, "Docs").await;
    upload(&mut client, Some(&docs), name, "mine", None)
        .await
        .unwrap();
    let source = listed(&mut client, Some(&docs)).await.remove(0).id;
    let state = client.list(None, "", 0).await.unwrap().state;
    let account = match way {
        Way::FromAnotherStorage => "team",
        _ => "mine",
    };
    client.select_account(account).unwrap();
    client.list(None, "", 0).await.unwrap();
    let theirs = upload(&mut client, None, there, "theirs", None)
        .await
        .unwrap();
    {
        let mut server = server.lock().unwrap();
        let node = server.storage(account).nodes.get_mut(&theirs).unwrap();
        node["modified"] = json!(format!("{year}-01-01T00:00:00Z"));
    }
    client.collision = CollisionPolicy::Newest;
    client.compare_case_insensitively = true;
    let result = match way {
        Way::Copied => client.copy(&source, None, name).await,
        Way::Moved => {
            let place = json!({"name": name, "parentId": null});
            client.update(&source, place).await
        }
        Way::FromAnotherStorage => {
            client
                .copy_from_account("mine", &state, &source, None, name)
                .await
        }
    };
    let mut tree = server.lock().unwrap().tree(account);
    tree.retain(|path| !path.starts_with("Docs"));
    (result.is_ok(), tree)
}

#[tokio::test]
async fn keep_newest_replaces_only_an_older_file() {
    for way in [Way::Copied, Way::Moved, Way::FromAnotherStorage] {
        for server in servers() {
            let (done, tree) = brought(server, way, "a.txt", "a.txt", 2100).await;
            assert!(!done, "{way:?}");
            assert_eq!(tree, ["a.txt=theirs"], "{way:?}");
        }
        for server in servers() {
            let (done, tree) = brought(server, way, "a.txt", "a.txt", 2020).await;
            assert!(done, "{way:?}");
            assert_eq!(tree, ["a.txt=mine"], "{way:?}");
        }
        for server in servers() {
            let (done, tree) = brought(server, way, "a.txt", "b.txt", 2100).await;
            assert!(done, "{way:?}");
            assert_eq!(tree, ["a.txt=mine", "b.txt=theirs"], "{way:?}");
        }
    }
}

#[tokio::test]
async fn keep_newest_keeps_a_name_that_only_the_server_takes_for_the_same() {
    for way in [Way::Copied, Way::Moved, Way::FromAnotherStorage] {
        for server in servers() {
            let (done, tree) = brought(server, way, "Stra\u{df}e.txt", "STRASSE.txt", 2100).await;
            assert!(!done, "{way:?}");
            assert_eq!(tree, ["STRASSE.txt=theirs"], "{way:?}");
        }
    }
}

/// Goes through every change on a real server, which `FLECTAR_FILES_TEST_URL`,
/// `_USER` and `_PASSWORD` name. It has to be one made for tests.
#[tokio::test]
#[ignore = "needs a server of its own"]
async fn a_real_server_takes_every_change() {
    let given = |name: &str| std::env::var(format!("FLECTAR_FILES_TEST_{name}")).unwrap();
    let (url, user, password) = (given("URL"), given("USER"), given("PASSWORD"));
    let mut client = FileClient::connect(&url, &user, &password, None)
        .await
        .unwrap();
    client.list(None, "", 0).await.unwrap();
    println!("{}", client.capabilities());

    let docs = folder(&mut client, None, "Docs").await;
    let old = folder(&mut client, Some(&docs), "Old").await;
    let first = upload(&mut client, Some(&docs), "a [1].txt", "one", None)
        .await
        .unwrap();
    upload(&mut client, Some(&old), "deep.txt", "deeper", None)
        .await
        .unwrap();
    upload(
        &mut client,
        Some(&docs),
        "a [1].txt",
        "changed",
        Some(&first),
    )
    .await
    .unwrap();
    let nodes = listed(&mut client, Some(&docs)).await;
    let file = nodes.iter().find(|node| node.id == first).unwrap();
    assert_eq!(client.download(file).await.unwrap(), b"changed");
    assert_eq!(file.media_type.as_deref(), Some("text/plain"));
    assert!(file.my_rights.delete());

    client
        .update(&first, json!({"name": "b [1].txt"}))
        .await
        .unwrap();
    client
        .update(&first, json!({"name": "b [1].txt", "parentId": old}))
        .await
        .unwrap();
    client.copy(&first, Some(&docs), "copy.txt").await.unwrap();
    client.copy(&docs, None, "Docs again").await.unwrap();
    let top = listed(&mut client, None).await;
    let again = top.iter().find(|node| node.name == "Docs again").unwrap();
    let again = again.id.clone();
    let inside = listed(&mut client, Some(&again)).await;
    let names = |nodes: &[FileNode]| {
        let mut names = nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>();
        names.sort();
        names
    };
    assert_eq!(names(&inside), ["Old", "copy.txt"]);
    let below = inside.iter().find(|node| node.is_directory()).unwrap();
    let below = listed(&mut client, Some(&below.id)).await;
    assert_eq!(names(&below), ["b [1].txt", "deep.txt"]);

    for (kind, max_size, sort, text, expected) in [
        (Some("directory"), None, "name", "", vec!["Old"]),
        (Some("file"), None, "size", "", vec!["copy.txt"]),
        (Some("file"), Some(6), "nodeType", "", vec![]),
        (Some("file"), Some(7), "nodeType", "", vec!["copy.txt"]),
        (None, None, "name", "B [1", vec!["b [1].txt"]),
    ] {
        let options = BrowseOptions {
            node_type: kind.map(str::to_owned),
            max_size,
            sort: sort.into(),
            ..Default::default()
        };
        let page = client.list_options(Some(&docs), text, 0, &options).await;
        assert_eq!(names(&page.unwrap().nodes), expected, "{kind:?} {text}");
    }

    client.list(None, "", 0).await.unwrap();
    client.collision = CollisionPolicy::Newest;
    // The dates are whole seconds.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    upload(&mut client, Some(&docs), "copy.txt", "newer", None)
        .await
        .unwrap();
    client.collision = CollisionPolicy::Reject;
    assert!(
        upload(&mut client, Some(&docs), "copy.txt", "refused", None)
            .await
            .is_err()
    );

    // To the storage of someone else, if this user has one.
    client.list(None, "", 0).await.unwrap();
    let (mine, state) = (client.account_id.clone(), client.state.clone().unwrap());
    let other = client
        .accounts
        .iter()
        .find(|other| other.id != mine && !other.read_only)
        .map(|other| other.id.clone());
    println!("another storage: {other:?}");
    if let Some(other) = other {
        client.select_account(&other).unwrap();
        let shared = listed(&mut client, None).await.remove(0).id;
        client
            .copy_from_account(&mine, &state, &docs, Some(&shared), "Across")
            .await
            .unwrap();
        let across = listed(&mut client, Some(&shared)).await;
        let across = across.iter().find(|node| node.name == "Across").unwrap();
        let across = across.id.clone();
        let inside = listed(&mut client, Some(&across)).await;
        assert_eq!(names(&inside), ["Old", "copy.txt"]);
        client.select_account(&mine).unwrap();
        client.list(None, "", 0).await.unwrap();
    }
    client.delete(&docs, true).await.unwrap();
    client.delete(&again, true).await.unwrap();
    assert!(listed(&mut client, None).await.is_empty());
}
