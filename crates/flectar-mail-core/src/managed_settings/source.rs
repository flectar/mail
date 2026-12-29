//! One policy decision, including its source for diagnostics.
use super::Policy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Invalid,
    Unreadable,
}

pub(super) type Read = Result<Option<bool>, Failure>;

pub(super) type Decision = Result<Option<(&'static str, bool)>, (&'static str, Failure)>;

pub(super) fn policy(decision: Decision) -> Policy<bool> {
    match decision {
        Ok(Some((_, value))) => Policy::Forced(value),
        Ok(None) => Policy::UserChoice,
        Err(_) => Policy::Unavailable,
    }
}

#[cfg(any(windows, target_os = "macos"))]
static LAST: std::sync::Mutex<Option<Decision>> = std::sync::Mutex::new(None);

/// The copy button can use the worker's last decision without synchronizing
/// preferences on the UI thread. Never use this snapshot to permit a check.
#[cfg(target_os = "macos")]
pub(super) fn latest() -> Option<Decision> {
    *LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn apply(result: Decision) -> Policy<bool> {
    // Log a failure once until it changes or clears. Never log any values.
    let previous = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(result);
    if let Err((kind, failure)) = result
        && previous != Some(result)
    {
        match failure {
            Failure::Invalid => tracing::warn!(kind, "CheckForUpdates policy is invalid"),
            Failure::Unreadable => tracing::warn!(kind, "CheckForUpdates policy could not be read"),
        }
    }
    policy(result)
}

pub(super) fn describe(result: Decision, offered: bool) -> String {
    match result {
        Ok(None) => String::new(),
        Ok(Some((source, enabled))) => {
            let state = if offered {
                if enabled { "on" } else { "off" }
            } else {
                "not applicable"
            };
            format!("\nCheckForUpdates ({source}): {state}")
        }
        Err((source, error)) => format!("\nCheckForUpdates ({source}): {error:?}"),
    }
}

// Only list plain policy names. Unknown values can contain arbitrary
// private data, so never read their contents, even for diagnostics.
pub(super) fn report_unknown(report: &mut String, scope: &str, name: &str) -> bool {
    if !(1..=64).contains(&name.len()) || !name.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    report.push_str(&format!("\nUnknown policy ({scope}): {name}"));
    true
}
