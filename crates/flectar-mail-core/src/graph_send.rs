//! Sending the mail of Microsoft accounts. It goes over SMTP, and through
//! Microsoft Graph when Microsoft refuses the SMTP sign-in with 5.7.139, as it
//! does where Authenticated SMTP is turned off (#670). Graph gets the app's own
//! message, so it goes out as it would have over SMTP.

// Adapted from Nick Gluschenko's SMTP fallback in nickalie/mail (3dd91db6).
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::exchange::BeforeSend;
use crate::graph::mail::{Mail, Upload};
use crate::models::{AccountConfig, AuthKind, MailProtocol, Provider};
use crate::oauth::providers::{MS_MAIL_SEND_SCOPE, MS_MAIL_WRITE_SCOPE};
use crate::smtp;
use crate::sync::engine::{self, SyncCmd, SyncCtx};
use crate::{Core, CoreEvent};

/// Microsoft Graph permissions for one pending submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SendPermission {
    Send,
    Upload,
}

impl SendPermission {
    pub(crate) fn scopes(self) -> &'static [&'static str] {
        match self {
            Self::Send => &[MS_MAIL_SEND_SCOPE],
            Self::Upload => &[MS_MAIL_SEND_SCOPE, MS_MAIL_WRITE_SCOPE],
        }
    }
}

impl std::fmt::Display for SendPermission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Send => "send mail through Microsoft Graph",
            Self::Upload => {
                "read and write mail to upload attachments and send through Microsoft Graph"
            }
        })
    }
}

/// A durable pending request. Several sends may need the same permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendPermissionRequest {
    pub account_id: i64,
    pub action_id: i64,
    pub permission: SendPermission,
}

/// A message ready to go out.
pub(crate) struct Message<'a> {
    pub from: &'a str,
    pub recipients: &'a [String],
    /// With its Bcc field.
    pub raw: &'a [u8],
    /// When it must have gone out by, as in [`smtp::send_raw_before`].
    pub deadline: Option<i64>,
    pub action: &'a repo::actions::PendingAction,
    pub upload: Option<&'a Upload>,
}

/// How a message was handed over.
#[derive(Debug)]
pub(crate) enum Submission {
    /// To the SMTP server, with its answer.
    Smtp(Result<()>),
    /// To Graph, which took it. Exchange files its copy in Sent Items.
    Graph,
}

pub(crate) fn applies(config: &AccountConfig) -> bool {
    config.provider == Provider::Microsoft
        && config.auth_kind == AuthKind::Oauth2
        && config.mail_protocol == MailProtocol::Imap
        && !config.is_shared_mailbox()
}

impl Message<'_> {
    /// Both Graph mailboxes and IMAP fallback share MIME, resumable uploads
    /// and the durable boundary before a send can reach the server.
    pub(crate) async fn graph(
        &self,
        ctx: &SyncCtx,
        mail: Mail,
        before: BeforeSend<'_>,
    ) -> Result<Option<String>> {
        let mail = mail.with_deadline(self.deadline);
        if let Some(upload) = self.upload {
            return self
                .upload_files(ctx, &mail, upload, before)
                .await
                .map(Some);
        }
        mail.send(self.raw, before).await?;
        Ok(None)
    }

    /// Keep the in-progress server draft out of normal sync. A crash before
    /// the send boundary can leave an incomplete upload. Retrying starts with
    /// a clean draft and never deletes anything outside the Drafts folder.
    async fn upload_files(
        &self,
        ctx: &SyncCtx,
        mail: &Mail,
        upload: &Upload,
        before: BeforeSend<'_>,
    ) -> Result<String> {
        if let Some(previous) = self.action.payload["graphDraftId"].as_str() {
            mail.delete_draft("drafts", previous).await?;
        }
        let id = mail.create_upload_draft(self.raw, upload).await?;
        let saved = id.clone();
        let action_id = self.action.id;
        let sent = async {
            ctx.db
                .write_durable(move |tx| {
                    let changed = tx.execute(
                        "UPDATE pending_actions
                         SET payload = json_set(payload, '$.graphDraftId', ?2)
                         WHERE id = ?1 AND state = 'inflight' AND kind = 'send'",
                        rusqlite::params![action_id, saved],
                    )?;
                    if changed != 1 {
                        return Err(CoreError::NotFound("queued Graph submission".into()));
                    }
                    Ok(())
                })
                .await?;
            mail.upload_and_send(&id, upload, before).await
        }
        .await;
        if let Err(error) = sent {
            // An ambiguous send may still be using this draft. Leave throttled
            // sessions alone, too. The next attempt handles their cleanup.
            if !matches!(
                error,
                CoreError::SendUncertain(_) | CoreError::RateLimited { .. }
            ) {
                let _ = mail.delete_draft("drafts", &id).await;
            }
            return Err(error);
        }
        Ok(id)
    }
}

/// A positive SMTP AUTH refusal is the only way into the fallback. Once the
/// mailbox has successfully used Graph, try SMTP again only after a definite
/// refusal. Never resend a possibly accepted message on another transport.
pub(crate) async fn submit(
    ctx: &SyncCtx,
    config: &AccountConfig,
    message: &Message<'_>,
    before: BeforeSend<'_>,
) -> Result<Submission> {
    let account_id = config.id;
    let eligible = applies(config);
    let preferred = eligible
        && ctx
            .db
            .read(move |conn| repo::graph_sends::preferred(conn, account_id))
            .await?;
    let graph = async || {
        let permission = if message.upload.is_some() {
            SendPermission::Upload
        } else {
            SendPermission::Send
        };
        let mail = Mail::for_submission(account_id, ctx.tokens.clone(), permission);
        message.graph(ctx, mail, before).await
    };

    // A previous attempt can leave a throttled upload draft. Resume on
    // Graph so its normal cleanup runs before any further submission.
    let retrying_upload = eligible && message.action.payload["graphDraftId"].is_string();
    let refusal = if preferred || retrying_upload {
        match graph().await {
            Ok(_) => {
                if !preferred {
                    remember(ctx, account_id, true).await;
                }
                return Ok(Submission::Graph);
            }
            Err(error @ (CoreError::NeedsSendPermission(_) | CoreError::ExchangeRefused(_))) => {
                Some(error)
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };

    match through_smtp(ctx, config, message, before).await {
        Ok(()) => {
            if preferred {
                remember(ctx, account_id, false).await;
            }
            Ok(Submission::Smtp(Ok(())))
        }
        Err(CoreError::SmtpAuthPolicy { .. }) if eligible => {
            if let Some(error) = refusal {
                return Err(error);
            }
            graph().await?;
            remember(ctx, account_id, true).await;
            Ok(Submission::Graph)
        }
        // Keep SMTP's actual delivery error, including any uncertainty.
        Err(error) => Ok(Submission::Smtp(Err(error))),
    }
}

/// Remember whether the account starts with Graph. Best effort: the message
/// went out, and a failure here must not send it again.
async fn remember(ctx: &SyncCtx, account_id: i64, graph: bool) {
    let saved = ctx
        .db
        .write(move |conn| {
            if graph {
                repo::graph_sends::prefer(conn, account_id)
            } else {
                repo::graph_sends::forget(conn, account_id)
            }
        })
        .await;
    if let Err(error) = saved {
        tracing::warn!(account_id, %error, "could not remember how the account sends");
    }
}

async fn through_smtp(
    ctx: &SyncCtx,
    config: &AccountConfig,
    message: &Message<'_>,
    before: BeforeSend<'_>,
) -> Result<()> {
    let auth = smtp::account_auth(ctx, config).await?;
    let send = async |auth: &smtp::SmtpAuth| {
        smtp::send_raw_before(
            config,
            auth,
            message.from,
            message.recipients,
            message.raw,
            message.deadline,
            before(),
        )
        .await
    };
    match send(&auth).await {
        Err(CoreError::Auth(_) | CoreError::SmtpAuthPolicy { refresh: true, .. })
            if config.auth_kind == AuthKind::Oauth2 =>
        {
            // AUTH rejection happens before MAIL FROM/DATA, so it is safe
            // to invalidate an unexpectedly stale provider token and retry
            // the connection once without risking a duplicate delivery.
            tracing::info!(
                account_id = config.id,
                provider = ?config.provider,
                "SMTP rejected cached OAuth token; refreshing once"
            );
            if let smtp::SmtpAuth::XOAuth2(rejected) = &auth {
                engine::invalidate_rejected(ctx, config, rejected).await?;
            }
            let token = engine::access_token(ctx, config).await?;
            send(&smtp::SmtpAuth::XOAuth2(token)).await
        }
        result => result,
    }
}

/// Only the send that failed waits. Consent can finish between a rejected
/// token refresh and this database write. Rechecking the scoped cache after
/// the write closes that race without opening a browser from a worker.
pub(crate) async fn pause(
    ctx: &SyncCtx,
    account_id: i64,
    action_id: i64,
    permission: SendPermission,
) -> Result<()> {
    ctx.db
        .write(move |conn| repo::graph_sends::wait(conn, action_id, permission))
        .await?;
    if ctx
        .tokens
        .has_submission_token(account_id, permission)
        .await
    {
        ctx.db
            .write(move |conn| repo::graph_sends::release(conn, account_id, permission))
            .await?;
    } else {
        ctx.bus.emit(CoreEvent::ActionState {
            action_id,
            state: "paused".into(),
            error: Some(CoreError::NeedsSendPermission(permission).to_string()),
        });
    }
    ctx.bus.emit(CoreEvent::SendPermissionsChanged);
    Ok(())
}

/// Sleep through unrelated mailbox activity while the browser is open.
/// On a lost event (or another process changing the database) read again.
pub(crate) async fn wait_for_change(
    events: &mut tokio::sync::broadcast::Receiver<CoreEvent>,
    action_id: i64,
) {
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while let Ok(event) = events.recv().await {
            match event {
                CoreEvent::SendPermissionsChanged => break,
                CoreEvent::ActionState { action_id: id, .. } if id == action_id => break,
                _ => {}
            }
        }
    })
    .await;
}

impl Core {
    /// A snapshot for the main window, including requests from earlier launches.
    pub async fn waiting_send_permissions(&self) -> Result<Vec<SendPermissionRequest>> {
        self.db.read(|conn| repo::graph_sends::waiting(conn)).await
    }

    /// The browser only opens after an explicit user action. Keep the primary
    /// IMAP audience and verify the selected Microsoft account at sign-in.
    pub async fn allow_sending_through_graph(
        &self,
        account_id: i64,
        permission: SendPermission,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<()> {
        self.credentials.ask_again();
        let account = self
            .db
            .read(move |conn| {
                let config = repo::accounts::get_config(conn, account_id)?
                    .filter(applies)
                    .ok_or_else(|| CoreError::NotFound("Microsoft IMAP account".into()))?;
                repo::accounts::get(conn, config.id)?
                    .ok_or_else(|| CoreError::NotFound("account".into()))
            })
            .await?;
        match self
            .tokens
            .graph_submission_token(account_id, permission)
            .await
        {
            Ok(_) => {}
            Err(CoreError::NeedsReauth) => {
                self.grant_graph_feature(&account, permission.scopes(), open_url)
                    .await?;
                self.tokens
                    .graph_submission_token(account_id, permission)
                    .await?;
            }
            Err(error) => return Err(error),
        }
        self.db
            .write(move |conn| repo::graph_sends::release(conn, account_id, permission))
            .await?;
        self.bus.emit(CoreEvent::SendPermissionsChanged);
        self.nudge(Some(account_id), || SyncCmd::RunActions).await;
        Ok(())
    }

    /// The user won't let the app send through Graph for now: the messages
    /// of account `account_id` that wait for it fail and stay in Drafts.
    /// Scheduled ones stay in Scheduled.
    pub async fn decline_sending_through_graph(
        &self,
        account_id: i64,
        permission: SendPermission,
    ) -> Result<()> {
        let failed = self
            .db
            .write(move |conn| repo::graph_sends::decline(conn, account_id, permission))
            .await?;
        self.bus.emit(CoreEvent::SendPermissionsChanged);
        for (action_id, error) in failed {
            self.bus.emit(CoreEvent::ActionState {
                action_id,
                state: "failed".into(),
                error,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "graph_send_tests.rs"]
mod tests;
