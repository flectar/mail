//! Desktop credential backend: the operating system's keychain, through
//! `keyring` or [`secret_service`], under a keyring service of each profile's
//! own (see [`profile`]), with the explicit development file fallback used in
//! test and debug builds.

#[cfg(any(test, debug_assertions))]
use super::DevelopmentFileCredentialStore;
use super::{CredentialStore, Slot};
use crate::error::{CoreError, Result};

mod profile;
#[cfg(secret_service)]
mod secret_service;
#[cfg(not(secret_service))]
use keyring::Entry;
#[cfg(secret_service)]
use secret_service::Entry;

/// The keyring service every profile named its secrets under before each got
/// one of its own.
const SHARED_SERVICE: &str = "flectar-mail";

/// The operating system's keychain, under the keyring service of one profile.
#[derive(Debug)]
pub struct SystemCredentialStore {
    service: profile::ProfileService,
    #[cfg(secret_service)]
    prompts: super::prompts::Prompts,
}

impl SystemCredentialStore {
    /// The keychain entries of the profile at `paths`.
    pub fn for_profile(paths: &crate::config::Paths) -> Self {
        Self {
            service: profile::ProfileService::of(paths),
            #[cfg(secret_service)]
            prompts: Default::default(),
        }
    }

    /// Runs `call` with the profile's keyring service for the entry of `slot`.
    /// A prompt the user dismissed comes back only once they need the keyring
    /// again.
    #[cfg(secret_service)]
    fn call<T>(
        &self,
        account_id: i64,
        slot: &Slot,
        storing: bool,
        call: impl FnOnce(&str) -> Result<T>,
    ) -> Result<T> {
        let turn = self.prompts.turn();
        if let Some(dismissed) = turn.dismissed()
            && self.would_prompt(account_id, slot, storing)?
        {
            return Err(dismissed);
        }
        let result = self.service.get().and_then(|service| {
            secret_service::reveal(&service, &entry_user(account_id, slot))?;
            call(&service)
        });
        // The user allowed this entry, but not all the others.
        if let Some(error) = secret_service::denied_others() {
            turn.dismiss(&error);
        }
        if let Err(error) = &result
            && secret_service::left_closed(error)
            && turn.answered()
        {
            turn.dismiss(error);
        }
        result
    }

    /// Whether a call would show a prompt, without showing one.
    #[cfg(secret_service)]
    fn would_prompt(&self, account_id: i64, slot: &Slot, storing: bool) -> Result<bool> {
        if self.service.would_prompt()? {
            return Ok(true);
        }
        let user = entry_user(account_id, slot);
        secret_service::would_prompt(&self.service.get()?, &user, storing).map_err(Into::into)
    }

    #[cfg(not(secret_service))]
    fn call<T>(
        &self,
        _account_id: i64,
        _slot: &Slot,
        _storing: bool,
        call: impl FnOnce(&str) -> Result<T>,
    ) -> Result<T> {
        call(&self.service.get()?)
    }

    /// Whether the default keyring exists and is locked, without prompting the
    /// user to create or unlock it.
    #[cfg(secret_service)]
    pub fn default_keyring_locked() -> Result<bool> {
        secret_service::default_collection_locked().map_err(Into::into)
    }
}

impl From<keyring::Error> for CoreError {
    fn from(error: keyring::Error) -> Self {
        let (cause, fallback) = match &error {
            keyring::Error::PlatformFailure(cause) => (
                cause,
                "the system keyring could not be reached; start or unlock it and try again",
            ),
            keyring::Error::NoStorageAccess(cause) => (
                cause,
                "the system keyring is locked or denied access; unlock it and try again",
            ),
            _ => return CoreError::Keyring(error.to_string()),
        };
        tracing::warn!(%error, "platform credential service is unavailable");
        #[cfg(secret_service)]
        if let Some(reason) = secret_service::unavailable_reason(cause.as_ref()) {
            return CoreError::CredentialStoreUnavailable(reason);
        }
        CoreError::CredentialStoreUnavailable(format!("{fallback} ({cause})"))
    }
}

fn entry_user(account_id: i64, slot: &Slot) -> String {
    format!("{account_id}:{}", slot.key())
}

fn entry(service: &str, account_id: i64, slot: &Slot) -> Result<Entry> {
    Entry::new(service, &entry_user(account_id, slot)).map_err(Into::into)
}

// Windows Credential Manager caps a credential blob at 2560 bytes
// (CRED_MAX_CREDENTIAL_BLOB_SIZE) and the native store encodes secrets as
// UTF-16, so ~1280 code units. Microsoft AAD refresh tokens routinely exceed
// that, and the store then fails with a "secure storage error" that leaves the
// account uncredentialed. Split oversized secrets across sibling entries on
// Windows; other platforms have no such limit and store secrets whole.
#[cfg(target_os = "windows")]
const MAX_SECRET_UTF16: usize = 1024;
#[cfg(not(target_os = "windows"))]
const MAX_SECRET_UTF16: usize = usize::MAX;

// A NUL-prefixed header no real token or password starts with. When present in
// the primary entry it means the value is split across `<slot>:c0..cN` entries.
const CHUNK_MARKER: &str = "\u{0}flectar-mail-chunks:";
const GENERATION_CHUNK_MARKER: &str = "\u{0}flectar-mail-chunks:v2:";

// Chunk sanity cap; MAX_SECRET_UTF16 * this is far beyond any real secret.
const MAX_CHUNKS: usize = 512;

fn chunk_entry(service: &str, account_id: i64, slot: &Slot, index: usize) -> Result<Entry> {
    let user = format!("{account_id}:{}:c{index}", slot.key());
    Entry::new(service, &user).map_err(Into::into)
}

#[cfg(target_os = "windows")]
fn generation_chunk_entry(
    service: &str,
    account_id: i64,
    slot: &Slot,
    generation: u8,
    index: usize,
) -> Result<Entry> {
    let user = format!("{account_id}:{}:g{generation}:c{index}", slot.key());
    Entry::new(service, &user).map_err(Into::into)
}

fn parse_generation_chunk_header(head: &str) -> Result<Option<(u8, usize)>> {
    let Some(header) = head.strip_prefix(GENERATION_CHUNK_MARKER) else {
        return Ok(None);
    };
    let (generation, count) = header
        .split_once(':')
        .ok_or_else(|| CoreError::Other("corrupt keyring chunk header".into()))?;
    let generation: u8 = generation
        .parse()
        .map_err(|_| CoreError::Other("corrupt keyring chunk header".into()))?;
    let count: usize = count
        .parse()
        .map_err(|_| CoreError::Other("corrupt keyring chunk header".into()))?;
    if generation > 1 || count == 0 || count > MAX_CHUNKS {
        return Err(CoreError::Other("corrupt keyring chunk header".into()));
    }
    Ok(Some((generation, count)))
}

/// Split on char boundaries so no chunk exceeds `max_units` UTF-16 code units
/// (what the Windows blob limit counts). Returns a single chunk when it fits.
fn split_utf16_chunks(secret: &str, max_units: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut units = 0usize;
    for ch in secret.chars() {
        let w = ch.len_utf16();
        if units.saturating_add(w) > max_units && !cur.is_empty() {
            chunks.push(std::mem::take(&mut cur));
            units = 0;
        }
        cur.push(ch);
        units += w;
    }
    chunks.push(cur);
    chunks
}

/// Delete `<slot>:c{index}` entries starting at `start`. Chunks are written
/// contiguously, so stop at the first missing index and surface storage errors.
fn delete_chunks_from(service: &str, account_id: i64, slot: &Slot, start: usize) -> Result<()> {
    for index in start..start + MAX_CHUNKS {
        match chunk_entry(service, account_id, slot, index)?.delete_credential() {
            Ok(()) => {}
            Err(keyring::Error::NoEntry) => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn delete_generation_chunks_from(
    service: &str,
    account_id: i64,
    slot: &Slot,
    generation: u8,
    start: usize,
) -> Result<()> {
    for index in start..start + MAX_CHUNKS {
        match generation_chunk_entry(service, account_id, slot, generation, index)?
            .delete_credential()
        {
            Ok(()) => {}
            Err(keyring::Error::NoEntry) => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Explicit test/debug fallback for machines without a Secret Service:
/// FLECTAR_MAIL_CREDENTIALS_INSECURE_FILE=<path> stores secrets as plaintext
/// JSON.
/// Release builds ignore this variable.
#[cfg(any(test, debug_assertions))]
fn insecure_file() -> Option<std::path::PathBuf> {
    std::env::var("FLECTAR_MAIL_CREDENTIALS_INSECURE_FILE")
        .ok()
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
}

/// Keyring calls are blocking (D-Bus on Linux); call from spawn_blocking in async paths.
fn system_store(service: &str, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
    let chunks = split_utf16_chunks(secret, MAX_SECRET_UTF16);
    if chunks.len() > MAX_CHUNKS {
        return Err(CoreError::Keyring(
            "credential exceeds the platform storage limit".into(),
        ));
    }
    if chunks.len() <= 1 {
        // Replacing the primary entry commits the new value before stale
        // Windows chunks are cleaned up.
        let result = entry(service, account_id, &slot)?.set_password(secret);
        #[cfg(target_os = "windows")]
        if result.is_ok() {
            for cleanup in [
                delete_chunks_from(service, account_id, &slot, 0),
                delete_generation_chunks_from(service, account_id, &slot, 0, 0),
                delete_generation_chunks_from(service, account_id, &slot, 1, 0),
            ] {
                if let Err(error) = cleanup {
                    tracing::warn!(slot = %slot.key(), %error, "could not remove stale credential chunks");
                }
            }
        }
        return result.map_err(Into::into);
    }

    #[cfg(target_os = "windows")]
    {
        // Alternate between two chunk generations. The primary header is
        // the commit point, so a crash while writing the inactive
        // generation leaves the previously committed value intact.
        let current_generation = match entry(service, account_id, &slot)?.get_password() {
            Ok(head) => parse_generation_chunk_header(&head)
                .ok()
                .flatten()
                .map(|(generation, _)| generation),
            Err(keyring::Error::NoEntry) => None,
            Err(error) => return Err(error.into()),
        };
        let target_generation = current_generation.map_or(0, |generation| generation ^ 1);
        for (index, part) in chunks.iter().enumerate() {
            generation_chunk_entry(service, account_id, &slot, target_generation, index)?
                .set_password(part)
                .map_err(CoreError::from)?;
        }
        delete_generation_chunks_from(service, account_id, &slot, target_generation, chunks.len())?;
        entry(service, account_id, &slot)?
            .set_password(&format!(
                "{GENERATION_CHUNK_MARKER}{target_generation}:{}",
                chunks.len()
            ))
            .map_err(CoreError::from)?;

        for cleanup in [
            delete_chunks_from(service, account_id, &slot, 0),
            delete_generation_chunks_from(service, account_id, &slot, target_generation ^ 1, 0),
        ] {
            if let Err(error) = cleanup {
                tracing::warn!(slot = %slot.key(), %error, "could not remove stale credential chunks");
            }
        }
        // Other platforms compile a fallback after this block.
        #[allow(clippy::needless_return)]
        return Ok(());
    }

    #[cfg(not(target_os = "windows"))]
    {
        // MAX_SECRET_UTF16 is unlimited on this platform, so this is only
        // a defensive fallback for an impossible oversized branch.
        for (index, part) in chunks.iter().enumerate() {
            chunk_entry(service, account_id, &slot, index)?.set_password(part)?;
        }
        delete_chunks_from(service, account_id, &slot, chunks.len())?;
        entry(service, account_id, &slot)?
            .set_password(&format!("{CHUNK_MARKER}{}", chunks.len()))
            .map_err(Into::into)
    }
}

fn system_load(service: &str, account_id: i64, slot: Slot) -> Result<String> {
    load_current_secret(service, account_id, &slot)?
        .ok_or_else(|| CoreError::Auth("no stored credential".into()))
}

fn load_current_secret(service: &str, account_id: i64, slot: &Slot) -> Result<Option<String>> {
    let head = match entry(service, account_id, slot)?.get_password() {
        Ok(secret) => secret,
        Err(keyring::Error::NoEntry) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if let Some((generation, count)) = parse_generation_chunk_header(&head)? {
        #[cfg(target_os = "windows")]
        {
            let mut out = String::new();
            for index in 0..count {
                match generation_chunk_entry(service, account_id, slot, generation, index)?
                    .get_password()
                {
                    Ok(secret) => out.push_str(&secret),
                    Err(keyring::Error::NoEntry) => {
                        return Err(CoreError::Auth("no stored credential".into()));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            return Ok(Some(out));
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (generation, count);
            return Err(CoreError::Other(
                "Windows keyring chunks cannot be read on this platform".into(),
            ));
        }
    }
    let count = head.strip_prefix(CHUNK_MARKER);
    let Some(count) = count else {
        return Ok(Some(head));
    };
    let count: usize = count
        .parse()
        .map_err(|_| CoreError::Other("corrupt keyring chunk header".into()))?;
    if count == 0 || count > MAX_CHUNKS {
        return Err(CoreError::Other("corrupt keyring chunk header".into()));
    }
    let mut out = String::new();
    for index in 0..count {
        let chunk = chunk_entry(service, account_id, slot, index)?;
        match chunk.get_password() {
            Ok(s) => out.push_str(&s),
            Err(keyring::Error::NoEntry) => {
                return Err(CoreError::Auth("no stored credential".into()));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Some(out))
}

fn system_delete(service: &str, account_id: i64, slot: Slot) -> Result<()> {
    match entry(service, account_id, &slot)?.delete_credential() {
        Ok(()) => {}
        Err(keyring::Error::NoEntry) => {}
        Err(error) => return Err(error.into()),
    }
    #[cfg(target_os = "windows")]
    {
        delete_chunks_from(service, account_id, &slot, 0)?;
        delete_generation_chunks_from(service, account_id, &slot, 0, 0)?;
        delete_generation_chunks_from(service, account_id, &slot, 1, 0)?;
    }
    Ok(())
}

/// The plaintext file [`insecure_file`] names, which takes the keyring's place.
#[cfg(any(test, debug_assertions))]
fn development_file() -> Option<DevelopmentFileCredentialStore> {
    insecure_file().map(DevelopmentFileCredentialStore::new)
}

/// The slots of an account, or of the app itself under account id 0, that
/// `delete_all` deletes. The keyring can't list its entries, so those that
/// are named by an id of their own are noted and deleted by
/// [`crate::removal_notes`].
const WITHOUT_ID: [Slot; 16] = [
    Slot::Password,
    Slot::RefreshToken,
    Slot::AccessToken,
    Slot::OAuthClientId,
    Slot::OAuthClientSecret,
    Slot::OAuthBundle,
    Slot::AiApiKey,
    Slot::AccountCaldavPassword,
    Slot::CarddavPassword,
    Slot::DeviceSync,
    Slot::SyncTrial,
    Slot::DeeplKey,
    Slot::MicrosoftTranslateKey,
    Slot::LibreTranslateKey,
    Slot::ProxyPassword,
    Slot::SmtpPassword,
];

impl CredentialStore for SystemCredentialStore {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
        #[cfg(any(test, debug_assertions))]
        if let Some(file) = development_file() {
            return file.store(account_id, slot, secret);
        }
        self.call(account_id, &slot, true, |service| {
            system_store(service, account_id, slot, secret)
        })
    }

    fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
        #[cfg(any(test, debug_assertions))]
        if let Some(file) = development_file() {
            return file.load(account_id, slot);
        }
        self.call(account_id, &slot, false, |service| {
            system_load(service, account_id, slot)
        })
    }

    fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
        #[cfg(any(test, debug_assertions))]
        if let Some(file) = development_file() {
            return file.delete(account_id, slot);
        }
        self.call(account_id, &slot, false, |service| {
            system_delete(service, account_id, slot)
        })
    }

    fn delete_all(&self, account_id: i64) -> Result<()> {
        #[cfg(any(test, debug_assertions))]
        if let Some(file) = development_file() {
            return file.delete_all(account_id);
        }
        for slot in WITHOUT_ID {
            self.delete(account_id, slot)?;
        }
        Ok(())
    }

    #[cfg(secret_service)]
    fn ask_again(&self) {
        self.prompts.ask_again();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unusable_platform_storage_keeps_the_platform_error() {
        let failure = keyring::Error::PlatformFailure(Box::new(std::io::Error::other("offline")));
        assert_eq!(
            CoreError::from(failure).to_string(),
            "secure credential storage is unavailable: the system keyring could not be reached; \
             start or unlock it and try again (offline)"
        );
        let denied = keyring::Error::NoStorageAccess(Box::new(std::io::Error::other("denied")));
        assert_eq!(
            CoreError::from(denied).to_string(),
            "secure credential storage is unavailable: the system keyring is locked or denied \
             access; unlock it and try again (denied)"
        );
        assert!(matches!(
            CoreError::from(keyring::Error::NoEntry),
            CoreError::Keyring(_)
        ));
    }

    /// Whose a slot is. A new one doesn't compile here until somebody says
    /// so: add it to [`WITHOUT_ID`] too, unless it is `Noted`, and to the
    /// test below.
    #[derive(Debug, PartialEq)]
    enum Of {
        App,
        Account,
        /// The app's or an account's.
        Both,
        /// Named by an id, and deleted by its note.
        Noted,
    }

    fn of(slot: Slot) -> Of {
        match slot {
            Slot::AiApiKey
            | Slot::DeviceSync
            | Slot::SyncTrial
            | Slot::DeeplKey
            | Slot::MicrosoftTranslateKey
            | Slot::LibreTranslateKey => Of::App,
            Slot::ProxyPassword => Of::Both,
            Slot::Password
            | Slot::RefreshToken
            | Slot::AccessToken
            | Slot::OAuthClientId
            | Slot::OAuthClientSecret
            | Slot::OAuthBundle
            | Slot::AccountCaldavPassword
            | Slot::CarddavPassword
            | Slot::SmtpPassword => Of::Account,
            Slot::CaldavPassword(_) | Slot::LinkServicePassword(_) => Of::Noted,
        }
    }

    #[test]
    fn every_slot_without_an_id_is_deleted() {
        let whose = |whose: Of| -> Vec<Slot> {
            WITHOUT_ID
                .into_iter()
                .filter(|slot| of(*slot) == whose)
                .collect()
        };
        assert_eq!(
            whose(Of::App),
            [
                Slot::AiApiKey,
                Slot::DeviceSync,
                Slot::SyncTrial,
                Slot::DeeplKey,
                Slot::MicrosoftTranslateKey,
                Slot::LibreTranslateKey,
            ]
        );
        assert_eq!(whose(Of::Both), [Slot::ProxyPassword]);
        assert_eq!(
            whose(Of::Account),
            [
                Slot::Password,
                Slot::RefreshToken,
                Slot::AccessToken,
                Slot::OAuthClientId,
                Slot::OAuthClientSecret,
                Slot::OAuthBundle,
                Slot::AccountCaldavPassword,
                Slot::CarddavPassword,
                Slot::SmtpPassword,
            ]
        );
        assert!(whose(Of::Noted).is_empty());
    }

    #[test]
    fn short_secret_is_one_chunk() {
        assert_eq!(split_utf16_chunks("abc", 1024), vec!["abc"]);
        assert_eq!(split_utf16_chunks("", 1024), vec![""]);
    }

    #[test]
    fn oversized_secret_splits_and_rejoins() {
        let secret: String = "a".repeat(2500);
        let chunks = split_utf16_chunks(&secret, 1024);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.encode_utf16().count() <= 1024));
        assert_eq!(chunks.concat(), secret);
    }

    #[test]
    fn split_never_breaks_a_surrogate_pair() {
        // '😀' is two UTF-16 code units; a boundary must not land mid-char.
        let secret: String = "😀".repeat(600); // 1200 UTF-16 units
        let chunks = split_utf16_chunks(&secret, 1023); // odd cap, forces a squeeze
        assert!(chunks.iter().all(|c| c.encode_utf16().count() <= 1023));
        assert_eq!(chunks.concat(), secret);
    }

    #[test]
    fn generation_chunk_headers_are_strictly_bounded() {
        assert_eq!(parse_generation_chunk_header("ordinary").unwrap(), None);
        assert_eq!(
            parse_generation_chunk_header(&format!("{GENERATION_CHUNK_MARKER}1:3")).unwrap(),
            Some((1, 3))
        );
        for header in [
            format!("{GENERATION_CHUNK_MARKER}2:3"),
            format!("{GENERATION_CHUNK_MARKER}0:0"),
            format!("{GENERATION_CHUNK_MARKER}0:{}", MAX_CHUNKS + 1),
            format!("{GENERATION_CHUNK_MARKER}broken"),
        ] {
            assert!(parse_generation_chunk_header(&header).is_err());
        }
    }
}
