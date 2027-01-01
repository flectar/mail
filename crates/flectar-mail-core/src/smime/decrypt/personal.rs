//! Prepare an explicit, one-message choice using public certificates only.
//! The private provider is never exposed to the caller of the picker.
use super::{
    DecryptionError::{
        AccountMismatch, Changed, Limit, NotRecipient, OriginalUnavailable, Unavailable,
        Unsupported,
    },
    KeyError, Message, OctetString, Result, decode_recipients, encryption_certificate, parse,
    recipient_key, signer,
};
use crate::db::{Db, repo::sender_identities};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[cfg(all(test, windows))]
mod hosted;
#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Cng,
    Legacy,
}

// Only a request for user interaction is independent of the encrypted
// input at this stage. Never distinguish other private operation errors.
fn windows_key_result(status: i32, written: u32) -> std::result::Result<usize, KeyError> {
    #[cfg(windows)]
    use windows_sys::Win32::Foundation::NTE_SILENT_CONTEXT;
    #[cfg(not(windows))]
    const NTE_SILENT_CONTEXT: i32 = 0x8009_0022u32 as i32;

    match status {
        0 => Ok(written as usize),
        NTE_SILENT_CONTEXT => Err(KeyError::Unavailable),
        _ => Err(KeyError::Failed),
    }
}

/// Details of one matching certificate. The selection is its complete
/// SHA-256 fingerprint, never its position, a display name or an address.
pub struct PersonalCertificate {
    pub address: String,
    pub fingerprint: String,
    pub issuer: String,
    pub serial: String,
    pub not_before: i64,
    pub not_after: i64,
    der: Vec<u8>,
    wrapped: OctetString,
}

/// Drop this when leaving the message. It holds the encrypted content
/// and public certificates, without an open store or any private handles.
pub struct DecryptionRequest {
    db: Db,
    owner: Owner,
    message: Message,
    choices: Vec<PersonalCertificate>,
}

// SQLite row numbers can be reused after deletion. Also compare the
// account's sign-in address and the original's Message-ID when present.
#[derive(Clone, PartialEq, Eq)]
struct Owner {
    row: i64,
    account_id: i64,
    login: String,
    message_id: Option<String>,
}

struct Scope {
    owner: Owner,
    addresses: HashSet<String>,
}

// rfc822Name carries the ASCII form of an international domain (RFC 5280
// §7.5). The certificate parser accepts only ASCII mailbox names.
fn address_key(address: &str) -> Option<String> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    if local.is_empty() || local == "*" || !local.is_ascii() {
        return None;
    }
    let domain = idna::domain_to_ascii(domain).ok()?;
    (!domain.is_empty()).then(|| format!("{}@{domain}", local.to_ascii_lowercase()))
}

async fn scope(db: &Db, row: i64) -> Result<Scope> {
    db.read(move |conn| {
        let tx = conn.transaction()?;
        let (owner, size) = tx.query_row(
            "SELECT a.id, a.email, m.message_id, m.size FROM messages m
             JOIN accounts a ON m.account_id = a.id
             WHERE m.id = ?1 AND m.is_draft = 0 AND a.email IS NOT NULL",
            [row],
            |r| {
                Ok((
                    Owner {
                        row,
                        account_id: r.get(0)?,
                        login: r.get(1)?,
                        message_id: r.get(2)?,
                    },
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        )?;
        // Avoid fetching a known oversized message. Always enforce the
        // actual byte limit again when the original arrives.
        if size.is_some_and(|n| n > crate::smime::MAX_MESSAGE as i64) {
            return Ok(None);
        }
        let mut addresses = HashSet::from_iter(address_key(&owner.login));
        for identity in sender_identities::list(&tx, owner.account_id)? {
            // An outgoing server's delivery status says nothing about
            // mail received at an address the person has approved.
            if identity.is_selectable() {
                addresses.extend(address_key(&identity.email));
            }
        }
        tx.commit()?;
        Ok(Some(Scope { owner, addresses }))
    })
    .await
    .map_err(|_| OriginalUnavailable)?
    .ok_or(Limit)
}

#[cfg(windows)]
impl crate::Core {
    /// Only on a request to open this message. Fetch its original once and
    /// offer matching certificates even if their validity period has ended.
    pub async fn prepare_smime_decryption(&self, message_id: i64) -> Result<DecryptionRequest> {
        let account = scope(&self.db, message_id).await?;
        let raw = self
            .message_original(message_id)
            .await
            .map_err(|_| OriginalUnavailable)?;
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || prepare(db, account, &raw, windows::visit))
            .await
            .map_err(|_| Unavailable)?
    }
}

fn prepare(
    db: Db,
    account: Scope,
    raw: &[u8],
    visit: impl FnOnce(&mut dyn FnMut(&[u8], Provider) -> Result<()>) -> Result<()>,
) -> Result<DecryptionRequest> {
    let message = parse(raw)?;
    let recipients = decode_recipients(message.recipients.value())?;
    if recipients.is_empty() {
        return Err(NotRecipient);
    }
    let mut choices: Vec<PersonalCertificate> = Vec::new();
    let mut missing = NotRecipient;
    visit(&mut |der, provider| {
        // Unrelated certificates in a personal store can have arbitrary
        // purposes and algorithms. One such entry must not hide another.
        let Ok((cert, len)) = encryption_certificate(der) else {
            return Ok(());
        };
        let Ok((addresses, _)) = signer::addresses(&cert) else {
            return Ok(());
        };
        let wrapped = recipient_key(&recipients, &cert, len);
        let Some(address) = addresses
            .into_iter()
            .find(|email| account.addresses.contains(&email.to_ascii_lowercase()))
        else {
            if wrapped.is_ok() && missing == NotRecipient {
                missing = AccountMismatch;
            }
            return Ok(());
        };
        let wrapped = match wrapped {
            Ok(_) if provider == Provider::Legacy => {
                missing = Unsupported;
                return Ok(());
            }
            Ok(key) => key,
            Err(NotRecipient) => return Ok(()),
            Err(error) => {
                missing = error;
                return Ok(());
            }
        };
        let fingerprint = format!("{:X}", Sha256::digest(der));
        if choices.iter().any(|c| c.fingerprint == fingerprint) {
            return Ok(());
        }
        if choices.len() == 64 {
            return Err(Limit);
        }
        let tbs = cert.tbs_certificate();
        let validity = tbs.validity();
        choices.push(PersonalCertificate {
            address,
            fingerprint,
            issuer: crate::mime::without_bidi_controls(&tbs.issuer().to_string())
                .chars()
                .filter(|c| !c.is_control())
                .collect(),
            serial: tbs.serial_number().to_string(),
            not_before: validity.not_before.to_unix_duration().as_secs() as i64,
            not_after: validity.not_after.to_unix_duration().as_secs() as i64,
            der: der.to_vec(),
            wrapped,
        });
        Ok(())
    })?;
    if choices.is_empty() {
        return Err(missing);
    }
    choices.sort_unstable_by(|a, b| {
        b.not_after
            .cmp(&a.not_after)
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    Ok(DecryptionRequest {
        db,
        owner: account.owner,
        message,
        choices,
    })
}

async fn recheck(db: &Db, owner: &Owner, address: &str) -> Result<()> {
    let current = scope(db, owner.row).await.map_err(|_| Changed)?;
    if *owner != current.owner || !current.addresses.contains(&address.to_ascii_lowercase()) {
        return Err(Changed);
    }
    Ok(())
}

#[cfg(windows)]
static KEY_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

impl DecryptionRequest {
    pub fn certificates(&self) -> &[PersonalCertificate] {
        &self.choices
    }

    async fn select(self, fingerprint: &str) -> Result<(Message, PersonalCertificate)> {
        let selected = self
            .choices
            .into_iter()
            .find(|c| c.fingerprint == fingerprint)
            .ok_or(Unavailable)?;
        recheck(&self.db, &self.owner, &selected.address).await?;
        Ok((self.message, selected))
    }

    /// Consume the request only after the user chose this certificate.
    /// No default selection and no retry with a different key.
    #[cfg(windows)]
    pub async fn open(self, fingerprint: &str) -> Result<super::Decrypted> {
        self.open_with(fingerprint, std::future::ready).await
    }

    /// Build a value for the reader, without displaying it. The message or
    /// its account may disappear while an inner signature is being checked.
    /// Drop the result if it no longer belongs to the requesting account.
    #[cfg(windows)]
    pub async fn open_with<T, F: Future<Output = T>>(
        self,
        fingerprint: &str,
        read: impl FnOnce(super::Decrypted) -> F,
    ) -> Result<T> {
        let permit = KEY_SLOT
            .try_acquire()
            .map_err(|_| super::DecryptionError::Busy)?;
        let (db, owner) = (self.db.clone(), self.owner.clone());
        let (message, selected) = self.select(fingerprint).await?;
        let address = selected.address;
        let opened = tokio::task::spawn_blocking(move || {
            // A card can outlive the window's timeout. Keep the permit
            // with the native operation until the provider returns.
            let _permit = permit;
            super::open(
                message,
                &selected.wrapped,
                &windows::Installed(&selected.der),
            )
        })
        .await
        .map_err(|_| super::DecryptionError::Failed)??;
        let value = read(opened).await;
        recheck(&db, &owner, &address).await?;
        Ok(value)
    }
}

#[cfg(test)]
mod tests;
