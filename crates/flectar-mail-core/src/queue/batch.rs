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

/// Lets the claimed actions of `on` wait again, as they did.
pub(crate) async fn release<Id>(ctx: &SyncCtx, on: Vec<Changed<Id>>) -> Result<()> {
    let ids = actions_of(on).into_iter().map(|action| action.id);
    note_each(ctx, &ids.collect::<Vec<_>>(), |conn, id| {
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

/// Notes that the claimed `actions` failed together with `error`. It returns an
/// error that ends the pass, as what comes next would meet it too.
pub(crate) async fn failed(
    ctx: &SyncCtx,
    actions: Vec<PendingAction>,
    error: CoreError,
) -> Result<()> {
    if matches!(error, CoreError::RateLimited { .. }) {
        // The account waits as a whole.
        let ids = actions.iter().map(|action| action.id).collect::<Vec<_>>();
        defer_limited(ctx, &ids, &error).await?;
        return Err(error);
    }
    let message = error.to_string();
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
        fail_action(ctx, action, message.clone()).await?;
    }
    if let Some(first) = again.first() {
        // At one time, to go out together again.
        let tries = again.iter().map(|action| tries(action)).max();
        let retry_at = now_ms() + retry_delay(tries.unwrap_or_default(), first.id);
        // The server may have moved the mail, and only its answer got lost.
        // Undo tells it then, though the move waits.
        let moves = again.iter().filter(|action| is_move_kind(&action.kind));
        let moved = moves.filter_map(|action| action.message_id);
        note_each(ctx, &moved.collect::<Vec<_>>(), |conn, message_id| {
            repo::actions::note_server_moved(conn, message_id)
        })
        .await?;
        let ids = again.iter().map(|action| action.id).collect::<Vec<_>>();
        let saved = message.clone();
        note_each(ctx, &ids, move |conn, id| {
            repo::actions::bump_attempt(conn, id, retry_at, &saved)
        })
        .await?;
    }
    // Nothing gets through until the account connects again.
    if !matches!(error, CoreError::ImapRefused(_)) && is_connection_failure(&message) {
        return Err(error);
    }
    Ok(())
}
