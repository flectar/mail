//! What changes in the Inbox between its sync and the wait for new mail: it
//! shows at once, and one difference makes one more pass, however the server
//! tells it. The end of the file has what changes while a pass that finds
//! nothing new is under way. The clock moves only when a test moves it.
use super::sync_cycle_tests::{
    deleted_mail_context, meanwhile, spawn_actor, stored_uids, tls_acceptor,
};
use super::*;
use crate::sync::outage::{at_this_moment, settle_with, until};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The Inbox of a [`Server`].
struct Mailbox {
    uids: Vec<u32>,
    next: u32,
    validity: u32,
    /// Whether SELECT reports UIDNEXT.
    tells_next: bool,
    /// The messages that are read.
    seen: HashSet<u32>,
    /// The second folder, "Filed", if there is one.
    filed: Option<Box<Mailbox>>,
    /// Whether the app knows the folder and all its older mail from before.
    /// The first look into any other one leaves the mail in it to the history
    /// worker, whose connection the server never answers.
    known: bool,
    /// The number in the name of each message whose UID doesn't name it.
    names: HashMap<u32, u32>,
}

impl Mailbox {
    /// With the UIDs up to `messages`.
    fn holding(messages: u32) -> Self {
        Self {
            uids: (1..=messages).collect(),
            next: messages + 1,
            validity: 7,
            tells_next: true,
            seen: HashSet::new(),
            filed: None,
            known: false,
            names: HashMap::new(),
        }
    }

    fn name(&self, uid: u32) -> u32 {
        self.names.get(&uid).copied().unwrap_or(uid)
    }

    /// What LIST-STATUS says of it.
    fn listed(&self, path: &str) -> String {
        format!(
            "* LIST () \"/\" {path}\r\n* STATUS {path} (MESSAGES {} UIDNEXT {} UNSEEN {} \
             UIDVALIDITY {})\r\n",
            self.uids.len(),
            self.next,
            self.uids
                .iter()
                .filter(|uid| !self.seen.contains(uid))
                .count(),
            self.validity
        )
    }

    fn flags(&self, uid: u32) -> &'static str {
        if self.seen.contains(&uid) {
            "\\Seen"
        } else {
            ""
        }
    }

    /// Moves the messages in `set` to "Filed". Returns what a server says of
    /// it, which names `validity` as the UIDVALIDITY there.
    fn file(&mut self, set: &str, validity: u32) -> String {
        let held = self.held(set);
        let mut filed = self.filed.take().unwrap();
        let (mut from, mut to, mut gone) = (Vec::new(), Vec::new(), String::new());
        for (moved, (number, uid)) in held.into_iter().enumerate() {
            from.push(uid.to_string());
            to.push(filed.next.to_string());
            if self.seen.remove(&uid) {
                filed.seen.insert(filed.next);
            }
            filed.names.insert(filed.next, self.name(uid));
            filed.arrive();
            self.uids.retain(|here| *here != uid);
            gone.push_str(&format!("* {} EXPUNGE\r\n", number - moved));
        }
        self.filed = Some(filed);
        let (from, to) = (from.join(","), to.join(","));
        format!("* OK [COPYUID {validity} {from} {to}] moved\r\n{gone}")
    }

    /// A message arrives. Returns what a server says of it.
    fn arrive(&mut self) -> String {
        self.uids.push(self.next);
        self.next += 1;
        format!("* {} EXISTS\r\n", self.uids.len())
    }

    /// The oldest message goes. Returns what a server says of it.
    fn lose(&mut self) -> String {
        self.uids.remove(0);
        "* 1 EXPUNGE\r\n".into()
    }

    /// The UIDs in `set`, with their sequence numbers.
    fn held(&self, set: &str) -> Vec<(usize, u32)> {
        let within = |uid: u32| {
            set.split(',').any(|range| {
                let (first, last) = range.split_once(':').unwrap_or((range, range));
                let first: u32 = first.parse().unwrap();
                first <= uid && (last == "*" || uid <= last.parse().unwrap())
            })
        };
        let numbered = self.uids.iter().copied().enumerate();
        numbered
            .map(|(index, uid)| (index + 1, uid))
            .filter(|(_, uid)| within(*uid))
            .collect()
    }
}

/// What a test has the server do as it gets a command, before it answers,
/// with how often the command came. What it returns goes before the answer.
/// "WAITING" comes once the server agreed to IDLE.
type Turn = Box<dyn FnMut(&str, usize, &mut Mailbox) -> String + Send>;

struct State {
    mailbox: Mailbox,
    turn: Option<Turn>,
    asked: Vec<String>,
    /// All commands since the test last looked, by what they ask for.
    commands: Vec<&'static str>,
    /// Whether the client looked into the Inbox in this pass.
    looked: bool,
    /// Turn down a FETCH of headers that names no last message.
    wants_uids: bool,
    /// The UIDVALIDITY that the answer to MOVE names.
    moves_to: u32,
    /// Whether the folder that is open is "Filed".
    in_filed: bool,
    /// The tag of the last IDLE, and whether it runs.
    idle: String,
    idles: bool,
    /// The lines sent to keep the connection alive, one each
    /// [`STILL_HERE`] of IDLE, if any are.
    still_here: Option<usize>,
}

/// As often as Dovecot sends them.
const STILL_HERE: Duration = Duration::from_secs(120);

impl State {
    /// The folder that is open.
    fn open(&self) -> &Mailbox {
        match &self.mailbox.filed {
            Some(filed) if self.in_filed => filed,
            _ => &self.mailbox,
        }
    }

    fn turn(&mut self, name: &str) -> String {
        self.asked.push(name.into());
        let times = self.asked.iter().filter(|asked| *asked == name).count();
        let mut turn = self.turn.take().unwrap();
        let said = turn(name, times, &mut self.mailbox);
        self.turn = Some(turn);
        said
    }

    fn answer(&mut self, line: &str) -> String {
        let fields: Vec<_> = line.split_whitespace().collect();
        let tag = fields[0].to_owned();
        self.commands.push(asks_for(line));
        match (fields.get(1).copied(), fields.get(2).copied()) {
            (None, _) => {
                self.idles = false;
                self.looked = false;
                let said = self.turn("DONE");
                format!("{said}{} OK done\r\n", self.idle)
            }
            (Some("CAPABILITY"), _) => {
                format!("* CAPABILITY IMAP4rev1 IDLE LIST-STATUS MOVE\r\n{tag} OK done\r\n")
            }
            (Some("LIST"), _) => {
                if line.contains("STATUS") {
                    self.turn("PASS");
                }
                let inbox = self.mailbox.listed("INBOX");
                let filed = self.mailbox.filed.as_ref();
                let filed = filed.map(|filed| filed.listed("Filed")).unwrap_or_default();
                format!("{inbox}{filed}{tag} OK done\r\n")
            }
            (Some("SELECT"), path) => {
                self.in_filed = path.is_some_and(|path| path.contains("Filed"));
                if !self.in_filed {
                    let again = self.looked;
                    self.looked = !again;
                    self.turn(if again { "SELECT AGAIN" } else { "SELECT" });
                } else {
                    self.turn("SELECT FILED");
                    if self.mailbox.filed.is_none() {
                        return format!("{tag} NO no such folder\r\n");
                    }
                }
                let open = self.open();
                let next = if open.tells_next {
                    format!("* OK [UIDNEXT {}] next\r\n", open.next)
                } else {
                    String::new()
                };
                format!(
                    "* {} EXISTS\r\n* OK [UIDVALIDITY {}] valid\r\n{next}\
                     {tag} OK [READ-WRITE] done\r\n",
                    open.uids.len(),
                    open.validity
                )
            }
            (Some("UID"), Some("SEARCH")) => {
                let set = if fields[3] == "UID" { fields[4] } else { "1:*" };
                let found: String = self
                    .open()
                    .held(set)
                    .iter()
                    .map(|(_, uid)| format!(" {uid}"))
                    .collect();
                let said = self.turn("SEARCH");
                format!("* SEARCH{found}\r\n{said}{tag} OK done\r\n")
            }
            (Some("UID"), Some("FETCH"))
                if self.wants_uids && line.contains("HEADER.FIELDS") && line.contains(":*") =>
            {
                format!("{tag} NO which ones?\r\n")
            }
            (Some("UID"), Some("FETCH")) if line.contains("HEADER.FIELDS") => {
                self.looked |= !self.in_filed;
                let date = chrono::Utc::now().format("%d-%b-%Y %H:%M:%S +0000");
                let mut reply = String::new();
                for (number, uid) in self.open().held(fields[3]) {
                    let name = self.open().name(uid);
                    let header = format!(
                        "Message-ID: <mail-{name}@example.test>\r\nFrom: sender@example.test\r\n\
                         To: reader@example.test\r\nSubject: Mail {name}\r\n\r\n"
                    );
                    reply.push_str(&format!(
                        "* {number} FETCH (UID {uid} FLAGS ({}) INTERNALDATE \"{date}\" \
                         RFC822.SIZE 200 BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] \
                         {{{}}}\r\n{header})\r\n",
                        self.open().flags(uid),
                        header.len()
                    ));
                }
                format!("{reply}{tag} OK done\r\n")
            }
            (Some("UID"), Some("FETCH")) if line.contains("(UID FLAGS)") => {
                let held = self.open().held(fields[3]);
                let flags = held.into_iter().map(|(number, uid)| {
                    let flags = self.open().flags(uid);
                    format!("* {number} FETCH (UID {uid} FLAGS ({flags}))\r\n")
                });
                let flags: String = flags.collect();
                format!("{flags}{tag} OK done\r\n")
            }
            (Some("IDLE"), _) => {
                self.idle = tag;
                let said = self.turn("IDLE");
                let pushed = self.turn("WAITING");
                self.idles = true;
                format!("{said}+ idling\r\n{pushed}")
            }
            // The worker for the user's changes opens the Inbox by itself.
            (Some("UID"), Some("STORE")) => {
                self.looked = false;
                let uids = self.open().held(fields[3]);
                let open = match &mut self.mailbox.filed {
                    Some(filed) if self.in_filed => filed,
                    _ => &mut self.mailbox,
                };
                if line.contains("+FLAGS.SILENT (\\Seen)") {
                    open.seen.extend(uids.iter().map(|(_, uid)| uid));
                }
                let said = self.turn("STORE");
                format!("{said}{tag} OK done\r\n")
            }
            (Some("UID"), Some("MOVE")) => {
                let said = self.mailbox.file(fields[3], self.moves_to);
                self.turn("MOVE");
                format!("{said}{tag} OK done\r\n")
            }
            _ => format!("{tag} OK done\r\n"),
        }
    }
}

fn asks_for(line: &str) -> &'static str {
    [
        "HEADER.FIELDS",
        "BODYSTRUCTURE",
        "SEARCH",
        "STATUS",
        "LIST",
        "SELECT",
        "CAPABILITY",
        "LOGIN",
        "IDLE",
        "STORE",
        "MOVE",
        "DONE",
    ]
    .into_iter()
    .find(|part| line.contains(part))
    .unwrap_or("another")
}

/// An account whose worker runs, on a server whose main folder is the Inbox. A
/// "PASS" begins with LIST-STATUS, and its "SELECT AGAIN" is the one before
/// the wait.
struct Account {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    config: AccountConfig,
    inbox: i64,
    server: Arc<Mutex<State>>,
    commands: mpsc::Sender<SyncCmd>,
    actor: tokio::task::JoinHandle<()>,
}

impl Drop for Account {
    fn drop(&mut self) {
        self.actor.abort();
        // Another account of the same test pauses it again.
        tokio::time::resume();
    }
}

impl Account {
    /// With `messages` in the Inbox, and a server that does as `turn` says.
    async fn new(
        messages: u32,
        turn: impl FnMut(&str, usize, &mut Mailbox) -> String + Send + 'static,
    ) -> Self {
        Self::with(messages, |_| {}, turn).await
    }

    async fn with(
        messages: u32,
        change: impl FnOnce(&mut Mailbox),
        turn: impl FnMut(&str, usize, &mut Mailbox) -> String + Send + 'static,
    ) -> Self {
        let mut mailbox = Mailbox::holding(messages);
        change(&mut mailbox);
        // The longest there is, so that no check comes by itself meanwhile.
        Self::checking_every(60, mailbox, None, turn).await
    }

    /// With a check each `minutes`, on a server that sends lines to keep the
    /// connection alive if `still_here` counts them.
    async fn checking_every(
        minutes: u32,
        mailbox: Mailbox,
        still_here: Option<usize>,
        turn: impl FnMut(&str, usize, &mut Mailbox) -> String + Send + 'static,
    ) -> Self {
        let known = mailbox.filed.as_ref().is_some_and(|filed| filed.known);
        let server = Arc::new(Mutex::new(State {
            mailbox,
            turn: Some(Box::new(turn)),
            asked: Vec::new(),
            commands: Vec::new(),
            looked: false,
            wants_uids: false,
            moves_to: 7,
            in_filed: false,
            idle: String::new(),
            idles: false,
            still_here,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = server.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
                let mut reply = "* OK ready\r\n".to_owned();
                while stream.write_all(reply.as_bytes()).await.is_ok() {
                    let alive = {
                        let server = served.lock().unwrap();
                        server.idles && server.still_here.is_some()
                    };
                    let quiet = tokio::select! {
                        _ = stream.fill_buf() => false,
                        () = tokio::time::sleep(STILL_HERE), if alive => true,
                    };
                    if quiet {
                        reply = "* OK Still here\r\n".into();
                        let mut server = served.lock().unwrap();
                        server.still_here = server.still_here.map(|lines| lines + 1);
                        continue;
                    }
                    let mut line = String::new();
                    if !matches!(stream.read_line(&mut line).await, Ok(1..)) {
                        break;
                    }
                    reply = served.lock().unwrap().answer(&line);
                }
            }
        });
        let (dir, ctx, mut config, inbox) = deleted_mail_context(port).await;
        config.settings.check_interval = crate::models::CheckInterval::Minutes(minutes);
        crate::db::testutil::store_settings(&ctx.db, &config).await;
        if known {
            let account_id = config.id;
            let filed = ctx.db.write(move |conn| {
                let id = repo::folders::upsert(conn, account_id, "Filed", Some("/"), None)?;
                repo::folders::set_backfill(conn, id, Some(1), true)
            });
            filed.await.unwrap();
        }
        let (commands, actor) = spawn_actor(&ctx, &config);
        tokio::time::pause();
        Self {
            _dir: dir,
            ctx,
            config,
            inbox: inbox.id,
            server,
            commands,
            actor,
        }
    }

    fn count(&self, name: &str) -> usize {
        let server = self.server.lock().unwrap();
        server.asked.iter().filter(|asked| *asked == name).count()
    }

    /// Waits until the account waits for new mail after `passes`, and sees
    /// that it goes on waiting.
    async fn waits_after(&self, passes: usize) {
        let waits = || {
            let server = self.server.lock().unwrap();
            server.asked.last().is_some_and(|asked| asked == "WAITING")
        };
        until(|| self.count("PASS") >= passes && waits()).await;
        settle_with(&self.ctx.db).await;
        assert_eq!(self.count("PASS"), passes, "not as many passes");
        assert!(waits(), "it doesn't wait");
    }

    /// Has it make another pass.
    fn check_again(&self) {
        let pass = SyncCmd::SyncNow { complete: None };
        self.commands.try_send(pass).unwrap();
    }

    /// Closes the app and starts it again. `meanwhile` happens on the server.
    async fn restart(&mut self, meanwhile: impl FnOnce(&mut Mailbox)) {
        self.actor.abort();
        let _ = (&mut self.actor).await;
        {
            let mut server = self.server.lock().unwrap();
            meanwhile(&mut server.mailbox);
            server.looked = false;
            server.idles = false;
            server.asked.clear();
            server.commands.clear();
        }
        tokio::time::resume();
        (self.commands, self.actor) = spawn_actor(&self.ctx, &self.config);
        tokio::time::pause();
    }

    /// The commands since the last call.
    fn commands(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.server.lock().unwrap().commands)
    }

    /// Reads the store while the clock stands still. Otherwise the wait for it
    /// could have the next check begin.
    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> T {
        at_this_moment(self.ctx.db.read(read)).await.unwrap()
    }

    /// The user changes the message that has `uid` in the Inbox, which waits
    /// for the server from then on.
    async fn change(&self, kind: &'static str, uid: i64) {
        let inbox = self.inbox;
        let changed = self.ctx.db.write(move |conn| {
            let id: i64 = conn.query_row(
                "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2",
                [inbox, uid],
                |row| row.get(0),
            )?;
            let mut payload = serde_json::json!({});
            if kind == "move" {
                let filed: i64 =
                    conn.query_row("SELECT id FROM folders WHERE path = 'Filed'", [], |row| {
                        row.get(0)
                    })?;
                payload = serde_json::json!({
                    "srcFolderId": inbox, "srcUid": uid, "targetFolderId": filed
                });
                repo::messages::set_uid_and_folder(conn, id, filed, None)?;
            } else {
                conn.execute("UPDATE messages SET is_read = 1 WHERE id = ?1", [id])?;
            }
            repo::actions::enqueue(conn, 1, kind, Some(id), None, &payload, None)?;
            Ok(())
        });
        at_this_moment(changed).await.unwrap();
        self.commands.try_send(SyncCmd::RunActions).unwrap();
    }

    /// The UIDs of the mail in "Filed" here, with whether their texts are.
    async fn filed(&self) -> Vec<(Option<i64>, bool)> {
        let filed = self.read(|conn| {
            let mut rows = conn.prepare(
                "SELECT uid, body_state = 'cached' FROM messages
                 WHERE folder_id = (SELECT id FROM folders WHERE path = 'Filed') ORDER BY uid",
            )?;
            let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        });
        filed.await
    }

    /// With two messages in the Inbox, whose texts are here, and one in
    /// "Filed", both with all their older mail.
    async fn filing(
        turn: impl FnMut(&str, usize, &mut Mailbox) -> String + Send + 'static,
    ) -> Self {
        let mut mailbox = Mailbox::holding(2);
        mailbox.filed = Some(Box::new(Mailbox {
            known: true,
            names: (1..10).map(|uid| (uid, 100 + uid)).collect(),
            ..Mailbox::holding(1)
        }));
        let account = Self::checking_every(60, mailbox, None, turn).await;
        account.waits_after(1).await;
        let texts = account.ctx.db.write(|conn| {
            conn.execute_batch("UPDATE messages SET body_state = 'cached';")?;
            Ok(())
        });
        at_this_moment(texts).await.unwrap();
        account.commands();
        account
    }

    /// How far "Filed" is read: the last UID seen, and the one below which its
    /// older mail is still to come, if any is.
    async fn filed_read(&self) -> (i64, Option<i64>) {
        let read = self.read(|conn| {
            let sql = "SELECT last_seen_uid, iif(backfill_done, NULL, backfill_cursor)
                       FROM folders WHERE path = 'Filed'";
            Ok(conn.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?)
        });
        read.await
    }

    async fn state(&self) -> Option<String> {
        self.read(|conn| repo::accounts::sync_state(conn, 1)).await
    }

    async fn stored(&self) -> Vec<i64> {
        self.stored_in(self.inbox).await
    }

    async fn stored_in(&self, folder: i64) -> Vec<i64> {
        at_this_moment(stored_uids(&self.ctx, folder)).await
    }
}

/// Nothing, for a turn that says nothing.
fn quiet() -> String {
    String::new()
}

#[tokio::test]
async fn mail_that_came_after_the_sync_shows_before_the_wait() {
    for tells_next in [true, false] {
        let account = Account::with(
            1,
            |mailbox| mailbox.tells_next = tells_next,
            |name, times, mailbox| {
                if (name, times) == ("SELECT AGAIN", 1) {
                    mailbox.arrive();
                }
                quiet()
            },
        )
        .await;
        account.waits_after(2).await;
        assert_eq!(account.stored().await, [1, 2]);
    }
}

/// Mail of a burst that goes on comes in with one pass each.
#[tokio::test]
async fn each_pass_starts_from_what_the_last_one_saw() {
    let account = Account::new(1, |name, times, mailbox| {
        if name == "SELECT AGAIN" && times <= 3 {
            mailbox.arrive();
        }
        quiet()
    })
    .await;
    account.waits_after(4).await;
    assert_eq!(account.stored().await, [1, 2, 3, 4]);
}

#[tokio::test]
async fn mail_removed_after_the_sync_goes_before_the_wait() {
    let account = Account::new(2, |name, times, mailbox| {
        if (name, times) == ("SELECT AGAIN", 1) {
            mailbox.lose();
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [2]);
}

/// The number of messages stays the same.
#[tokio::test]
async fn mail_removed_as_other_mail_comes_goes_too() {
    let account = Account::new(2, |name, times, mailbox| {
        if (name, times) == ("SELECT AGAIN", 1) {
            mailbox.lose();
            mailbox.arrive();
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [2, 3]);
}

#[tokio::test]
async fn an_inbox_numbered_anew_after_the_sync_is_read_again() {
    let account = Account::new(2, |name, times, mailbox| {
        if (name, times) == ("SELECT AGAIN", 1) {
            mailbox.validity = 8;
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
    let inbox = account.inbox;
    let folder = account.read(move |conn| repo::folders::get(conn, inbox));
    assert_eq!(folder.await.unwrap().uidvalidity, Some(8));
}

/// The server tells of it with the answer to IDLE, when no wait runs yet.
#[tokio::test]
async fn mail_told_of_before_the_wait_begins_shows() {
    let account = Account::new(1, |name, times, mailbox| {
        if (name, times) == ("IDLE", 1) {
            return mailbox.arrive();
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [1, 2]);
}

#[tokio::test]
async fn a_removal_told_of_before_the_wait_begins_counts() {
    let account = Account::new(2, |name, times, mailbox| {
        if (name, times) == ("IDLE", 1) {
            return mailbox.lose();
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [2]);
}

/// UIDNEXT rose for a message that is gone again, so there is a SEARCH.
#[tokio::test]
async fn mail_told_of_with_the_search_before_the_wait_shows() {
    let mut gone = false;
    let account = Account::new(1, move |name, times, mailbox| {
        if (name, times) == ("SELECT AGAIN", 1) {
            mailbox.next += 1;
            gone = true;
        } else if name == "SEARCH" && std::mem::take(&mut gone) {
            return mailbox.arrive();
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [1, 3]);
}

/// A message went right after another came.
#[tokio::test]
async fn a_removal_told_of_as_the_wait_ends_counts() {
    let account = Account::new(2, |name, times, mailbox| match (name, times) {
        ("WAITING", 1) => mailbox.arrive(),
        ("DONE", 1) => mailbox.lose(),
        _ => quiet(),
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [2, 3]);
}

/// The wait is only renewed, as no check is due yet.
#[tokio::test]
async fn mail_told_of_as_the_wait_is_renewed_shows() {
    let account = Account::new(1, |name, times, mailbox| {
        if (name, times) == ("DONE", 1) {
            return mailbox.arrive();
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
    tokio::time::advance(IDLE_MAX + Duration::from_secs(1)).await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [1, 2]);
}

#[tokio::test]
async fn an_inbox_as_its_sync_left_it_is_waited_in_at_once() {
    let account = Account::new(3, |_, _, _| quiet()).await;
    account.waits_after(1).await;
    let asked = account.server.lock().unwrap().asked.clone();
    assert!(
        asked.ends_with(&["SELECT AGAIN".into(), "IDLE".into(), "WAITING".into()]),
        "{asked:?}"
    );
}

/// UIDNEXT rises each time without a message to show for it.
#[tokio::test]
async fn a_uid_no_message_has_starts_no_pass() {
    let account = Account::new(1, |name, _, mailbox| {
        if name == "SELECT AGAIN" {
            mailbox.next += 1;
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
}

/// The number of messages again, and words that tell of nothing, before the
/// wait begins and in it.
#[tokio::test]
async fn what_says_nothing_new_starts_no_pass() {
    let account = Account::new(2, |name, _, _| {
        if name == "IDLE" || name == "WAITING" {
            return "* 2 EXISTS\r\n* 0 RECENT\r\n* OK Still here\r\n".into();
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
}

/// A message more in one SELECT than in the other, each time.
#[tokio::test]
async fn a_removal_no_pass_settles_starts_only_one() {
    let account = Account::new(2, |name, _, mailbox| {
        match name {
            "SELECT" if mailbox.uids.len() == 1 => mailbox.uids.insert(0, 1),
            "SELECT AGAIN" => {
                mailbox.lose();
            }
            _ => {}
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
}

/// New mail that only the second SELECT has, each time.
#[tokio::test]
async fn new_mail_no_pass_finds_starts_only_one() {
    let account = Account::new(1, |name, _, mailbox| {
        match name {
            "SELECT" if mailbox.uids.len() == 2 => {
                mailbox.uids.pop();
                mailbox.next -= 1;
            }
            "SELECT AGAIN" => {
                mailbox.arrive();
            }
            _ => {}
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
}

/// The same flags before each wait.
#[tokio::test]
async fn flags_told_of_before_each_wait_start_only_one_pass() {
    let account = Account::new(1, |name, _, _| {
        if name == "IDLE" {
            return "* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n".into();
        }
        quiet()
    })
    .await;
    account.waits_after(2).await;
}

/// A filter on the server puts mail into another folder, which only a check
/// finds. The lines that keep the connection alive must not put that off.
#[tokio::test]
async fn mail_in_another_folder_shows_in_time_while_the_server_keeps_idle_alive() {
    let mut mailbox = Mailbox::holding(0);
    mailbox.filed = Some(Box::new(Mailbox::holding(0)));
    let account = Account::checking_every(5, mailbox, Some(0), |_, _, _| quiet()).await;
    account.waits_after(1).await;
    {
        let mut server = account.server.lock().unwrap();
        server.mailbox.filed.as_mut().unwrap().arrive();
    }

    let lines = || account.server.lock().unwrap().still_here.unwrap();
    for sent in 1..=2 {
        tokio::time::advance(STILL_HERE + Duration::from_secs(1)).await;
        until(|| lines() >= sent).await;
        account.waits_after(1).await;
    }
    tokio::time::advance(STILL_HERE + Duration::from_secs(1)).await;
    account.waits_after(2).await;

    let folders = account.read(|conn| repo::folders::list(conn, None)).await;
    let filed = folders
        .iter()
        .find(|folder| folder.path == "Filed")
        .unwrap();
    assert_eq!(account.stored_in(filed.id).await, [1]);
}

/// Each job wakes the store's thread and the account's worker. A pass that
/// finds nothing new has one before it asks the server and one after.
#[tokio::test]
async fn a_pass_without_news_takes_two_jobs_of_the_store() {
    type Seen = Vec<(String, usize)>;
    let store: Arc<std::sync::OnceLock<Db>> = Arc::default();
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let (of_turn, noted) = (store.clone(), seen.clone());
    let mut mailbox = Mailbox::holding(1);
    mailbox.filed = Some(Box::new(Mailbox::holding(1)));
    let account = Account::checking_every(60, mailbox, None, move |name, _, _| {
        if let Some(db) = of_turn.get() {
            noted.lock().unwrap().push((name.into(), db.jobs()));
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
    let db = store.get_or_init(|| account.ctx.db.clone());
    let before = db.jobs();
    account.check_again();
    account.waits_after(2).await;
    let jobs: Seen = std::mem::take(&mut *seen.lock().unwrap());
    let jobs: Vec<_> = jobs
        .iter()
        .map(|(name, jobs)| (name.as_str(), jobs - before))
        .collect();
    let expected = [
        ("DONE", 0),
        ("PASS", 1),
        ("SELECT", 1),
        ("SELECT AGAIN", 2),
        ("IDLE", 2),
        ("WAITING", 2),
    ];
    assert_eq!(jobs, expected);
    assert_eq!(account.state().await.as_deref(), Some("idle"));
}

/// Mail comes in at each point of a pass that had found nothing new so far.
#[tokio::test]
async fn mail_that_comes_during_a_pass_without_news_shows_before_the_wait() {
    for (at, passes) in [("SELECT", 2), ("SELECT AGAIN", 3)] {
        let account = Account::new(1, move |name, times, mailbox| {
            if (name, times) == (at, 2) {
                mailbox.arrive();
            }
            quiet()
        })
        .await;
        account.waits_after(1).await;
        account.check_again();
        account.waits_after(passes).await;
        assert_eq!(account.stored().await, [1, 2], "{at}");
    }
}

/// The server's count from before is stored, so the next pass sees that one
/// is gone.
#[tokio::test]
async fn mail_removed_during_a_pass_without_news_goes_with_the_next() {
    let account = Account::new(2, |name, times, mailbox| {
        if (name, times) == ("SELECT", 2) {
            mailbox.lose();
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
    account.check_again();
    account.waits_after(2).await;
    account.check_again();
    account.waits_after(3).await;
    assert_eq!(account.stored().await, [2]);
}

#[tokio::test]
async fn an_inbox_numbered_anew_during_a_pass_is_read_again() {
    let account = Account::new(2, |name, times, mailbox| {
        if (name, times) == ("SELECT", 2) {
            mailbox.validity = 8;
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
    account.check_again();
    account.waits_after(2).await;
    let inbox = account.inbox;
    let folder = account.read(move |conn| repo::folders::get(conn, inbox));
    assert_eq!(folder.await.unwrap().uidvalidity, Some(8));
}

/// What the app stores of the Inbox while the server answers makes the pass
/// look at it as before, here at one that starts over.
#[tokio::test]
async fn an_inbox_that_changed_here_during_a_pass_is_not_taken_as_quiet() {
    let store: Arc<std::sync::OnceLock<Db>> = Arc::default();
    let of_turn = store.clone();
    let account = Account::new(2, move |name, _, _| {
        if name == "SELECT"
            && let Some(db) = of_turn.get()
        {
            meanwhile(db, |conn| {
                conn.execute_batch(
                    "UPDATE folders SET last_seen_uid = 0; DELETE FROM messages WHERE uid = 2;",
                )?;
                Ok(())
            });
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
    store.get_or_init(|| account.ctx.db.clone());
    account.check_again();
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [1, 2]);
}

/// The folder's new mail shows in LIST-STATUS, and then the folder is gone.
#[tokio::test]
async fn a_folder_that_goes_during_a_pass_ends_neither_the_pass_nor_the_wait() {
    let mut mailbox = Mailbox::holding(1);
    mailbox.filed = Some(Box::new(Mailbox::holding(1)));
    let account = Account::checking_every(60, mailbox, None, |name, times, mailbox| {
        if (name, times) == ("SELECT FILED", 2) {
            mailbox.filed = None;
        }
        quiet()
    })
    .await;
    account.waits_after(1).await;
    {
        let mut server = account.server.lock().unwrap();
        server.mailbox.filed.as_mut().unwrap().arrive();
    }
    account.check_again();
    account.waits_after(2).await;
    assert_eq!(account.count("SELECT FILED"), 2);
    let listed = account.read(|conn| repo::folders::list(conn, None)).await;
    let paths: Vec<_> = listed.into_iter().map(|it| it.path).collect();
    assert_eq!(paths, ["INBOX"]);
    assert_eq!(account.state().await.as_deref(), Some("idle"));
}

/// As the app starts, the Inbox comes before the folder list, what the server
/// offers is asked once after the sign-in, and a few UIDs without a SEARCH.
#[tokio::test]
async fn new_mail_comes_first_as_the_app_starts() {
    let mut account = Account::new(2, |_, _, _| quiet()).await;
    account.waits_after(1).await;
    for (come, brings) in [
        (0, &[][..]),
        (1, &["HEADER.FIELDS", "BODYSTRUCTURE"]),
        // Some that are gone again leave gaps.
        (3, &["HEADER.FIELDS", "BODYSTRUCTURE"]),
        (51, &["SEARCH", "HEADER.FIELDS"]),
    ] {
        account
            .restart(|mailbox| {
                (0..come).for_each(|_| drop(mailbox.arrive()));
                if come == 3 {
                    mailbox.uids.retain(|uid| *uid != 4);
                }
            })
            .await;
        account.waits_after(1).await;
        let commands = account.commands();
        let signed_in = commands.iter().position(|command| *command == "LOGIN");
        let after = &commands[signed_in.unwrap() + 1..];
        let expected = [&["CAPABILITY", "SELECT"][..], brings, &["LIST"]].concat();
        assert_eq!(after[..expected.len()], expected, "{come}: {after:?}");
        assert!(after.ends_with(&["STATUS", "SELECT", "IDLE"]), "{after:?}");
        let on_server = account.server.lock().unwrap().mailbox.uids.clone();
        let here = account.stored().await;
        let on_server: Vec<_> = on_server.into_iter().map(i64::from).collect();
        assert_eq!(here, on_server);
    }
}

/// Mail that comes while the app waits takes one trip after the wait. The
/// other folders are asked after it.
#[tokio::test]
async fn new_mail_comes_first_as_the_wait_ends() {
    for wants_uids in [false, true] {
        let account = Account::new(2, |name, times, mailbox| match (name, times) {
            ("WAITING", 2) => mailbox.arrive() + &mailbox.arrive(),
            _ => quiet(),
        })
        .await;
        account.waits_after(1).await;
        account.server.lock().unwrap().wants_uids = wants_uids;
        account.commands();
        account.check_again();
        account.waits_after(3).await;
        let commands = account.commands();
        let waits = commands.iter().position(|command| *command == "IDLE");
        let after = &commands[waits.unwrap() + 1..];
        let brings = match wants_uids {
            false => &["HEADER.FIELDS"][..],
            true => &["HEADER.FIELDS", "SELECT", "HEADER.FIELDS"],
        };
        let rest = &["BODYSTRUCTURE", "STATUS", "SELECT", "IDLE"];
        assert_eq!(after, [&["DONE"][..], brings, rest].concat());
        assert_eq!(account.stored().await, [1, 2, 3, 4]);
    }
}

/// One of the messages that came is gone again before the wait ends, so how
/// many the server has to send isn't known.
#[tokio::test]
async fn mail_that_came_and_went_during_the_wait_opens_the_inbox_again() {
    let account = Account::new(2, |name, times, mailbox| match (name, times) {
        ("WAITING", 1) => mailbox.arrive() + &mailbox.arrive() + &mailbox.lose(),
        _ => quiet(),
    })
    .await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [2, 3, 4]);
}

/// Each change takes the server one command, and the folders are checked once
/// for all of them, a minute after the check before.
#[tokio::test]
async fn ten_changes_within_a_minute_take_one_check() {
    let account = Account::new(10, |_, _, _| quiet()).await;
    account.waits_after(1).await;
    account.commands();
    for uid in 1..=10 {
        tokio::time::advance(Duration::from_secs(4)).await;
        account.change("mark_read", uid).await;
        until(|| account.count("STORE") as i64 == uid).await;
        account.waits_after(1).await;
        let commands = account.commands();
        assert_eq!(commands, ["DONE", "STORE", "SELECT", "IDLE"], "{uid}");
    }
    let seen = account.server.lock().unwrap().mailbox.seen.len();
    assert_eq!(seen, 10);
    tokio::time::advance(Duration::from_secs(21)).await;
    account.waits_after(2).await;

    // The last check is a minute ago again.
    tokio::time::advance(Duration::from_secs(61)).await;
    account.waits_after(2).await;
    account.commands();
    account.change("mark_read", 1).await;
    account.waits_after(3).await;
    let commands = account.commands();
    assert_eq!(commands[..3], ["DONE", "STORE", "STATUS"]);
}

#[tokio::test]
async fn mail_in_another_folder_shows_within_a_minute_of_changes() {
    let account = Account::filing(|_, _, _| quiet()).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    account.change("mark_read", 1).await;
    until(|| account.count("STORE") == 1).await;
    account.waits_after(1).await;
    {
        let mut server = account.server.lock().unwrap();
        server.mailbox.filed.as_mut().unwrap().arrive();
    }
    tokio::time::advance(Duration::from_secs(51)).await;
    account.waits_after(2).await;
    let filed = account.filed().await;
    let uids: Vec<_> = filed.into_iter().map(|(uid, _)| uid).collect();
    assert_eq!(uids, [Some(1), Some(2)]);
}

/// The server says where the message went, so neither folder is looked at,
/// also when the folders are checked next.
#[tokio::test]
async fn a_moved_message_stays_as_it_is_here() {
    let account = Account::filing(|_, _, _| quiet()).await;
    account.change("move", 1).await;
    until(|| account.count("MOVE") == 1).await;
    account.waits_after(1).await;
    assert_eq!(account.commands(), ["DONE", "MOVE", "SELECT", "IDLE"]);
    assert_eq!(account.filed().await, [(Some(1), true), (Some(2), true)]);

    tokio::time::advance(Duration::from_secs(61)).await;
    account.waits_after(2).await;
    let commands = account.commands();
    assert_eq!(commands, ["DONE", "STATUS", "SELECT", "SELECT", "IDLE"]);
    assert_eq!(account.filed().await, [(Some(1), true), (Some(2), true)]);
    assert_eq!(account.stored().await, [2]);
}

/// The message has its UID there at once, but the folder doesn't stand as read:
/// the next check leaves all of its older mail to the history worker.
#[tokio::test]
async fn a_message_moved_to_a_folder_never_read_leaves_its_mail_to_the_history() {
    let account = Account::filing(|_, _, _| quiet()).await;
    let never_read = account.ctx.db.write(|conn| {
        conn.execute_batch(
            "DELETE FROM messages
             WHERE folder_id = (SELECT id FROM folders WHERE path = 'Filed');
             UPDATE folders SET uidvalidity = NULL, uidnext = NULL, highestmodseq = NULL,
                                last_seen_uid = 0, backfill_cursor = NULL, backfill_done = 0,
                                server_messages = NULL, server_unseen = NULL,
                                server_only_unseen = NULL
             WHERE path = 'Filed';",
        )?;
        Ok(())
    });
    at_this_moment(never_read).await.unwrap();
    account.change("move", 2).await;
    until(|| account.count("MOVE") == 1).await;
    account.waits_after(1).await;
    assert_eq!(account.filed().await, [(Some(2), true)]);
    assert_eq!(account.filed_read().await, (0, None));

    tokio::time::advance(Duration::from_secs(61)).await;
    account.waits_after(2).await;
    assert_eq!(account.filed_read().await, (2, Some(3)));
    // It is still the message that moved, with its text.
    assert_eq!(account.filed().await, [(Some(2), true)]);
    assert_eq!(account.stored().await, [1]);
}

/// The UID says nothing then, so a check looks into the folder at once. All
/// its mail waits for the history worker, which finds it by its Message-ID.
#[tokio::test]
async fn a_message_moved_to_a_folder_numbered_anew_is_looked_for() {
    let account = Account::filing(|_, _, _| quiet()).await;
    {
        let mut server = account.server.lock().unwrap();
        server.moves_to = 8;
        server.mailbox.filed.as_mut().unwrap().validity = 8;
    }
    let looked = account.count("SELECT FILED");
    account.change("move", 1).await;
    account.waits_after(2).await;
    assert!(account.count("SELECT FILED") > looked);
    assert_eq!(account.filed().await, [(None, true), (None, true)]);
    assert_eq!(account.filed_read().await, (2, Some(3)));
    assert_eq!(account.stored().await, [2]);
}

/// Anything else that the server tells of along with a change of the app's has
/// a check follow at once.
#[tokio::test]
async fn what_comes_along_with_a_change_shows_at_once() {
    let account = Account::new(2, |name, times, mailbox| match (name, times) {
        ("STORE", 1) => mailbox.arrive(),
        ("STORE", 2) => {
            mailbox.seen.insert(3);
            "* 3 FETCH (UID 3 FLAGS (\\Seen))\r\n".into()
        }
        _ => quiet(),
    })
    .await;
    account.waits_after(1).await;
    account.change("mark_read", 1).await;
    account.waits_after(2).await;
    assert_eq!(account.stored().await, [1, 2, 3]);

    account.change("mark_read", 2).await;
    account.waits_after(3).await;
    let read = account.read(|conn| {
        let sql = "SELECT is_read FROM messages WHERE uid = 3";
        Ok(conn.query_row(sql, [], |row| row.get::<_, bool>(0))?)
    });
    assert!(read.await);
}

/// An account that checks only when asked checks after changes too, and then
/// goes back to that.
#[tokio::test]
async fn an_account_without_checks_has_one_after_its_changes() {
    let mut account = Account::new(3, |_, _, _| quiet()).await;
    account.waits_after(1).await;
    account.config.settings.check_interval = crate::models::CheckInterval::Manual;
    crate::db::testutil::store_settings(&account.ctx.db, &account.config).await;
    account.restart(|_| {}).await;
    let checked = async |times| {
        until(|| account.count("PASS") >= times).await;
        settle_with(&account.ctx.db).await;
        assert_eq!(account.count("PASS"), times);
    };
    checked(1).await;
    for uid in 1..=3 {
        account.change("mark_read", uid).await;
        until(|| account.count("STORE") as i64 == uid).await;
        checked(1).await;
        // Each has a connection of its own, and the account rests after it.
        assert_eq!(account.state().await.as_deref(), Some("idle"));
    }
    tokio::time::advance(Duration::from_secs(61)).await;
    checked(2).await;
    tokio::time::advance(Duration::from_secs(3 * 60 * 60)).await;
    checked(2).await;
}
