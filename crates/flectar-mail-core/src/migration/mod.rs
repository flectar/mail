//! Moving accounts from other mail applications into Flectar.
//!
//! Import runs in three stages with separate responsibilities:
//!
//! 1. A source adapter ([`k9`], [`thunderbird`]) reads a foreign format into
//!    the source-neutral [`model`]. Adapters have no database or credential
//!    access and keep every source value, including ones Flectar cannot use.
//! 2. The [`plan`]ner decides, per account, whether and how it maps onto a
//!    Flectar account and records each difference as a [`plan::Finding`].
//!    The host shows this plan for review before anything is written.
//! 3. [`crate::Core::import_accounts`] persists the selected drafts after
//!    validating them again.
//!
//! Imports never carry passwords or tokens: every imported account waits for
//! the user to sign in, and existing Flectar accounts are never modified.
//! Flectar's own account backups are a restore operation, not a migration;
//! [`detect`] recognizes them so a host can offer one entry point for both.

mod apply;
pub mod k9;
pub mod model;
pub mod plan;
mod prefs;
pub mod thunderbird;

pub use apply::{AccountImportReport, FailedAccount, ImportedAccount, MAX_IMPORTED_ACCOUNTS};
pub use model::*;
pub use plan::{
    AccountDraft, AccountPlan, AliasDraft, Finding, FindingCode, PlanStatus, Severity, SignIn,
    SignatureDraft, plan,
};

use crate::mail_import::ChosenFile;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Largest settings file read into memory. Thunderbird profiles with many
/// add-ons can have multi-megabyte `prefs.js` files; account data is small.
pub const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

/// The format of a selected file, decided from its content rather than its
/// name: mobile pickers often rename files or drop extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedFormat {
    K9Settings,
    ThunderbirdPrefs,
    /// A ZIP archive, such as Thunderbird's profile export.
    Zip,
    /// A Flectar Mail account backup, which hosts restore instead.
    FlectarBackup,
}

/// What a selected file or folder contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Accounts, and any mail their app keeps with them.
    Accounts(ImportInventory),
    /// The bytes of a Flectar Mail account backup, for the restore path.
    FlectarBackup(Vec<u8>),
    /// Saved mail without accounts: mbox files, messages, or folders or
    /// archives of them.
    Mail(crate::mail_import::MailSource),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    #[error("the file could not be read: {0}")]
    Unreadable(String),
    #[error("the file is larger than the {} MB limit", MAX_SOURCE_BYTES / 1024 / 1024)]
    TooLarge,
    #[error("mail paths exceed {0} levels. Import the nested folders separately.")]
    MailTooDeep(usize),
    #[error("the mail source has more than {0} entries. Split it into smaller imports.")]
    TooManyMailEntries(usize),
    #[error("the file is not a supported settings export")]
    UnknownFormat,
    #[error("the {format} settings are damaged: {reason}")]
    Malformed {
        format: &'static str,
        reason: String,
    },
    #[error("settings format version {0} is not supported")]
    UnsupportedVersion(String),
    #[error("the settings contain no mail accounts")]
    NoAccounts,
    /// A Thunderbird data folder with several profiles and no default.
    #[error("the folder contains several Thunderbird profiles")]
    MultipleProfiles,
    /// A chosen folder that is neither a profile nor Thunderbird's data
    /// folder.
    #[error("the folder is not a Thunderbird profile")]
    NotAProfile,
    /// A Thunderbird data folder whose profile is on a network location,
    /// which is only opened when the user chooses it directly.
    #[error("the folder's Thunderbird profile is on a network location")]
    NetworkProfile,
    /// A folder or archive with neither a Thunderbird profile nor saved
    /// mail in it.
    #[error("no saved mail was found")]
    NoMail,
}

pub fn detect(bytes: &[u8]) -> Option<DetectedFormat> {
    if bytes.starts_with(b"PK\x03\x04") {
        return Some(DetectedFormat::Zip);
    }
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(64 * 1024)]);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with('{') {
        let backup = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
        return (backup.get("format").and_then(serde_json::Value::as_str)
            == Some("flectar-mail-account-backup"))
        .then_some(DetectedFormat::FlectarBackup);
    }
    if text.starts_with('<') {
        return text
            .contains("<k9settings")
            .then_some(DetectedFormat::K9Settings);
    }
    text.contains("user_pref(")
        .then_some(DetectedFormat::ThunderbirdPrefs)
}

/// Reads a K-9 export, a Thunderbird `prefs.js`, profile folder or profile
/// export, a Flectar backup, or saved mail: an mbox file, a message, or a
/// folder or ZIP archive of them. Only settings files are read into memory,
/// so a profile export or mail may be far larger than [`MAX_SOURCE_BYTES`].
pub fn open(path: &Path) -> Result<Source, SourceError> {
    open_chosen(&ChosenFile::at(path.to_owned()))
}

/// [`open`] for a picked file that a host stores under a generated name: mail
/// in it is named after the name the user picked.
pub fn open_chosen(chosen: &ChosenFile) -> Result<Source, SourceError> {
    let path = chosen.path.as_path();
    if path.is_dir() {
        if path.join("prefs.js").is_file() || path.join("profiles.ini").is_file() {
            return accounts(thunderbird::read_profile_dir(path)?);
        }
        return crate::mail_import::scan_folder(path).map(Source::Mail);
    }
    let mut file =
        std::fs::File::open(path).map_err(|error| SourceError::Unreadable(error.to_string()))?;
    let mut head = vec![0; 64 * 1024];
    let head_len = read_prefix(&mut file, &mut head)?;
    let head = &head[..head_len];
    if detect(&head[..head.len().min(4)]) == Some(DetectedFormat::Zip) {
        drop(file);
        return match thunderbird::read_export(path) {
            // Not a profile export; it may hold saved mail.
            Err(SourceError::UnknownFormat) => {
                match crate::mail_import::scan::scan_archive(path, "") {
                    Ok(mail) => Ok(Source::Mail(mail)),
                    Err(SourceError::NoMail) => Err(SourceError::UnknownFormat),
                    Err(error) => Err(error),
                }
            }
            inventory => accounts(inventory?),
        };
    }
    // Settings never start like mail: with `From ` or a header field, or as
    // an Outlook message.
    if crate::mail_import::scan::is_mbox(head)
        || crate::mail_import::scan::is_message(head)
        || crate::mail_import::scan::is_outlook_message(path, head)
    {
        drop(file);
        return crate::mail_import::scan_files(std::slice::from_ref(chosen)).map(Source::Mail);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|error| SourceError::Unreadable(error.to_string()))?;
    let bytes = read_bounded(file)?;
    match detect(&bytes) {
        // A backup restores accounts and settings, so only a file named as
        // one is read as one: not a file disguised as something else.
        Some(DetectedFormat::FlectarBackup) if named_json(chosen) => {
            Ok(Source::FlectarBackup(bytes))
        }
        Some(DetectedFormat::FlectarBackup) => Err(SourceError::UnknownFormat),
        Some(DetectedFormat::K9Settings) => accounts(k9::parse(&bytes)?),
        Some(DetectedFormat::ThunderbirdPrefs) => accounts(thunderbird::parse_prefs(&bytes)?),
        Some(DetectedFormat::Zip) | None => Err(SourceError::UnknownFormat),
    }
}

/// Whether the chosen file's name ends in `.json`.
fn named_json(chosen: &ChosenFile) -> bool {
    let name = if chosen.name.is_empty() {
        chosen
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        chosen.name.clone()
    };
    name.len() > 5
        && name
            .get(name.len() - 5..)
            .is_some_and(|extension| extension.eq_ignore_ascii_case(".json"))
}

fn accounts(inventory: ImportInventory) -> Result<Source, SourceError> {
    if inventory.accounts.is_empty() && inventory.mail.is_empty() {
        Err(SourceError::NoAccounts)
    } else {
        Ok(Source::Accounts(inventory))
    }
}

fn read_prefix(file: &mut std::fs::File, buffer: &mut [u8]) -> Result<usize, SourceError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(SourceError::Unreadable(error.to_string())),
        }
    }
    Ok(filled)
}

fn read_bounded(reader: impl Read) -> Result<Vec<u8>, SourceError> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| SourceError::Unreadable(error.to_string()))?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(SourceError::TooLarge);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{ChosenFile, Source, SourceError, open_chosen};

    const BACKUP: &str = r#"{"format":"flectar-mail-account-backup","version":1,"accounts":[]}"#;

    fn chosen(dir: &std::path::Path, name: &str) -> ChosenFile {
        let path = dir.join("picked");
        std::fs::write(&path, BACKUP).unwrap();
        ChosenFile {
            path,
            name: name.into(),
        }
    }

    #[test]
    fn a_backup_must_be_named_as_one() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            open_chosen(&chosen(dir.path(), "flectar-mail-backup-2026-11-23.JSON")),
            Ok(Source::FlectarBackup(_))
        ));
        for disguise in ["invoice.eml", "statement.pdf", "json", ""] {
            assert!(
                matches!(
                    open_chosen(&chosen(dir.path(), disguise)),
                    Err(SourceError::UnknownFormat)
                ),
                "{disguise}"
            );
        }
    }
}
