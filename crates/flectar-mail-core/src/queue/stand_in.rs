//! An IMAP server for tests, with the mail and the ways a test gives it.

use crate::imap::{self, Session};
use crate::models::{ConnectionSecurity, MailConnectionSettings};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stored {
    pub(super) uid: u32,
    pub(super) message_id: String,
    pub(super) flags: Vec<String>,
    pub(super) size: u32,
}

pub(super) fn stored(uid: u32, message_id: &str, flags: &[&str]) -> Stored {
    Stored {
        uid,
        message_id: message_id.into(),
        flags: flags.iter().map(|flag| flag.to_string()).collect(),
        size: 100,
    }
}

/// Mailboxes by name: the next UID and the messages. A next UID of 0 makes
/// the server refuse the mailbox for now.
pub(super) type Mailboxes = BTreeMap<String, (u32, Vec<Stored>)>;

/// How a server does things.
pub(super) struct Ways {
    pub(super) capabilities: &'static str,
    /// The flags its mailboxes keep (PERMANENTFLAGS), if it says so.
    pub(super) permanent: Option<&'static str>,
    /// The UIDVALIDITY of its mailboxes.
    pub(super) uid_validity: u32,
    /// It says which UIDs moved and copied messages got (COPYUID).
    pub(super) tells_uids: bool,
    /// Its search looks at the headers of its mail. Without, it finds nothing
    /// there.
    pub(super) searches_headers: bool,
    /// The characters it takes in a command.
    pub(super) longest_command: usize,
    /// Its answer to commands that start this way.
    pub(super) answers: Vec<(&'static str, &'static str)>,
    /// How many messages a MOVE takes at once. It says nothing of the others.
    pub(super) moves_at_once: usize,
    /// Messages it refuses to change, by Message-ID. A MOVE stops there.
    pub(super) refusing: BTreeSet<String>,
    /// Messages it leaves as they are and says nothing of.
    pub(super) skipping: BTreeSet<String>,
    /// Messages it copies, but doesn't mark, and says nothing of.
    pub(super) keeping: BTreeSet<String>,
    /// Whether it does anything when it expunges.
    pub(super) expunges: bool,
    /// It carries out the next command that starts this way, and is gone
    /// before it answers.
    pub(super) gone_after: Option<&'static str>,
    /// It carries out commands that start this way, and answers each once it
    /// gets a permit.
    pub(super) answers_late: Option<(&'static str, Arc<Semaphore>)>,
}

impl Default for Ways {
    fn default() -> Self {
        Self {
            capabilities: "IMAP4rev1 MOVE UIDPLUS",
            permanent: None,
            uid_validity: 7,
            tells_uids: false,
            searches_headers: true,
            longest_command: usize::MAX,
            answers: Vec::new(),
            moves_at_once: usize::MAX,
            refusing: BTreeSet::new(),
            skipping: BTreeSet::new(),
            keeping: BTreeSet::new(),
            expunges: true,
            gone_after: None,
            answers_late: None,
        }
    }
}

#[derive(Default)]
struct State {
    mailboxes: Mailboxes,
    ways: Ways,
    commands: Vec<String>,
}

/// A server that moves and flags messages. Its SEARCH HEADER matches loosely,
/// as word-based server searches do, and returns every message.
pub(super) struct Server {
    port: u16,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    pub(super) async fn start(mailboxes: Mailboxes) -> Self {
        Self::with(mailboxes, Ways::default()).await
    }

    pub(super) async fn with(mailboxes: Mailboxes, ways: Ways) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            mailboxes,
            ways,
            commands: Vec::new(),
        }));
        let task = tokio::spawn({
            let state = state.clone();
            async move {
                loop {
                    let (tcp, _) = listener.accept().await.unwrap();
                    serve(tcp, &state).await;
                }
            }
        });
        Self { port, state, task }
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    pub(super) async fn connect(&self) -> Session {
        imap::connect_with_settings(
            "127.0.0.1",
            self.port,
            imap::ImapCredentials::Password {
                user: "me".into(),
                password: "password".into(),
            },
            &MailConnectionSettings::new(ConnectionSecurity::None, ConnectionSecurity::None),
        )
        .await
        .unwrap()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(super) fn mailbox(&self, name: &str) -> Vec<Stored> {
        self.state().mailboxes[name].1.clone()
    }

    pub(super) fn mailboxes(&self) -> Mailboxes {
        self.state().mailboxes.clone()
    }

    /// Changes the mail on the server, as another device does.
    pub(super) fn change(&self, change: impl FnOnce(&mut Mailboxes)) {
        change(&mut self.state().mailboxes);
    }

    /// Changes how the server does things from now on.
    pub(super) fn now(&self, change: impl FnOnce(&mut Ways)) {
        change(&mut self.state().ways);
    }

    /// Returns once a command that starts this way came.
    pub(super) async fn got(&self, start: &str) {
        let came = |command: &String| command.starts_with(start);
        while !self.state().commands.iter().any(came) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// The commands on mail since the last call: all but those that only look
    /// around.
    pub(super) fn commands(&self) -> Vec<String> {
        let mut commands = std::mem::take(&mut self.state().commands);
        commands.retain(|command| !command.starts_with("LOGIN ") && command != "CAPABILITY");
        commands
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(tcp: TcpStream, state: &Mutex<State>) {
    let mut stream = BufReader::new(tcp);
    stream.write_all(b"* OK ready\r\n").await.unwrap();
    let mut selected = String::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let (reply, gone, permits) = {
            let mut state = state.lock().unwrap();
            let reply = answer(&mut state, &mut selected, tag, command);
            state.commands.push(command.into());
            let late = state.ways.answers_late.clone();
            let late = late.filter(|(start, _)| command.starts_with(start));
            let gone = state.ways.gone_after;
            let gone = gone.is_some_and(|start| command.starts_with(start));
            if gone {
                state.ways.gone_after = None;
            }
            (reply, gone, late.map(|(_, permits)| permits))
        };
        if let Some(permits) = permits {
            permits.acquire().await.unwrap().forget();
        }
        if gone || stream.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// The reply to one command, with its tag.
fn answer(state: &mut State, selected: &mut String, tag: &str, command: &str) -> String {
    let ways = &state.ways;
    if tag.len() + 1 + command.len() > ways.longest_command {
        return format!("{tag} BAD [PARSE] Command too long\r\n");
    }
    let given = ways
        .answers
        .iter()
        .find(|(start, _)| command.starts_with(start));
    if let Some((_, given)) = given {
        return format!("{tag} {given}\r\n");
    }
    match respond(&mut state.mailboxes, ways, selected, command) {
        Ok(untagged) => format!("{untagged}{tag} OK done\r\n"),
        Err((untagged, refusal)) => format!("{untagged}{tag} NO {refusal}\r\n"),
    }
}

/// The UIDs of `messages` that a set such as `3,5:8,12:*` names. The star is
/// the last of them, and a range can have its ends either way.
fn named(set: &str, messages: &[Stored]) -> BTreeSet<u32> {
    let uids = messages.iter().map(|message| message.uid);
    let last = uids.clone().max().unwrap_or(0);
    let number = |number: &str| match number {
        "*" => last,
        number => number.parse().unwrap(),
    };
    let ranges = set.split(',').map(|range| {
        let (from, to) = range.split_once(':').unwrap_or((range, range));
        let (from, to) = (number(from), number(to));
        from.min(to)..=from.max(to)
    });
    let ranges = ranges.collect::<Vec<_>>();
    uids.filter(|uid| ranges.iter().any(|range| range.contains(uid)))
        .collect()
}

/// The untagged part of the reply to one command, and why the server refuses
/// it if it does.
fn respond(
    mailboxes: &mut Mailboxes,
    ways: &Ways,
    selected: &mut String,
    command: &str,
) -> Result<String, (String, &'static str)> {
    let refuse = |why| Err((String::new(), why));
    let is_in =
        |messages: &BTreeSet<String>, message: &Stored| messages.contains(&message.message_id);
    let into = |mailboxes: &Mailboxes, target: &str| match mailboxes.get(target) {
        None => Err((String::new(), "[TRYCREATE] Unknown Mailbox")),
        Some((0, _)) => Err((String::new(), "[NOPERM] Read-only mailbox")),
        Some((next, _)) => Ok(*next),
    };
    Ok(if command.starts_with("LOGIN ") {
        String::new()
    } else if command == "CAPABILITY" {
        format!("* CAPABILITY {}\r\n", ways.capabilities)
    } else if command.starts_with("LIST ") {
        mailboxes
            .keys()
            .map(|name| format!("* LIST () \"/\" \"{name}\"\r\n"))
            .collect()
    } else if let Some(name) = command.strip_prefix("CREATE ") {
        let name = name.trim_matches('"');
        if mailboxes.contains_key(name) {
            return refuse("[ALREADYEXISTS] Mailbox exists");
        }
        mailboxes.insert(name.into(), (1, Vec::new()));
        String::new()
    } else if let Some(name) = command.strip_prefix("DELETE ") {
        // Its mail goes with it (RFC 9051 section 6.3.5).
        if mailboxes.remove(name.trim_matches('"')).is_none() {
            return refuse("[NONEXISTENT] Unknown Mailbox");
        }
        String::new()
    } else if ["SUBSCRIBE ", "UNSUBSCRIBE ", "LOGOUT"]
        .iter()
        .any(|start| command.starts_with(start))
    {
        String::new()
    } else if let Some(name) = command.strip_prefix("SELECT ") {
        let name = name.trim_matches('"');
        let (next, messages) = match mailboxes.get(name) {
            None => return refuse("[NONEXISTENT] Unknown Mailbox"),
            Some((0, _)) => return refuse("[UNAVAILABLE] Try again later"),
            Some(mailbox) => mailbox,
        };
        *selected = name.into();
        let permanent = ways
            .permanent
            .map(|flags| format!("* OK [PERMANENTFLAGS ({flags})] kept\r\n"))
            .unwrap_or_default();
        format!(
            "{permanent}* {} EXISTS\r\n* OK [UIDVALIDITY {}] valid\r\n* OK [UIDNEXT {next}] next\r\n",
            messages.len(),
            ways.uid_validity
        )
    } else if let Some(rest) = command.strip_prefix("STATUS ") {
        let (name, _) = rest.split_once(" (").unwrap();
        let next = match mailboxes.get(name.trim_matches('"')) {
            None => return refuse("[NONEXISTENT] Unknown Mailbox"),
            Some((0, _)) => return refuse("[UNAVAILABLE] Try again later"),
            Some((next, _)) => next,
        };
        let validity = ways.uid_validity;
        format!("* STATUS {name} (UIDNEXT {next} UIDVALIDITY {validity})\r\n")
    } else if let Some(criteria) = command.strip_prefix("UID SEARCH ") {
        let set = match criteria.split_once(' ') {
            Some(("UID", set)) => set,
            Some(("HEADER", _)) if !ways.searches_headers => return Ok("* SEARCH\r\n".into()),
            Some(("HEADER", _)) => "1:*",
            _ if criteria == "ALL" => "1:*",
            // The messages from this one on, by their numbers.
            _ if criteria.ends_with(":*") => {
                let first: usize = criteria.trim_end_matches(":*").parse().unwrap();
                let from = mailboxes[selected.as_str()].1[first - 1..].iter();
                let uids = from.map(|message| format!(" {}", message.uid));
                return Ok(format!("* SEARCH{}\r\n", uids.collect::<String>()));
            }
            _ => panic!("unexpected search: {criteria}"),
        };
        let uids = named(set, &mailboxes[selected.as_str()].1).into_iter();
        let uids = uids.map(|uid| format!(" {uid}")).collect::<String>();
        format!("* SEARCH{uids}\r\n")
    } else if let Some(rest) = command.strip_prefix("UID FETCH ") {
        let (set, _) = rest.split_once(' ').unwrap();
        let messages = &mailboxes[selected.as_str()].1;
        let named = named(set, messages);
        let mut out = String::new();
        for (index, message) in messages.iter().enumerate() {
            if named.contains(&message.uid) {
                let name = match message.message_id.as_str() {
                    "" => String::new(),
                    id => format!("Message-ID: <{id}>\r\n"),
                };
                let header = format!("{name}Subject: Plans\r\n\r\n");
                out += &format!(
                    "* {} FETCH (UID {} FLAGS ({}) RFC822.SIZE {} BODY[HEADER.FIELDS (MESSAGE-ID SUBJECT)] {{{}}}\r\n{header})\r\n",
                    index + 1,
                    message.uid,
                    message.flags.join(" "),
                    message.size,
                    header.len()
                );
            }
        }
        out
    } else if let Some(rest) = command.strip_prefix("UID MOVE ") {
        let (set, target) = rest.split_once(' ').unwrap();
        let target = target.trim_matches('"');
        let mut next = into(mailboxes, target)?;
        let source = &mut mailboxes.get_mut(selected.as_str()).unwrap().1;
        let named = named(set, source);
        let (mut from, mut to, mut moved) = (Vec::new(), Vec::new(), Vec::new());
        let mut refusal = None;
        source.retain(|message| {
            if refusal.is_some()
                || moved.len() == ways.moves_at_once
                || !named.contains(&message.uid)
                || is_in(&ways.skipping, message)
            {
                return true;
            }
            if is_in(&ways.refusing, message) {
                refusal = Some("[CANNOT] This message stays here");
                return true;
            }
            from.push(message.uid);
            to.push(next);
            moved.push(Stored {
                uid: next,
                ..message.clone()
            });
            next += 1;
            false
        });
        let gone = "* 1 EXPUNGE\r\n".repeat(moved.len());
        let (at, messages) = mailboxes.get_mut(target).unwrap();
        *at = next;
        messages.append(&mut moved);
        let untagged = copied(ways, &from, &to)
            .map(|code| format!("* OK [{code}] Moved\r\n"))
            .unwrap_or_default()
            + &gone;
        match refusal {
            Some(refusal) => return Err((untagged, refusal)),
            None => untagged,
        }
    } else if let Some(rest) = command.strip_prefix("UID COPY ") {
        let (set, target) = rest.split_once(' ').unwrap();
        let target = target.trim_matches('"');
        let next = into(mailboxes, target)?;
        let messages = &mailboxes[selected.as_str()].1;
        let named = named(set, messages);
        let mut copying = messages.clone();
        copying.retain(|message| named.contains(&message.uid));
        // All of them or none.
        if copying.iter().any(|message| is_in(&ways.refusing, message)) {
            return refuse("[CANNOT] This message stays here");
        }
        copying.retain(|message| !is_in(&ways.skipping, message));
        let from = copying.iter().map(|message| message.uid);
        let from = from.collect::<Vec<_>>();
        let to = (next..).take(from.len()).collect::<Vec<_>>();
        let (at, messages) = mailboxes.get_mut(target).unwrap();
        for (mut copy, uid) in copying.into_iter().zip(&to) {
            copy.uid = *uid;
            messages.push(copy);
            *at = uid + 1;
        }
        copied(ways, &from, &to)
            .map(|code| format!("* OK [{code}] Copied\r\n"))
            .unwrap_or_default()
    } else if let Some(rest) = command.strip_prefix("UID STORE ") {
        let (set, change) = rest.split_once(' ').unwrap();
        let (on, flag) = change.split_at(1);
        let flag = flag
            .strip_prefix("FLAGS.SILENT (")
            .and_then(|flag| flag.strip_suffix(')'))
            .unwrap();
        let messages = &mut mailboxes.get_mut(selected.as_str()).unwrap().1;
        let named = named(set, messages);
        let mut changing = messages
            .iter_mut()
            .filter(|message| named.contains(&message.uid) && !is_in(&ways.skipping, message))
            .filter(|message| !is_in(&ways.keeping, message))
            .collect::<Vec<_>>();
        if changing
            .iter()
            .any(|message| is_in(&ways.refusing, message))
        {
            return refuse("[CANNOT] This message stays as it is");
        }
        for message in &mut changing {
            message.flags.retain(|kept| kept != flag);
            if on == "+" {
                message.flags.push(flag.into());
            }
        }
        String::new()
    } else if command == "EXPUNGE" || command.starts_with("UID EXPUNGE ") {
        let set = command.strip_prefix("UID EXPUNGE ").unwrap_or("1:*");
        let messages = &mut mailboxes.get_mut(selected.as_str()).unwrap().1;
        let named = named(set, messages);
        messages.retain(|message| {
            !ways.expunges
                || !named.contains(&message.uid)
                || !message.flags.iter().any(|flag| flag == "\\Deleted")
        });
        String::new()
    } else {
        panic!("unexpected command: {command}");
    })
}

/// The COPYUID that says which UIDs messages got, unless the server keeps
/// that to itself.
fn copied(ways: &Ways, from: &[u32], to: &[u32]) -> Option<String> {
    let set = imap::uid_set;
    (ways.tells_uids && !from.is_empty())
        .then(|| format!("COPYUID {} {} {}", ways.uid_validity, set(from), set(to)))
}
