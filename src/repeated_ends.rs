//! The searches for the earlier message that an opened one repeats at its end
//! ([`flectar_mail_core::repeated_text`]).
//!
//! One runs at a time. A message shows whole when its search takes longer
//! than it may wait, and what is found later is kept for the next time that
//! it opens. The search ends when another message opens.

use flectar_mail_core::Core;
use flectar_mail_core::models::MessageDetail;
use flectar_mail_core::repeated_text::{RepeatedEnd, ReplyBody};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::task::JoinHandle;

/// What is found is kept for this many messages, and up to this many bytes.
const KEPT: usize = 32;
const KEPT_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct RepeatedEnds {
    pub(crate) turn: tokio::sync::Mutex<()>,
    found: Mutex<VecDeque<(i64, RepeatedEnd)>>,
    /// The search for the message opened last.
    opened: Mutex<Option<(i64, JoinHandle<RepeatedEnd>)>>,
}

/// A search, or what an earlier one found.
pub(crate) enum Search {
    Found(RepeatedEnd),
    Runs(JoinHandle<RepeatedEnd>),
}

fn bytes(end: &RepeatedEnd) -> usize {
    [&end.html, &end.text]
        .into_iter()
        .flatten()
        .map(|end| end.len())
        .sum()
}

impl RepeatedEnds {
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
    pub(crate) fn search(
        self: &Arc<Self>,
        core: &Arc<Core>,
        message: &MessageDetail,
        wait: Duration,
    ) -> Search {
        if let Some(found) = self.found(message.id) {
            return Search::Found(found);
        }
        if wait.is_zero() {
            return Search::Found(RepeatedEnd::default());
        }
        let Some(reply) = ReplyBody::of(message) else {
            return Search::Found(RepeatedEnd::default());
        };
        let (ends, core, id) = (Arc::clone(self), Arc::clone(core), message.id);
        Search::Runs(tokio::spawn(async move {
            let _turn = ends.turn.lock().await;
            let end = core.repeated_end(reply).await;
            ends.keep(id, &end);
            end
        }))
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
        let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found
            .iter()
            .find(|(kept, _)| *kept == id)
            .map(|(_, end)| end.clone())
    }

    fn keep(&self, id: i64, end: &RepeatedEnd) {
        if *end == RepeatedEnd::default() {
            return;
        }
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.retain(|(kept, _)| *kept != id);
        found.push_back((id, end.clone()));
        while found.len() > KEPT
            || found.len() > 1
                && found.iter().map(|(_, end)| bytes(end)).sum::<usize>() > KEPT_BYTES
        {
            found.pop_front();
        }
    }
}
