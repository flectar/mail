//! Prepare an explicit, one-message choice using public certificates only.
//! The private provider is never exposed to the caller of the picker.
use super::{
    DecryptionError::{Limit, NotRecipient, Unavailable},
    Message, OctetString, Result, decode_recipients, encryption_certificate, envelope, parse,
    recipient_key, signer,
};
use crate::{
    db::{Db, repo::sender_identities},
    models::{SenderDeliveryStatus, SenderIdentitySource},
};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[cfg(all(test, windows))]
mod hosted;
#[cfg(windows)]
mod windows;

/// Details of one matching certificate. The selection is its complete
/// SHA-256 fingerprint, never its position, a display name or an address.
pub struct PersonalCertificate {
    pub address: String,
    pub fingerprint: String,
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
#[derive(PartialEq, Eq)]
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
        let mut addresses = HashSet::from([owner.login.to_ascii_lowercase()]);
        for identity in sender_identities::list(&tx, owner.account_id)? {
            if identity.is_selectable()
                && identity.delivery_status != SenderDeliveryStatus::Rejected
                && (identity.source == SenderIdentitySource::Provider
                    || identity.delivery_status == SenderDeliveryStatus::Confirmed)
            {
                addresses.insert(identity.email.to_ascii_lowercase());
            }
        }
        tx.commit()?;
        Ok(Some(Scope { owner, addresses }))
    })
    .await
    .map_err(|_| Unavailable)?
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
            .map_err(|_| Unavailable)?;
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
    visit: impl FnOnce(&mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>,
) -> Result<DecryptionRequest> {
    let message = parse(&envelope::ciphertext(raw)?)?;
    let recipients = decode_recipients(message.recipients.value())?;
    if recipients.is_empty() {
        return Err(NotRecipient);
    }
    let mut choices: Vec<PersonalCertificate> = Vec::new();
    let mut missing = NotRecipient;
    visit(&mut |der| {
        // Unrelated certificates in a personal store can have arbitrary
        // purposes and algorithms. One such entry must not hide another.
        let Ok((cert, len)) = encryption_certificate(der) else {
            return Ok(());
        };
        let Ok((addresses, _)) = signer::addresses(&cert) else {
            return Ok(());
        };
        let Some(address) = addresses
            .into_iter()
            .find(|email| account.addresses.contains(&email.to_ascii_lowercase()))
        else {
            return Ok(());
        };
        let wrapped = match recipient_key(&recipients, &cert, len) {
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
        let validity = cert.tbs_certificate().validity();
        choices.push(PersonalCertificate {
            address,
            fingerprint,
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
    choices.sort_unstable_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
    Ok(DecryptionRequest {
        db,
        owner: account.owner,
        message,
        choices,
    })
}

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
        let current = scope(&self.db, self.owner.row).await?;
        if self.owner != current.owner
            || !current
                .addresses
                .contains(&selected.address.to_ascii_lowercase())
        {
            return Err(Unavailable);
        }
        Ok((self.message, selected))
    }

    /// Consume the request only after the user chose this certificate.
    /// No default selection and no retry with a different key.
    #[cfg(windows)]
    pub async fn open(self, fingerprint: &str) -> Result<super::Decrypted> {
        let (message, selected) = self.select(fingerprint).await?;
        tokio::task::spawn_blocking(move || {
            super::open(
                message,
                &selected.wrapped,
                &windows::Installed(&selected.der),
            )
        })
        .await
        .map_err(|_| super::DecryptionError::Failed)?
    }
}

#[cfg(test)]
mod tests;
