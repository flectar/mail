//! What the service says of a mailbox itself: its address, and whether its
//! organization limits it in Outlook on the web. An app that can't follow
//! such a limit leaves the mailbox alone.

use super::{CoreError, Result, unusable};
use crate::config::Paths;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub(super) const ACTION: &str = "GetOwaUserConfiguration";
pub(super) const LIMIT: usize = 4 * 1024 * 1024;

/// Whether the organization limits what people may do with the mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limits {
    /// Nothing limits what this app does. That needs all three fields of
    /// [`Said`] to be there and to leave the way open, never a missing one.
    /// What the service calls them isn't known yet, so no answer gives this.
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
    /// Not all of them came that a trial asks for, so there may be a limit
    /// that nobody has seen.
    pub(super) partial: bool,
}

/// Whether this build is for trying mailboxes of which nobody can tell whether
/// they are limited. It is decided when the app is built, and no build that
/// goes out is one.
pub fn trial() -> bool {
    option_env!("FLECTAR_OUTLOOK_WEB_TRIAL") == Some("1")
}

/// What a trial finds out, in the folder of the log. The log itself takes no
/// names that the app doesn't know, so people can read this before they send
/// it.
pub const TRIAL_FILE: &str = "outlook-web-settings.txt";
/// The most it holds before it starts anew.
const TRIAL_FILE_BYTES: u64 = 256 * 1024;

/// Where a build for a [`trial`] writes [`TRIAL_FILE`], and none for any other.
pub(crate) fn trial_file(paths: &Paths) -> Option<PathBuf> {
    #[cfg(desktop)]
    let dir = Paths::log_dir();
    #[cfg(not(desktop))]
    let dir = None;
    trial().then(|| {
        dir.unwrap_or_else(|| paths.data_dir.clone())
            .join(TRIAL_FILE)
    })
}

/// What came of one of the two questions of a trial.
pub(super) enum Told<'a> {
    Answer(&'a [u8]),
    /// The token wasn't taken any more.
    Refused,
    Failed(&'a CoreError),
    NotAsked,
}

/// Writes down for a trial what the two answers say of limits.
pub(super) fn note(file: &Path, first: &Told<'_>, second: &Told<'_>) {
    match written(file, first, second) {
        Ok(()) => tracing::info!(
            "outlook-web-settings.txt beside this log has what the mailbox's settings say of limits"
        ),
        Err(error) => {
            tracing::warn!(%error, "what the mailbox's settings say of limits couldn't be written down");
        }
    }
}

fn written(file: &Path, first: &Told<'_>, second: &Told<'_>) -> std::io::Result<()> {
    let said = |told: &Told<'_>| match told {
        Told::Answer(answer) => {
            let fields = about_limits(answer);
            match fields.is_empty() {
                true => "nothing about limits".to_owned(),
                false => fields.join("\n"),
            }
        }
        Told::Refused => "no answer, as the sign-in wasn't taken any more".into(),
        Told::Failed(error) => {
            let error = crate::log_words::known(&error.to_string());
            format!("no answer ({error})")
        }
        Told::NotAsked => "not asked for".into(),
    };
    let text = format!(
        "{}\nThe settings that Outlook on the web asks for itself\n{}\nAll settings\n{}\n\n",
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
        said(first),
        said(second),
    );
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let full = std::fs::metadata(file).is_ok_and(|file| file.len() > TRIAL_FILE_BYTES);
    let mut options = std::fs::File::options();
    options
        .create(true)
        .write(true)
        .append(!full)
        .truncate(full);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(text.as_bytes())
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
            partial: false,
        })
    }

    /// Fails unless the organization leaves the mailbox as it is. A build for
    /// a `trial` also opens one whose limits it can't tell once it has read all
    /// there is, and never one that is limited.
    pub(crate) fn admit(&self, trial: bool) -> Result<()> {
        Err(CoreError::Exchange(
            match self.limits {
                Limits::Free => return Ok(()),
                Limits::CantTell if trial && !self.partial => return Ok(()),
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

/// What an answer says of the three limits that Microsoft documents for what
/// this app does, in Set-OwaMailboxPolicy. Each is whether it leaves the way
/// open, or none when nothing tells.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Said {
    /// `ConditionalAccessPolicy`, the rule for computers that the organization
    /// doesn't manage, with `Off` as its value without one.
    pub(super) any_computer: Option<bool>,
    /// `OfflineEnabledWeb`. Without it "no items are saved to the user's
    /// device", and saving them is what this app does.
    pub(super) offline: Option<bool>,
    /// `DirectFileAccessOnPrivateComputersEnabled`. Without it attachments
    /// can't be opened.
    pub(super) files: Option<bool>,
}

impl Said {
    /// Free only when each is there and leaves the way open.
    pub(super) fn limits(self) -> Limits {
        let all = [self.any_computer, self.offline, self.files];
        if all.contains(&Some(false)) {
            Limits::Limited
        } else if all == [None; 3] {
            Limits::CantTell
        } else {
            Limits::Free
        }
    }
}

/// What the service calls the three isn't documented, so any field counts that
/// has such a name.
fn said(answer: &Value) -> Said {
    let mut said = Said::default();
    // One that closes the way counts more than any that leaves it open.
    let note = |known: &mut Option<bool>, open: bool| *known = Some(known.unwrap_or(true) && open);
    each(answer, &mut Vec::new(), &mut |path, value| {
        let about = |words: &str| {
            path.iter().any(|name| {
                let letters = name.chars().filter(char::is_ascii_alphabetic);
                let name: String = letters.map(|c| c.to_ascii_lowercase()).collect();
                // The files of another program, and computers that nobody is on
                // by default.
                let other = name.starts_with("attachments") || name.contains("public");
                name.contains(words) && !other
            })
        };
        let word = match value {
            Value::Bool(value) => value.to_string(),
            Value::Number(number) => match number.as_f64() == Some(0.0) {
                true => "false".into(),
                false => "another number".into(),
            },
            Value::String(text) => text.to_ascii_lowercase(),
            // The members of a list come on their own.
            Value::Null | Value::Array(_) | Value::Object(_) => String::new(),
        };
        if word.is_empty() {
            return;
        }
        let off = ["off", "none", "false", "disabled"].contains(&word.as_str());
        if about("conditionalaccess") {
            note(&mut said.any_computer, off);
        }
        for (words, known) in [
            ("offlinedisabled", &mut said.offline),
            ("directfileaccess", &mut said.files),
        ] {
            if about(words) {
                if off {
                    note(known, false);
                } else if ["on", "true", "enabled"].contains(&word.as_str()) {
                    note(known, true);
                }
            }
        }
    });
    said
}

/// The limits in an answer. That a mailbox is free isn't said yet, as the
/// names in [`said`] are a guess until a trial has shown them.
fn limits(answer: &Value) -> Limits {
    match said(answer).limits() {
        Limits::Free => Limits::CantTell,
        limits => limits,
    }
}

/// The fields of an answer that speak of limits, with their values, for a
/// trial to show which one the rule has to follow. A name that nobody knows,
/// a number and a text can each tell of someone, so they are given only when
/// they are plain settings.
pub(super) fn about_limits(answer: &[u8]) -> Vec<String> {
    const ABOUT: [&str; 16] = [
        "access",
        "allow",
        "attach",
        "block",
        "complian",
        "conditional",
        "directfile",
        "download",
        "limit",
        "manage",
        "offline",
        "polic",
        "print",
        "readonly",
        "restrict",
        "unmanaged",
    ];
    /// Names that say nothing of limits and nothing of anyone.
    const PLAIN: [&str; 14] = [
        "body",
        "enabled",
        "isenabled",
        "level",
        "mode",
        "name",
        "options",
        "segmentationsettings",
        "sessionsettings",
        "settings",
        "state",
        "type",
        "useroptions",
        "value",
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
        let small = |number: usize| match number {
            0..usize::MAX => number.to_string(),
            _ => "another number".into(),
        };
        if !path.iter().any(about) {
            return;
        }
        let names = path.iter().map(|name| {
            let letters = name.len() <= 60 && name.bytes().all(|b| b.is_ascii_alphabetic());
            let known = about(name) || PLAIN.contains(&name.to_ascii_lowercase().as_str());
            let plain = letters || known;
            if plain { *name } else { "?" }
        });
        let said = match value {
            Value::String(text) if WORDS.contains(&text.to_ascii_lowercase().as_str()) => {
                text.clone()
            }
            Value::String(text) if text.is_empty() => "an empty text".into(),
            Value::String(_) => "another text".into(),
            Value::Array(values) => format!("a list of {}", small(values.len())),
            Value::Number(number) => {
                let number = number.as_u64().and_then(|number| number.try_into().ok());
                small(number.unwrap_or(usize::MAX))
            }
            plain => plain.to_string(),
        };
        fields.push(format!("{} = {said}", names.collect::<Vec<_>>().join(".")));
    });
    fields
}
