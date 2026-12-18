//! JSON pointers (RFC 6901) as PatchObject keys (RFC 8620 section 5.3,
//! RFC 9553 section 1.4.3, JSCalendar 2.0 section 1.5.9) and as the JSPTR
//! paths of JSPROP lines (RFC 9555 section 3.2.1, the iCalendar mapping
//! of JSCalendar section 4.1.2).

use serde_json::{Map, Value};

/// The reference tokens of a JSPTR value, whose root is the card whether
/// or not it starts with `/` (RFC 9555 section 3.2.1).
pub(crate) fn tokens(pointer: &str) -> Vec<String> {
    let pointer = match pointer.strip_prefix('/') {
        Some(rest) => rest,
        None if pointer.is_empty() => return Vec::new(),
        None => pointer,
    };
    pointer
        .split('/')
        .map(|token| token.replace("~1", "/").replace("~0", "~"))
        .collect()
}

/// A PatchObject key: a pointer without its implicit leading `/` (RFC
/// 9553 section 1.4.3).
pub(crate) fn pointer<S: AsRef<str>>(tokens: &[S]) -> String {
    tokens
        .iter()
        .map(|token| token.as_ref().replace('~', "~0").replace('/', "~1"))
        .collect::<Vec<_>>()
        .join("/")
}

/// A JSPTR value. Its leading `/` is optional, so a path that starts
/// with an empty token needs one.
pub(crate) fn jsptr<S: AsRef<str>>(tokens: &[S]) -> String {
    let pointer = pointer(tokens);
    if tokens
        .first()
        .is_some_and(|token| token.as_ref().is_empty())
    {
        format!("/{pointer}")
    } else {
        pointer
    }
}

/// Whether a JSPTR parameter carries `token` unchanged: parameter values
/// lose control characters other than line feed and tab (RFC 6868).
fn writable(token: &str) -> bool {
    !token
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
}

/// The patches as JSPROP lines can carry them. A patch below a key that
/// no JSPTR can name patches the member above that key instead, with its
/// value in `expected`, and covers the other patches below that member.
/// A top-level key of that kind cannot be patched at all.
pub(crate) fn writable_patches(
    patches: Vec<(Vec<String>, Value)>,
    expected: &Value,
) -> Vec<(Vec<String>, Value)> {
    let mut out: Vec<(Vec<String>, Value)> = Vec::with_capacity(patches.len());
    for (mut path, mut value) in patches {
        if let Some(index) = path.iter().position(|token| !writable(token)) {
            if index == 0 {
                continue;
            }
            path.truncate(index);
            value = path
                .iter()
                .try_fold(expected, |node, token| node.get(token))
                .cloned()
                .unwrap_or(Value::Null);
        }
        out.push((path, value));
    }
    // A path sorts right before the paths below it.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|later, earlier| later.0.starts_with(&earlier.0));
    out
}

/// Applies a PatchObject to `target`, all patches or none. A patch must
/// not point into an array, every token before its last must already
/// exist, and no pointer may be a prefix of another (RFC 9553 section
/// 1.4.3, RFC 9555 section 3.2.1).
pub(crate) fn apply(target: &mut Map<String, Value>, patches: &[(Vec<String>, Value)]) -> bool {
    for (index, (path, _)) in patches.iter().enumerate() {
        if path.is_empty() {
            return false;
        }
        let overlaps = patches.iter().enumerate().any(|(other, (other_path, _))| {
            other != index && other_path.len() >= path.len() && other_path[..path.len()] == path[..]
        });
        if overlaps {
            return false;
        }
        let mut node = &*target;
        for token in &path[..path.len() - 1] {
            match node.get(token) {
                Some(Value::Object(child)) => node = child,
                _ => return false,
            }
        }
    }
    for (path, value) in patches {
        let mut node = &mut *target;
        for token in &path[..path.len() - 1] {
            match node.get_mut(token) {
                Some(Value::Object(child)) => node = child,
                _ => return false,
            }
        }
        let last = &path[path.len() - 1];
        if value.is_null() {
            node.remove(last);
        } else {
            node.insert(last.clone(), value.clone());
        }
    }
    true
}

/// The patches that turn `actual` into `expected`, as precise as objects
/// allow: arrays and other values are replaced whole.
pub(crate) fn diff(expected: &Value, actual: &Value) -> Vec<(Vec<String>, Value)> {
    let mut patches = Vec::new();
    let mut path = Vec::new();
    diff_into(&mut path, Some(expected), Some(actual), &mut patches);
    patches
}

fn diff_into(
    path: &mut Vec<String>,
    expected: Option<&Value>,
    actual: Option<&Value>,
    patches: &mut Vec<(Vec<String>, Value)>,
) {
    match (expected, actual) {
        (Some(Value::Object(expected)), Some(Value::Object(actual))) => {
            let mut keys: Vec<&String> = expected.keys().chain(actual.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                path.push(key.clone());
                diff_into(path, expected.get(key), actual.get(key), patches);
                path.pop();
            }
        }
        (Some(expected), Some(actual)) if expected == actual => {}
        (Some(expected), _) => patches.push((path.clone(), expected.clone())),
        (None, Some(_)) => patches.push((path.clone(), Value::Null)),
        (None, None) => {}
    }
}
