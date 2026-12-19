//! Plaintext credential storage for isolated development containers and tests.

use super::{CredentialStore, Slot};
use crate::error::{CoreError, Result};

const MAX_INSECURE_CREDENTIAL_FILE_BYTES: u64 = 1024 * 1024;

/// Plaintext credential storage for isolated development containers. It is
/// compiled only for tests and debug builds and must never be used for a
/// distributable application.
#[derive(Debug, Clone)]
pub struct DevelopmentFileCredentialStore {
    path: std::path::PathBuf,
}

impl DevelopmentFileCredentialStore {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file of the profile at `paths`, beside its databases. Not
    /// [`Paths::keyring_file`](crate::config::Paths::keyring_file), which
    /// names the profile's keychain service on desktops.
    pub fn for_profile(paths: &crate::config::Paths) -> Self {
        Self::new(paths.data_dir.join("credentials-v1.json"))
    }

    /// Where the secrets are kept.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

static INSECURE_FILE_LOCK: once_cell::sync::Lazy<std::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(()));

fn file_map(path: &std::path::Path) -> Result<std::collections::HashMap<String, String>> {
    use std::io::Read;

    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_INSECURE_CREDENTIAL_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INSECURE_CREDENTIAL_FILE_BYTES {
        return Err(CoreError::Other(
            "insecure credential file exceeds its 1 MiB safety limit".into(),
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| CoreError::Other(format!("invalid insecure credential file: {error}")))
}

fn file_save(
    path: &std::path::Path,
    map: &std::collections::HashMap<String, String>,
) -> Result<()> {
    use std::io::Write;

    let bytes = serde_json::to_vec(map)?;
    if bytes.len() as u64 > MAX_INSECURE_CREDENTIAL_FILE_BYTES {
        return Err(CoreError::Other(
            "insecure credential file exceeds its 1 MiB safety limit".into(),
        ));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&bytes)?;
    temporary.as_file_mut().sync_all()?;
    temporary
        .persist(path)
        .map_err(|error| CoreError::Io(error.error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn slot_key(account_id: i64, slot: &Slot) -> String {
    format!("{account_id}:{}", slot.key())
}

impl CredentialStore for DevelopmentFileCredentialStore {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
        let _guard = INSECURE_FILE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = file_map(&self.path)?;
        map.insert(slot_key(account_id, &slot), secret.to_string());
        file_save(&self.path, &map)
    }

    fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
        let _guard = INSECURE_FILE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        file_map(&self.path)?
            .remove(&slot_key(account_id, &slot))
            .ok_or_else(|| CoreError::Auth("no stored credential".into()))
    }

    fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
        let _guard = INSECURE_FILE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = file_map(&self.path)?;
        map.remove(&slot_key(account_id, &slot));
        file_save(&self.path, &map)
    }

    fn delete_all(&self, account_id: i64) -> Result<()> {
        let _guard = INSECURE_FILE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = file_map(&self.path)?;
        map.retain(|key, _| !key.starts_with(&format!("{account_id}:")));
        file_save(&self.path, &map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insecure_file_is_bounded_strict_and_atomically_replaceable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("credentials.json");
        std::fs::write(&path, b"not json").unwrap();
        assert!(file_map(&path).is_err());

        let first = std::collections::HashMap::from([("1:password".into(), "first".into())]);
        file_save(&path, &first).unwrap();
        assert_eq!(file_map(&path).unwrap(), first);

        let second = std::collections::HashMap::from([("2:password".into(), "second".into())]);
        file_save(&path, &second).unwrap();
        assert_eq!(file_map(&path).unwrap(), second);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn development_file_store_round_trips_and_deletes_one_account() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("credentials.json");
        let store = DevelopmentFileCredentialStore::new(&path);
        store.store(7, Slot::RefreshToken, "refresh-token").unwrap();
        store.store(8, Slot::Password, "other-account").unwrap();
        assert_eq!(store.load(7, Slot::RefreshToken).unwrap(), "refresh-token");

        store.delete_all(7).unwrap();
        assert!(store.load(7, Slot::RefreshToken).is_err());
        assert_eq!(store.load(8, Slot::Password).unwrap(), "other-account");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
