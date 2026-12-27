//! A Gmail for tests: messages in conversations, with labels, and the history
//! of what changed. It answers as Google's reference says Gmail does and,
//! where that says nothing, as the client can least count on.

use super::label_list_tests::signed_in;
use super::search_tests::stand_in_holding;
use super::*;
use crate::models::{ActionKind, ActionParams};
use std::sync::{Arc, Mutex};

/// The history id of a mailbox that nothing has changed.
const FIRST_HISTORY_ID: usize = 100;

pub(super) struct Mail {
    conversation: String,
    pub(super) labels: BTreeSet<String>,
}

/// Which labels of a message the history gives with a change to them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Listed {
    #[default]
    After,
    Before,
    /// None: Google's reference says that its messages typically have only
    /// their ids.
    Never,
}

#[derive(Default)]
pub(super) struct Gmail {
    /// By message id.
    pub(super) mail: BTreeMap<String, Mail>,
    history: Vec<Value>,
    /// What was asked for, such as `modify m1 +STARRED -INBOX` or `modify 40
    /// messages -INBOX`. The labels, the history and the drafts, which every
    /// check asks for, don't count.
    pub(super) calls: Vec<String>,
    /// Gmail takes no change of labels on these messages.
    pub(super) refusing: BTreeSet<String>,
    /// A request to change one of these meets a server error.
    pub(super) breaking: BTreeSet<String>,
    /// The next change goes through, and meets a server error afterwards.
    pub(super) loses_answer: bool,
    /// How many requests go through before the minute's quota is spent.
    pub(super) quota: Option<usize>,
    pub(super) listed: Listed,
    /// How many records a page of the history holds, when not all.
    pub(super) history_page: Option<usize>,
    /// The labels users made, by id.
    pub(super) user_labels: BTreeMap<String, String>,
    /// The account's own address, and the others it can send from.
    pub(super) address: String,
    pub(super) aliases: Vec<String>,
    /// Every path asked for, without its query.
    pub(super) asked: Vec<String>,
    /// Paths that are answered with this status.
    pub(super) refused: BTreeMap<String, u16>,
    /// Paths that get their answers once all of them were asked for.
    pub(super) together: Vec<(Vec<&'static str>, Arc<tokio::sync::Barrier>)>,
}

/// The path of the mailbox API in `target`, and its query.
fn path_and_query(target: &str) -> (&str, &str) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    (path.strip_prefix("/gmail/v1/users/me/").unwrap(), query)
}

impl Gmail {
    /// Message `id` has long been there, in `conversation`.
    pub(super) fn keep(&mut self, id: &str, conversation: &str, labels: &[&str]) {
        let labels = labels.iter().map(|label| (*label).to_owned()).collect();
        let conversation = conversation.to_owned();
        let mail = Mail {
            conversation,
            labels,
        };
        self.mail.insert(id.to_owned(), mail);
    }

    /// Message `id` comes in, in `conversation`.
    pub(super) fn receive(&mut self, id: &str, conversation: &str, labels: &[&str]) {
        self.keep(id, conversation, labels);
        self.record(json!({"messagesAdded": [{"message": self.named(id)}]}));
    }

    /// Message `id` is deleted for good.
    pub(super) fn delete(&mut self, id: &str) {
        let message = self.named(id);
        self.mail.remove(id);
        self.record(json!({"messagesDeleted": [{"message": message}]}));
    }

    /// The history names message `id` without saying what changed.
    pub(super) fn mention(&mut self, id: &str) {
        self.record(json!({"messages": [self.named(id)]}));
    }

    /// The labels of message `id` change, here or in another app.
    pub(super) fn change(&mut self, id: &str, on: &[&str], off: &[&str]) {
        for (kind, changed) in [("labelsAdded", on), ("labelsRemoved", off)] {
            let before = self.mail[id].labels.clone();
            let labels = &mut self.mail.get_mut(id).unwrap().labels;
            let mut changed = changed.to_vec();
            changed.retain(|label| {
                if kind == "labelsAdded" {
                    labels.insert((*label).to_owned())
                } else {
                    labels.remove(*label)
                }
            });
            if changed.is_empty() {
                continue;
            }
            let listed = match self.listed {
                Listed::After => labels.clone(),
                Listed::Before => before,
                Listed::Never => BTreeSet::new(),
            };
            let mut message = self.named(id);
            // A list with nothing in it is left out.
            if !listed.is_empty() {
                message["labelIds"] = json!(listed);
            }
            self.record(json!({kind: [{"message": message, "labelIds": changed}]}));
        }
    }

    /// Message `id` by its ids.
    fn named(&self, id: &str) -> Value {
        json!({"id": id, "threadId": self.mail[id].conversation})
    }

    /// Adds `record` to the history, which names its message in `messages`
    /// too.
    fn record(&mut self, mut record: Value) {
        for kind in [
            "messagesAdded",
            "messagesDeleted",
            "labelsAdded",
            "labelsRemoved",
        ] {
            if let Some(id) = record[kind][0]["message"]["id"].as_str() {
                let conversation = &record[kind][0]["message"]["threadId"];
                record["messages"] = json!([{"id": id, "threadId": conversation}]);
            }
        }
        record["id"] = json!((FIRST_HISTORY_ID + self.history.len() + 1).to_string());
        self.history.push(record);
    }

    fn history_id(&self) -> String {
        (FIRST_HISTORY_ID + self.history.len()).to_string()
    }

    /// Message `id` in Gmail's metadata format.
    fn metadata(&self, id: &str) -> Value {
        let mail = &self.mail[id];
        json!({
            "id": id, "threadId": mail.conversation, "labelIds": mail.labels,
            "internalDate": "1583056800000", "sizeEstimate": 400, "snippet": "Hello",
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "From", "value": "Ana <ana@example.com>"},
                    {"name": "Subject", "value": format!("About {}", mail.conversation)},
                    {"name": "Message-ID", "value": format!("<{id}@example.com>")},
                ]
            }
        })
    }

    fn messages_of(&self, conversation: &str) -> Vec<String> {
        let mail = self.mail.iter();
        mail.filter(|(_, mail)| mail.conversation == conversation)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn answer(&mut self, method: &str, target: &str, body: &str) -> (u16, Value) {
        let refusal = |status: u16, reason: &str| {
            let error = json!({
                "code": status, "message": reason, "errors": [{"reason": reason}],
            });
            (status, json!({ "error": error }))
        };
        match &mut self.quota {
            Some(0) => return refusal(429, "rateLimitExceeded"),
            Some(left) => *left -= 1,
            None => {}
        }
        let (path, query) = path_and_query(target);
        self.asked.push(path.to_owned());
        if let Some(status) = self.refused.get(path) {
            return refusal(*status, "refused");
        }
        let body = serde_json::from_str::<Value>(body).unwrap_or_default();
        let labels = |key: &str| {
            let labels = body[key].as_array().into_iter().flatten();
            labels
                .map(|label| label.as_str().unwrap())
                .collect::<Vec<_>>()
        };
        let (on, off) = (labels("addLabelIds"), labels("removeLabelIds"));
        let change = on
            .iter()
            .map(|label| format!(" +{label}"))
            .chain(off.iter().map(|label| format!(" -{label}")))
            .collect::<String>();
        let parts = path.split('/').collect::<Vec<_>>();
        // The messages a request changes, and what it was.
        let (ids, call) = match (method, parts.as_slice()) {
            ("GET", ["labels"]) => return (200, self.labels()),
            ("GET", ["labels", "INBOX"]) => return (200, json!({"messagesUnread": 0})),
            ("GET", ["settings", "sendAs"]) => return (200, self.senders()),
            ("GET", ["settings", "vacation"]) => return (200, json!({"enableAutoReply": false})),
            ("GET", ["drafts"]) => return (200, json!({})),
            ("GET", ["profile"]) => return (200, json!({"historyId": self.history_id()})),
            ("GET", ["history"]) => return (200, self.history_from(query)),
            ("GET", ["threads", conversation]) => {
                self.calls.push(format!("read conversation {conversation}"));
                let messages = self.messages_of(conversation);
                if messages.is_empty() {
                    return refusal(404, "notFound");
                }
                let messages = messages.iter().map(|id| self.metadata(id));
                let messages = messages.collect::<Vec<_>>();
                return (200, json!({"id": conversation, "messages": messages}));
            }
            ("POST", ["messages", batch @ ("batchModify" | "batchDelete")]) => {
                let ids = body["ids"].as_array().unwrap().iter();
                let ids = ids.map(|id| id.as_str().unwrap().to_owned());
                let ids = ids.collect::<Vec<_>>();
                assert!(ids.len() <= 1000, "Google's reference allows 1000");
                if *batch == "batchDelete" {
                    self.calls.push(format!("delete {} messages", ids.len()));
                    // It "provides no guarantees that messages were not
                    // already deleted or even existed at all".
                    for id in &ids {
                        if self.mail.contains_key(id) {
                            self.delete(id);
                        }
                    }
                    return (200, json!({}));
                }
                let call = format!("modify {} messages{change}", ids.len());
                (ids, call)
            }
            ("DELETE", ["messages", id]) => {
                self.calls.push(format!("delete {id}"));
                if !self.mail.contains_key(*id) {
                    return refusal(404, "notFound");
                }
                self.delete(id);
                return (200, json!({}));
            }
            ("POST", ["messages", id, call]) => {
                (vec![(*id).to_owned()], format!("{call} {id}{change}"))
            }
            ("POST", ["threads", conversation, call]) => {
                // Google says that a change reaches every message, and that
                // no label can be applied to a draft. So it leaves drafts out.
                let ids = self.messages_of(conversation).into_iter();
                let ids = ids
                    .filter(|id| *call != "modify" || !self.mail[id].labels.contains("DRAFT"))
                    .collect();
                (ids, format!("{call} conversation {conversation}{change}"))
            }
            _ => panic!("{method} {target}"),
        };
        self.calls.push(call);
        if ids.iter().any(|id| self.breaking.contains(id)) {
            return refusal(500, "backendError");
        }
        // Google doesn't say what a batch does about a message that is gone.
        if ids.is_empty() || ids.iter().any(|id| !self.mail.contains_key(id)) {
            return refusal(404, "notFound");
        }
        let (on, off): (&[&str], &[&str]) = match parts.last() {
            Some(&"trash") => (&["TRASH"], &[]),
            Some(&"untrash") => (&[], &["TRASH"]),
            _ => {
                let system = |label: &&str| ["SENT", "DRAFT"].contains(label);
                let refused = |id: &String| {
                    self.refusing.contains(id) || self.mail[id].labels.contains("DRAFT")
                };
                let mut labels = on.iter().chain(&off).peekable();
                if labels.peek().is_none() || labels.any(system) || ids.iter().any(refused) {
                    return refusal(400, "invalidArgument");
                }
                (&on, &off)
            }
        };
        for id in &ids {
            self.change(id, on, off);
        }
        if std::mem::take(&mut self.loses_answer) {
            return refusal(502, "badGateway");
        }
        (200, json!({}))
    }

    fn labels(&self) -> Value {
        let system = ["INBOX", "SENT", "SPAM", "TRASH", "DRAFT"];
        let system = system.map(|id| json!({"id": id, "name": id, "type": "system"}));
        let user = self.user_labels.iter();
        let user = user.map(|(id, name)| json!({"id": id, "name": name, "type": "user"}));
        json!({"labels": system.into_iter().chain(user).collect::<Vec<_>>()})
    }

    fn senders(&self) -> Value {
        let own = json!({
            "sendAsEmail": self.address, "isPrimary": true, "isDefault": true,
        });
        let aliases = self.aliases.iter();
        let aliases =
            aliases.map(|email| json!({"sendAsEmail": email, "verificationStatus": "accepted"}));
        json!({"sendAs": std::iter::once(own).chain(aliases).collect::<Vec<_>>()})
    }

    fn history_from(&self, query: &str) -> Value {
        let asked = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name));
        let start = asked("startHistoryId=").unwrap().parse::<usize>().unwrap();
        let from = asked("pageToken=").map_or(start - FIRST_HISTORY_ID, |token| {
            token.parse::<usize>().unwrap()
        });
        let end = self.history_page.map_or(self.history.len(), |page| {
            self.history.len().min(from + page)
        });
        let mut answer =
            json!({"historyId": self.history_id(), "history": self.history[from..end]});
        if end < self.history.len() {
            answer["nextPageToken"] = json!(end.to_string());
        }
        answer
    }
}

/// The labels as labels.list gives them.
fn listed_labels() -> Vec<GmailLabel> {
    [
        ("INBOX", "INBOX"),
        ("SENT", "SENT"),
        ("SPAM", "SPAM"),
        ("TRASH", "TRASH"),
        ("DRAFT", "DRAFT"),
        ("Label_1", "Work"),
        ("Label_2", "Home"),
    ]
    .map(|(id, name)| GmailLabel {
        id: id.into(),
        name: name.into(),
        kind: if id == name { "system" } else { "user" }.into(),
        background_color: None,
        text_color: None,
        list_visibility: LabelListVisibility::Show,
    })
    .into()
}

/// Gmail account 1, signed in to [`Gmail`] and caught up with it. Its folders
/// are those of [`gmail_account`](super::tests::gmail_account), with Trash,
/// Drafts and the labels Work and Home.
pub(super) struct Account {
    _dir: tempfile::TempDir,
    pub(super) ctx: SyncCtx,
    pub(super) config: AccountConfig,
    pub(super) api: GmailApi,
    pub(super) base: String,
    pub(super) gmail: Arc<Mutex<Gmail>>,
}

impl Account {
    /// The account with `mail`, as message, conversation and labels.
    pub(super) async fn with(mail: &[(&str, &str, &[&str])]) -> Self {
        let gmail = Arc::new(Mutex::new(Gmail {
            user_labels: [("Label_1", "Work"), ("Label_2", "Home")]
                .map(|(id, name)| (id.to_owned(), name.to_owned()))
                .into(),
            ..Gmail::default()
        }));
        for (id, conversation, labels) in mail {
            gmail.lock().unwrap().receive(id, conversation, labels);
        }
        let (dir, ctx, mut config) = signed_in().await;
        config.settings.mail_history = MailHistory::All;
        gmail.lock().unwrap().address = config.email.clone();
        store_labels(&ctx, 1, listed_labels()).await.unwrap();
        let (origin, _) = stand_in_holding(
            {
                let gmail = gmail.clone();
                move |(method, target, body)| {
                    let (status, answer) = gmail.lock().unwrap().answer(method, target, body);
                    (status, "application/json".into(), answer.to_string())
                }
            },
            {
                let gmail = gmail.clone();
                move |target| {
                    let (path, _) = path_and_query(target);
                    let gmail = gmail.lock().unwrap();
                    let mut together = gmail.together.iter();
                    let (_, barrier) = together.find(|(paths, _)| paths.contains(&path))?;
                    Some(barrier.clone())
                }
            },
        )
        .await;
        let account = Self {
            _dir: dir,
            api: GmailApi::new(ctx.clone(), config.clone()).unwrap(),
            ctx,
            config,
            base: format!("{origin}/gmail/v1/users/me"),
            gmail,
        };
        let ids = mail.iter().map(|(id, ..)| *id).collect::<Vec<_>>();
        account.download(&ids).await;
        let history_id = account.gmail.lock().unwrap().history_id();
        account
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO gmail_sync_state
                       (account_id, history_id, generation, backfill_done, updated_at)
                     VALUES (1, ?1, 1, 1, 0)",
                    [history_id],
                )?;
                Ok(())
            })
            .await;
        account
    }

    /// The labels `ids` are deleted, here or in another app, and the account
    /// lists its labels again.
    pub(super) async fn labels_deleted(&self, ids: &[&str]) {
        for mail in self.gmail.lock().unwrap().mail.values_mut() {
            mail.labels.retain(|label| !ids.contains(&label.as_str()));
        }
        let mut listed = listed_labels();
        listed.retain(|label| !ids.contains(&label.id.as_str()));
        store_labels(&self.ctx, 1, listed).await.unwrap();
    }

    /// The messages `ids` come here as a full sync stores them.
    pub(super) async fn download(&self, ids: &[&str]) {
        let resources = {
            let gmail = self.gmail.lock().unwrap();
            ids.iter().map(|id| gmail.metadata(id)).collect::<Vec<_>>()
        };
        store_resources(
            &self.ctx,
            &self.config,
            &resources,
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
    }

    pub(super) async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&mut rusqlite::Connection) -> Result<T> + Send + 'static,
    ) -> T {
        self.ctx.db.read(read).await.unwrap()
    }

    pub(super) async fn write<T: Send + 'static>(
        &self,
        write: impl FnOnce(&mut rusqlite::Connection) -> Result<T> + Send + 'static,
    ) -> T {
        self.ctx.db.write(write).await.unwrap()
    }

    /// The user does `kind` to `conversations`, with `params`. Returns the
    /// changes that wait for Gmail.
    pub(super) async fn act(
        &self,
        kind: ActionKind,
        conversations: &[&str],
        params: Option<ActionParams>,
    ) -> Vec<i64> {
        let conversations = conversations.iter().map(|id| (*id).to_owned());
        let conversations = conversations.collect::<Vec<_>>();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let mut waiting = Vec::new();
            for id in conversations {
                let thread = repo::threads::by_gm_thrid(&tx, 1, &id)?.unwrap();
                let params = params.as_ref();
                let applied = crate::apply_thread_action_in(&tx, thread, None, kind, params)?;
                waiting.extend(applied.actions.into_iter().map(|(action, _)| action));
            }
            tx.commit()?;
            Ok(waiting)
        })
        .await
    }

    /// The user does `kind` to message `id` alone.
    pub(super) async fn act_on_message(
        &self,
        kind: ActionKind,
        id: &str,
        params: Option<ActionParams>,
    ) -> Vec<i64> {
        let id = id.to_owned();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let message = repo::messages::by_gm_msgid(&tx, 1, &id)?.unwrap();
            let (thread, only) = (message.thread_id.unwrap(), [message.id]);
            let applied =
                crate::apply_thread_action_in(&tx, thread, Some(&only), kind, params.as_ref())?;
            tx.commit()?;
            let actions = applied.actions.into_iter().map(|(action, _)| action);
            Ok(actions.collect())
        })
        .await
    }

    pub(super) async fn undo(&self, actions: Vec<i64>) {
        self.write(move |conn| {
            for id in actions {
                let action = repo::actions::get(conn, id)?.unwrap();
                crate::revert_action(conn, &action)?;
            }
            Ok(())
        })
        .await;
    }

    /// The folder with `path`.
    pub(super) async fn folder(&self, path: &'static str) -> i64 {
        self.read(move |conn| {
            let sql = "SELECT id FROM folders WHERE account_id = 1 AND path = ?1";
            Ok(conn.query_row(sql, [path], |row| row.get(0))?)
        })
        .await
    }

    /// Everything that waits goes out. Returns what Gmail was asked for.
    pub(super) async fn go_out(&self) -> Vec<String> {
        while self.go_out_once().await.unwrap() {}
        self.calls()
    }

    /// What waits goes out until sync gets a turn. Returns whether more waits.
    pub(super) async fn go_out_once(&self) -> Result<bool> {
        let (_send_tx, mut send_rx) = mpsc::channel(1);
        execute_actions_at(&self.api, &self.base, &mut send_rx).await
    }

    /// Checks for what changed on Gmail, to the end of it. Returns what it
    /// asked for besides the history.
    pub(super) async fn check(&self) -> Vec<String> {
        while self.check_once().await == Reached::MoreChanges {}
        self.calls()
    }

    /// One pass through the history.
    pub(super) async fn check_once(&self) -> Reached {
        let (_send_tx, mut send_rx) = mpsc::channel(1);
        let state = self.read(|conn| repo::gmail::state(conn, 1)).await;
        catch_up_at(
            &self.ctx,
            &self.config,
            &self.api,
            &self.base,
            &mut send_rx,
            self.config.settings.mail_history,
            0,
            &state,
            now_ms(),
            None,
        )
        .await
        .unwrap()
    }

    /// One pass of the account's sync, with the senders and the automatic
    /// reply when `settings` says so. Returns the paths it asked for.
    pub(super) async fn pass(&self, settings: bool) -> (Result<(bool, Reached)>, Vec<String>) {
        self.gmail.lock().unwrap().asked.clear();
        let (_send_tx, mut send_rx) = mpsc::channel(1);
        let batch = "http://127.0.0.1:9/no-batch-is-asked-for";
        let pass = sync_pass(
            &self.ctx,
            &self.config,
            &self.api,
            (&self.base, batch),
            &mut send_rx,
            settings,
            self.config.settings.mail_history,
            0,
            now_ms(),
        );
        // A question that waits for another one's answer never gets its own
        // when both are held back until the other was asked.
        let done = tokio::time::timeout(std::time::Duration::from_secs(30), pass);
        let done = done.await.expect("these are asked for at once");
        (done, self.gmail.lock().unwrap().asked.clone())
    }

    /// Gmail answers `paths` once all of them were asked for.
    pub(super) fn answer_together(&self, paths: &[&'static str]) {
        let barrier = Arc::new(tokio::sync::Barrier::new(paths.len()));
        let mut gmail = self.gmail.lock().unwrap();
        gmail.together.push((paths.to_vec(), barrier));
    }

    /// How the mail here is filed.
    pub(super) async fn filed(&self) -> Vec<String> {
        self.read(|conn| {
            let mut filed = Vec::new();
            for sql in [
                "SELECT m.gm_msgid || ' is at home in ' || f.path || ', read ' || m.is_read
                        || ', starred ' || m.is_starred
                 FROM messages m JOIN folders f ON f.id = m.folder_id ORDER BY 1",
                "SELECT m.gm_msgid || ' is in ' || f.path FROM message_folders mf
                 JOIN messages m ON m.id = mf.message_id
                 JOIN folders f ON f.id = mf.folder_id ORDER BY 1",
                "SELECT m.gm_msgid || ' is labeled ' || l.name FROM message_labels ml
                 JOIN messages m ON m.id = ml.message_id
                 JOIN labels l ON l.id = ml.label_id ORDER BY 1",
                "SELECT gm_thrid || ' has ' || message_count || ', unread ' || unread_count
                        || ', starred ' || starred_count
                 FROM threads ORDER BY 1",
            ] {
                let mut statement = conn.prepare(sql)?;
                let rows = statement.query_map([], |row| row.get(0))?;
                filed.extend(rows.collect::<rusqlite::Result<Vec<String>>>()?);
            }
            Ok(filed)
        })
        .await
    }

    /// The mail here is filed as it is when all of it is read from Gmail.
    pub(super) async fn assert_filed_as_on_gmail(&self) {
        let filed = self.filed().await;
        let ids = Vec::from_iter(self.gmail.lock().unwrap().mail.keys().cloned());
        let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
        self.download(&ids).await;
        assert_eq!(filed, self.filed().await);
    }

    /// The labels message `id` has here, by their ids on Gmail.
    pub(super) async fn labels_here(&self, id: &str) -> Vec<String> {
        let id = id.to_owned();
        self.read(move |conn| {
            let message = repo::messages::by_gm_msgid(conn, 1, &id)?.unwrap();
            let mut labels = repo::gmail::labels_of_message(conn, 1, message.id)?;
            labels.extend((!message.is_read).then(|| "UNREAD".to_owned()));
            labels.extend(message.is_starred.then(|| "STARRED".to_owned()));
            Ok(Vec::from_iter(labels))
        })
        .await
    }

    /// What Gmail was asked for since the last time.
    pub(super) fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.gmail.lock().unwrap().calls)
    }

    /// The labels Gmail has on message `id`.
    pub(super) fn labels(&self, id: &str) -> Vec<String> {
        Vec::from_iter(self.gmail.lock().unwrap().mail[id].labels.clone())
    }

    /// The states of the actions `ids`.
    pub(super) async fn states(&self, ids: Vec<i64>) -> Vec<String> {
        self.read(move |conn| {
            let states = ids.iter().map(|id| {
                let action = repo::actions::get(conn, *id)?.unwrap();
                Ok(action.state)
            });
            states.collect()
        })
        .await
    }
}
