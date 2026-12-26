//! What changes in the Inbox between its sync and the wait for new mail: it
//! shows at once, and one difference makes one more pass, however the server
//! tells it. The clock moves only when a test moves it.
use super::sync_cycle_tests::{deleted_mail_context, spawn_actor, stored_uids, tls_acceptor};
use super::*;
use crate::sync::outage::{settle_with, until};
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
}

impl Mailbox {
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
    /// The SELECTs of this pass.
    selects: usize,
    /// The tag of the IDLE that runs.
    idle: String,
}

impl State {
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
        match (fields.get(1).copied(), fields.get(2).copied()) {
            (None, _) => {
                let said = self.turn("DONE");
                format!("{said}{} OK done\r\n", self.idle)
            }
            (Some("CAPABILITY"), _) => {
                format!("* CAPABILITY IMAP4rev1 IDLE LIST-STATUS\r\n{tag} OK done\r\n")
            }
            (Some("LIST"), _) => {
                if line.contains("STATUS") {
                    self.turn("PASS");
                    self.selects = 0;
                }
                let Mailbox {
                    uids,
                    next,
                    validity,
                    ..
                } = &self.mailbox;
                format!(
                    "* LIST () \"/\" INBOX\r\n* STATUS INBOX (MESSAGES {} UIDNEXT {next} \
                     UNSEEN {} UIDVALIDITY {validity})\r\n{tag} OK done\r\n",
                    uids.len(),
                    uids.len()
                )
            }
            (Some("SELECT"), _) => {
                self.selects += 1;
                self.turn(if self.selects > 1 {
                    "SELECT AGAIN"
                } else {
                    "SELECT"
                });
                let next = if self.mailbox.tells_next {
                    format!("* OK [UIDNEXT {}] next\r\n", self.mailbox.next)
                } else {
                    String::new()
                };
                format!(
                    "* {} EXISTS\r\n* OK [UIDVALIDITY {}] valid\r\n{next}\
                     {tag} OK [READ-WRITE] done\r\n",
                    self.mailbox.uids.len(),
                    self.mailbox.validity
                )
            }
            (Some("UID"), Some("SEARCH")) => {
                let set = if fields[3] == "UID" { fields[4] } else { "1:*" };
                let found: String = self
                    .mailbox
                    .held(set)
                    .iter()
                    .map(|(_, uid)| format!(" {uid}"))
                    .collect();
                let said = self.turn("SEARCH");
                format!("* SEARCH{found}\r\n{said}{tag} OK done\r\n")
            }
            (Some("UID"), Some("FETCH")) if line.contains("HEADER.FIELDS") => {
                let date = chrono::Utc::now().format("%d-%b-%Y %H:%M:%S +0000");
                let mut reply = String::new();
                for (number, uid) in self.mailbox.held(fields[3]) {
                    let header = format!(
                        "Message-ID: <mail-{uid}@example.test>\r\nFrom: sender@example.test\r\n\
                         To: reader@example.test\r\nSubject: Mail {uid}\r\n\r\n"
                    );
                    reply.push_str(&format!(
                        "* {number} FETCH (UID {uid} FLAGS () INTERNALDATE \"{date}\" \
                         RFC822.SIZE 200 BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] \
                         {{{}}}\r\n{header})\r\n",
                        header.len()
                    ));
                }
                format!("{reply}{tag} OK done\r\n")
            }
            (Some("IDLE"), _) => {
                self.idle = tag;
                let said = self.turn("IDLE");
                let pushed = self.turn("WAITING");
                format!("{said}+ idling\r\n{pushed}")
            }
            _ => format!("{tag} OK done\r\n"),
        }
    }
}

/// An account whose worker runs, on a server with one folder, the Inbox. A
/// "PASS" begins with LIST-STATUS, and its "SELECT AGAIN" is the one before
/// the wait.
struct Account {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    inbox: i64,
    server: Arc<Mutex<State>>,
    _commands: mpsc::Sender<SyncCmd>,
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
        let mut mailbox = Mailbox {
            uids: (1..=messages).collect(),
            next: messages + 1,
            validity: 7,
            tells_next: true,
        };
        change(&mut mailbox);
        let server = Arc::new(Mutex::new(State {
            mailbox,
            turn: Some(Box::new(turn)),
            asked: Vec::new(),
            selects: 0,
            idle: String::new(),
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = server.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
                let mut reply = "* OK ready\r\n".to_owned();
                while stream.write_all(reply.as_bytes()).await.is_ok() {
                    let mut line = String::new();
                    if !matches!(stream.read_line(&mut line).await, Ok(1..)) {
                        break;
                    }
                    reply = served.lock().unwrap().answer(&line);
                }
            }
        });
        let (dir, ctx, mut config, inbox) = deleted_mail_context(port).await;
        // The longest there is, so that no check comes by itself meanwhile.
        config.settings.check_interval = crate::models::CheckInterval::Minutes(60);
        crate::db::testutil::store_settings(&ctx.db, &config).await;
        let (commands, actor) = spawn_actor(&ctx, &config);
        tokio::time::pause();
        Self {
            _dir: dir,
            ctx,
            inbox: inbox.id,
            server,
            _commands: commands,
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

    async fn stored(&self) -> Vec<i64> {
        stored_uids(&self.ctx, self.inbox).await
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
    let folder = account
        .ctx
        .db
        .read(move |conn| repo::folders::get(conn, inbox))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(folder.uidvalidity, Some(8));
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
