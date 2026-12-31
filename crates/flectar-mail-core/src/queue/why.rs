//! What the user is told of a change that the server didn't make. The log and
//! the queue keep the whole error, with its codes. The user reads only what
//! the server itself said, never the app's words as the server's.

use crate::db::repo;
use crate::error::CoreError;
use crate::events::ChangeFailure;

/// What an IMAP move doesn't find when its message isn't in its folder.
pub(super) const NOT_IN_SOURCE: &str = "message in the source mailbox";

/// Why a change failed for good with `error`. `undoes` says that it was an
/// Undo of another.
pub(super) fn failed(error: &CoreError, undoes: bool) -> ChangeFailure {
    let said = |words: Option<&str>| match words {
        Some(words) => ChangeFailure::Said(words.to_owned()),
        None => ChangeFailure::Unsaid,
    };
    match error {
        CoreError::NotConnected(_) | CoreError::Offline | CoreError::Io(_) => {
            ChangeFailure::Unanswered
        }
        CoreError::NotFound(what)
            if undoes && matches!(what.as_str(), repo::actions::MOVED_ON | NOT_IN_SOURCE) =>
        {
            ChangeFailure::MovedOn
        }
        CoreError::NotFound(what) if what == repo::actions::FOLDER_GONE => {
            ChangeFailure::FolderGone
        }
        CoreError::ImapRefused(reply) => said(crate::imap::server_words(reply)),
        CoreError::JmapRefused(reason) | CoreError::Jmap(reason) => {
            match crate::jmap::client::server_words(reason) {
                None if super::is_connection_failure(reason) => ChangeFailure::Unanswered,
                words => said(words),
            }
        }
        CoreError::Imap(reason) if reason.starts_with(crate::imap::NO_SAFE_DELETION) => {
            ChangeFailure::NotSingly
        }
        CoreError::Imap(reason) if super::is_connection_failure(reason) => {
            ChangeFailure::Unanswered
        }
        CoreError::Exchange(reason) | CoreError::ExchangeRefused(reason) => {
            said(crate::exchange::server_words(reason).flatten())
        }
        CoreError::Network(reason) => {
            let words = crate::sync::gmail::server_words(reason);
            match words.or_else(|| crate::exchange::server_words(reason)) {
                Some(words) => said(words),
                None if crate::graph::mail::is_answer(reason) => ChangeFailure::Unsaid,
                None => ChangeFailure::Unanswered,
            }
        }
        CoreError::Other(reason) => said(crate::sync::gmail::server_words(reason).flatten()),
        _ => ChangeFailure::Unsaid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(error: CoreError) -> ChangeFailure {
        failed(&error, false)
    }

    fn said(words: &str) -> ChangeFailure {
        ChangeFailure::Said(words.into())
    }

    /// Only what came from the server is given as its words (#1602).
    #[test]
    fn only_the_words_of_the_server_are_told_as_its_own() {
        let imap = |reply: &str| told(CoreError::ImapRefused(reply.into()));
        assert_eq!(
            imap("NO [NOPERM] This folder is read-only"),
            said("This folder is read-only")
        );
        assert_eq!(imap("BAD Unknown command"), said("Unknown command"));
        assert_eq!(imap("NO [X 1 2] Kept [here]"), said("Kept [here]"));
        for unsaid in [
            "NO",
            "NO [NOPERM]",
            crate::imap::KEPT,
            "UID COPY was accepted, but the other mailbox has no copy",
        ] {
            assert_eq!(imap(unsaid), ChangeFailure::Unsaid, "{unsaid}");
        }
        assert_eq!(
            told(crate::imap::no_safe_deletion()),
            ChangeFailure::NotSingly
        );

        let jmap = |reason: &str| told(CoreError::JmapRefused(reason.into()));
        for (reason, words) in [
            (
                "Set failed: forbidden: This mailbox: full (properties: mailboxIds)",
                Some("This mailbox: full"),
            ),
            (
                "Email/set failed: accountReadOnly: Ask your administrator",
                Some("Ask your administrator"),
            ),
            ("Set failed: forbidden", None),
            (
                "Set failed: invalidProperties (properties: keywords: a)",
                None,
            ),
            ("Request failed: Account read only", None),
            ("Email/set answered unexpectedly", None),
        ] {
            let expected = words.map_or(ChangeFailure::Unsaid, said);
            assert_eq!(jmap(reason), expected, "{reason}");
        }

        for (reason, words) in [
            (
                "mail.example.com: The mailbox is full. (ErrorQuotaExceeded)",
                Some("The mailbox is full."),
            ),
            ("mail.example.com: ErrorAccessDenied", None),
            (
                "mail.example.com: ErrorAccessDenied (ErrorAccessDenied)",
                None,
            ),
            ("mail.example.com: the answer has no item (Malformed)", None),
            ("mail.example.com answered 503 Service Unavailable", None),
        ] {
            let expected = words.map_or(ChangeFailure::Unsaid, said);
            for error in [CoreError::Exchange, CoreError::ExchangeRefused] {
                assert_eq!(told(error(reason.into())), expected, "{reason}");
            }
        }
        let graph = "Microsoft Graph refused the request (400 Bad Request)";
        let graph = told(CoreError::ExchangeRefused(graph.into()));
        assert_eq!(graph, ChangeFailure::Unsaid);
        let graph = "Microsoft Graph request failed (503 Service Unavailable)";
        let graph = told(CoreError::Network(graph.into()));
        assert_eq!(graph, ChangeFailure::Unsaid);

        for (reason, words) in [
            (
                "Gmail 400 Bad Request: Invalid label: Old",
                Some("Invalid label: Old"),
            ),
            (
                "Gmail 403 Forbidden: Gmail is turned off (domainPolicy)",
                Some("Gmail is turned off"),
            ),
            (
                "Gmail batch 500 Internal Server Error: Backend Error",
                Some("Backend Error"),
            ),
            ("Gmail 400 Bad Request: Bad Request", None),
            (
                "Gmail batch 500 Internal Server Error: 500 Internal Server Error",
                None,
            ),
        ] {
            let expected = words.map_or(ChangeFailure::Unsaid, said);
            for error in [CoreError::Network, CoreError::Other] {
                assert_eq!(told(error(reason.into())), expected, "{reason}");
            }
        }
    }

    /// The errors as the app makes them from what a server sends.
    #[test]
    fn the_words_come_out_of_the_errors_made_of_an_answer() {
        let words = "This mailbox is read-only";
        let reply = format!("code: None, info: Some(\"[NOPERM] {words}\")");
        let imap = crate::imap::command_error(async_imap::error::Error::No(reply));
        assert_eq!(told(imap), said(words));

        let refused = serde_json::json!({
            "type": "forbidden",
            "description": words,
            "properties": ["mailboxIds"],
        });
        let refused = jmap_client::Error::Set(serde_json::from_value(refused).unwrap());
        let jmap = crate::jmap::client::map_error(refused);
        assert_eq!(told(jmap), said(words));
        let failed = crate::jmap::client::Answer::Failed {
            kind: "accountReadOnly".into(),
            description: Some(words.into()),
        };
        let jmap = crate::jmap::methods::failure("Email/set", failed);
        assert_eq!(told(jmap), said(words));
    }

    /// No answer isn't a refusal: trying again can help (#1602).
    #[test]
    fn a_server_that_did_not_answer_refused_nothing() {
        for error in [
            CoreError::Offline,
            CoreError::NotConnected(Box::new(CoreError::Network("refused".into()))),
            CoreError::Network("the server did not answer in time".into()),
            CoreError::Network("Microsoft Graph request failed: connection closed".into()),
            CoreError::Network("mail.example.com: the connection broke off".into()),
            CoreError::Imap("UID MOVE timed out after 30s".into()),
            CoreError::Jmap("error sending request: connection closed".into()),
        ] {
            let words = error.to_string();
            assert_eq!(told(error), ChangeFailure::Unanswered, "{words}");
        }
    }

    /// An Undo says so when its message has moved on, unlike any other change
    /// and unlike one whose folder is gone (#1602).
    #[test]
    fn an_undo_tells_that_its_message_moved_on() {
        let gone = |what: &str, undoes| failed(&CoreError::NotFound(what.into()), undoes);
        for what in [repo::actions::MOVED_ON, NOT_IN_SOURCE] {
            assert_eq!(gone(what, true), ChangeFailure::MovedOn);
            assert_eq!(gone(what, false), ChangeFailure::Unsaid);
        }
        assert_eq!(gone("target folder", true), ChangeFailure::Unsaid);
    }
}
