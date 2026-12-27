//! The computer's Kerberos through SSPI's Negotiate package, with the
//! credentials of the person signed in to Windows. NTLM is left out of the
//! package list with `!ntlm`, as Microsoft documents for
//! SEC_WINNT_AUTH_IDENTITY_EX and as curl does, so Negotiate signs in with
//! Kerberos or not at all.

use super::{Failure, Handshake};
use std::ptr;
use windows_sys::Win32::Foundation::{
    SEC_E_CONTEXT_EXPIRED, SEC_E_KDC_UNABLE_TO_REFER, SEC_E_LOGON_DENIED,
    SEC_E_NO_AUTHENTICATING_AUTHORITY, SEC_E_NO_CREDENTIALS, SEC_E_OK, SEC_E_TARGET_UNKNOWN,
    SEC_I_COMPLETE_AND_CONTINUE, SEC_I_COMPLETE_NEEDED, SEC_I_CONTINUE_NEEDED,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    AcquireCredentialsHandleW, CompleteAuthToken, DeleteSecurityContext, FreeContextBuffer,
    FreeCredentialsHandle, GetUserNameExW, ISC_REQ_ALLOCATE_MEMORY, ISC_REQ_MUTUAL_AUTH,
    ISC_REQ_REPLAY_DETECT, ISC_RET_MUTUAL_AUTH, InitializeSecurityContextW, NameUserPrincipal,
    SEC_CHANNEL_BINDINGS, SEC_WINNT_AUTH_IDENTITY_EXW, SEC_WINNT_AUTH_IDENTITY_VERSION,
    SECBUFFER_CHANNEL_BINDINGS, SECBUFFER_TOKEN, SECBUFFER_VERSION, SECPKG_CRED_OUTBOUND,
    SECURITY_NATIVE_DREP, SecBuffer, SecBufferDesc,
};
use windows_sys::Win32::Security::Credentials::SecHandle;

/// SEC_WINNT_AUTH_IDENTITY_UNICODE (sspi.h): the identity's strings are
/// UTF-16.
const SEC_WINNT_AUTH_IDENTITY_UNICODE: u32 = 2;

/// The services asked for: mutual authentication, which MS-SPNG 3.3.3
/// has a client ask for, and replay detection. Never delegation.
const REQUESTED: u32 = ISC_REQ_MUTUAL_AUTH | ISC_REQ_REPLAY_DETECT | ISC_REQ_ALLOCATE_MEMORY;

pub(super) fn account() -> Option<String> {
    signed_in_as()
}

pub(super) fn holds(principal: &str) -> bool {
    signed_in_as().is_some_and(|account| same_principal(&account, principal))
}

pub(super) fn begin(
    principal: &str,
    host: &str,
    application_data: Option<&[u8]>,
) -> Result<Box<dyn Handshake>, Failure> {
    // Windows signs in as the person signed in to it, so a sign-in for
    // anyone else isn't there.
    if !holds(principal) {
        return Err(Failure::NoTicket);
    }
    let credential = acquire()?;
    Ok(Box::new(Negotiate {
        credential,
        context: None,
        target: wide(&format!("HTTP/{host}")),
        bindings: application_data.map(channel_bindings),
        complete: false,
        attributes: 0,
    }))
}

/// The user principal name of the person signed in to Windows, as
/// `ana@example.com`, when it's a domain account.
fn signed_in_as() -> Option<String> {
    let mut length = 0_u32;
    // SAFETY: a null buffer asks for the length only.
    unsafe { GetUserNameExW(NameUserPrincipal, ptr::null_mut(), &mut length) };
    if length == 0 {
        return None;
    }
    let mut name = vec![0_u16; length as usize + 1];
    let mut length = u32::try_from(name.len()).ok()?;
    // SAFETY: `name` holds `length` characters.
    if !unsafe { GetUserNameExW(NameUserPrincipal, name.as_mut_ptr(), &mut length) } {
        return None;
    }
    name.truncate(length as usize);
    String::from_utf16(&name)
        .ok()
        .filter(|name| !name.is_empty())
}

/// Whether two user principal names are the same, which Windows matches
/// without regard to case.
fn same_principal(left: &str, right: &str) -> bool {
    left.trim().to_lowercase() == right.trim().to_lowercase()
}

/// `text` as a NUL-terminated UTF-16 string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The credentials of the person signed in to Windows, for Negotiate
/// without NTLM. An identity with no user, domain or password stands for
/// theirs.
fn acquire() -> Result<Credential, Failure> {
    let package = wide("Negotiate");
    let mut packages: Vec<u16> = "!ntlm".encode_utf16().collect();
    let identity = SEC_WINNT_AUTH_IDENTITY_EXW {
        Version: SEC_WINNT_AUTH_IDENTITY_VERSION,
        Length: size_of::<SEC_WINNT_AUTH_IDENTITY_EXW>() as u32,
        User: ptr::null_mut(),
        UserLength: 0,
        Domain: ptr::null_mut(),
        DomainLength: 0,
        Password: ptr::null_mut(),
        PasswordLength: 0,
        Flags: SEC_WINNT_AUTH_IDENTITY_UNICODE,
        PackageList: packages.as_mut_ptr(),
        PackageListLength: packages.len() as u32,
    };
    let mut handle = SecHandle::default();
    let mut expiry = 0_i64;
    // SAFETY: the strings and the identity outlive the call, and the
    // handle is freed by Credential's drop.
    let status = unsafe {
        AcquireCredentialsHandleW(
            ptr::null(),
            package.as_ptr(),
            SECPKG_CRED_OUTBOUND,
            ptr::null(),
            ptr::from_ref(&identity).cast(),
            None,
            ptr::null(),
            &mut handle,
            &mut expiry,
        )
    };
    if status != SEC_E_OK {
        return Err(classify(status));
    }
    Ok(Credential(handle))
}

/// A credentials handle, freed when dropped.
struct Credential(SecHandle);

impl Drop for Credential {
    fn drop(&mut self) {
        // SAFETY: the handle came from AcquireCredentialsHandleW and is
        // freed once.
        unsafe { FreeCredentialsHandle(&self.0) };
    }
}

/// SEC_CHANNEL_BINDINGS with `application_data` after it, as SSPI takes
/// channel bindings: no addresses, and the data at the header's end.
fn channel_bindings(application_data: &[u8]) -> Vec<u8> {
    let header = size_of::<SEC_CHANNEL_BINDINGS>();
    let fields = [
        0, // dwInitiatorAddrType
        0, // cbInitiatorLength
        0, // dwInitiatorOffset
        0, // dwAcceptorAddrType
        0, // cbAcceptorLength
        0, // dwAcceptorOffset
        application_data.len() as u32,
        header as u32,
    ];
    let mut bindings: Vec<u8> = fields
        .iter()
        .flat_map(|field| field.to_ne_bytes())
        .collect();
    debug_assert_eq!(bindings.len(), header);
    bindings.extend_from_slice(application_data);
    bindings
}

/// A Negotiate handshake.
struct Negotiate {
    credential: Credential,
    context: Option<SecHandle>,
    /// The service principal name, `HTTP/host`, NUL-terminated.
    target: Vec<u16>,
    bindings: Option<Vec<u8>>,
    complete: bool,
    /// What the context gave (ISC_RET_*).
    attributes: u32,
}

// SAFETY: SSPI handles belong to no thread; the handshake is used by one
// thread at a time.
unsafe impl Send for Negotiate {}

impl Handshake for Negotiate {
    fn step(&mut self, token: Option<&[u8]>) -> Result<Option<Vec<u8>>, Failure> {
        let mut inputs = Vec::with_capacity(2);
        if let Some(token) = token {
            inputs.push(SecBuffer {
                cbBuffer: u32::try_from(token.len())
                    .map_err(|_| Failure::Other("the server's token is too long".into()))?,
                BufferType: SECBUFFER_TOKEN,
                pvBuffer: token.as_ptr().cast_mut().cast(),
            });
        }
        if let Some(bindings) = &self.bindings {
            inputs.push(SecBuffer {
                cbBuffer: bindings.len() as u32,
                BufferType: SECBUFFER_CHANNEL_BINDINGS,
                pvBuffer: bindings.as_ptr().cast_mut().cast(),
            });
        }
        let input = SecBufferDesc {
            ulVersion: SECBUFFER_VERSION,
            cBuffers: inputs.len() as u32,
            pBuffers: inputs.as_mut_ptr(),
        };
        let mut output_buffer = SecBuffer {
            cbBuffer: 0,
            BufferType: SECBUFFER_TOKEN,
            pvBuffer: ptr::null_mut(),
        };
        let mut output = SecBufferDesc {
            ulVersion: SECBUFFER_VERSION,
            cBuffers: 1,
            pBuffers: &mut output_buffer,
        };
        let mut context = self.context.unwrap_or_default();
        let mut attributes = 0;
        let mut expiry = 0_i64;
        // SAFETY: every buffer outlives the call; SSPI allocates the
        // output token, which is freed below.
        let mut status = unsafe {
            InitializeSecurityContextW(
                &self.credential.0,
                self.context.as_ref().map_or(ptr::null(), ptr::from_ref),
                self.target.as_ptr(),
                REQUESTED,
                0,
                SECURITY_NATIVE_DREP,
                if inputs.is_empty() {
                    ptr::null()
                } else {
                    ptr::from_ref(&input)
                },
                0,
                &mut context,
                &mut output,
                &mut attributes,
                &mut expiry,
            )
        };
        if matches!(
            status,
            SEC_E_OK | SEC_I_CONTINUE_NEEDED | SEC_I_COMPLETE_NEEDED | SEC_I_COMPLETE_AND_CONTINUE
        ) {
            self.context = Some(context);
        }
        if matches!(status, SEC_I_COMPLETE_NEEDED | SEC_I_COMPLETE_AND_CONTINUE) {
            // SAFETY: the context and the output token are valid.
            let completed = unsafe { CompleteAuthToken(&context, &output) };
            if completed != SEC_E_OK {
                status = completed;
            } else if status == SEC_I_COMPLETE_NEEDED {
                status = SEC_E_OK;
            } else {
                status = SEC_I_CONTINUE_NEEDED;
            }
        }
        let token = if output_buffer.pvBuffer.is_null() {
            Vec::new()
        } else {
            // SAFETY: SSPI filled `cbBuffer` bytes, freed once here.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    output_buffer.pvBuffer.cast::<u8>(),
                    output_buffer.cbBuffer as usize,
                )
            }
            .to_vec();
            // SAFETY: as above.
            unsafe { FreeContextBuffer(output_buffer.pvBuffer) };
            bytes
        };
        match status {
            SEC_E_OK => {
                self.complete = true;
                self.attributes = attributes;
            }
            SEC_I_CONTINUE_NEEDED => {}
            status => return Err(classify(status)),
        }
        Ok((!token.is_empty()).then_some(token))
    }

    fn proven(&self) -> bool {
        self.complete && self.attributes & ISC_RET_MUTUAL_AUTH != 0
    }
}

impl Drop for Negotiate {
    fn drop(&mut self) {
        if let Some(context) = &self.context {
            // SAFETY: the context came from InitializeSecurityContextW and
            // is deleted once.
            unsafe { DeleteSecurityContext(context) };
        }
    }
}

/// What an SSPI status says about the sign-in.
fn classify(status: i32) -> Failure {
    match status {
        SEC_E_NO_CREDENTIALS => Failure::NoTicket,
        SEC_E_LOGON_DENIED | SEC_E_CONTEXT_EXPIRED => Failure::Expired,
        SEC_E_NO_AUTHENTICATING_AUTHORITY => Failure::Unreachable,
        SEC_E_TARGET_UNKNOWN | SEC_E_KDC_UNABLE_TO_REFER => Failure::UnknownServer,
        status => Failure::Other(format!("SSPI error {:#010x}", status as u32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bindings_follow_their_header() {
        let bindings = channel_bindings(b"tls-server-end-point:hash");
        assert_eq!(bindings.len(), 32 + 25);
        assert_eq!(&bindings[24..28], &25_u32.to_ne_bytes());
        assert_eq!(&bindings[28..32], &32_u32.to_ne_bytes());
        assert!(bindings[..24].iter().all(|byte| *byte == 0));
        assert_eq!(&bindings[32..], b"tls-server-end-point:hash");
    }

    #[test]
    fn principal_names_match_without_regard_to_case() {
        assert!(same_principal("Ana@Example.COM", "ana@example.com"));
        assert!(!same_principal("ana@example.com", "bob@example.com"));
    }
}
