//! Decrypt with the selected personal certificate, including archived ones.
use super::super::{DecryptionError, DecryptionIdentity, KeyError, Result};
use super::{Provider, windows_key_result};
use crate::smime::windows::{self, Purpose, StoreError};
use windows_sys::Win32::Security::Cryptography::*;

impl From<StoreError> for DecryptionError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Limit => Self::Limit,
            StoreError::Unavailable => Self::Unavailable,
        }
    }
}

pub(super) fn visit(visitor: &mut dyn FnMut(&[u8], Provider) -> Result<()>) -> Result<()> {
    windows::visit(Purpose::Open, visitor)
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
        windows::with_key(Purpose::Open, self.0, |key| {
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
            windows_key_result(status, count)
        })
        .ok_or(KeyError::Unavailable)?
    }
}
