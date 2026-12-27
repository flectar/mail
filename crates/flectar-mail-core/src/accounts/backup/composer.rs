//! Composer data in account backups. Account addresses and the choices on
//! each signature take the place of account, signature and sync IDs.

use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::{
    Account, AccountConfig, PortableAccountConfig, SenderIdentitySource, Settings, Signature,
    Snippet,
};
use crate::sender_identities::{
    MAX_IDENTITIES, ManualIdentityPolicy, manual_identity_fields, manual_identity_policy_for,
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

/// A checked import. The host can inspect the sanitized signatures and
/// approve individual defaults, but the file cannot grant that approval.
pub struct Restore {
    pub(crate) configs: Vec<PortableAccountConfig>,
    pub(crate) composer: Composer,
}

impl Restore {
    pub fn new(configs: Vec<PortableAccountConfig>, mut composer: Composer) -> Result<Self> {
        for config in &configs {
            crate::validate_portable_account(config)?;
        }
        composer.prepare(&configs)?;
        Ok(Self { configs, composer })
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
            data.prepare()?;
        }
        for template in &mut self.templates {
            template.prepare()?;
        }
        Ok(())
    }

    pub(crate) fn merge(self, conn: &Connection, added: &HashSet<i64>) -> Result<()> {
        if !self.by_account.is_empty() {
            let mut settings = repo::settings::get(conn)?;
            for (email, data) in self.by_account {
                let account = repo::accounts::find_by_mailbox(conn, &email)?
                    .ok_or_else(|| CoreError::NotFound("composer account".into()))?;
                for signature in data.signatures {
                    signature.merge(&mut settings, account.id, added.contains(&account.id))?;
                }
                merge_senders(conn, &account, &data.manual_senders)?;
            }
            repo::settings::set(conn, &settings)?;
        }
        if !self.templates.is_empty() {
            merge_templates(conn, &self.templates)?;
        }
        Ok(())
    }
}

impl AccountComposer {
    fn prepare(&mut self) -> Result<()> {
        if self.signatures.len() > signatures::MAX_SIGNATURES_PER_ACCOUNT
            || self.signatures.iter().filter(|s| s.for_new_mail).count() > 1
            || self.signatures.iter().filter(|s| s.for_replies).count() > 1
        {
            return Err(CoreError::Other("invalid signature list in backup".into()));
        }
        for signature in &mut self.signatures {
            (signature.name, signature.html) =
                signatures::checked_signature(&signature.name, &signature.html)?;
        }
        if self.manual_senders.len() >= MAX_IDENTITIES {
            return Err(CoreError::Other(
                "too many sender addresses in backup".into(),
            ));
        }
        for sender in &mut self.manual_senders {
            (sender.email, sender.display_name, sender.reply_to_email) = manual_identity_fields(
                std::mem::take(&mut sender.email),
                sender.display_name.take(),
                sender.reply_to_email.take(),
            )
            .map_err(|_| CoreError::Other("invalid sender address in backup".into()))?;
        }
        Ok(())
    }
}

/// A backup cannot authorize a From address or redirect replies. The
/// address stays pending until saved in Settings, where the normal checks
/// apply, including JMAP's grant for the domain.
fn merge_senders(conn: &Connection, account: &Account, senders: &[ManualSender]) -> Result<()> {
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
            return Err(CoreError::Other(
                "too many sender addresses for this account".into(),
            ));
        }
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
    fn merge(self, settings: &mut Settings, account_id: i64, new_account: bool) -> Result<()> {
        let existing = settings
            .signature_list
            .iter()
            .filter(|s| s.account_id == account_id);
        let id = if let Some(twin) = existing
            .clone()
            .find(|s| s.name == self.name && s.html == self.html)
        {
            twin.id.clone()
        } else {
            if existing.count() >= signatures::MAX_SIGNATURES_PER_ACCOUNT {
                return Err(CoreError::Other(
                    "An account can have up to 20 signatures".into(),
                ));
            }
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
        Ok(())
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
        if self.name.is_empty()
            || (self.subject.is_none() && self.body_text.trim().is_empty())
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

fn merge_templates(conn: &Connection, templates: &[Template]) -> Result<()> {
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
