//! What becomes of a message whose recipients the server refused.
//!
//! A server may take a submission and refuse some of its recipients, or all
//! of them, and say so only in the submission's `deliveryStatus` (RFC 8621
//! section 7): `delivered` is `no` once "delivery to the recipient permanently
//! failed". Anything else there, such as `queued`, and a status that is
//! missing or can't be read, count as sent. A server that took a recipient and
//! fails to deliver later has to mail a notification (RFC 5321 section 6.1).

use super::client::{self, ConnectedClient};
use super::held::{self, Submission};
use super::sync::{ensure_role_mailbox, leave};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{AccountConfig, RefusedRecipient, roles};
use crate::sync::engine::SyncCtx;
use jmap_client::core::request::Request;
use jmap_client::email_submission::query::Filter;
use jmap_client::mailbox::Role;
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::HashSet;

/// The longest reason that is kept, in characters.
const LONGEST_REASON: usize = 400;

/// Where a send notes, before it hands its message over, which submissions of
/// the Email were refused by then. One that isn't among them is its own.
const REFUSED_BEFORE: &str = "jmapRefusedBefore";

/// Where [`repo::actions::note_refused_to_all`] notes how the send ended.
const REFUSED_TO_ALL: &str = "refusedToAll";

/// Whom the server refused of a submission's recipients.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Refusals {
    pub(super) recipients: Vec<RefusedRecipient>,
    /// Nobody is left. Said only where the server also lists everyone the
    /// submission goes to, as RFC 8621 has it do.
    pub(super) everyone: bool,
}

impl Refusals {
    /// Reads an EmailSubmission as the server gave it.
    pub(super) fn read(submission: &Value) -> Self {
        let recipients = submission["deliveryStatus"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, status)| status["delivered"] == "no")
            .map(|(email, status)| RefusedRecipient {
                email: email.clone(),
                reason: on_one_line(status["smtpReply"].as_str().unwrap_or_default()),
            })
            .collect::<Vec<_>>();
        // A server may write an address there in another way than here, as a
        // domain in its other form, so the numbers count.
        let listed = submission["deliveryStatus"]
            .as_object()
            .map_or(0, serde_json::Map::len);
        let to = submission["envelope"]["rcptTo"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|to| to["email"].as_str().map(str::to_lowercase))
            .collect::<HashSet<_>>();
        let everyone = !to.is_empty() && listed >= to.len() && recipients.len() == listed;
        Self {
            recipients,
            everyone,
        }
    }

    /// The server's reason, after each address where there are several.
    fn words(&self) -> String {
        match self.recipients.as_slice() {
            all if all.iter().all(|one| one.reason.is_empty()) => {
                "the server refused the recipients".into()
            }
            [first, rest @ ..] if rest.iter().all(|other| other.reason == first.reason) => {
                first.reason.clone()
            }
            all => all
                .iter()
                .map(|one| format!("{}: {}", one.email, one.reason.trim_end_matches('.')))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

fn on_one_line(reply: &str) -> String {
    let words = crate::mime::without_bidi_controls(reply).replace(char::is_control, " ");
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    words.chars().take(LONGEST_REASON).collect()
}

/// Adds to a request that hands over Email `email_id` a look at the
/// submissions the server then has of it (RFC 8620 section 3.7), where the
/// server takes that many calls at once.
pub(super) fn look_after(request: &mut Request<'_>, c: &ConnectedClient, email_id: &str) {
    if c.calls_per_request() < 3 {
        return;
    }
    request
        .query_email_submission()
        .account_id(&c.account_id)
        .filter(Filter::email_ids([email_id.to_owned()]));
    let found = request.last_result_reference("/ids");
    request
        .get_email_submission()
        .account_id(&c.account_id)
        .ids_ref(found);
}

/// What the look of [`look_after`] says of submission `id`. A look that
/// failed says of nobody that they were refused.
pub(super) fn said_by(answers: &[Box<RawValue>], id: Option<&str>) -> Refusals {
    let Some(id) = id else {
        return Refusals::default();
    };
    answers
        .iter()
        .filter_map(|answer| serde_json::from_str::<Value>(answer.get()).ok())
        .filter(|answer| answer[0] == "EmailSubmission/get")
        .find_map(|answer| {
            let list = answer[1]["list"].as_array()?;
            list.iter().find(|one| one["id"] == id).map(Refusals::read)
        })
        .unwrap_or_default()
}

/// What an earlier try of this send learned or left to learn: the server
/// refused everyone, though the try ended before the message was a draft again.
/// The server may have deleted that submission since.
pub(super) fn of_earlier_try<'a>(
    action: &repo::actions::PendingAction,
    refused: impl IntoIterator<Item = (&'a String, &'a Submission)>,
) -> Option<Refusals> {
    let before = action.payload[REFUSED_BEFORE].as_array()?;
    let own = refused
        .into_iter()
        .find(|(id, _)| !before.iter().any(|known| known == id.as_str()))
        .map(|(_, submission)| submission.refused.clone());
    own.or_else(|| {
        (action.payload[REFUSED_TO_ALL] == true).then(|| Refusals {
            recipients: Vec::new(),
            everyone: true,
        })
    })
}

/// Note that the send hands its message over now, while the server has these
/// submissions of it that everyone was `refused` on.
pub(super) async fn note_handing_over(
    ctx: &SyncCtx,
    action: &repo::actions::PendingAction,
    email_id: &str,
    refused: Vec<String>,
) -> Result<()> {
    let (account_id, action_id) = (action.account_id, action.id);
    let email_id = email_id.to_owned();
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut current = repo::actions::get(&tx, action_id)?
                .ok_or_else(|| CoreError::NotFound(format!("action {action_id}")))?;
            current.payload[REFUSED_BEFORE] = refused.into();
            current.payload[REFUSED_TO_ALL] = false.into();
            repo::actions::set_payload(&tx, action_id, &current.payload)?;
            repo::actions::forget_refused(&tx, account_id, &email_id)?;
            if let Some(message_id) = current.message_id {
                repo::refused_recipients::forget(&tx, message_id)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
}

/// Keep whom the server refused of a message that goes out to others. The
/// message went out, so a failure here is only logged.
pub(super) async fn note_some(
    ctx: &SyncCtx,
    action_id: i64,
    message_id: Option<i64>,
    refused: Refusals,
) {
    let Some(message_id) = message_id.filter(|_| !refused.recipients.is_empty()) else {
        return;
    };
    let noted = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::refused_recipients::note(&tx, message_id, &refused.recipients)?;
            tx.commit()?;
            Ok(())
        })
        .await;
    match noted {
        Ok(()) => ctx.bus.emit(CoreEvent::ActionState {
            action_id,
            state: "partly-refused".into(),
            error: None,
        }),
        Err(error) => {
            tracing::warn!(%error, "could not keep whom the server refused");
        }
    }
}

/// Everyone was refused, so nothing went out: the message is a draft in Drafts
/// again, here and on the server. Returns what its send ends with, whatever
/// fails on the way. Where the server doesn't let the Email come back, the
/// draft lets go of it: a sync would take it for sent otherwise. Where the
/// server didn't answer, a save of the draft waits, which takes its place.
pub(super) async fn nobody(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    (action_id, draft_id): (i64, Option<i64>),
    email_id: &str,
    refused: &Refusals,
) -> Result<CoreError> {
    // A reminder that nobody replied goes too, before the draft may lose the
    // Message-ID that names it.
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::actions::note_refused_to_all(&tx, action_id)?;
            if let Some(draft_id) = draft_id {
                repo::reply_reminders::forget_draft(&tx, draft_id)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
    let error = CoreError::RecipientsRefused(refused.words());
    let back = async {
        let drafts =
            ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
        match held::place(c, email_id).await? {
            Some(place) => {
                held::back_to_drafts(ctx, config, c, draft_id, email_id, drafts, Some(place)).await
            }
            None => Ok(false),
        }
    };
    let kept = match back.await {
        Ok(true) => return Ok(error),
        Ok(false) => true,
        Err(why) => {
            tracing::warn!(account_id = config.id, error = %why, "a message that everyone was refused on didn't come back to Drafts");
            matches!(why, CoreError::JmapRefused(_))
        }
    };
    let Some(draft_id) = draft_id else {
        return Ok(error);
    };
    let (account_id, email_id) = (config.id, email_id.to_owned());
    let (thread, error) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let thread = held::show_in_drafts(&tx, account_id, draft_id)?;
            leave(&tx, draft_id, kept, &error)?;
            if !kept {
                repo::actions::replace_refused(&tx, draft_id, &email_id)?;
            }
            tx.commit()?;
            Ok((thread, error))
        })
        .await?;
    if let Some(thread) = thread {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread],
        });
    }
    Ok(error)
}

/// Whom the server refused of an Email that went out already. A look that
/// fails names nobody.
pub(super) async fn of_sent(c: &ConnectedClient, email_id: &str) -> Refusals {
    match held::submitted(c, email_id).await {
        Ok(submitted) => submitted
            .live
            .into_values()
            .next()
            .map(|submission| submission.refused)
            .unwrap_or_default(),
        Err(error) => {
            tracing::info!(%error, "the JMAP server didn't say whom a message went to");
            Refusals::default()
        }
    }
}

/// Whether Email `email_id` never went out though it left Drafts: every
/// submission of it that wasn't cancelled was refused to everyone, or a save
/// notes that and the server has none any more. False where the server can't
/// say and nothing is noted.
pub(super) async fn never_went_out(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    email_id: &str,
) -> Result<bool> {
    let email = email_id.to_owned();
    let noted = ctx
        .db
        .read(move |conn| repo::actions::is_noted_refused(conn, account_id, &email))
        .await?;
    match held::submitted(c, email_id).await {
        Ok(submitted) => Ok(submitted.live.is_empty() && (noted || !submitted.refused.is_empty())),
        Err(error @ (CoreError::Jmap(_) | CoreError::JmapRefused(_)))
            if !client::is_unreached(&error) =>
        {
            tracing::info!(%error, "the JMAP server didn't say whom a message went to");
            Ok(noted)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn submission(status: Value) -> Value {
        json!({
            "id": "S1", "emailId": "E1", "undoStatus": "final",
            "envelope": {"rcptTo": [{"email": "ana@example.com"}, {"email": "ben@example.com"}]},
            "deliveryStatus": status
        })
    }

    /// An answer without the look, and looks that failed or show nothing.
    #[test]
    fn a_look_that_is_missing_or_broken_says_nothing() {
        let raw = |answer: Value| RawValue::from_string(answer.to_string()).unwrap();
        let get = |list: Value| raw(json!(["EmailSubmission/get", {"list": list}, "s2"]));
        let filed = raw(json!(["Email/set", {"updated": {"E1": null}}, "s0"]));
        for answers in [
            vec![],
            vec![filed],
            vec![raw(
                json!(["error", {"type": "invalidResultReference"}, "s2"]),
            )],
            vec![raw(json!("EmailSubmission/get"))],
            vec![get(Value::Null)],
            vec![get(json!([submission(Value::Null)]))],
        ] {
            assert_eq!(said_by(&answers, Some("S1")), Refusals::default());
        }
        let no = json!({"ana@example.com": {"delivered": "no", "smtpReply": "550 a"}});
        let found = [get(json!([submission(no)]))];
        assert_eq!(said_by(&found, Some("S1")).recipients.len(), 1);
        assert_eq!(said_by(&found, Some("S2")), Refusals::default());
        assert_eq!(said_by(&found, None), Refusals::default());
    }

    #[test]
    fn only_a_delivery_that_failed_for_good_counts_as_refused() {
        for status in [
            Value::Null,
            json!("no"),
            json!({"ana@example.com": null, "ben@example.com": {"delivered": 5}}),
            json!({
                "ana@example.com": {"delivered": "queued", "smtpReply": "250 2.1.5 Queued"},
                "ben@example.com": {"delivered": "unknown", "smtpReply": "550 5.0.0 Relayed"}
            }),
        ] {
            assert_eq!(Refusals::read(&submission(status)), Refusals::default());
        }
        let no = |reply: &str| json!({"delivered": "no", "smtpReply": reply});
        let one = Refusals::read(&submission(
            json!({"BEN@example.com": no("550 5.1.1 No\r\n such user")}),
        ));
        assert!(!one.everyone);
        assert_eq!(one.recipients[0].reason, "550 5.1.1 No such user");

        let both = json!({"ana@example.com": no("550 a"), "ben@example.com": no("550 b")});
        let all = Refusals::read(&submission(both.clone()));
        assert!(all.everyone);
        assert_eq!(
            all.words(),
            "ana@example.com: 550 a; ben@example.com: 550 b"
        );
        // The server writes a domain in its other form.
        let mut other_form = submission(
            json!({"ana@example.com": no("550 a"), "ben@xn--bcher-kva.example": no("550 b")}),
        );
        other_form["envelope"]["rcptTo"][1]["email"] = json!("ben@bücher.example");
        assert!(Refusals::read(&other_form).everyone);
        other_form["deliveryStatus"]["ana@example.com"]["delivered"] = json!("queued");
        assert!(!Refusals::read(&other_form).everyone);
        // Without the list of recipients, there may be others.
        let mut unlisted = submission(both);
        unlisted["envelope"] = Value::Null;
        let unlisted = Refusals::read(&unlisted);
        assert!(!unlisted.everyone);
        assert_eq!(unlisted.recipients.len(), 2);
    }
}
