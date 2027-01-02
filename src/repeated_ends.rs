//! The searches for the earlier message that an opened one repeats at its end.
//! The core finds one with the same words
//! ([`flectar_mail_core::repeated_text`]), and only where the reader shows
//! those alike in both ([`shows_alike`]) does the end fold as a repeat. Any
//! other quote folds behind a button that says what it is, where the core can
//! tell that nobody wrote beside it.
//!
//! One runs at a time. A message shows whole when its search takes longer
//! than it may wait, and what is found later is kept for the next time that
//! it opens. The search ends when another message opens.
//!
//! A message that was unread as its conversation opened isn't what another
//! repeats there: opening marks all of a conversation as read, and nobody saw
//! that message's text by then. That goes on until the conversation opens
//! again after the message, or one that shows all of it, was on the screen.

use crate::kept_messages::body_number;
use crate::mail::readable_message_html;
use crate::message_appearance::EmailAppearance;
use crate::renderer::shows_alike;
use flectar_mail_core::Core;
use flectar_mail_core::models::MessageDetail;
use flectar_mail_core::repeated_text::{Quoted, QuotedEnd, Quotes, RepeatedEnd, ReplyBody};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// What is found is kept for this many messages, and up to this many bytes.
const KEPT: usize = 32;
const KEPT_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct RepeatedEnds {
    pub(crate) turn: tokio::sync::Mutex<()>,
    /// By the message and the number of its body. One without an end says that
    /// the comparison took too long in this look.
    found: Mutex<VecDeque<(i64, u64, RepeatedEnd)>>,
    /// The colors that the reader shows messages in.
    appearance: Mutex<EmailAppearance>,
    /// The search for the message opened last.
    opened: Mutex<Option<(i64, JoinHandle<RepeatedEnd>)>>,
    unread: Mutex<Unread>,
}

/// The messages that were unread as their conversation opened.
#[derive(Default)]
struct Unread {
    /// The row that the main window shows, by its conversation and, where it
    /// opens one message alone, that.
    shown: Option<(i64, Option<i64>)>,
    /// By conversation.
    noted: HashMap<i64, HashSet<i64>>,
    /// The messages whose text was on the screen since then.
    seen: HashSet<i64>,
}

impl Unread {
    /// Forgets what was unread in these conversations and was seen since.
    fn forget_seen(&mut self, conversation: impl Fn(i64) -> bool) {
        let Self { noted, seen, .. } = self;
        noted.retain(|&thread, messages| {
            if conversation(thread) {
                messages.retain(|id| !seen.contains(id));
            }
            !messages.is_empty()
        });
        seen.retain(|id| noted.values().any(|noted| noted.contains(id)));
    }
}

/// A search, or what an earlier one found.
pub(crate) enum Search {
    Found(RepeatedEnd),
    Runs(JoinHandle<RepeatedEnd>),
}

/// Ends a comparison on another thread once its search ends.
#[derive(Default)]
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The thread that compares messages, from the first comparison on. It stays
/// until the app quits: for each thread that styles a page, the style engine
/// keeps 35 KB that it never frees, not even when the thread ends.
#[cfg_attr(test, derive(Default))]
struct ComparingThread(Mutex<Option<mpsc::Sender<Comparison>>>);

type Comparison = Box<dyn FnOnce() + Send>;

static COMPARING: ComparingThread = ComparingThread(Mutex::new(None));

impl ComparingThread {
    /// What `compare` returns, or nothing where it panics.
    async fn run<T: Send + 'static>(
        &self,
        compare: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (sender, result) = oneshot::channel();
        self.start(Box::new(move || {
            if let Ok(result) = catch_unwind(AssertUnwindSafe(compare)) {
                let _ = sender.send(result);
            }
        }));
        result.await.ok()
    }

    fn start(&self, comparison: Comparison) {
        let mut thread = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if thread.is_none() {
            let (sender, comparisons) = mpsc::channel::<Comparison>();
            let started = std::thread::Builder::new()
                .name("compare-quotes".into())
                .spawn(move || comparisons.iter().for_each(|compare| compare()));
            if let Err(error) = started {
                tracing::warn!(%error, "messages can't be compared");
                return;
            }
            *thread = Some(sender);
        }
        if let Some(thread) = thread.as_ref() {
            let _ = thread.send(comparison);
        }
    }
}

/// Whether messages were compared on that thread.
#[cfg(test)]
pub(crate) fn compared() -> bool {
    COMPARING.0.lock().unwrap().is_some()
}

fn bytes(end: &RepeatedEnd) -> usize {
    [&end.html, &end.text]
        .into_iter()
        .flatten()
        .map(|end| end.words.len())
        .sum()
}

impl RepeatedEnds {
    /// The reader shows messages in these colors from now on.
    pub(crate) fn set_appearance(&self, appearance: EmailAppearance) {
        *self
            .appearance
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = appearance;
    }

    fn appearance(&self) -> EmailAppearance {
        *self
            .appearance
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The main window opens a row. What was unread in the one before and was
    /// seen there is forgotten, but for the conversations in windows of their
    /// own. The reader shows messages in `colors`.
    pub(crate) fn show(
        &self,
        thread_id: i64,
        message_id: Option<i64>,
        windows: &[i64],
        colors: EmailAppearance,
    ) {
        self.set_appearance(colors);
        let mut unread = self.unread.lock().unwrap_or_else(PoisonError::into_inner);
        if unread.shown.replace((thread_id, message_id)) != Some((thread_id, message_id)) {
            unread.forget_seen(|thread| !windows.contains(&thread));
        }
    }

    /// A conversation opens in a window of its own.
    #[cfg(desktop)]
    pub(crate) fn show_in_window(&self, thread_id: i64, colors: EmailAppearance) {
        self.set_appearance(colors);
        let mut unread = self.unread.lock().unwrap_or_else(PoisonError::into_inner);
        if unread.shown.is_none_or(|(shown, _)| shown != thread_id) {
            unread.forget_seen(|thread| thread == thread_id);
        }
    }

    /// Every message was deleted, and new ones get their numbers.
    pub(crate) fn forget_messages(&self) {
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, search)) = opened.take() {
            search.abort();
        }
        self.found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        *self.unread.lock().unwrap_or_else(PoisonError::into_inner) = Unread::default();
    }

    /// The reader shows message `id`, whose end folds as `end` tells, or none
    /// while its body isn't there. One that doesn't fold shows the text of the
    /// message that it repeats, too.
    pub(crate) fn shown(&self, id: i64, end: Option<&RepeatedEnd>) {
        let Some(end) = end else {
            return;
        };
        let repeated = (*end == RepeatedEnd::default())
            .then(|| self.found(id))
            .flatten()
            .map_or_else(Vec::new, |found| found.messages);
        // Someone can have quoted only a part of it.
        let repeated = repeated
            .iter()
            .filter(|quoted| quoted.whole)
            .map(|quoted| quoted.id);
        let mut unread = self.unread.lock().unwrap_or_else(PoisonError::into_inner);
        unread.seen.insert(id);
        unread.seen.extend(repeated);
    }

    /// These messages of an open conversation are unread. Whoever marks them
    /// as read notes them first.
    pub(crate) fn note_unread(&self, thread_id: i64, messages: impl IntoIterator<Item = i64>) {
        let mut messages = messages.into_iter().peekable();
        if messages.peek().is_some() {
            let mut unread = self.unread.lock().unwrap_or_else(PoisonError::into_inner);
            unread.noted.entry(thread_id).or_default().extend(messages);
        }
    }

    pub(crate) fn was_unread(&self, message_id: i64) -> bool {
        let unread = self.unread.lock().unwrap_or_else(PoisonError::into_inner);
        unread
            .noted
            .values()
            .any(|noted| noted.contains(&message_id))
    }

    /// Message `id` opens, so the search for the one before it ends.
    pub(crate) fn open(&self, id: i64) {
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, search)) = opened.take_if(|(before, _)| *before != id) {
            search.abort();
        }
    }

    /// Starts to look for what `message` repeats, beside what else loads with
    /// it. What can't wait at all isn't searched for, as the search would hold
    /// up the database that it reads from.
    pub(crate) async fn search(
        self: &Arc<Self>,
        core: &Arc<Core>,
        message: &MessageDetail,
        wait: Duration,
    ) -> Search {
        let Some(reply) = ReplyBody::of(message) else {
            return Search::Found(RepeatedEnd::default());
        };
        let body = reply.number();
        // It changes with the settings for plain text, too.
        let html = readable_message_html(
            message.html_body.as_deref(),
            message.text_body.as_deref(),
            &message.snippet,
        );
        let shown = body_number(Some(&html), message.text_body.as_deref());
        let found = self
            .found_for(message.id, Some(body))
            .filter(|found| found.shown == shown);
        if let Some(found) = found {
            if found.is_none() {
                return Search::Found(RepeatedEnd::default());
            }
            // The user can have marked a message as unread since, a body can
            // have been stored anew, and a message that was missing can be here.
            let found = self.if_read(core, found).await;
            if found != RepeatedEnd::default() {
                return Search::Found(found);
            }
        }
        if wait.is_zero() {
            return Search::Found(RepeatedEnd::default());
        }
        let (ends, core, id) = (Arc::clone(self), Arc::clone(core), message.id);
        Search::Runs(tokio::spawn(async move {
            let _turn = ends.turn.lock().await;
            let quoted = core.quoted_messages(reply).await;
            let appearance = ends.appearance();
            let stop = Stop::default();
            let stopped = Arc::clone(&stop.0);
            // It ends with nothing where the engine can't take a message.
            let compared = COMPARING.run(move || {
                let mut end = RepeatedEnd::default();
                let mut late = false;
                // The sender's own colors are always compared as well.
                let appearance = EmailAppearance {
                    original: false,
                    ..appearance
                };
                for (plain, other) in quoted.others {
                    let version = if plain { &mut end.text } else { &mut end.html };
                    *version = Some(other);
                }
                end.messages = quoted.changed;
                end.missing_in = quoted.missing_in;
                for candidate in quoted.candidates {
                    let version = match candidate.plain {
                        true => &mut end.text,
                        false => &mut end.html,
                    };
                    if version.is_some() {
                        continue;
                    }
                    let alike = shows_alike(&candidate, appearance, &stopped);
                    late |= alike.is_none();
                    let (words, quotes) = match (alike, candidate.changed) {
                        (Some(true), _) => (candidate.end, Quotes::Same),
                        (Some(false), Some(quote)) => (quote, Quotes::Changed),
                        _ => continue,
                    };
                    *version = Some(QuotedEnd { words, quotes });
                    end.messages.push(Quoted {
                        whole: candidate.message.whole && quotes == Quotes::Same,
                        ..candidate.message
                    });
                }
                if late || !end.is_none() {
                    end.look = appearance.number();
                    end.shown = shown;
                }
                end
            });
            let end = compared.await.unwrap_or_default();
            ends.keep(id, body, &end);
            ends.if_read(&core, end).await
        }))
    }

    /// `end`, unless a message that it repeats is unread, or was as the
    /// conversation opened, or one that wasn't here can have come. The store is
    /// asked before the notes, so a message that is noted before it is marked
    /// as read is never missed.
    async fn if_read(&self, core: &Core, end: RepeatedEnd) -> RepeatedEnd {
        let read = !end.is_none()
            && core.are_read(end.messages.clone()).await
            && !end.messages.iter().any(|quoted| self.was_unread(quoted.id));
        let still_missing = match end.missing_in {
            Some(before) if read => core.is_as_before(before).await,
            _ => true,
        };
        if read && still_missing {
            end
        } else {
            RepeatedEnd::default()
        }
    }

    /// What `search` finds within `wait`, or nothing.
    pub(crate) async fn result(
        &self,
        id: i64,
        search: Search,
        wait: Duration,
        opens: bool,
    ) -> RepeatedEnd {
        let mut search = match search {
            Search::Found(end) => return end,
            Search::Runs(search) => search,
        };
        if let Ok(end) = tokio::time::timeout(wait, &mut search).await {
            return end.unwrap_or_default();
        }
        if opens {
            let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
            // The same message can load again while its search still runs.
            match opened.as_ref() {
                Some((before, runs)) if *before == id && !runs.is_finished() => search.abort(),
                _ => *opened = Some((id, search)),
            }
        }
        RepeatedEnd::default()
    }

    /// What a search found for message `id` before.
    pub(crate) fn found(&self, id: i64) -> Option<RepeatedEnd> {
        self.found_for(id, None).filter(|end| !end.is_none())
    }

    /// The same, for this body alone where one is given.
    fn found_for(&self, id: i64, body: Option<u64>) -> Option<RepeatedEnd> {
        let look = self.appearance().number();
        let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found
            .iter()
            .find(|(kept, of, end)| {
                *kept == id && end.look == look && body.is_none_or(|body| body == *of)
            })
            .map(|(.., end)| end.clone())
    }

    /// As if the comparison for message `id` had taken too long.
    #[cfg(test)]
    pub(crate) fn took_too_long(&self, id: i64) {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        for (.., end) in found.iter_mut().filter(|(kept, ..)| *kept == id) {
            *end = RepeatedEnd {
                look: end.look,
                shown: end.shown,
                ..RepeatedEnd::default()
            };
        }
    }

    fn keep(&self, id: i64, body: u64, end: &RepeatedEnd) {
        if *end == RepeatedEnd::default() {
            return;
        }
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.retain(|(kept, ..)| *kept != id);
        found.push_back((id, body, end.clone()));
        while found.len() > KEPT
            || found.len() > 1
                && found.iter().map(|(.., end)| bytes(end)).sum::<usize>() > KEPT_BYTES
        {
            found.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_comparison_runs_on_the_same_thread() {
        let thread = ComparingThread::default();
        let id = || std::thread::current().id();
        let first = thread.run(id).await.unwrap();
        assert_ne!(first, id());
        assert_eq!(thread.run(id).await, Some(first));
        assert!(thread.run(|| panic!("a comparison fails")).await.is_none());
        assert_eq!(thread.run(id).await, Some(first));
    }
}
