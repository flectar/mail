//! Composer data in account backups. Account addresses and the choices on
//! each signature take the place of account, signature and sync IDs.

use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{
    Account, AccountConfig, PortableAccountConfig, SenderIdentitySource, Settings, Signature,
    Snippet,
};
use crate::sender_identities::{
    MAX_IDENTITIES, ManualIdentityPolicy, checked_copies, manual_identity_fields,
    manual_identity_policy_for,
};
use crate::{Core, signatures};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// One consistent read of the data the host selects preferences from. Only
/// the portable fields of the accounts and settings go into the file.
pub struct Contents {
    pub configs: Vec<AccountConfig>,
    pub settings: Settings,
    pub composer: Composer,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Composer {
    #[serde(default)]
    by_account: BTreeMap<String, AccountComposer>,
    #[serde(default)]
    templates: Vec<Template>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountComposer {
    #[serde(default)]
    signatures: Vec<BackupSignature>,
    #[serde(default)]
    manual_senders: Vec<ManualSender>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManualSender {
    email: String,
    display_name: Option<String>,
    reply_to_email: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSignature {
    pub name: String,
    pub html: String,
    #[serde(default)]
    pub for_new_mail: bool,
    #[serde(default)]
    pub for_replies: bool,
    // Only the person reviewing the signature can approve it.
    #[serde(skip)]
    approved: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Template {
    name: String,
    shortcut: Option<String>,
    subject: Option<String>,
    body_text: String,
}

impl From<Snippet> for Template {
    fn from(snippet: Snippet) -> Self {
        Self {
            name: snippet.name,
            shortcut: snippet.shortcut,
            subject: snippet.subject,
            body_text: snippet.body_text,
        }
    }
}

/// Counts only new items, never duplicates. A full account can still
/// receive the rest of the backup.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub accounts: usize,
    pub signatures: usize,
    pub senders: usize,
    pub templates: usize,
    pub skipped_signatures: usize,
    pub skipped_senders: usize,
}

/// The user approves automatic signatures and copies after inspection.
/// Templates are available for manual insertion as soon as the file is restored.
pub struct Restore {
    pub(crate) configs: Vec<PortableAccountConfig>,
    pub(crate) composer: Composer,
    pub(crate) approved_copies: HashSet<usize>,
}

impl Restore {
    pub fn new(mut configs: Vec<PortableAccountConfig>, mut composer: Composer) -> Result<Self> {
        for config in &mut configs {
            crate::validate_portable_account(config)?;
            let settings = &mut config.settings;
            settings.copies = checked_copies(std::mem::take(&mut settings.copies))?;
            if settings.identity_copies.len() > MAX_IDENTITIES {
                return Err(CoreError::Other(
                    "too many senders with automatic copies".into(),
                ));
            }
            // Use the same keys as AccountSettings::copies_for, so the
            // list shown for a sender is the one the composer will use.
            for (sender, copies) in std::mem::take(&mut settings.identity_copies) {
                let (sender, _, _) = manual_identity_fields(sender, None, None)?;
                let copies = checked_copies(copies)?;
                if !copies.is_empty()
                    && settings
                        .identity_copies
                        .insert(sender.to_lowercase(), copies)
                        .is_some()
                {
                    return Err(CoreError::Other(
                        "duplicate sender with automatic copies".into(),
                    ));
                }
            }
        }
        composer.prepare(&configs)?;
        Ok(Self {
            configs,
            composer,
            approved_copies: HashSet::new(),
        })
    }

    /// The indexes refer to the checked, immutable account list.
    pub fn approve_copies(&mut self, selected: HashSet<usize>) {
        self.approved_copies = selected;
    }

    pub fn accounts(&self) -> &[PortableAccountConfig] {
        &self.configs
    }

    /// The same order is used when applying the user's choices.
    pub fn signature_defaults(&self) -> impl Iterator<Item = (&str, &BackupSignature)> {
        self.composer
            .by_account
            .iter()
            .flat_map(|(email, account)| {
                account
                    .signatures
                    .iter()
                    .filter(|s| s.for_new_mail || s.for_replies)
                    .map(move |s| (email.as_str(), s))
            })
    }

    pub fn approve_signature_defaults(&mut self, selected: &HashSet<usize>) {
        for (index, signature) in self
            .composer
            .by_account
            .values_mut()
            .flat_map(|account| &mut account.signatures)
            .filter(|s| s.for_new_mail || s.for_replies)
            .enumerate()
        {
            signature.approved = selected.contains(&index);
        }
    }
}

impl Core {
    pub async fn account_backup(&self) -> Result<Contents> {
        self.db
            .read(|conn| {
                let tx = conn.transaction()?;
                let configs = repo::accounts::list_configs(&tx)?;
                let settings = repo::settings::get(&tx)?;
                let composer = Composer::read(&tx, &configs, &settings)?;
                tx.commit()?;
                Ok(Contents {
                    configs,
                    settings,
                    composer,
                })
            })
            .await
    }
}

impl Composer {
    fn read(conn: &Connection, configs: &[AccountConfig], settings: &Settings) -> Result<Self> {
        let mut by_account = BTreeMap::new();
        for config in configs {
            let defaults = settings.signature_defaults.get(&config.id.to_string());
            let signatures = settings
                .signature_list
                .iter()
                .filter(|s| s.account_id == config.id)
                .map(|s| BackupSignature {
                    name: s.name.clone(),
                    html: s.html.clone(),
                    for_new_mail: defaults.and_then(|d| d.new_id.as_ref()) == Some(&s.id),
                    for_replies: defaults.and_then(|d| d.reply_id.as_ref()) == Some(&s.id),
                    approved: false,
                })
                .collect::<Vec<_>>();
            let manual_senders = repo::sender_identities::list(conn, config.id)?
                .into_iter()
                .filter(|s| s.source == SenderIdentitySource::Manual)
                .map(|s| ManualSender {
                    email: s.email,
                    display_name: s.display_name,
                    reply_to_email: s.reply_to_email,
                })
                .collect::<Vec<_>>();
            if !signatures.is_empty() || !manual_senders.is_empty() {
                by_account.insert(
                    config.email.clone(),
                    AccountComposer {
                        signatures,
                        manual_senders,
                    },
                );
            }
        }
        let templates = repo::snippets::list(conn)?
            .into_iter()
            .map(Template::from)
            .collect();
        Ok(Self {
            by_account,
            templates,
        })
    }

    /// Check the whole file before opening the write transaction. In
    /// particular a file cannot name an unrelated account on this device.
    fn prepare(&mut self, configs: &[PortableAccountConfig]) -> Result<()> {
        let mut accounts = configs
            .iter()
            .map(|config| config.email.trim().to_ascii_lowercase())
            .collect::<HashSet<_>>();
        for (email, data) in &mut self.by_account {
            if !accounts.remove(&email.trim().to_ascii_lowercase()) {
                return Err(CoreError::Other(
                    "invalid or duplicate composer account in backup".into(),
                ));
            }
            data.prepare(email)?;
        }
        if self.templates.len() > 1000 {
            return Err(CoreError::Other(
                "a backup can contain at most 1,000 email templates".into(),
            ));
        }
        for template in &mut self.templates {
            template.prepare().map_err(|error| {
                let name = template.name.chars().take(80).collect::<String>();
                CoreError::Other(format!("Email template “{name}”: {error}"))
            })?;
        }
        Ok(())
    }

    pub(crate) fn merge(self, conn: &Connection, added: &HashSet<i64>) -> Result<Report> {
        let mut report = Report {
            accounts: added.len(),
            ..Report::default()
        };
        if !self.by_account.is_empty() {
            let mut settings = repo::settings::get(conn)?;
            for (email, data) in self.by_account {
                let account = repo::accounts::find_by_mailbox(conn, &email)?
                    .ok_or_else(|| CoreError::NotFound("composer account".into()))?;
                for signature in data.signatures {
                    signature.merge(
                        &mut settings,
                        account.id,
                        added.contains(&account.id),
                        &mut report,
                    );
                }
                merge_senders(conn, &account, &data.manual_senders, &mut report)?;
            }
            repo::settings::set(conn, &settings)?;
        }
        if !self.templates.is_empty() {
            merge_templates(conn, &self.templates, &mut report)?;
        }
        Ok(report)
    }
}

impl AccountComposer {
    fn prepare(&mut self, email: &str) -> Result<()> {
        if self.signatures.len() > signatures::MAX_SIGNATURES_PER_ACCOUNT
            || self.signatures.iter().filter(|s| s.for_new_mail).count() > 1
            || self.signatures.iter().filter(|s| s.for_replies).count() > 1
        {
            return Err(CoreError::Other(format!(
                "Account {email}: invalid signature list in backup"
            )));
        }
        for signature in &mut self.signatures {
            (signature.name, signature.html) = signatures::checked_signature(
                &signature.name,
                &signature.html,
                signatures::MAX_STORED_SIGNATURE_BYTES,
            )
            .map_err(|error| {
                let name = signature.name.chars().take(80).collect::<String>();
                CoreError::Other(format!("Signature “{name}” of {email}: {error}"))
            })?;
        }
        if self.manual_senders.len() >= MAX_IDENTITIES {
            return Err(CoreError::Other(format!(
                "Account {email}: too many sender addresses in backup"
            )));
        }
        for sender in &mut self.manual_senders {
            (sender.email, sender.display_name, sender.reply_to_email) = manual_identity_fields(
                std::mem::take(&mut sender.email),
                sender.display_name.take(),
                sender.reply_to_email.take(),
            )
            .map_err(|_| {
                CoreError::Other(format!("Account {email}: invalid sender address in backup"))
            })?;
        }
        Ok(())
    }
}

/// A backup cannot authorize a From address or redirect replies. The
/// address stays pending until saved in Settings, where the normal checks
/// apply, including JMAP's grant for the domain.
fn merge_senders(
    conn: &Connection,
    account: &Account,
    senders: &[ManualSender],
    report: &mut Report,
) -> Result<()> {
    if senders.is_empty()
        || manual_identity_policy_for(account.mail_protocol) == ManualIdentityPolicy::Never
    {
        return Ok(());
    }
    let mut known = repo::sender_identities::list(conn, account.id)?
        .into_iter()
        .map(|identity| identity.email.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    known.insert(account.email.to_ascii_lowercase());
    for sender in senders {
        if !known.insert(sender.email.to_ascii_lowercase()) {
            continue;
        }
        if known.len() > MAX_IDENTITIES {
            report.skipped_senders += 1;
            continue;
        }
        report.senders += 1;
        repo::sender_identities::insert_pending_manual(
            conn,
            account.id,
            &sender.email,
            sender.display_name.as_deref(),
            sender.reply_to_email.as_deref(),
        )?;
    }
    Ok(())
}

impl BackupSignature {
    fn merge(
        self,
        settings: &mut Settings,
        account_id: i64,
        new_account: bool,
        report: &mut Report,
    ) {
        let existing = settings
            .signature_list
            .iter()
            .filter(|s| s.account_id == account_id);
        let id = if let Some(twin) = existing.clone().find(|s| {
            s.name == self.name
                && (s.html == self.html || signatures::sanitize_html(&s.html) == self.html)
        }) {
            twin.id.clone()
        } else {
            if existing.count() >= signatures::MAX_SIGNATURES_PER_ACCOUNT {
                report.skipped_signatures += 1;
                return;
            }
            report.signatures += 1;
            let id = signatures::new_id();
            settings.signature_list.push(Signature {
                id: id.clone(),
                account_id,
                name: self.name,
                html: self.html,
            });
            id
        };
        // Never start appending a file's text to an existing account's
        // outgoing mail, even when its current choice is no signature.
        if new_account && self.approved && (self.for_new_mail || self.for_replies) {
            let defaults = settings
                .signature_defaults
                .entry(account_id.to_string())
                .or_default();
            if self.for_new_mail {
                defaults.new_id.get_or_insert_with(|| id.clone());
            }
            if self.for_replies {
                defaults.reply_id.get_or_insert(id);
            }
        }
    }
}

impl Template {
    fn prepare(&mut self) -> Result<()> {
        self.name = self.name.trim().to_owned();
        self.subject = self
            .subject
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.shortcut = self
            .shortcut
            .as_deref()
            .map(|s| s.trim().trim_start_matches('/').trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if self.name.is_empty() || self.name.chars().count() > 256 {
            return Err(CoreError::Other("use a name of 1–256 characters".into()));
        }
        if (self.subject.is_none() && self.body_text.trim().is_empty())
            || self
                .subject
                .as_deref()
                .is_some_and(|s| s.contains(['\r', '\n', '\0']))
        {
            return Err(CoreError::Other("invalid email template in backup".into()));
        }
        Ok(())
    }
}

fn merge_templates(conn: &Connection, templates: &[Template], report: &mut Report) -> Result<()> {
    // Match the same fields as device sync's adopt_template_twin. A
    // shortcut can change or already belong to a different local template.
    let local = repo::snippets::list(conn)?;
    let mut known = local
        .iter()
        .map(|t| (&t.name, &t.subject, &t.body_text))
        .collect::<HashSet<_>>();
    let mut shortcuts = local
        .iter()
        .filter_map(|t| t.shortcut.as_deref())
        .collect::<HashSet<_>>();
    for template in templates {
        if !known.insert((&template.name, &template.subject, &template.body_text)) {
            continue;
        }
        let shortcut = template
            .shortcut
            .as_deref()
            .filter(|s| shortcuts.insert(*s));
        report.templates += 1;
        repo::snippets::save(
            conn,
            None,
            &template.name,
            shortcut,
            template.subject.as_deref(),
            &template.body_text,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_layout_can_grow_during_cleaning_and_still_match_its_older_copy() {
        let mut html = "<table><tbody><tr><td>Work</td></tr></tbody></table>".to_owned();
        html.push_str(&"x".repeat(signatures::MAX_SIGNATURE_BYTES - html.len()));
        let (_, cleaned) =
            signatures::checked_signature("Work", &html, signatures::MAX_SIGNATURE_BYTES).unwrap();
        assert!(cleaned.len() > signatures::MAX_SIGNATURE_BYTES);
        let mut data = AccountComposer::default();
        data.signatures.push(BackupSignature {
            name: "Work".into(),
            html: cleaned,
            for_new_mail: false,
            for_replies: false,
            approved: false,
        });
        data.prepare("me@example.test").unwrap();
        let mut settings = Settings::default();
        settings.signature_list.push(Signature {
            id: "original".into(),
            account_id: 1,
            name: "Work".into(),
            html,
        });
        let mut report = Report::default();
        data.signatures
            .pop()
            .unwrap()
            .merge(&mut settings, 1, false, &mut report);
        assert_eq!(report.signatures, 0);
        assert_eq!(settings.signature_list.len(), 1);
    }
}
