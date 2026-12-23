//! Keeps a keyring prompt that the user dismissed from coming back by itself.
//!
//! Every account reads its credentials in the background and tries again after
//! a failure, so each failed try used to bring the prompt back, for every
//! account (#1349). Now one call at a time goes to the keyring. Once the user
//! dismisses its prompt, calls that would show it again fail with the same
//! error, until the user does something that needs the keyring
//! ([`CredentialStore::ask_again`]).
//!
//! Taking turns also keeps GNOME Keyring working: when a prompt is dismissed
//! while two more wait, it shows no other one until the next login, not even
//! to other apps.
//!
//! [`CredentialStore::ask_again`]: super::CredentialStore::ask_again

use crate::error::CoreError;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Nobody answers a prompt sooner than this. The desktop couldn't show one
/// then, as while a login is still starting, so the next call may ask.
pub(super) const SOONEST_ANSWER: Duration = Duration::from_millis(500);

/// The prompts of one credential store.
#[derive(Debug, Default)]
pub(super) struct Prompts {
    turn: Mutex<()>,
    /// Why calls have failed since the user dismissed a prompt.
    dismissed: Mutex<Option<String>>,
}

/// A call's turn with the keyring. The next call waits until it's dropped, and
/// so learns how the user answered this one's prompt.
pub(super) struct Turn<'a> {
    prompts: &'a Prompts,
    started: Instant,
    _turn: MutexGuard<'a, ()>,
}

impl Prompts {
    /// Waits for the calls before this one, and the prompt one may show.
    pub(super) fn turn(&self) -> Turn<'_> {
        let turn = lock(&self.turn);
        Turn {
            prompts: self,
            started: Instant::now(),
            _turn: turn,
        }
    }

    /// Lets the next call show a prompt again. Waits for nothing.
    pub(super) fn ask_again(&self) {
        *lock(&self.dismissed) = None;
    }
}

impl Turn<'_> {
    /// The error to give instead of showing the prompt that the user dismissed.
    pub(super) fn dismissed(&self) -> Option<CoreError> {
        lock(&self.prompts.dismissed)
            .clone()
            .map(CoreError::CredentialStoreUnavailable)
    }

    /// Whether this call took long enough for the user to answer a prompt.
    pub(super) fn answered(&self) -> bool {
        self.started.elapsed() >= SOONEST_ANSWER
    }

    /// The user dismissed this call's prompt, and it failed with `error`.
    pub(super) fn dismiss(&self, error: &CoreError) {
        if let CoreError::CredentialStoreUnavailable(reason) = error {
            tracing::info!("credential: the keyring stays closed until the user needs it");
            *lock(&self.prompts.dismissed) = Some(reason.clone());
        }
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closed() -> CoreError {
        CoreError::CredentialStoreUnavailable("closed".into())
    }

    #[test]
    fn a_dismissed_prompt_stays_away_until_the_user_needs_it() {
        let prompts = Prompts::default();
        let turn = prompts.turn();
        assert!(turn.dismissed().is_none());
        turn.dismiss(&closed());
        drop(turn);
        for _ in 0..2 {
            assert_eq!(
                prompts.turn().dismissed().unwrap().to_string(),
                closed().to_string()
            );
        }
        prompts.ask_again();
        assert!(prompts.turn().dismissed().is_none());
    }

    #[test]
    fn an_answer_takes_the_user_a_moment() {
        let prompts = Prompts::default();
        let turn = prompts.turn();
        assert!(!turn.answered());
        std::thread::sleep(SOONEST_ANSWER);
        assert!(turn.answered());
    }

    #[test]
    fn asking_again_does_not_wait_for_an_open_prompt() {
        let prompts = Prompts::default();
        let _open = prompts.turn();
        prompts.ask_again();
    }
}
