//! What the service says of a mailbox itself: its address, and whether its
//! organization limits it in Outlook on the web. An app that can't follow
//! such a limit leaves the mailbox alone.

use super::{CoreError, Result, unusable};
use serde_json::{Value, json};

pub(super) const ACTION: &str = "GetOwaUserConfiguration";
pub(super) const LIMIT: usize = 4 * 1024 * 1024;

/// Whether the organization limits what people may do with the mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limits {
    /// Which field of the answer says so isn't known yet, so nothing gives
    /// this.
    Free,
    Limited,
    CantTell,
}

impl Limits {
    /// What two answers say together.
    pub(super) fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Limited, _) | (_, Self::Limited) => Self::Limited,
            (Self::CantTell, _) | (_, Self::CantTell) => Self::CantTell,
            (Self::Free, Self::Free) => Self::Free,
        }
    }
}

/// What an answer says of limits.
pub(super) fn limits_in(answer: &[u8]) -> Limits {
    serde_json::from_slice(answer).map_or(Limits::CantTell, |answer| limits(&answer))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Settings {
    /// The mailbox's own address.
    pub(crate) address: Option<String>,
    pub(crate) limits: Limits,
}

/// Whether this build is for trying mailboxes of which nobody can tell whether
/// they are limited. It is decided when the app is built, and no build that
/// goes out is one.
pub(crate) fn trial() -> bool {
    option_env!("FLECTAR_OUTLOOK_WEB_TRIAL") == Some("1")
}

pub(super) fn request() -> Value {
    json!({ "Owaconfigs": ["MasterCategoryList"] })
}

impl Settings {
    pub(super) fn read(answer: &[u8]) -> Result<Self> {
        let answer: Value =
            serde_json::from_slice(answer).map_err(|_| unusable("the mailbox's settings"))?;
        let Some(session) = answer["SessionSettings"].as_object() else {
            return Err(unusable("the mailbox's settings"));
        };
        let address = session.get("UserEmailAddress").and_then(Value::as_str);
        Ok(Self {
            address: address.and_then(crate::normalize_account_email),
            limits: limits(&answer),
        })
    }

    /// Fails unless the organization leaves the mailbox as it is. A build for
    /// a `trial` also opens one whose limits it can't tell, and never one that
    /// is limited.
    pub(crate) fn admit(&self, trial: bool) -> Result<()> {
        Err(CoreError::Exchange(
            match self.limits {
                Limits::Free => return Ok(()),
                Limits::CantTell if trial => return Ok(()),
                Limits::Limited => {
                    "Your organization limits this mailbox in Outlook on the web, so Flectar Mail doesn't open it."
                }
                Limits::CantTell => {
                    "Flectar Mail can't tell whether your organization limits this mailbox in Outlook on the web, so it doesn't open it."
                }
            }
            .into(),
        ))
    }
}

/// Calls `with` for each value in `value` that holds no others, and for each
/// list, with the names that lead to it.
fn each<'a>(value: &'a Value, path: &mut Vec<&'a str>, with: &mut impl FnMut(&[&str], &Value)) {
    match value {
        Value::Object(members) => {
            for (name, member) in members {
                path.push(name);
                each(member, path, with);
                path.pop();
            }
        }
        Value::Array(values) => {
            with(path, value);
            for member in values {
                each(member, path, with);
            }
        }
        plain => with(path, plain),
    }
}

/// Microsoft names the rule for computers that the organization doesn't
/// manage `ConditionalAccessPolicy`, with `Off` as its value without one
/// (Set-OwaMailboxPolicy). What the service calls it isn't documented, so any
/// such field counts that says anything else.
fn limits(answer: &Value) -> Limits {
    let mut limits = Limits::CantTell;
    each(answer, &mut Vec::new(), &mut |path, value| {
        let about = |name: &&str| name.to_ascii_lowercase().contains("conditionalaccess");
        let off = match value {
            Value::Null | Value::Bool(false) => true,
            Value::Number(number) => number.as_f64() == Some(0.0),
            Value::String(text) => {
                ["", "off", "none", "false"].contains(&text.to_ascii_lowercase().as_str())
            }
            // Its members come on their own.
            Value::Array(_) => true,
            _ => false,
        };
        if !off && path.iter().any(about) {
            limits = Limits::Limited;
        }
    });
    limits
}

/// The fields of an answer that speak of limits, with their values, for a
/// trial to show which one the rule has to follow. Of a text only a word that
/// is known to be a setting's is given, as any other can name someone.
pub(super) fn about_limits(answer: &[u8]) -> Vec<String> {
    const ABOUT: [&str; 14] = [
        "access",
        "allow",
        "attach",
        "block",
        "complian",
        "conditional",
        "download",
        "limit",
        "manage",
        "polic",
        "print",
        "readonly",
        "restrict",
        "unmanaged",
    ];
    const WORDS: [&str; 15] = [
        "allow",
        "allowed",
        "block",
        "blocked",
        "disabled",
        "enabled",
        "false",
        "forcesave",
        "full",
        "none",
        "off",
        "on",
        "readonly",
        "readonlyplusattachmentsblocked",
        "true",
    ];
    let Ok(answer) = serde_json::from_slice::<Value>(answer) else {
        return vec!["no JSON".into()];
    };
    let mut fields = Vec::new();
    each(&answer, &mut Vec::new(), &mut |path, value| {
        let about = |name: &&str| {
            let name = name.to_ascii_lowercase();
            ABOUT.iter().any(|word| name.contains(word))
        };
        if !path.iter().any(about) {
            return;
        }
        let names = path.iter().map(|name| {
            let plain = name.len() <= 60 && name.bytes().all(|b| b.is_ascii_alphabetic());
            if plain { *name } else { "?" }
        });
        let said = match value {
            Value::String(text) if WORDS.contains(&text.to_ascii_lowercase().as_str()) => {
                text.clone()
            }
            Value::String(text) if text.is_empty() => "an empty text".into(),
            Value::String(_) => "another text".into(),
            Value::Array(values) => format!("a list of {}", values.len()),
            plain => plain.to_string(),
        };
        fields.push(format!("{} = {said}", names.collect::<Vec<_>>().join(".")));
    });
    fields
}
