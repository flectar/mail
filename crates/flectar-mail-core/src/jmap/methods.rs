//! What the sync of every JMAP data type shares: the calls that read an
//! account's changes of one type (RFC 8620 section 5.2) and the answers to
//! /get, /changes and /set, read the same way for each.

use super::client::{Answer, ConnectedClient};
use crate::error::{CoreError, Result};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The most objects one call gets, as Stalwart refuses more than 500.
pub(crate) const PAGE: usize = 500;

/// The methods of one type of object, and the properties its gets ask for,
/// all of them when `None`.
pub(crate) struct Kind {
    pub changes: &'static str,
    pub get: &'static str,
    pub properties: Option<&'static [&'static str]>,
}

/// What a /changes call told, with the objects it created or updated.
pub(crate) struct Changes {
    pub objects: Vec<Value>,
    /// The ids of those it created. One it only updated was there before,
    /// though the user may not have had it: a calendar someone shares comes
    /// so, and no change tells of what is in it.
    pub created: HashSet<String>,
    pub destroyed: Vec<String>,
    pub state: String,
    pub more: bool,
}

/// A /changes call of `kind` in the server's `account` since `since`, and
/// gets of what it created and updated, to go at position `first` of a
/// request. At most `page` changes come at once, so the gets keep to the
/// server's limit.
pub(crate) fn change_calls(
    kind: &Kind,
    account: &str,
    page: usize,
    since: &str,
    first: usize,
) -> Vec<(&'static str, Value)> {
    let get = |path: &str| {
        let mut get = json!({
            "accountId": account,
            "#ids": {"resultOf": format!("c{first}"), "name": kind.changes, "path": path},
        });
        if let Some(properties) = kind.properties {
            get["properties"] = json!(properties);
        }
        get
    };
    vec![
        (
            kind.changes,
            json!({"accountId": account, "sinceState": since, "maxChanges": page}),
        ),
        (kind.get, get("/created")),
        (kind.get, get("/updated")),
    ]
}

/// The answers of the gets among those of one or more [`change_calls`] in
/// a row, to see if any found their objects too large (see
/// [`Page::smaller_after`]).
pub(crate) fn gets_of_changes(answers: &[Answer]) -> impl Iterator<Item = &Answer> {
    answers
        .iter()
        .skip(1)
        .step_by(3)
        .chain(answers.iter().skip(2).step_by(3))
}

/// Reads the answers to [`change_calls`]: the changes, or `None` when the
/// server can't tell them any more.
pub(crate) fn read_changes(
    kind: &Kind,
    answers: &mut impl Iterator<Item = Answer>,
) -> Result<Option<Changes>> {
    let mut answer = || answers.next().expect("calls answers every call");
    let (changes, created, updated) = (answer(), answer(), answer());
    let changes = match changes {
        Answer::Done(changes) => changes,
        Answer::Failed { kind: error, .. } if error == "cannotCalculateChanges" => {
            return Ok(None);
        }
        answer => return Err(failure(kind.changes, answer)),
    };
    let mut found = objects(created, kind.get)?;
    found.extend(objects(updated, kind.get)?);
    Ok(Some(Changes {
        objects: found,
        created: strings(&changes["created"]).into_iter().collect(),
        destroyed: strings(&changes["destroyed"]),
        state: text(&changes, "newState", kind.changes)?,
        more: changes["hasMoreChanges"].as_bool() == Some(true),
    }))
}

/// Gets at most this many objects in one call.
pub(crate) fn page_size(c: &ConnectedClient) -> usize {
    c.client
        .session()
        .core_capabilities()
        .map_or(256, |core| core.max_objects_in_get())
        .clamp(1, PAGE)
}

/// How many objects a sync gets in one call: [`page_size`] at first, and
/// half as many each time the server answers a get of them with
/// requestTooLarge, down to one. RFC 8620 section 5.1 has that error for
/// more ids than the server is willing to process in one call. Some servers
/// also answer so when the objects would make the answer larger than they
/// send, whatever maxObjectsInGet says, and fewer objects help with both.
/// The size that worked stays for the rest of the sync, which starts at the
/// full size again next time, as objects may have become smaller.
///
/// Only that method error makes it smaller. The request-level limits
/// (section 3.6.1) are of what the client sends, which a smaller page
/// doesn't change.
pub(crate) struct Page(AtomicUsize);

impl Page {
    pub fn of(c: &ConnectedClient) -> Self {
        Self::new(page_size(c))
    }

    pub fn new(size: usize) -> Self {
        Self(AtomicUsize::new(size.max(1)))
    }

    pub fn get(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }

    /// Makes the page smaller when one of the `answers` of gets is
    /// requestTooLarge: whether there is a smaller page to ask for again.
    /// With one object to a page there is none, and the refusal is the
    /// sync's error.
    pub fn smaller_after<'a>(&self, answers: impl IntoIterator<Item = &'a Answer>) -> bool {
        let refused = answers.into_iter().any(
            |answer| matches!(answer, Answer::Failed { kind, .. } if kind == "requestTooLarge"),
        );
        let size = self.get();
        if !refused || size <= 1 {
            return false;
        }
        self.0.store(size / 2, Ordering::Relaxed);
        true
    }
}

/// The most bytes of objects one /set call carries.
const SET_BYTES: usize = 4 * 1024 * 1024;

/// How many changes one /set call takes, and about how many bytes of
/// objects: half of the largest request, up to a few MiB.
pub(crate) fn set_limits(c: &ConnectedClient) -> (usize, usize) {
    let session = c.client.session();
    let core = session.core_capabilities();
    (
        core.map_or(PAGE, |core| core.max_objects_in_set())
            .clamp(1, PAGE),
        core.map_or(SET_BYTES, |core| core.max_size_request() / 2)
            .clamp(64 * 1024, SET_BYTES),
    )
}

/// What a server answered to a /set call (RFC 8620 section 5.3).
pub(crate) enum SetAnswer {
    Done(Value),
    /// Nothing of the call went up, as the objects are in another state than
    /// the one it went over, or only some of it did. Either way a pull brings
    /// them as they are now, and the rest goes again over them.
    Outdated,
    /// The server turned the whole call down, for `reason`, so nothing of it
    /// went up (section 3.6.2). When `split`, one of its changes may be the
    /// cause, so each goes again in a call of its own.
    Refused {
        reason: String,
        split: bool,
    },
}

/// Reads the answer to a /set call of `method`. One to try again as it is
/// later, as the server is busy, fails the sync.
pub(crate) fn set_answer(method: &str, answer: Answer) -> Result<SetAnswer> {
    let (kind, description) = match answer {
        Answer::Done(response) => return Ok(SetAnswer::Done(response)),
        Answer::Failed { kind, description } => (kind, description),
    };
    Ok(match kind.as_str() {
        "stateMismatch" | "serverPartialFail" => SetAnswer::Outdated,
        "serverUnavailable" => return Err(failure(method, Answer::Failed { kind, description })),
        _ => SetAnswer::Refused {
            // Errors of the account or the method, which no change causes.
            split: !matches!(
                kind.as_str(),
                "accountNotFound"
                    | "accountNotSupportedByMethod"
                    | "accountReadOnly"
                    | "forbidden"
                    | "unknownMethod"
            ),
            reason: description
                .filter(|description| !description.trim().is_empty())
                .unwrap_or_else(|| format!("the server refused the changes: {kind}")),
        },
    })
}

/// The state the objects are in after a /set call that `answer` answers,
/// for the next call to go over: its new state when the call went over the
/// state held, `held`, as one `guarded` by it did, and none when another
/// change may have come between, so that the next waits for a pull to bring
/// that one (RFC 8620 section 5.3).
pub(crate) fn state_after(answer: &Value, held: Option<&str>, guarded: bool) -> Option<String> {
    let over_held = guarded || held.is_some() && answer["oldState"].as_str() == held;
    over_held
        .then(|| answer["newState"].as_str().map(str::to_owned))
        .flatten()
}

pub(crate) fn done(answer: Answer, method: &str) -> Result<Value> {
    match answer {
        Answer::Done(response) => Ok(response),
        answer => Err(failure(method, answer)),
    }
}

/// The objects a /get returned.
pub(crate) fn objects(answer: Answer, method: &str) -> Result<Vec<Value>> {
    done(answer, method).map(list)
}

pub(crate) fn list(mut response: Value) -> Vec<Value> {
    match response["list"].take() {
        Value::Array(list) => list,
        _ => Vec::new(),
    }
}

/// The method that failed and its error type, from the message [`failure`]
/// gives it: "{method} failed: {kind}", with ": {description}" after it when
/// the server described it. None for any other message.
pub(crate) fn failed_call(message: &str) -> Option<(&str, &str)> {
    let (method, error) = message.split_once(" failed: ")?;
    let kind = error.split_once(':').map_or(error, |(kind, _)| kind);
    let method_like = method.contains('/') && !method.contains(' ');
    (method_like && !kind.is_empty() && !kind.contains(' ')).then_some((method, kind))
}

pub(crate) fn failure(method: &str, answer: Answer) -> CoreError {
    let Answer::Failed { kind, description } = answer else {
        return CoreError::Jmap(format!("{method} answered unexpectedly"));
    };
    let message = match description {
        Some(description) => format!("{method} failed: {kind}: {description}"),
        None => format!("{method} failed: {kind}"),
    };
    match kind.as_str() {
        // See `client::is_refusal`.
        "forbidden" | "accountReadOnly" => CoreError::JmapRefused(message),
        _ => CoreError::Jmap(message),
    }
}

pub(crate) fn text(response: &Value, key: &str, method: &str) -> Result<String> {
    response[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::Jmap(format!("{method} omitted its {key}")))
}

/// Whether a /set's response has the change under `key` in `answered`: a
/// map of those created or updated, or a list of those destroyed.
pub(crate) fn took(response: &Value, answered: &str, key: &str) -> bool {
    match &response[answered] {
        Value::Object(changes) => changes.contains_key(key),
        Value::Array(ids) => ids.iter().any(|id| id == key),
        _ => false,
    }
}

pub(crate) fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(kind: &str, description: Option<&str>) -> Answer {
        Answer::Failed {
            kind: kind.into(),
            description: description.map(str::to_owned),
        }
    }

    #[test]
    fn pages_get_smaller_only_when_a_get_finds_them_too_large() {
        let page = Page::new(5);
        let done = Answer::Done(json!({}));
        let too_large = failed("requestTooLarge", None);
        assert!(!page.smaller_after([&done, &failed("serverFail", None)]));
        assert_eq!(page.get(), 5);
        for size in [2, 1] {
            assert!(page.smaller_after([&done, &too_large]));
            assert_eq!(page.get(), size);
        }
        // With one object to a page, the refusal stands.
        assert!(!page.smaller_after([&too_large]));
        assert_eq!(page.get(), 1);
        assert_eq!(Page::new(0).get(), 1);
    }

    #[test]
    fn the_gets_of_changes_leave_out_the_changes() {
        let answers = (0..6)
            .map(|n| failed(&format!("a{n}"), None))
            .collect::<Vec<_>>();
        let mut kinds = gets_of_changes(&answers)
            .map(|answer| match answer {
                Answer::Failed { kind, .. } => kind.as_str(),
                Answer::Done(_) => unreachable!(),
            })
            .collect::<Vec<_>>();
        kinds.sort_unstable();
        assert_eq!(kinds, ["a1", "a2", "a4", "a5"]);
    }

    #[test]
    fn a_set_answer_tells_what_went_up_and_what_goes_again() {
        let done = set_answer("Foo/set", Answer::Done(json!({"newState": "2"}))).unwrap();
        assert!(matches!(done, SetAnswer::Done(answer) if answer["newState"] == "2"));
        for kind in ["stateMismatch", "serverPartialFail"] {
            let answer = set_answer("Foo/set", failed(kind, None)).unwrap();
            assert!(matches!(answer, SetAnswer::Outdated), "{kind}");
        }
        // The server is busy: nothing to blame on a change.
        let busy = set_answer("Foo/set", failed("serverUnavailable", Some("later")));
        assert!(matches!(busy, Err(CoreError::Jmap(message)) if message.contains("later")));

        let refused = |kind, description| match set_answer("Foo/set", failed(kind, description)) {
            Ok(SetAnswer::Refused { reason, split }) => (reason, split),
            _ => panic!("{kind} wasn't a refusal"),
        };
        assert_eq!(
            refused("invalidArguments", Some("bad patch")),
            ("bad patch".to_owned(), true)
        );
        assert_eq!(
            refused("requestTooLarge", Some("  ")),
            (
                "the server refused the changes: requestTooLarge".to_owned(),
                true
            )
        );
        assert!(refused("serverFail", None).1);
        assert!(refused("example.com:limit", None).1);
        for kind in ["accountReadOnly", "forbidden", "unknownMethod"] {
            assert!(!refused(kind, None).1, "{kind}");
        }
    }

    #[test]
    fn the_next_set_goes_over_a_state_only_without_a_change_between() {
        let answer = json!({"oldState": "1", "newState": "2"});
        // A call that waited for the state the server had.
        assert_eq!(state_after(&answer, Some("1"), true).as_deref(), Some("2"));
        // One that didn't, over the state held.
        assert_eq!(state_after(&answer, Some("1"), false).as_deref(), Some("2"));
        // Another change came between, or may have.
        assert_eq!(state_after(&answer, Some("0"), false), None);
        assert_eq!(state_after(&answer, None, false), None);
        let unknown = json!({"oldState": null, "newState": "2"});
        assert_eq!(state_after(&unknown, Some("1"), false), None);
        // No new state to go over.
        assert_eq!(
            state_after(&json!({"oldState": "1"}), Some("1"), true),
            None
        );
    }
}
