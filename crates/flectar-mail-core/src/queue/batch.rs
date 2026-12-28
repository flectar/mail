//! What the workers of the accounts share to send many waiting changes at
//! once.

use super::*;
use crate::db::repo::actions::PendingAction;

/// Something on the server, such as a message, by its id there, with the
/// actions that change it.
pub(crate) struct Changed<Id> {
    pub(crate) id: Id,
    pub(crate) actions: Vec<PendingAction>,
}

/// A worker's turn to change mail on the account's server, before sync goes on.
pub(super) struct Turn<'a> {
    pub(super) ctx: &'a SyncCtx,
    pub(super) config: &'a AccountConfig,
    pub(super) ends: Instant,
    /// How many actions it got to.
    pub(super) processed: usize,
}

impl<'a> Turn<'a> {
    pub(super) fn begin(ctx: &'a SyncCtx, config: &'a AccountConfig) -> Self {
        Self {
            ctx,
            config,
            ends: Instant::now() + MAX_SLICE_DURATION,
            processed: 0,
        }
    }

    pub(super) fn is_over(&self) -> bool {
        Instant::now() >= self.ends
    }

    pub(super) async fn end(self) -> Result<ActionSliceResult> {
        turn_over(self.ctx, self.config.id, self.processed).await
    }

    /// Claims the actions of `on` (see [`claim`]).
    pub(super) async fn claim<Id: Send + 'static>(
        &mut self,
        on: Vec<Changed<Id>>,
    ) -> Result<Vec<Changed<Id>>> {
        let on = claim(self.ctx, on).await?;
        self.processed += on.iter().map(|some| some.actions.len()).sum::<usize>();
        Ok(on)
    }

    /// Claims `actions`, each by itself.
    pub(super) async fn claim_each(
        &mut self,
        actions: Vec<PendingAction>,
    ) -> Result<Vec<PendingAction>> {
        let each = actions.into_iter().map(|action| Changed {
            id: (),
            actions: vec![action],
        });
        Ok(actions_of(self.claim(each.collect()).await?))
    }

    /// Carries out `actions` one at a time.
    pub(super) async fn one_by_one(
        &mut self,
        target: ActionTarget<'_>,
        actions: Vec<PendingAction>,
    ) -> Result<()> {
        let ran = execute_actions(self.ctx, self.config.id, target, actions, self.ends).await?;
        self.processed += ran.processed;
        Ok(())
    }

    /// Notes that the claimed `actions` are done. What they deleted for good
    /// goes here too.
    pub(super) async fn done(&self, actions: Vec<PendingAction>) -> Result<()> {
        let deletions = actions.iter().filter(|action| deletes(&action.kind));
        let gone = deletions.filter_map(|action| action.message_id);
        crate::sync::finish_permanent_deletes(self.ctx, gone.collect()).await?;
        self.ended(actions).await
    }

    /// Notes that the claimed `actions` are over, and leaves their mail.
    pub(super) async fn ended(&self, actions: Vec<PendingAction>) -> Result<()> {
        let ids = actions.iter().map(|action| action.id).collect::<Vec<_>>();
        note_each(self.ctx, &ids, |conn, id| {
            repo::actions::set_state(conn, id, "done", None)
        })
        .await
    }

    /// Notes that the claimed `actions` failed together with `error`. It
    /// returns an error that ends the pass, as what comes next would meet it
    /// too.
    pub(super) async fn failed(&self, actions: Vec<PendingAction>, error: CoreError) -> Result<()> {
        let ids = actions.iter().map(|action| action.id).collect::<Vec<_>>();
        let message = error.to_string();
        match error {
            // The account waits as a whole.
            CoreError::RateLimited { .. } => {
                defer_limited(self.ctx, &ids, &error).await?;
                return Err(error);
            }
            // So it does until the user signs in again.
            CoreError::NeedsReauth | CoreError::Auth(_) => {
                let retry_at = now_ms() + 60_000;
                note_each(self.ctx, &ids, move |conn, id| {
                    repo::actions::defer_offline(conn, id, retry_at, &message)
                })
                .await?;
                return Err(CoreError::NeedsReauth);
            }
            // The server saw nothing of them. They wait as they did, and go
            // out first once it is back.
            CoreError::NotConnected(_) => {
                wait_again(self.ctx, &ids).await?;
                return Err(error);
            }
            _ => {}
        }
        let tries = |action: &PendingAction| action.attempts + 1;
        let (ended, again) = actions
            .iter()
            .partition::<Vec<_>, _>(|action| tries(action) >= MAX_ATTEMPTS || is_permanent(&error));
        if let Some(action) = actions.first() {
            tracing::warn!(
                account_id = action.account_id,
                kind = %action.kind,
                ended = ended.len(),
                again = again.len(),
                error = %message,
                "changes failed",
            );
        }
        for action in ended {
            fail_action(self.ctx, action, &error).await?;
        }
        if let Some(first) = again.first() {
            // At one time, to go out together again.
            let tries = again.iter().map(|action| tries(action)).max();
            let retry_at = now_ms() + retry_delay(tries.unwrap_or_default(), first.id);
            // An IMAP server may have moved the mail, and only its answer got
            // lost. Undo tells it then, though the move waits.
            if self.config.mail_protocol == MailProtocol::Imap {
                let moves = again.iter().filter(|action| is_move_kind(&action.kind));
                let moved = moves.filter_map(|action| action.message_id);
                note_each(self.ctx, &moved.collect::<Vec<_>>(), |conn, message_id| {
                    repo::actions::note_server_moved(conn, message_id)
                })
                .await?;
            }
            let ids = again.iter().map(|action| action.id).collect::<Vec<_>>();
            let saved = message.clone();
            let unsure = may_have_run(&error);
            note_each(self.ctx, &ids, move |conn, id| {
                if unsure {
                    repo::actions::note_may_have_run(conn, id)?;
                }
                repo::actions::bump_attempt(conn, id, retry_at, &saved)
            })
            .await?;
        }
        // Nothing gets through until the account connects again.
        let ends = match error {
            CoreError::ImapRefused(_) | CoreError::ExchangeRefused(_) => false,
            CoreError::Network(_) => true,
            _ => is_connection_failure(&message),
        };
        if ends { Err(error) } else { Ok(()) }
    }
}

/// Claims the actions of `on`, and returns what it got all of. Until then,
/// Undo can take one back. What lost one that way keeps its others waiting,
/// and they go out with the next plan.
pub(crate) async fn claim<Id: Send + 'static>(
    ctx: &SyncCtx,
    on: Vec<Changed<Id>>,
) -> Result<Vec<Changed<Id>>> {
    let mut claimed = Vec::with_capacity(on.len());
    for some in in_parts(on, crate::CHANGES_AT_ONCE) {
        let (got, ended) = ctx
            .db
            .write(move |conn| {
                let mut tx = conn.transaction()?;
                let (mut got, mut ended) = (Vec::new(), Vec::new());
                for changed in some {
                    let step = tx.savepoint()?;
                    let claims = changed
                        .actions
                        .iter()
                        .map(|action| repo::actions::claim(&step, action.id))
                        .collect::<Result<Option<Vec<_>>>>()?;
                    if let Some(claims) = claims {
                        step.commit()?;
                        ended.extend(claims.into_iter().flatten());
                        got.push(changed);
                    }
                }
                tx.commit()?;
                Ok((got, ended))
            })
            .await?;
        tell_ended(&ctx.bus, ended);
        claimed.extend(got);
    }
    Ok(claimed)
}

/// Puts off what of `deleted` is yet to be moved, and returns the rest (see
/// [`repo::actions::wait_for_moves`]).
pub(crate) async fn put_off<Id: Send + 'static>(
    ctx: &SyncCtx,
    deleted: Vec<Changed<Id>>,
) -> Result<Vec<Changed<Id>>> {
    let mut ready = Vec::with_capacity(deleted.len());
    for some in in_parts(deleted, crate::CHANGES_AT_ONCE) {
        let some = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let mut ready = Vec::with_capacity(some.len());
            for mail in some {
                let mut waits = false;
                for deletion in &mail.actions {
                    waits |= repo::actions::wait_for_moves(&tx, deletion)?;
                }
                if !waits {
                    ready.push(mail);
                }
            }
            tx.commit()?;
            Ok(ready)
        });
        ready.extend(some.await?);
    }
    Ok(ready)
}

/// Lets the claimed actions of `on` wait again, as they did.
pub(crate) async fn release<Id>(ctx: &SyncCtx, on: Vec<Changed<Id>>) -> Result<()> {
    let ids = actions_of(on).into_iter().map(|action| action.id);
    wait_again(ctx, &ids.collect::<Vec<_>>()).await
}

/// Lets the claimed actions `ids` wait again, as they did.
pub(super) async fn wait_again(ctx: &SyncCtx, ids: &[i64]) -> Result<()> {
    note_each(ctx, ids, |conn, id| {
        repo::actions::set_state(conn, id, "pending", None)
    })
    .await
}

pub(crate) fn actions_of<Id>(on: Vec<Changed<Id>>) -> Vec<PendingAction> {
    on.into_iter().flat_map(|changed| changed.actions).collect()
}

/// `all` in parts of `size`, and a last one of the rest.
pub(crate) fn in_parts<T>(all: Vec<T>, size: usize) -> Vec<Vec<T>> {
    let mut all = all.into_iter();
    let parts = std::iter::from_fn(|| Some(all.by_ref().take(size).collect::<Vec<_>>()));
    parts.take_while(|part| !part.is_empty()).collect()
}
