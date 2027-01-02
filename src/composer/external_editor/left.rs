//! What an editor saves after the app let go of its file: it outlives the app,
//! and some editors make the message's folder anew to save into it. Beside
//! each folder a note says which text the app has, so that the next start
//! knows what it doesn't.

use super::{EDIT_FOLDER_PREFIX, FILE_NAME, decode, from_editor_file};
use crate::mail::CoreMailSource;
use flectar_mail_core::MAX_DRAFT_ATTACHMENT_BYTES;
use flectar_mail_core::error::Result;
use flectar_mail_core::models::{DraftAttachmentIn, SaveDraftArgs};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const NOTE_EXTENSION: &str = "taken";

/// The text the app took last from the folder of an edit.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Taken {
    pub(super) account_id: i64,
    digest: String,
    /// The text itself, while the message is open.
    text: String,
}

impl Taken {
    pub(super) fn open(account_id: i64, text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Self::closed(account_id, text)
        }
    }

    /// For a message that is saved, sent or gone, which leaves no text behind.
    pub(super) fn closed(account_id: i64, text: &str) -> Self {
        Self {
            account_id,
            digest: digest(text),
            text: String::new(),
        }
    }

    /// Without the note, what is in `folder` counts as new to the app.
    pub(super) fn note(&self, folder: &Path) {
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::from)
            .and_then(|note| std::fs::write(folder.with_extension(NOTE_EXTENSION), note));
        if let Err(error) = written {
            tracing::warn!(%error, "could not note what an external editor saved");
        }
    }

    fn of(folder: &Path) -> Option<Self> {
        let note = std::fs::read(folder.with_extension(NOTE_EXTENSION)).ok()?;
        serde_json::from_slice(&note).ok()
    }
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// What is in a left folder.
enum Left {
    /// Nothing that the app doesn't have.
    Nothing,
    Text(String),
    /// No text that the app can read.
    File(PathBuf),
    /// Not the app's to take.
    Other,
}

fn look(folder: &Path, taken: Option<&Taken>) -> Left {
    let file = folder.join(FILE_NAME);
    let size = match std::fs::symlink_metadata(&file) {
        Ok(meta) if meta.is_file() => meta.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Left::Nothing,
        _ => return Left::Other,
    };
    if size > MAX_DRAFT_ATTACHMENT_BYTES as u64 {
        return Left::Other;
    }
    let Ok(bytes) = std::fs::read(&file) else {
        return Left::Other;
    };
    let Some(text) = decode(&bytes).map(|text| from_editor_file(&text)) else {
        return Left::File(file);
    };
    let is_taken = taken.is_some_and(|taken| taken.digest == digest(&text));
    if is_taken || text.trim().is_empty() {
        Left::Nothing
    } else {
        Left::Text(text)
    }
}

/// The folders of edits below `temp_dir` from before `start`, and removes the
/// notes that have no folder any more.
fn left_folders(temp_dir: &Path, start: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_ours = entry
            .file_name()
            .to_string_lossy()
            .starts_with(EDIT_FOLDER_PREFIX);
        // Not of what a link leads to.
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !is_ours || !meta.modified().is_ok_and(|changed| changed < start) {
            continue;
        }
        if meta.is_dir() {
            folders.push(path);
        } else if path.extension().is_some_and(|it| it == NOTE_EXTENSION)
            && !path.with_extension("").exists()
        {
            let _ = std::fs::remove_file(&path);
        }
    }
    folders
}

fn remove(folder: &Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(folder)?;
    let _ = std::fs::remove_file(folder.with_extension(NOTE_EXTENSION));
    Ok(())
}

/// Puts what editors saved after the app let go of it into Drafts, each as a
/// message of its own that nothing sends. The message it was for may be sent
/// or deleted by now, here or on another device. What can't be saved stays for
/// the next start, and so does what isn't a file of the app. Returns whether
/// there was any.
pub(super) async fn take(core: &CoreMailSource, temp_dir: PathBuf, start: SystemTime) -> bool {
    let found = tokio::task::spawn_blocking(move || {
        left_folders(&temp_dir, start)
            .into_iter()
            .map(|folder| {
                let taken = Taken::of(&folder);
                let left = look(&folder, taken.as_ref());
                (folder, taken.unwrap_or_default(), left)
            })
            .collect::<Vec<_>>()
    });
    let mut came_back = false;
    for (folder, taken, left) in found.await.unwrap_or_default() {
        let saved = match left {
            Left::Other => continue,
            Left::Nothing => Ok(false),
            Left::Text(text) => save(core, taken.account_id, text, None).await,
            Left::File(file) => save(core, taken.account_id, taken.text, Some(file)).await,
        };
        let removed = match saved {
            Ok(saved) => {
                came_back |= saved;
                tokio::task::spawn_blocking(move || remove(&folder))
                    .await
                    .unwrap_or(Ok(()))
            }
            Err(error) => {
                tracing::warn!(%error, "could not save what an external editor left");
                continue;
            }
        };
        if let Err(error) = removed {
            tracing::warn!(%error, "could not remove what an external editor left");
        }
    }
    came_back
}

async fn save(
    core: &CoreMailSource,
    account_id: i64,
    text: String,
    file: Option<PathBuf>,
) -> Result<bool> {
    let core = core.file_core();
    let accounts = core.list_accounts().await?;
    let account = accounts
        .iter()
        .find(|account| account.id == account_id)
        .or(accounts.first());
    let Some(account) = account else {
        return Err(flectar_mail_core::error::CoreError::NotFound(
            "an account for it".into(),
        ));
    };
    let attachments = file.map(|file| DraftAttachmentIn {
        file_path: file.to_string_lossy().into_owned(),
        filename: "message.txt".into(),
        mime_type: None,
    });
    core.save_draft(SaveDraftArgs {
        account_id: account.id,
        body_text: text,
        mode: "new".into(),
        attachments: attachments.into_iter().collect(),
        ..SaveDraftArgs::default()
    })
    .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer::kept_drafts_tests::{drafts, html_of, setup_with_core};
    use std::time::Duration;

    fn folder(temp_dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let folder = temp_dir.join(format!("{EDIT_FOLDER_PREFIX}{name}"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(FILE_NAME), content).unwrap();
        folder
    }

    #[test]
    fn the_start_keeps_only_what_the_app_did_not_take() {
        let (setup, core) = setup_with_core();
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path();
        let later = SystemTime::now() + Duration::from_secs(60);
        let start = |start| {
            let taken = take(&core, temp.to_path_buf(), start);
            setup._runtime.block_on(taken)
        };

        // The app has the text of the first two, and one was never written in.
        let kept = folder(temp, "kept", b"Hello\r\n");
        Taken::open(1, "Hello").note(&kept);
        let sent = folder(temp, "sent", b"Sent\n");
        Taken::closed(1, "Sent").note(&sent);
        let blank = folder(temp, "blank", b"\n");
        // These were saved after the app let go, one into a folder made anew.
        let saved = folder(temp, "saved", "Grüße\n".as_bytes());
        Taken::open(1, "Hello").note(&saved);
        let anew = folder(temp, "anew", b"Written later\n");
        std::fs::write(temp.join("email-1.html"), "<p></p>").unwrap();
        let old_note = temp.join(format!("{EDIT_FOLDER_PREFIX}gone.taken"));
        std::fs::write(&old_note, "{}").unwrap();

        // It may look late, when a message is in an editor already.
        assert!(!start(SystemTime::UNIX_EPOCH));
        assert!(saved.exists() && kept.exists() && old_note.exists());

        assert!(start(later));
        for folder in [kept, sent, blank, saved, anew] {
            assert!(!folder.exists());
            assert!(!folder.with_extension(NOTE_EXTENSION).exists());
        }
        assert!(!old_note.exists());
        assert!(temp.join("email-1.html").exists());
        let found = drafts(&setup, &core);
        let mut texts: Vec<String> = found
            .iter()
            .map(|draft| html_of(&setup, &core, *draft).0)
            .collect();
        texts.sort();
        assert_eq!(texts, ["Grüße", "Written later"]);
        // Nothing sends them.
        let waiting = setup._runtime.block_on(core.file_core().db.read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM pending_actions", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            )
        }));
        assert_eq!(waiting.unwrap(), 0);

        assert!(!start(later));
        assert_eq!(drafts(&setup, &core).len(), 2);
    }

    #[test]
    fn a_left_file_that_is_no_text_goes_along_as_a_file() {
        let (setup, core) = setup_with_core();
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path();
        let later = SystemTime::now() + Duration::from_secs(60);
        let start = || {
            let taken = take(&core, temp.to_path_buf(), later);
            setup._runtime.block_on(taken)
        };
        let latin = folder(temp, "latin", b"Gr\xfc\xdfe\n");
        Taken::open(1, "Before").note(&latin);
        assert!(start());
        assert!(!latin.exists());
        let found = drafts(&setup, &core);
        assert_eq!(found.len(), 1);
        let (draft, _hold) = setup
            ._runtime
            .block_on(core.draft_to_edit(found[0]))
            .unwrap();
        assert_eq!(draft.body_text, "Before");
        let [file] = &draft.attachments[..] else {
            panic!("one file");
        };
        assert_eq!(std::fs::read(&file.file_path).unwrap(), b"Gr\xfc\xdfe\n");
    }

    #[cfg(unix)]
    #[test]
    fn what_is_no_file_of_the_app_stays_where_it_is() {
        let (setup, core) = setup_with_core();
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path();
        let other = dir.path().join("other.txt");
        std::fs::write(&other, "Not ours").unwrap();
        let link = folder(temp, "link", b"");
        std::fs::remove_file(link.join(FILE_NAME)).unwrap();
        std::os::unix::fs::symlink(&other, link.join(FILE_NAME)).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join(FILE_NAME), "Not ours").unwrap();
        let linked = temp.join(format!("{EDIT_FOLDER_PREFIX}linked"));
        std::os::unix::fs::symlink(elsewhere.path(), &linked).unwrap();
        let text = vec![b'a'; MAX_DRAFT_ATTACHMENT_BYTES + 1];
        let large = folder(temp, "large", &text);

        let later = SystemTime::now() + Duration::from_secs(60);
        let taken = take(&core, temp.to_path_buf(), later);
        assert!(!setup._runtime.block_on(taken));
        assert!(drafts(&setup, &core).is_empty());
        assert!(link.exists() && linked.exists() && large.exists());
        assert!(elsewhere.path().join(FILE_NAME).exists() && other.exists());
    }

    #[test]
    fn what_cannot_be_saved_waits_for_the_next_start() {
        let (setup, core) = setup_with_core();
        let write = |sql: &'static str| {
            let core = core.file_core();
            let written = core.db.write(move |conn| Ok(conn.execute_batch(sql)?));
            setup._runtime.block_on(written).unwrap();
        };
        write(
            "CREATE TRIGGER full BEFORE INSERT ON messages
             BEGIN SELECT RAISE(ABORT, 'full'); END",
        );
        let dir = tempfile::tempdir().unwrap();
        let left = folder(dir.path(), "left", b"Still here\n");
        let later = SystemTime::now() + Duration::from_secs(60);
        let start = || {
            let taken = take(&core, dir.path().to_path_buf(), later);
            setup._runtime.block_on(taken)
        };
        assert!(!start());
        assert!(left.join(FILE_NAME).exists());
        write("DROP TRIGGER full");
        assert!(start());
        assert!(!left.exists());
        assert_eq!(drafts(&setup, &core).len(), 1);
    }
}
