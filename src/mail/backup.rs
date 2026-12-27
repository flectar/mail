//! The account backup file, shared by storage settings and the import dialog.

use super::{AccountConfig, CoreMailSource, PortableAccountConfig};
use chrono::Utc;
use flectar_mail_core::accounts::backup as account_backup;

const MAX_ACCOUNT_BACKUP_BYTES: u64 = 1024 * 1024;

impl CoreMailSource {
    pub async fn account_backup(&self) -> Result<account_backup::Contents, String> {
        self.core
            .account_backup()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn import_account_backup(
        &self,
        restore: account_backup::Restore,
    ) -> Result<usize, String> {
        self.core
            .import_account_backup(restore)
            .await
            .map_err(|error| error.to_string())
    }
}

fn check_backup_size(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > MAX_ACCOUNT_BACKUP_BYTES {
        return Err("backup is larger than the 1 MB safety limit".into());
    }
    Ok(())
}

pub(crate) fn account_backup_bytes(
    configs: &[AccountConfig],
    preferences: serde_json::Value,
    composer: account_backup::Composer,
) -> Result<Vec<u8>, String> {
    if configs.is_empty() {
        return Err("no accounts to back up".into());
    }
    if configs.len() > flectar_mail_core::migration::MAX_IMPORTED_ACCOUNTS {
        return Err("backup contains more than 100 accounts".into());
    }
    let accounts = configs
        .iter()
        .map(PortableAccountConfig::from)
        .collect::<Vec<_>>();
    let backup = serde_json::json!({
        "format": account_backup::FORMAT,
        "version": account_backup::VERSION,
        "createdAt": Utc::now().to_rfc3339(),
        "includesCredentials": false,
        "accounts": accounts,
        "preferences": preferences,
        "composer": composer,
    });
    let bytes = serde_json::to_vec_pretty(&backup).map_err(|error| error.to_string())?;
    // Refuse to save a file this version could not restore.
    AccountBackup::parse(&bytes)?;
    Ok(bytes)
}

/// Keep the same parsed data through review and restore, even if the
/// original file changes while the dialog is open.
pub(crate) struct AccountBackup {
    pub restore: account_backup::Restore,
    pub backup: serde_json::Value,
}

impl AccountBackup {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        check_backup_size(bytes)?;
        let mut backup: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|error| format!("invalid JSON: {error}"))?;
        if backup.get("format").and_then(|value| value.as_str()) != Some(account_backup::FORMAT) {
            return Err("this is not a Flectar Mail account backup".into());
        }
        let Some(version) = backup.get("version").and_then(|value| value.as_u64()) else {
            return Err("this backup version is not supported".into());
        };
        if backup
            .get("includesCredentials")
            .and_then(|value| value.as_bool())
            == Some(true)
        {
            return Err("backups containing credentials are not accepted".into());
        }
        let configs = account_backup::parse_accounts(
            version,
            backup
                .get_mut("accounts")
                .map(serde_json::Value::take)
                .ok_or_else(|| "backup has no accounts list".to_owned())?,
        )?;
        if configs.len() > flectar_mail_core::migration::MAX_IMPORTED_ACCOUNTS {
            return Err("backup contains more than 100 accounts".into());
        }
        let composer = match backup.get_mut("composer") {
            Some(data) => serde_json::from_value(data.take())
                .map_err(|_| "invalid composer data in backup".to_owned())?,
            None => account_backup::Composer::default(),
        };
        let restore =
            account_backup::Restore::new(configs, composer).map_err(|error| error.to_string())?;
        Ok(Self { restore, backup })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::config::Paths;

    #[tokio::test]
    async fn backup_file_carries_templates_and_respects_the_read_limit() {
        let dir = tempfile::tempdir().unwrap();
        let core = flectar_mail_core::Core::start_mail_ui(Paths::for_tests(dir.path()))
            .await
            .unwrap();
        let configs = account_backup::parse_accounts(
            1,
            serde_json::json!([{
                "email":"me@example.test", "username":"me", "provider":"imap",
                "authKind":"password", "imapHost":"imap.example.test", "imapPort":993,
                "smtpHost":"smtp.example.test", "smtpPort":587
            }]),
        )
        .unwrap();
        core.import_account_configs(configs).await.unwrap();
        let template = core
            .save_snippet(None, "Hello".into(), None, None, "Hi".into())
            .await
            .unwrap();
        let encode = |contents: account_backup::Contents| {
            account_backup_bytes(&contents.configs, serde_json::json!({}), contents.composer)
        };
        let bytes = encode(core.account_backup().await.unwrap()).unwrap();
        let file: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(file["includesCredentials"], false);
        assert_eq!(file["composer"]["templates"][0]["bodyText"], "Hi");
        let parsed = AccountBackup::parse(&bytes).unwrap();
        assert_eq!(parsed.restore.accounts()[0].email, "me@example.test");

        core.save_snippet(
            Some(template.id),
            "Hello".into(),
            None,
            None,
            "x".repeat(MAX_ACCOUNT_BACKUP_BYTES as usize),
        )
        .await
        .unwrap();
        assert!(encode(core.account_backup().await.unwrap()).is_err());
    }
}
