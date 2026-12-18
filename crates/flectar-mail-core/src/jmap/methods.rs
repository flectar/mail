//! What the sync of every JMAP data type shares: the calls that read an
//! account's changes of one type (RFC 8620 section 5.2) and the answers to
//! /get and /changes, read the same way for each.

use super::client::{Answer, ConnectedClient};
use crate::error::{CoreError, Result};
use serde_json::{Value, json};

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

pub(crate) fn failure(method: &str, answer: Answer) -> CoreError {
    match answer {
        Answer::Failed { kind, description } => CoreError::Jmap(match description {
            Some(description) => format!("{method} failed: {kind}: {description}"),
            None => format!("{method} failed: {kind}"),
        }),
        Answer::Done(_) => CoreError::Jmap(format!("{method} answered unexpectedly")),
    }
}

pub(crate) fn text(response: &Value, key: &str, method: &str) -> Result<String> {
    response[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::Jmap(format!("{method} omitted its {key}")))
}

pub(crate) fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect()
}
