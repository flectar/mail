//! Current-user CNG identities. Listing is read-only and uses provider
//! metadata only. Reopen for the exact certificate at the private operation.

use super::{Provider, signer};
use der::Decode;
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{CRYPT_E_NOT_FOUND, ERROR_NO_MORE_FILES, GetLastError},
        Security::Cryptography::*,
    },
    core::w,
};
use x509_cert::ext::pkix::ExtendedKeyUsage;

pub(super) static KEY_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Clone, Copy)]
pub(super) enum Purpose {
    Open,
    Sign,
}

pub(super) enum StoreError {
    Unavailable,
    Limit,
}

struct Store {
    handle: HCERTSTORE,
    current: *const CERT_CONTEXT,
    remaining: usize,
}

impl Store {
    fn open(purpose: Purpose) -> Result<Self, StoreError> {
        // SAFETY: MY is a static, terminated UTF-16 store name.
        let handle = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                CERT_SYSTEM_STORE_CURRENT_USER
                    | CERT_STORE_OPEN_EXISTING_FLAG
                    | match purpose {
                        Purpose::Open => CERT_STORE_ENUM_ARCHIVED_FLAG,
                        Purpose::Sign => 0,
                    }
                    | CERT_STORE_READONLY_FLAG,
                w!("MY").cast(),
            )
        };
        if handle.is_null() {
            return Err(StoreError::Unavailable);
        }
        Ok(Self {
            handle,
            current: null(),
            remaining: 4096,
        })
    }

    fn next(&mut self) -> Result<Option<(&CERT_CONTEXT, &[u8])>, StoreError> {
        loop {
            // SAFETY: enumeration takes ownership of the previous context
            // even on failure. Only the returned context remains ours.
            self.current = unsafe { CertEnumCertificatesInStore(self.handle, self.current) };
            if self.current.is_null() {
                // SAFETY: read immediately on the same thread.
                let code = unsafe { GetLastError() };
                return if code == CRYPT_E_NOT_FOUND as u32 || code == ERROR_NO_MORE_FILES {
                    Ok(None)
                } else {
                    Err(StoreError::Unavailable)
                };
            }
            self.remaining = self.remaining.checked_sub(1).ok_or(StoreError::Limit)?;
            // SAFETY: this live context owns the encoded bytes until the
            // next advance or drop. The borrow prevents both.
            let cert = unsafe { &*self.current };
            if cert.pbCertEncoded.is_null() || !(1..=64 * 1024).contains(&cert.cbCertEncoded) {
                continue;
            }
            // SAFETY: the length in the context is in bytes.
            let der = unsafe {
                std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize)
            };
            return Ok(Some((cert, der)));
        }
    }

    // Missing or unreadable metadata disqualifies just this certificate.
    fn provider(cert: &CERT_CONTEXT, purpose: Purpose) -> Option<Provider> {
        if matches!(purpose, Purpose::Sign) && !store_permits_mail(cert) {
            return None;
        }
        let mut size = 0;
        // SAFETY: only query the size of the stored provider information.
        // Never request a key handle or try to repair a missing association.
        if unsafe {
            CertGetCertificateContextProperty(
                cert,
                CERT_KEY_PROV_INFO_PROP_ID,
                null_mut(),
                &mut size,
            )
        } == 0
        {
            return None;
        }
        let unit = size_of::<CRYPT_KEY_PROV_INFO>();
        if !(unit..=64 * 1024).contains(&(size as usize)) {
            return None;
        }
        let mut info = vec![CRYPT_KEY_PROV_INFO::default(); (size as usize).div_ceil(unit)];
        // SAFETY: the buffer is aligned and includes room for trailing data.
        // Only inspect the fixed header. No provider pointers escape.
        if unsafe {
            CertGetCertificateContextProperty(
                cert,
                CERT_KEY_PROV_INFO_PROP_ID,
                info.as_mut_ptr().cast(),
                &mut size,
            )
        } == 0
            || (size as usize) < unit
            || info[0].dwFlags & CRYPT_MACHINE_KEYSET != 0
        {
            return None;
        }
        Some(if info[0].dwProvType == 0 {
            Provider::Cng
        } else {
            Provider::Legacy
        })
    }
}

// Windows can further restrict a certificate in the personal store.
// The signed extension is checked separately. Neither copying the DER
// nor evaluating the chain from those bytes preserves this property.
fn store_permits_mail(cert: &CERT_CONTEXT) -> bool {
    let mut size = 0;
    // SAFETY: query this live context for the encoded usage property.
    unsafe {
        if CertGetCertificateContextProperty(cert, CERT_ENHKEY_USAGE_PROP_ID, null_mut(), &mut size)
            == 0
        {
            return GetLastError() == CRYPT_E_NOT_FOUND as u32;
        }
    }
    if !(1..=64 * 1024).contains(&size) {
        return false;
    }
    let mut der = vec![0; size as usize];
    // SAFETY: the buffer holds exactly the requested number of bytes.
    if unsafe {
        CertGetCertificateContextProperty(
            cert,
            CERT_ENHKEY_USAGE_PROP_ID,
            der.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return false;
    }
    der.truncate(size as usize);
    ExtendedKeyUsage::from_der(&der).is_ok_and(|usage| signer::permits_mail(&usage))
}

impl Drop for Store {
    fn drop(&mut self) {
        // SAFETY: an early return leaves one enumeration context to free.
        unsafe {
            if !self.current.is_null() {
                CertFreeCertificateContext(self.current);
            }
            CertCloseStore(self.handle, 0);
        }
    }
}

pub(super) fn visit<E: From<StoreError>>(
    purpose: Purpose,
    mut visitor: impl FnMut(&[u8], Provider) -> Result<(), E>,
) -> Result<(), E> {
    let mut store = Store::open(purpose)?;
    while let Some((cert, der)) = store.next()? {
        if let Some(provider) = Store::provider(cert, purpose) {
            visitor(der, provider)?;
        }
    }
    Ok(())
}

pub(super) fn with_key<T>(
    purpose: Purpose,
    selected: &[u8],
    operation: impl FnOnce(NCRYPT_KEY_HANDLE) -> T,
) -> Option<T> {
    let mut store = Store::open(purpose).ok()?;
    while let Some((cert, der)) = store.next().ok()? {
        if der == selected && Store::provider(cert, purpose) == Some(Provider::Cng) {
            let key = acquire(cert)?;
            return Some(operation(key.0));
        }
    }
    None
}

struct Key(NCRYPT_KEY_HANDLE);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: exactly one caller-owned CNG handle, released on every outcome.
        unsafe { NCryptFreeObject(self.0) };
    }
}

fn acquire(cert: &CERT_CONTEXT) -> Option<Key> {
    let mut key = 0;
    let mut spec = 0;
    let mut owned = 0;
    // SAFETY: the enumeration context remains live throughout. No cache:
    // Windows skips the public-key comparison for cached handles.
    let acquired = unsafe {
        CryptAcquireCertificatePrivateKey(
            cert,
            CRYPT_ACQUIRE_ONLY_NCRYPT_KEY_FLAG
                | CRYPT_ACQUIRE_SILENT_FLAG
                | CRYPT_ACQUIRE_COMPARE_KEY_FLAG
                | CRYPT_ACQUIRE_NO_HEALING,
            null(),
            &mut key,
            &mut spec,
            &mut owned,
        )
    };
    if acquired == 0 || owned == 0 {
        return None;
    }
    if spec != CERT_NCRYPT_KEY_SPEC {
        // SAFETY: release a caller-owned legacy handle without using it.
        unsafe { CryptReleaseContext(key, 0) };
        return None;
    }
    Some(Key(key))
}
