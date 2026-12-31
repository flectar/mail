//! Saving messages as `.eml` files in a folder of the user (#1672), each as
//! it arrived, and all of a message's attachments (#1593).

use super::{Run, Source, retryable};
use crate::error::{CoreError, Result};
use crate::imap;
use crate::sync::pacing::Backoff;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Tries at a message that its server fails at, and such messages in a row
/// before the rest of the account's mail counts as out of reach.
const TRIES: u32 = 3;
/// The longest wait between those tries. A server that asks for a longer one
/// counts as out of reach.
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);
/// The longest file name most file systems take, in bytes.
const NAME_BYTES: usize = 255;
/// The longest one in a folder that eCryptfs encrypts, as some network drives
/// do.
const SHORT_NAME_BYTES: usize = 143;

/// What [`Core::save_messages`](crate::Core::save_messages) did.
#[derive(Debug, Default)]
pub struct SavedMessages {
    /// The new file of each saved message.
    pub files: Vec<(i64, PathBuf)>,
    /// The messages whose originals could not be had.
    pub missing: Vec<i64>,
    /// Why the folder took no more files. The messages after that were not
    /// tried.
    pub stopped: Option<CoreError>,
}

impl crate::Core {
    /// Saves `messages`, each with the name its file should have, as new
    /// files in `folder`: the bytes that arrived, every header field and any
    /// encryption included, from where this app keeps the whole message and
    /// otherwise from its server. A name that another of them or a file in
    /// the folder has gets a number, so nothing is replaced. A message that
    /// can't be had doesn't keep the others from being saved. Once `stop`
    /// ends, no more are saved.
    pub async fn save_messages(
        &self,
        messages: Vec<(i64, String)>,
        folder: &Path,
        stop: impl Future<Output = ()>,
    ) -> SavedMessages {
        self.credentials.ask_again();
        let mut run = Run::default();
        let mut servers = Servers::default();
        let mut names = FileNames::default();
        let mut saved = SavedMessages::default();
        let mut stop = std::pin::pin!(stop);
        for (message_id, name) in messages {
            let original = tokio::select! {
                biased;
                () = &mut stop => {
                    // Their servers may be in the middle of an answer.
                    run.imap.clear();
                    break;
                }
                original = self.original_to_save(&mut run, &mut servers, message_id) => original,
            };
            let raw = match original {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::warn!(message_id, %error, "a message to save could not be had");
                    saved.missing.push(message_id);
                    continue;
                }
            };
            match names.save(folder, &name, Content::Bytes(&raw)).await {
                Ok(path) => saved.files.push((message_id, path)),
                Err(error) => {
                    tracing::warn!(message_id, %error, "a message could not be saved");
                    saved.stopped = Some(error);
                    break;
                }
            }
        }
        for source in run.imap.into_values() {
            imap::logout(source.session).await;
        }
        saved
    }

    /// Saves the attachments `files`, each with the name its file should
    /// have, as new files in `folder`. A name that another of them or a file
    /// in the folder has gets a number, so nothing is replaced. Returns those
    /// that could not be saved, which doesn't keep the others from it, and
    /// why. Once `stop` ends, no more are saved.
    pub async fn save_attachments(
        &self,
        files: Vec<(i64, String)>,
        folder: &Path,
        stop: impl Future<Output = ()>,
    ) -> Vec<(i64, CoreError)> {
        self.credentials.ask_again();
        let mut names = FileNames::default();
        let mut failed = Vec::new();
        let mut stop = std::pin::pin!(stop);
        for (id, name) in files {
            let save = async {
                let copy = self.get_attachment(id).await?;
                let copy = Content::File(Path::new(&copy));
                names.save(folder, &name, copy).await
            };
            let saved = tokio::select! {
                biased;
                () = &mut stop => break,
                saved = save => saved,
            };
            if let Err(error) = saved {
                tracing::warn!(attachment_id = id, %error, "an attachment could not be saved");
                failed.push((id, error));
            }
        }
        failed
    }

    /// The message's bytes as they arrived. A server that fails is asked
    /// again a few times. One that can't be reached, or that fails at a few
    /// messages in a row, isn't asked again in this run: with a lot of mail to
    /// save, each message would wait for it, and a sign-in it refuses again
    /// and again can lock the account.
    async fn original_to_save(
        &self,
        run: &mut Run,
        servers: &mut Servers,
        message_id: i64,
    ) -> Result<Vec<u8>> {
        let source = self
            .db
            .read(move |conn| Source::get(conn, message_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("the message".into()))?;
        let account_id = source.account_id;
        if let Some(raw) = self.kept_original(message_id, &source).await? {
            return Ok(raw);
        }
        if servers.away.contains(&account_id) {
            return Err(CoreError::Offline);
        }
        let mut backoff = Backoff::default();
        let mut tries = 0;
        loop {
            let error = match self.original_from_server(run, &source).await {
                Ok(raw) => {
                    servers.failed.remove(&account_id);
                    servers.reached.insert(account_id);
                    return Ok(raw);
                }
                Err(error) => error,
            };
            let connected = run.connected_to(account_id, servers.reached.contains(&account_id));
            // A connection that failed is made again for the next try. One
            // whose server answered that the message isn't there still works.
            if !matches!(error, CoreError::NotFound(_) | CoreError::ImapRefused(_)) {
                run.imap.remove(&account_id);
                run.jmap.remove(&account_id);
            }
            if !out_of_reach(&error) {
                servers.failed.remove(&account_id);
                return Err(error);
            }
            tries += 1;
            let wait = backoff.after(&error).duration;
            let again = retryable(&error) && wait <= LONGEST_WAIT;
            if again && tries < TRIES {
                tokio::time::sleep(wait).await;
                continue;
            }
            // With a connection it can be this message alone, as a large one
            // that takes longer than the server timeout.
            let limited = matches!(error, CoreError::RateLimited { .. });
            let failed = servers.failed.entry(account_id).or_default();
            *failed += 1;
            if !again || !connected || limited || *failed == TRIES {
                servers.away.insert(account_id);
            }
            return Err(error);
        }
    }
}

impl Run {
    /// Whether this run has got as far as a connection to the account's
    /// server. Gmail's is only made with the request for a message, so there
    /// one has to have come (`reached`).
    fn connected_to(&self, account_id: i64, reached: bool) -> bool {
        self.imap.contains_key(&account_id)
            || self.jmap.contains_key(&account_id)
            || self.exchange.contains_key(&account_id)
            || reached && self.gmail.contains_key(&account_id)
    }
}

/// How the accounts' servers did so far in one run.
#[derive(Default)]
struct Servers {
    /// The accounts whose server is out of reach.
    away: HashSet<i64>,
    /// The accounts whose server a message came from.
    reached: HashSet<i64>,
    /// How many messages in a row an account's server failed at.
    failed: HashMap<i64, u32>,
}

/// Whether `error` is about the account's server, and not about one message.
fn out_of_reach(error: &CoreError) -> bool {
    retryable(error)
        || matches!(
            error,
            CoreError::NeedsReauth
                | CoreError::Auth(_)
                | CoreError::Tls(_)
                | CoreError::CertificateNameMismatch(_)
                | CoreError::KeyExchange(_)
                | CoreError::CredentialStoreUnavailable(_)
                | CoreError::Keyring(_)
        )
}

/// What a new file holds.
#[derive(Clone, Copy)]
enum Content<'a> {
    Bytes(&'a [u8]),
    /// What this app's own copy holds.
    File(&'a Path),
}

/// The names of the files of one run.
struct FileNames {
    /// The most bytes the folder takes in a name.
    longest: usize,
    /// In lower case, as Windows and macOS mostly don't tell them apart.
    taken: HashSet<String>,
    /// The number to try next for each name that was asked for.
    next: HashMap<String, u32>,
}

impl Default for FileNames {
    fn default() -> Self {
        Self {
            longest: NAME_BYTES,
            taken: HashSet::new(),
            next: HashMap::new(),
        }
    }
}

impl FileNames {
    /// Writes `content` to a new file in `folder` called `name`, or `name (2)`
    /// and so on where that's taken, and returns where it is. A name too long
    /// for the folder is cut.
    async fn save(&mut self, folder: &Path, name: &str, content: Content<'_>) -> Result<PathBuf> {
        let next = self.next.entry(name.to_lowercase()).or_insert(1);
        loop {
            let numbered = numbered(name, *next, self.longest);
            let path = folder.join(&numbered);
            if self.longest > SHORT_NAME_BYTES && too_long(&path) {
                self.longest = SHORT_NAME_BYTES;
                continue;
            }
            *next += 1;
            if self.taken.contains(&numbered.to_lowercase()) || exists(&path) {
                continue;
            }
            let written = match content {
                Content::Bytes(bytes) => crate::files::save_new_file(bytes, &path).await,
                Content::File(copy) => crate::files::save_cached_file(copy, &path).await,
            };
            match written {
                Ok(()) => {
                    // macOS quarantines what the app writes by itself.
                    #[cfg(windows)]
                    crate::new_file::mark_of_the_web(&path);
                    self.taken.insert(numbered.to_lowercase());
                    return Ok(path);
                }
                // Another program took the name meanwhile.
                Err(_) if exists(&path) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// Whether the folder has anything at `path`, a broken link too.
fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Whether the folder takes no name as long as that of `path`.
fn too_long(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::InvalidFilename)
}

/// `name` with `number` before its extension, but for the first, in no more
/// than `longest` bytes.
fn numbered(name: &str, number: u32, longest: usize) -> String {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut end = String::new();
    if number > 1 {
        end = format!(" ({number})");
    }
    if stem.len() < name.len() {
        end = format!("{end}.{extension}");
    }
    let room = longest.saturating_sub(end.len());
    let stem = if stem.len() > room {
        stem[..stem.floor_char_boundary(room)].trim_end()
    } else {
        stem
    };
    format!("{stem}{end}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_name_is_cut_before_its_number_and_extension() {
        let name = format!("{}.eml", "\u{4fe1}".repeat(200));
        for (number, longest, letters, end) in [
            (1, NAME_BYTES, 83, ".eml"),
            (2, NAME_BYTES, 82, " (2).eml"),
            (12, SHORT_NAME_BYTES, 44, " (12).eml"),
        ] {
            let cut = numbered(&name, number, longest);
            assert_eq!(cut, format!("{}{end}", "\u{4fe1}".repeat(letters)));
            assert!(cut.len() <= longest);
        }
        assert_eq!(numbered("Trip.eml", 1, NAME_BYTES), "Trip.eml");
        assert_eq!(numbered("Trip.eml", 2, NAME_BYTES), "Trip (2).eml");
        assert_eq!(numbered("Trip", 2, NAME_BYTES), "Trip (2)");
    }
}
