//! Commands on many messages of the selected mailbox at once.

use super::*;
use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::imap_proto::{Response, ResponseCode, Status};
use async_imap::types::{Capabilities, Capability};

/// How much one command names. A server that can't take it all in one says so
/// in its capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandLimits {
    pub messages: usize,
    characters: usize,
}

impl Default for CommandLimits {
    fn default() -> Self {
        Self {
            // RFC 9738 asks a server that limits them to take as many.
            messages: 1_000,
            // What RFC 2683 section 3.2.1.5 asks clients to stay near.
            characters: 1_000,
        }
    }
}

impl CommandLimits {
    pub(super) fn offered(capabilities: &Capabilities) -> Self {
        let mut limits = Self::default();
        for capability in capabilities.iter() {
            if let Capability::Atom(name) = capability
                && let Some(("MESSAGELIMIT" | "SAVELIMIT", limit)) = name.split_once('=')
                && let Ok(limit) = limit.parse::<usize>()
            {
                limits.messages = limits.messages.min(limit).max(1);
            }
        }
        if capabilities.has_str("CONDSTORE") || capabilities.has_str("QRESYNC") {
            // RFC 7162 section 4 raises it to 8,192 for these, but Stalwart
            // takes no argument over 8,000.
            limits.characters = 8_000;
        }
        limits
    }

    /// How many of the first of `uids`, in ascending order, a command names
    /// that has `other` characters in its own arguments. At least one.
    pub fn fit(&self, uids: &[u32], other: usize) -> usize {
        // The rest of the longest command, UID STORE, and its tag.
        const AROUND: usize = 50;
        let digits = |uid: u32| uid.checked_ilog10().unwrap_or(0) as usize + 1;
        let room = self.characters.saturating_sub(AROUND + other);
        let uids = &uids[..uids.len().min(self.messages)];
        let (mut length, mut fits) = (0, 0);
        for run in uids.chunk_by(|before, after| before.checked_add(1) == Some(*after)) {
            // The run, and a comma before it.
            length += 1 + match run {
                [uid] => digits(*uid),
                [first, .., last] => digits(*first) + 1 + digits(*last),
                [] => 0,
            };
            if length > room && fits > 0 {
                break;
            }
            fits += run.len();
        }
        fits
    }
}

/// Enough time for a slow server to change `messages`, while one that is gone
/// doesn't hold the account up for long.
fn time_for(messages: usize) -> Duration {
    METADATA_TIMEOUT + Duration::from_millis(messages as u64 * 90)
}

/// Sets or clears a flag of `uids`, in ascending order. Returns whether the
/// server told of the flags of other messages meanwhile.
pub async fn store_flag_of_many(
    session: &mut Session,
    uids: &[u32],
    flag: &str,
    add: bool,
) -> Result<bool> {
    with_deadline(
        "UID STORE",
        time_for(uids.len()),
        store_flag_set_inner(session, &uid_set(uids), flag, add),
    )
    .await
}

/// Expunges `uids`, in ascending order, and no others. Only for servers with
/// UIDPLUS.
pub async fn uid_expunge_many(session: &mut Session, uids: &[u32]) -> Result<()> {
    with_deadline(
        "UID EXPUNGE",
        time_for(uids.len()),
        uid_expunge_checked(session, uid_set(uids)),
    )
    .await
}

/// Which of `uids`, in ascending order, the selected mailbox has.
pub async fn uid_search_among(session: &mut Session, uids: &[u32]) -> Result<Vec<u32>> {
    with_deadline("UID SEARCH", METADATA_TIMEOUT, async {
        uid_search_checked(session, &format!("UID {}", uid_set(uids))).await
    })
    .await
}

/// Which of `uids`, in ascending order, the selected mailbox still has, and
/// whether each is marked as deleted.
pub async fn uid_fetch_kept(session: &mut Session, uids: &[u32]) -> Result<HashMap<u32, bool>> {
    with_deadline(
        "UID FETCH FLAGS",
        time_for(uids.len()),
        fetch_kept(session, uids),
    )
    .await
}

pub(super) async fn fetch_kept<T>(
    session: &mut async_imap::Session<T>,
    uids: &[u32],
) -> Result<HashMap<u32, bool>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut kept = HashMap::new();
    let set = uid_set(uids);
    uid_fetch_checked(
        session,
        &set,
        "(UID FLAGS)",
        command_error,
        |uid, attributes| {
            // A server can tell of other mail meanwhile.
            if uids.binary_search(&uid).is_ok() {
                *kept.entry(uid).or_default() |= fetched_flags(attributes).deleted;
            }
        },
    )
    .await?;
    Ok(kept)
}

fn fetched_size(attributes: &[AttributeValue<'_>]) -> Option<u32> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::Rfc822Size(size) => Some(*size),
        _ => None,
    })
}

/// The size of each of `uids`, in ascending order, that the selected mailbox
/// still has, as far as the server says.
pub async fn uid_fetch_sizes(
    session: &mut Session,
    uids: &[u32],
) -> Result<HashMap<u32, Option<u32>>> {
    with_deadline("UID FETCH sizes", time_for(uids.len()), async {
        let mut sizes = HashMap::<u32, Option<u32>>::new();
        let set = uid_set(uids);
        uid_fetch_checked(
            session,
            &set,
            "(UID RFC822.SIZE)",
            command_error,
            |uid, attributes| {
                // A server can tell of other changes meanwhile.
                let size = sizes.entry(uid).or_default();
                *size = fetched_size(attributes).or(*size);
            },
        )
        .await?;
        Ok(sizes)
    })
    .await
}

/// A message of the selected mailbox, by what tells it from others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub uid: u32,
    pub message_id: Option<String>,
    pub size: Option<u32>,
}

/// The messages that the selected mailbox has from the UID `first` on, in the
/// order of their UIDs.
pub async fn uid_fetch_message_ids(session: &mut Session, first: u32) -> Result<Vec<Named>> {
    fetch_message_ids(session, first, METADATA_TIMEOUT).await
}

async fn fetch_message_ids(
    session: &mut Session,
    first: u32,
    time: Duration,
) -> Result<Vec<Named>> {
    with_deadline("UID FETCH Message-IDs", time, async {
        let mut found = Vec::new();
        uid_fetch_checked(
            session,
            &format!("{first}:*"),
            "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])",
            command_error,
            |uid, attributes| {
                // The star is the last message, even if that is before `first`.
                if uid >= first && !fetched_flags(attributes).deleted {
                    let header = fetched_header(attributes).unwrap_or_default();
                    let parsed = crate::mime::parse_header_block(header);
                    found.push(Named {
                        uid,
                        message_id: parsed.ok().and_then(|parsed| parsed.message_id),
                        size: fetched_size(attributes),
                    });
                }
            },
        )
        .await?;
        found.sort_unstable_by_key(|message| message.uid);
        Ok(found)
    })
    .await
}

/// As [`uid_fetch_message_ids`], for the newest `most` of the `exists`
/// messages in the selected mailbox.
pub async fn uid_fetch_newest_message_ids(
    session: &mut Session,
    exists: u32,
    most: u32,
) -> Result<Vec<Named>> {
    let first = match exists.checked_sub(most) {
        None | Some(0) => Some(1),
        // By their numbers, which have no gaps.
        Some(before) => {
            with_deadline("UID SEARCH newest", METADATA_TIMEOUT, async {
                let uids = uid_search_checked(session, &format!("{}:*", before + 1)).await?;
                Ok(uids.first().copied())
            })
            .await?
        }
    };
    match first {
        Some(first) => fetch_message_ids(session, first, time_for(most as usize)).await,
        None => Ok(Vec::new()),
    }
}

/// How a command that moved or copied messages went.
#[derive(Debug, Default)]
pub struct Moved {
    /// The UID each message has in the other mailbox, by the one it had, as
    /// far as the server says (COPYUID, RFC 4315).
    pub uids: HashMap<u32, u32>,
    /// The UIDVALIDITY of that mailbox, if it says any.
    pub uid_validity: Option<i64>,
    /// Why the server stopped, if it did. A MOVE may have moved some by then.
    pub refused: Option<CoreError>,
    /// Whether it told of the flags of other messages meanwhile.
    pub others: bool,
}

impl Moved {
    /// Notes what `code` says of the messages `asked` for.
    fn note(&mut self, code: Option<&ResponseCode<'_>>, asked: &[u32]) {
        let Some(ResponseCode::CopyUid(validity, from, to)) = code else {
            return;
        };
        let named = |set: &[UidSetMember]| {
            let uids = set.iter().flat_map(|member| match member {
                UidSetMember::Uid(uid) => *uid..=*uid,
                UidSetMember::UidRange(range) => range.clone(),
            });
            // One more than there can be tells that a server made it up.
            uids.take(asked.len() + 1).collect::<Vec<_>>()
        };
        let (from, to) = (named(from), named(to));
        // Both name the messages in one order. Lists of two lengths can't be
        // matched.
        if from.len() == to.len() && from.len() <= asked.len() {
            self.uid_validity = Some(i64::from(*validity));
            let pairs = from.into_iter().zip(to);
            self.uids
                .extend(pairs.filter(|(from, to)| *to > 0 && asked.binary_search(from).is_ok()));
        }
    }
}

/// Moves `uids`, in ascending order, to the mailbox `target` with one MOVE
/// (RFC 6851). Those that aren't in the selected mailbox any more are passed
/// over, so it can go out again when it isn't known how it went.
pub async fn uid_move_many(session: &mut Session, uids: &[u32], target: &str) -> Result<Moved> {
    with_deadline(
        "UID MOVE",
        time_for(uids.len()),
        transfer(session, "UID MOVE", uids, target),
    )
    .await
}

/// Copies `uids`, in ascending order, to the mailbox `target`: all that the
/// selected mailbox has, or none if the server refuses (RFC 9051 section
/// 6.4.7).
pub async fn uid_copy_many(session: &mut Session, uids: &[u32], target: &str) -> Result<Moved> {
    with_deadline(
        "UID COPY",
        time_for(uids.len()),
        transfer(session, "UID COPY", uids, target),
    )
    .await
}

pub(super) async fn transfer<T>(
    session: &mut async_imap::Session<T>,
    command: &str,
    uids: &[u32],
    target: &str,
) -> Result<Moved>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let target = quoted_mailbox(target)
        .ok_or_else(|| CoreError::Imap("the mailbox name has a line break".into()))?;
    let tag = session
        .run_command(format!("{command} {} {target}", uid_set(uids)))
        .await
        .map_err(command_error)?;
    let mut moved = Moved::default();
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|error| CoreError::Imap(format!("{command} connection failed: {error}")))?
            .ok_or_else(|| CoreError::Imap(format!("connection closed during {command}")))?;
        match response.parsed() {
            Response::Done {
                tag: done,
                status,
                outcome,
            } if *done == tag => {
                moved.note(outcome.code.as_ref(), uids);
                if *status != Status::Ok {
                    let reply = ServerReply::from_outcome(*status == Status::Bad, outcome);
                    moved.refused = Some(refusal(reply));
                }
                return Ok(moved);
            }
            Response::Done { .. } => {
                return Err(CoreError::Imap(format!(
                    "unexpected {command} response; connection must close"
                )));
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => {
                return Err(CoreError::Imap(format!("server closed {command} session")));
            }
            // RFC 6851 section 4.3 has the UIDs come before the messages go.
            Response::Data { outcome, .. } => moved.note(outcome.code.as_ref(), uids),
            // Expunges are reconciled by the sync actor.
            response => moved.others |= tells_of_others(response, |uid| uids.contains(&uid)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::scripted_session;
    use super::*;

    fn limits(messages: usize, characters: usize) -> CommandLimits {
        CommandLimits {
            messages,
            characters,
        }
    }

    #[test]
    fn a_command_names_as_many_messages_as_it_has_room_for() {
        // 50 of the characters are the command's own.
        let sparse = [1, 3, 5, 100, 2_000, 2_001, 2_002, u32::MAX - 1, u32::MAX];
        for characters in 50..100 {
            for messages in 1..=sparse.len() {
                let limits = limits(messages, characters);
                let fits = limits.fit(&sparse, 0);
                assert!((1..=messages).contains(&fits));
                let set = uid_set(&sparse[..fits]);
                assert!(set.len() < characters - 50 || fits == 1, "{set}");
                // The next run of UIDs had no room.
                if fits < messages {
                    let more = uid_set(&sparse[..messages]);
                    assert!(more.len() >= characters - 50, "{set} of {more}");
                }
            }
        }
        // A run of UIDs is one range, however long.
        let run = (1..=5_000).collect::<Vec<_>>();
        assert_eq!(limits(1_000, 1_000).fit(&run, 0), 1_000);
        // The name of the mailbox takes room too.
        let sparse = (1..=1_000).map(|n| n * 1_000).collect::<Vec<_>>();
        let fits = CommandLimits::default().fit(&sparse, 0);
        assert!(CommandLimits::default().fit(&sparse, 100) < fits);
        assert_eq!(CommandLimits::default().fit(&sparse, 5_000), 1);
        assert_eq!(CommandLimits::default().fit(&[], 0), 0);
    }

    /// What `replies` to a MOVE of the UIDs 3, 5 and 6 say.
    async fn moved(replies: &'static [&'static str]) -> Result<Moved> {
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server
                .expect("UID MOVE 3,5:6 \"Old \\\"mail\\\"\"\r\n")
                .await;
            for reply in replies {
                server.send(&reply.replace("TAG", &tag)).await;
            }
            server
        });
        let moved = transfer(&mut session, "UID MOVE", &[3, 5, 6], "Old \"mail\"").await;
        script.await.unwrap();
        moved
    }

    #[tokio::test]
    async fn a_move_tells_the_new_uids() {
        // Before the messages go, as RFC 6851 has it, or in the last reply.
        // Gmail lists UIDs downward, each pair in its place.
        for replies in [
            &[
                "* OK [COPYUID 38505 3,5:6 10:12] Moved",
                "* 1 EXPUNGE",
                "* 2 FETCH (FLAGS (\\Seen))",
                "TAG OK Done",
            ] as &[_],
            &["TAG OK [COPYUID 38505 6,5,3 12,11,10] Done"],
            &[
                "* OK [COPYUID 38505 3 10] Moved",
                "* OK [COPYUID 38505 5:6 11:12] Moved",
                "TAG OK Done",
            ],
        ] {
            let moved = moved(replies).await.unwrap();
            assert_eq!(moved.uids, HashMap::from([(3, 10), (5, 11), (6, 12)]));
            assert_eq!(moved.uid_validity, Some(38505));
            assert!(moved.refused.is_none());
        }
    }

    #[tokio::test]
    async fn a_move_takes_no_uids_that_make_no_sense() {
        for reply in [
            "TAG OK Done",
            "TAG OK [COPYUID 38505 3,5:6 10:11] Two for three",
            "TAG OK [COPYUID 38505 1:4294967295 1:4294967295] All there are",
            "TAG OK [COPYUID 38505 7:9 10:12] Others",
            "TAG OK [UIDNOTSTICKY] No UIDs last here",
        ] {
            let moved = moved(Box::leak(Box::new([reply]))).await.unwrap();
            assert_eq!(moved.uids, HashMap::new(), "{reply}");
            assert!(moved.refused.is_none());
        }
    }

    /// Servers tell of other mail too while they answer.
    #[tokio::test]
    async fn only_the_mail_asked_for_is_kept() {
        let (mut session, mut server) = scripted_session().await;
        let script = tokio::spawn(async move {
            let tag = server.expect("UID FETCH 3,5:6 (UID FLAGS)\r\n").await;
            for reply in [
                "* 9 EXISTS",
                "* 1 FETCH (FLAGS (\\Seen))",
                "* 7 FETCH (UID 20 FLAGS (\\Seen))",
                "* 3 FETCH (UID 6 FLAGS (\\Seen))",
                "* 2 FETCH (FLAGS (\\Seen \\Deleted) UID 5)",
            ] {
                server.send(reply).await;
            }
            server.send(&format!("{tag} OK done")).await;
        });
        let kept = fetch_kept(&mut session, &[3, 5, 6]).await.unwrap();
        assert_eq!(kept, HashMap::from([(5, true), (6, false)]));
        script.await.unwrap();
    }

    /// A MOVE that stops halfway says what it moved until then.
    #[tokio::test]
    async fn a_refused_move_tells_what_it_moved() {
        let stopped = moved(&[
            "* OK [COPYUID 38505 3 10] Moved",
            "* 1 EXPUNGE",
            "TAG NO [OVERQUOTA] No room for more",
        ])
        .await
        .unwrap();
        assert_eq!(stopped.uids, HashMap::from([(3, 10)]));
        assert!(
            matches!(&stopped.refused, Some(CoreError::ImapRefused(reply))
                if reply.starts_with("NO [OVERQUOTA]")),
            "{stopped:?}"
        );
        let slow = moved(&["TAG NO Request is throttled"]).await.unwrap();
        assert!(matches!(slow.refused, Some(CoreError::RateLimited { .. })));
        // How it went isn't known then.
        for reply in ["* BYE Shutting down", "A9999 OK Another command's"] {
            let gone = moved(Box::leak(Box::new([reply]))).await;
            assert!(matches!(gone, Err(CoreError::Imap(_))), "{gone:?}");
        }
    }
}
