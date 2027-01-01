//! Use only a personal CNG key already registered for the current user.
//! Discovery reads public certificates and provider metadata. Acquisition
//! and the one private operation both prohibit interactive prompts.

use super::super::{DecryptionError, DecryptionIdentity, KeyError, Result};
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{
            CRYPT_E_NOT_FOUND, ERROR_NO_MORE_FILES, GetLastError, NTE_BAD_KEYSET,
            NTE_BAD_PUBLIC_KEY, NTE_DEVICE_NOT_FOUND, NTE_DEVICE_NOT_READY, NTE_NO_KEY,
            NTE_SILENT_CONTEXT, SCARD_W_REMOVED_CARD,
        },
        Security::Cryptography::*,
    },
    core::w,
};

struct Store {
    handle: HCERTSTORE,
    current: *const CERT_CONTEXT,
    remaining: usize,
}

impl Store {
    fn open() -> Result<Self> {
        // SAFETY: MY is a static, terminated UTF-16 store name.
        let handle = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                CERT_SYSTEM_STORE_CURRENT_USER
                    | CERT_STORE_OPEN_EXISTING_FLAG
                    | CERT_STORE_READONLY_FLAG,
                w!("MY").cast(),
            )
        };
        if handle.is_null() {
            return Err(DecryptionError::Unavailable);
        }
        Ok(Self {
            handle,
            current: null(),
            remaining: 4096,
        })
    }

    fn next(&mut self) -> Result<Option<(&CERT_CONTEXT, &[u8])>> {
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
                    Err(DecryptionError::Unavailable)
                };
            }
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(DecryptionError::Limit)?;
            // SAFETY: this live context owns the encoded bytes until the
            // next advance or drop. The borrow prevents both.
            let cert = unsafe { &*self.current };
            if cert.pbCertEncoded.is_null()
                || !(1..=64 * 1024).contains(&cert.cbCertEncoded)
                || !Self::user_key(cert)?
            {
                continue;
            }
            // SAFETY: the length in the context is in bytes.
            let der = unsafe {
                std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize)
            };
            return Ok(Some((cert, der)));
        }
    }

    fn user_key(cert: &CERT_CONTEXT) -> Result<bool> {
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
            // SAFETY: read immediately after failure.
            return if unsafe { GetLastError() } == CRYPT_E_NOT_FOUND as u32 {
                Ok(false)
            } else {
                Err(DecryptionError::Unavailable)
            };
        }
        let unit = size_of::<CRYPT_KEY_PROV_INFO>();
        if !(unit..=64 * 1024).contains(&(size as usize)) {
            return Err(DecryptionError::Limit);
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
        {
            return Err(DecryptionError::Unavailable);
        }
        Ok(info[0].dwProvType == 0 && info[0].dwFlags & CRYPT_MACHINE_KEYSET == 0)
    }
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

pub(super) fn visit(visitor: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
    let mut store = Store::open()?;
    while let Some((_, der)) = store.next()? {
        visitor(der)?;
    }
    Ok(())
}

pub(super) struct Installed<'a>(pub(super) &'a [u8]);

impl DecryptionIdentity for Installed<'_> {
    fn certificate_der(&self) -> &[u8] {
        self.0
    }

    fn unwrap_oaep_sha256(
        &self,
        wrapped: &[u8],
        output: &mut [u8],
    ) -> std::result::Result<usize, KeyError> {
        // Reopen after the choice. A renewal with the same address or
        // identifier cannot substitute for the selected certificate.
        let mut store = Store::open().map_err(|_| KeyError::Unavailable)?;
        while let Some((cert, der)) = store.next().map_err(|_| KeyError::Unavailable)? {
            if der == self.0 {
                return unwrap(cert, wrapped, output);
            }
        }
        Err(KeyError::Unavailable)
    }
}

fn unwrap(
    cert: &CERT_CONTEXT,
    wrapped: &[u8],
    output: &mut [u8],
) -> std::result::Result<usize, KeyError> {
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
    if acquired == 0 {
        // SAFETY: this is the acquisition result, before submission of
        // any ciphertext. Unknown failures get no separate diagnostic.
        return Err(match unsafe { GetLastError() } as i32 {
            CRYPT_E_NOT_FOUND | NTE_BAD_KEYSET | NTE_NO_KEY | NTE_BAD_PUBLIC_KEY
            | NTE_SILENT_CONTEXT | NTE_DEVICE_NOT_FOUND | NTE_DEVICE_NOT_READY
            | SCARD_W_REMOVED_CARD => KeyError::Unavailable,
            _ => KeyError::Failed,
        });
    }
    if owned == 0 {
        return Err(KeyError::Unavailable);
    }
    if spec != CERT_NCRYPT_KEY_SPEC {
        // SAFETY: release a caller-owned legacy handle without using it.
        unsafe { CryptReleaseContext(key, 0) };
        return Err(KeyError::Unavailable);
    }
    let padding = BCRYPT_OAEP_PADDING_INFO {
        pszAlgId: BCRYPT_SHA256_ALGORITHM,
        ..Default::default()
    };
    let mut count = 0;
    // SAFETY: both slices have the checked RSA modulus length. No pointer
    // outlives the call. The output is the core's zeroizing buffer.
    let status = unsafe {
        NCryptDecrypt(
            key,
            wrapped.as_ptr(),
            wrapped.len() as u32,
            std::ptr::from_ref(&padding).cast(),
            output.as_mut_ptr(),
            output.len() as u32,
            &mut count,
            NCRYPT_PAD_OAEP_FLAG | NCRYPT_SILENT_FLAG,
        )
    };
    // SAFETY: exactly one caller-owned CNG handle, released on either outcome.
    unsafe { NCryptFreeObject(key) };
    if status != 0 {
        return Err(KeyError::Failed);
    }
    Ok(count as usize)
}
