//! The account backup file, shared by storage settings and the import dialog.

use super::{AccountConfig, CoreMailSource, PortableAccountConfig};
use crate::data_controller::{
    PortableMailProfile, portable_account_colors, portable_mail_profiles,
};
use chrono::Utc;
use flectar_mail_core::accounts::backup as account_backup;
use flectar_mail_core::migration::{MAX_IMPORTED_ACCOUNTS, MAX_SOURCE_BYTES, SourceError};
use std::collections::{HashMap, HashSet};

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
    ) -> Result<account_backup::Report, String> {
        self.core
            .import_account_backup(restore)
            .await
            .map_err(|error| error.to_string())
    }
}

// Signatures can include pictures. Use the same limit as the file picker
// so any file we export can also pass the bounded read on import.
fn check_backup_size(bytes: u64) -> Result<(), String> {
    if bytes > MAX_SOURCE_BYTES {
        return Err(format!(
            "{}. Reduce the size of signature pictures or email templates.",
            SourceError::TooLarge
        ));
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
    if configs.len() > MAX_IMPORTED_ACCOUNTS {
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
    pub preferences: Option<serde_json::Value>,
    pub imported_emails: HashSet<String>,
    pub profiles: Option<Vec<PortableMailProfile>>,
    pub colors: Option<HashMap<String, String>>,
}

impl AccountBackup {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        check_backup_size(bytes.len() as u64)?;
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
        if configs.len() > MAX_IMPORTED_ACCOUNTS {
            return Err("backup contains more than 100 accounts".into());
        }
        let composer = match backup.get_mut("composer") {
            Some(data) => serde_json::from_value(data.take())
                .map_err(|_| "invalid composer data in backup".to_owned())?,
            None => account_backup::Composer::default(),
        };
        let restore =
            account_backup::Restore::new(configs, composer).map_err(|error| error.to_string())?;
        let imported_emails = restore
            .accounts()
            .iter()
            .map(|config| config.email.trim().to_ascii_lowercase())
            .collect::<HashSet<_>>();
        let profiles = portable_mail_profiles(&backup, &imported_emails)?;
        let colors = portable_account_colors(&backup, &imported_emails)?;
        let preferences = backup.get_mut("preferences").map(serde_json::Value::take);
        Ok(Self {
            restore,
            imported_emails,
            profiles,
            colors,
            preferences,
        })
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
        let account_id = core.list_accounts().await.unwrap()[0].id;
        // A handful of legal picture signatures already exceed 1 MiB.
        let picture = format!(
            "<img src=\"data:image/png;base64,{}\">",
            "AAAA".repeat(56 * 1024)
        );
        for n in 0..5 {
            core.save_signature(flectar_mail_core::models::Signature {
                id: String::new(),
                account_id,
                name: format!("Logo {n}"),
                html: picture.clone(),
            })
            .await
            .unwrap();
        }
        core.save_snippet(None, "Hello".into(), None, None, "Hi".into())
            .await
            .unwrap();
        let encode = |contents: account_backup::Contents| {
            account_backup_bytes(&contents.configs, serde_json::json!({}), contents.composer)
        };
        let bytes = encode(core.account_backup().await.unwrap()).unwrap();
        assert!(bytes.len() > 1024 * 1024);
        let file: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(file["includesCredentials"], false);
        assert_eq!(file["composer"]["templates"][0]["bodyText"], "Hi");
        let parsed = AccountBackup::parse(&bytes).unwrap();
        assert_eq!(parsed.restore.accounts()[0].email, "me@example.test");
        for invalid in [
            serde_json::json!({"mailProfiles":[{"name":"","color":"#abcd00"}]}),
            serde_json::json!({"accountColors":{"me@example.test":"invalid"}}),
        ] {
            let contents = core.account_backup().await.unwrap();
            assert!(account_backup_bytes(&contents.configs, invalid, contents.composer).is_err());
        }

        let other_dir = tempfile::tempdir().unwrap();
        let other = flectar_mail_core::Core::start_mail_ui(Paths::for_tests(other_dir.path()))
            .await
            .unwrap();
        let report = other.import_account_backup(parsed.restore).await.unwrap();
        assert_eq!(report.signatures, 5);
        assert_eq!(report.templates, 1);
        let settings = other.get_settings().await.unwrap();
        assert_eq!(settings.signature_list.len(), 5);
        assert!(
            settings
                .signature_list
                .iter()
                .all(|s| s.html.contains("data:image/png;base64,"))
        );
    }

    #[test]
    fn backup_size_matches_the_file_picker_limit() {
        assert!(check_backup_size(MAX_SOURCE_BYTES).is_ok());
        let error = check_backup_size(MAX_SOURCE_BYTES + 1).unwrap_err();
        assert!(error.contains("16 MB") && error.contains("signature pictures"));
    }
}
