//! The computer's Kerberos through GSS-API (RFC 2743, RFC 2744): Apple's
//! GSS.framework on macOS and MIT Kerberos's libgssapi_krb5 on Linux,
//! loaded when it's there, as Firefox and Chromium load them. It reads the
//! default ticket cache, whether KCM, KEYRING or FILE, as `klist` does.
//!
//! The messages are SPNEGO's (RFC 4178), as HTTP's Negotiate wants (RFC
//! 4559), with Kerberos the only mechanism SPNEGO may pick: MIT Kerberos
//! offers no other, as curl restricts it, and a handshake that picked
//! another is stopped before it sends anything of it, which covers
//! GSS.framework, which has no way to restrict the offer.
//!
//! MIT Kerberos's SPNEGO hides the Kerberos error behind a number of its
//! own, so a ticket for the server is first asked for through Kerberos
//! itself, whose errors say what went wrong. SPNEGO then finds the ticket
//! in the cache.

use super::{Failure, Handshake};
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

/// The library, as Firefox and Chromium name it.
#[cfg(target_os = "macos")]
const LIBRARY: &std::ffi::CStr = c"/System/Library/Frameworks/GSS.framework/GSS";
#[cfg(not(target_os = "macos"))]
const LIBRARY: &std::ffi::CStr = c"libgssapi_krb5.so.2";

// Status codes (RFC 2744 3.9.1) and flags (3.14).
const GSS_S_CONTINUE_NEEDED: u32 = 1;
const ROUTINE_ERROR_MASK: u32 = 0xff << 16;
const CALLING_ERROR_MASK: u32 = 0xff << 24;
const GSS_S_NO_CRED: u32 = 7 << 16;
const GSS_S_CREDENTIALS_EXPIRED: u32 = 11 << 16;
const GSS_C_GSS_CODE: c_int = 1;
const GSS_C_MECH_CODE: c_int = 2;
const GSS_C_INITIATE: c_int = 1;
const GSS_C_INDEFINITE: u32 = u32::MAX;
const GSS_C_MUTUAL_FLAG: u32 = 2;
const GSS_C_REPLAY_FLAG: u32 = 4;
/// GSS.framework wants integrity asked for along with channel bindings, as
/// .NET asks for it there.
const GSS_C_INTEG_FLAG: u32 = 32;
/// MIT Kerberos 1.19 and later tell the server that the ticket carries
/// channel bindings (KERB_AP_OPTIONS_CBT, [MS-KILE] 3.2.5.8), as Windows
/// does, when asked with this flag (gssapi_ext.h). Older ones ignore it.
///
/// [MS-KILE]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-kile/
const GSS_C_CHANNEL_BOUND_FLAG: u32 = 2048;

// Kerberos errors (MIT and Heimdal krb5_err.et), as GSS's minor status.
const KRB5KDC_ERR_C_PRINCIPAL_UNKNOWN: i32 = -1765328378;
const KRB5KDC_ERR_S_PRINCIPAL_UNKNOWN: i32 = -1765328377;
const KRB5KDC_ERR_CLIENT_REVOKED: i32 = -1765328366;
const KRB5KDC_ERR_TGT_REVOKED: i32 = -1765328364;
const KRB5KRB_AP_ERR_TKT_EXPIRED: i32 = -1765328352;
const KRB5_REALM_UNKNOWN: i32 = -1765328230;
const KRB5_KDC_UNREACH: i32 = -1765328228;
const KRB5_REALM_CANT_RESOLVE: i32 = -1765328164;

/// The Kerberos mechanism (RFC 1964), the krb5 principal name type (RFC
/// 1964 2.1.1), the host-based service name type (RFC 2743 4.1), SPNEGO
/// (RFC 4178), and the other Kerberos names a server may answer with:
/// Microsoft's (MS-SPNG 3.3.5.1) and IAKERB's.
static KERBEROS: Oid = Oid::new(b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x02");
static PRINCIPAL_NAME: Oid = Oid::new(b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x02\x01");
static HOST_BASED_SERVICE: Oid = Oid::new(b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x01\x04");
static SPNEGO: Oid = Oid::new(b"\x2b\x06\x01\x05\x05\x02");
const KERBEROS_NAMES: [&[u8]; 3] = [
    b"\x2a\x86\x48\x86\xf7\x12\x01\x02\x02",
    b"\x2a\x86\x48\x82\xf7\x12\x01\x02\x02",
    b"\x2b\x06\x01\x05\x02\x05",
];

/// gss_OID_desc. GSS.framework packs its structures to two bytes on
/// Intel Macs, as its gssapi.h says, "for compatibility with MIT Kerberos
/// on the Mac".
#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
struct Oid {
    length: u32,
    elements: *const c_void,
}

// SAFETY: an Oid points at bytes that live for the life of the process
// and are only read.
unsafe impl Sync for Oid {}

impl Oid {
    const fn new(der: &'static [u8]) -> Self {
        Self {
            length: der.len() as u32,
            elements: der.as_ptr().cast(),
        }
    }
}

/// gss_OID_set_desc.
#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
struct OidSet {
    count: usize,
    elements: *const Oid,
}

/// gss_buffer_desc.
#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
struct Buffer {
    length: usize,
    value: *mut c_void,
}

impl Buffer {
    const EMPTY: Self = Self {
        length: 0,
        value: ptr::null_mut(),
    };

    fn of(bytes: &[u8]) -> Self {
        Self {
            length: bytes.len(),
            value: bytes.as_ptr().cast_mut().cast(),
        }
    }
}

/// gss_channel_bindings_struct, with no addresses (RFC 5929 asks for
/// none) and the binding as application data.
#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), repr(C, packed(2)))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "x86_64")), repr(C))]
struct ChannelBindings {
    initiator_addrtype: u32,
    initiator_address: Buffer,
    acceptor_addrtype: u32,
    acceptor_address: Buffer,
    application_data: Buffer,
}

type Name = *mut c_void;
type Credential = *mut c_void;
type Context = *mut c_void;

// The functions used, as RFC 2744 and MIT's gssapi_ext.h declare them.
type ImportName = unsafe extern "C" fn(*mut u32, *const Buffer, *const Oid, *mut Name) -> u32;
type ReleaseName = unsafe extern "C" fn(*mut u32, *mut Name) -> u32;
type DisplayName = unsafe extern "C" fn(*mut u32, Name, *mut Buffer, *mut *const Oid) -> u32;
type AcquireCred = unsafe extern "C" fn(
    *mut u32,
    Name,
    u32,
    *const OidSet,
    c_int,
    *mut Credential,
    *mut *mut OidSet,
    *mut u32,
) -> u32;
type ReleaseCred = unsafe extern "C" fn(*mut u32, *mut Credential) -> u32;
type InquireCred = unsafe extern "C" fn(
    *mut u32,
    Credential,
    *mut Name,
    *mut u32,
    *mut c_int,
    *mut *mut OidSet,
) -> u32;
type InitSecContext = unsafe extern "C" fn(
    *mut u32,
    Credential,
    *mut Context,
    Name,
    *const Oid,
    u32,
    u32,
    *const ChannelBindings,
    *const Buffer,
    *mut *const Oid,
    *mut Buffer,
    *mut u32,
    *mut u32,
) -> u32;
type DeleteSecContext = unsafe extern "C" fn(*mut u32, *mut Context, *mut Buffer) -> u32;
type ReleaseBuffer = unsafe extern "C" fn(*mut u32, *mut Buffer) -> u32;
type DisplayStatus =
    unsafe extern "C" fn(*mut u32, u32, c_int, *const Oid, *mut u32, *mut Buffer) -> u32;
type SetNegMechs = unsafe extern "C" fn(*mut u32, Credential, *const OidSet) -> u32;

/// The functions used, from the library.
struct Gss {
    import_name: ImportName,
    release_name: ReleaseName,
    display_name: DisplayName,
    acquire_cred: AcquireCred,
    release_cred: ReleaseCred,
    inquire_cred: InquireCred,
    init_sec_context: InitSecContext,
    delete_sec_context: DeleteSecContext,
    release_buffer: ReleaseBuffer,
    display_status: DisplayStatus,
    /// MIT Kerberos's, since 1.8. GSS.framework has none.
    set_neg_mechs: Option<SetNegMechs>,
}

/// The library, loaded once. `None` where it isn't installed.
fn gss() -> Option<&'static Gss> {
    static GSS: OnceLock<Option<Gss>> = OnceLock::new();
    // SAFETY: the library stays loaded for the life of the process, and
    // each function's type mirrors its C declaration in RFC 2744 and
    // MIT's gssapi_ext.h.
    GSS.get_or_init(|| unsafe { load() }).as_ref()
}

unsafe fn load() -> Option<Gss> {
    // SAFETY: LIBRARY is NUL-terminated.
    let handle = unsafe { libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return None;
    }
    let symbol = |name: &std::ffi::CStr| {
        // SAFETY: `handle` is a loaded library and `name` NUL-terminated.
        let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
        (!address.is_null()).then_some(address)
    };
    macro_rules! function {
        ($name:literal as $kind:ty) => {
            // SAFETY: `$kind` is the function's C type.
            unsafe { std::mem::transmute::<*mut c_void, $kind>(symbol($name)?) }
        };
    }
    Some(Gss {
        import_name: function!(c"gss_import_name" as ImportName),
        release_name: function!(c"gss_release_name" as ReleaseName),
        display_name: function!(c"gss_display_name" as DisplayName),
        acquire_cred: function!(c"gss_acquire_cred" as AcquireCred),
        release_cred: function!(c"gss_release_cred" as ReleaseCred),
        inquire_cred: function!(c"gss_inquire_cred" as InquireCred),
        init_sec_context: function!(c"gss_init_sec_context" as InitSecContext),
        delete_sec_context: function!(c"gss_delete_sec_context" as DeleteSecContext),
        release_buffer: function!(c"gss_release_buffer" as ReleaseBuffer),
        display_status: function!(c"gss_display_status" as DisplayStatus),
        set_neg_mechs: symbol(c"gss_set_neg_mechs").map(|address| {
            // SAFETY: as above.
            unsafe { std::mem::transmute::<*mut c_void, SetNegMechs>(address) }
        }),
    })
}

/// Whether `major` is an error (RFC 2744 3.9.1's GSS_ERROR).
fn failed(major: u32) -> bool {
    major & (ROUTINE_ERROR_MASK | CALLING_ERROR_MASK) != 0
}

pub(super) fn account() -> Option<String> {
    let gss = gss()?;
    let credential = Held::acquire(gss, None).ok()?;
    let mut minor = 0;
    let mut name: Name = ptr::null_mut();
    let mut lifetime = 0;
    // SAFETY: the credential is held, and the name, if any, is released.
    let major = unsafe {
        (gss.inquire_cred)(
            &mut minor,
            credential.0,
            &mut name,
            &mut lifetime,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    let name = Owned(name, gss);
    if failed(major) || lifetime == 0 || name.0.is_null() {
        return None;
    }
    name.display()
}

pub(super) fn holds(principal: &str) -> bool {
    gss().is_some_and(|gss| {
        Owned::principal(gss, principal).is_ok_and(|name| Held::acquire(gss, Some(&name)).is_ok())
    })
}

pub(super) fn begin(
    principal: &str,
    host: &str,
    application_data: Option<&[u8]>,
) -> Result<Box<dyn Handshake>, Failure> {
    // Without the library, the computer holds no ticket this app can use.
    let gss = gss().ok_or(Failure::NoTicket)?;
    let name = Owned::principal(gss, principal)?;
    let credential = Held::acquire(gss, Some(&name))?;
    let target = Owned::service(gss, host)?;
    if let Some(set_neg_mechs) = gss.set_neg_mechs {
        let only_kerberos = OidSet {
            count: 1,
            elements: &KERBEROS,
        };
        let mut minor = 0;
        // SAFETY: the credential is held and the set outlives the call.
        let major = unsafe { set_neg_mechs(&mut minor, credential.0, &only_kerberos) };
        if failed(major) {
            return Err(Failure::Other(describe(gss, major, minor, &SPNEGO)));
        }
    }
    let mut handshake = Spnego {
        gss,
        credential,
        target,
        binding: application_data.map(<[u8]>::to_vec),
        context: ptr::null_mut(),
        complete: false,
        given: 0,
    };
    // Kerberos itself asks for the ticket first, to say what went wrong.
    handshake.ask_for_ticket()?;
    Ok(Box::new(handshake))
}

/// A GSS name, released when dropped.
struct Owned(Name, &'static Gss);

// SAFETY: GSS names belong to no thread; each is used by one at a time.
unsafe impl Send for Owned {}

impl Owned {
    /// The name of the principal `principal`, such as
    /// `ana@CORP.EXAMPLE.COM`.
    fn principal(gss: &'static Gss, principal: &str) -> Result<Self, Failure> {
        Self::import(gss, principal, &PRINCIPAL_NAME)
    }

    /// The name of the web service on `host` (`HTTP@host`), which Kerberos
    /// asks a ticket for as `HTTP/host`, the name IIS checks.
    fn service(gss: &'static Gss, host: &str) -> Result<Self, Failure> {
        Self::import(gss, &format!("HTTP@{host}"), &HOST_BASED_SERVICE)
    }

    fn import(gss: &'static Gss, text: &str, kind: &'static Oid) -> Result<Self, Failure> {
        let buffer = Buffer::of(text.as_bytes());
        let mut minor = 0;
        let mut name: Name = ptr::null_mut();
        // SAFETY: the buffer points at `text`, which outlives the call.
        let major = unsafe { (gss.import_name)(&mut minor, &buffer, kind, &mut name) };
        let name = Self(name, gss);
        if failed(major) {
            return Err(Failure::Other(describe(gss, major, minor, &KERBEROS)));
        }
        Ok(name)
    }

    /// The name as text.
    fn display(&self) -> Option<String> {
        let mut minor = 0;
        let mut text = Buffer::EMPTY;
        let mut kind: *const Oid = ptr::null();
        // SAFETY: the name is valid and the buffer released by `take`.
        let major = unsafe { (self.1.display_name)(&mut minor, self.0, &mut text, &mut kind) };
        let text = take(self.1, text);
        if failed(major) {
            return None;
        }
        String::from_utf8(text).ok().filter(|text| !text.is_empty())
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let mut minor = 0;
            // SAFETY: the name came from the library and is released once.
            unsafe { (self.1.release_name)(&mut minor, &mut self.0) };
        }
    }
}

/// A credential for starting sign-ins, released when dropped.
struct Held(Credential, &'static Gss);

// SAFETY: as for names.
unsafe impl Send for Held {}

impl Held {
    /// The credential of the default ticket cache's principal, or of
    /// `name` wherever the computer keeps its ticket.
    fn acquire(gss: &'static Gss, name: Option<&Owned>) -> Result<Self, Failure> {
        let mut minor = 0;
        let mut credential: Credential = ptr::null_mut();
        // SAFETY: the name, if any, is valid, and the credential is
        // released when dropped.
        let major = unsafe {
            (gss.acquire_cred)(
                &mut minor,
                name.map_or(ptr::null_mut(), |name| name.0),
                GSS_C_INDEFINITE,
                ptr::null(),
                GSS_C_INITIATE,
                &mut credential,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let credential = Self(credential, gss);
        if failed(major) {
            return Err(match classify(major, minor) {
                Some(failure) => failure,
                None if major & ROUTINE_ERROR_MASK == GSS_S_NO_CRED => Failure::NoTicket,
                None => Failure::Other(describe(gss, major, minor, &KERBEROS)),
            });
        }
        Ok(credential)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let mut minor = 0;
            // SAFETY: the credential came from the library and is released
            // once.
            unsafe { (self.1.release_cred)(&mut minor, &mut self.0) };
        }
    }
}

/// A SPNEGO handshake.
struct Spnego {
    gss: &'static Gss,
    credential: Held,
    target: Owned,
    binding: Option<Vec<u8>>,
    context: Context,
    complete: bool,
    /// The services the finished handshake gave.
    given: u32,
}

// SAFETY: a GSS context belongs to no thread; the handshake is used by one
// thread at a time.
unsafe impl Send for Spnego {}

impl Spnego {
    /// Ask Kerberos itself for a ticket for the server, which lands in the
    /// ticket cache for SPNEGO to find, and say why when there's none.
    fn ask_for_ticket(&mut self) -> Result<(), Failure> {
        let mut context: Context = ptr::null_mut();
        let mut minor = 0;
        let mut token = Buffer::EMPTY;
        // SAFETY: the credential and name are valid; the context and token
        // are released below.
        let major = unsafe {
            (self.gss.init_sec_context)(
                &mut minor,
                self.credential.0,
                &mut context,
                self.target.0,
                &KERBEROS,
                GSS_C_MUTUAL_FLAG,
                0,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                &mut token,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        // The token never goes out.
        drop(take(self.gss, token));
        delete(self.gss, &mut context);
        if failed(major) {
            return Err(classify(major, minor)
                .unwrap_or_else(|| Failure::Other(describe(self.gss, major, minor, &KERBEROS))));
        }
        Ok(())
    }

    /// The services asked for: mutual authentication and replay
    /// detection, as curl asks, and never delegation.
    fn requested(&self) -> u32 {
        let flags = GSS_C_MUTUAL_FLAG | GSS_C_REPLAY_FLAG;
        if cfg!(target_os = "macos") {
            flags | GSS_C_INTEG_FLAG
        } else if self.binding.is_some() {
            flags | GSS_C_CHANNEL_BOUND_FLAG
        } else {
            flags
        }
    }
}

impl Handshake for Spnego {
    fn step(&mut self, token: Option<&[u8]>) -> Result<Option<Vec<u8>>, Failure> {
        let input = token.map(Buffer::of);
        let flags = self.requested();
        let bindings = self.binding.as_deref().map(|data| ChannelBindings {
            initiator_addrtype: 0,
            initiator_address: Buffer::EMPTY,
            acceptor_addrtype: 0,
            acceptor_address: Buffer::EMPTY,
            application_data: Buffer::of(data),
        });
        let mut minor = 0;
        let mut mechanism: *const Oid = ptr::null();
        let mut output = Buffer::EMPTY;
        let mut given = 0;
        // SAFETY: every pointer is valid for the call; the input and the
        // bindings borrow buffers that outlive it, and the output is
        // released by `take`.
        let major = unsafe {
            (self.gss.init_sec_context)(
                &mut minor,
                self.credential.0,
                &mut self.context,
                self.target.0,
                &SPNEGO,
                flags,
                0,
                bindings.as_ref().map_or(ptr::null(), ptr::from_ref),
                input.as_ref().map_or(ptr::null(), ptr::from_ref),
                &mut mechanism,
                &mut output,
                &mut given,
                ptr::null_mut(),
            )
        };
        let output = take(self.gss, output);
        if failed(major) {
            return Err(classify(major, minor)
                .unwrap_or_else(|| Failure::Other(describe(self.gss, major, minor, &SPNEGO))));
        }
        // Nothing of another mechanism goes out.
        if !kerberos_or_unknown(mechanism) {
            return Err(Failure::Other(
                "the server picked a way of signing in other than Kerberos".into(),
            ));
        }
        self.complete = major & GSS_S_CONTINUE_NEEDED == 0;
        self.given = given;
        Ok((!output.is_empty()).then_some(output))
    }

    fn proven(&self) -> bool {
        self.complete && self.given & GSS_C_MUTUAL_FLAG != 0
    }
}

impl Drop for Spnego {
    fn drop(&mut self) {
        delete(self.gss, &mut self.context);
    }
}

/// Whether `mechanism`, as SPNEGO reports the one it picked, is Kerberos,
/// or not picked yet.
fn kerberos_or_unknown(mechanism: *const Oid) -> bool {
    if mechanism.is_null() {
        return true;
    }
    // SAFETY: the library returned a pointer to an OID it keeps.
    let (length, elements) = unsafe { ((*mechanism).length, (*mechanism).elements) };
    if elements.is_null() {
        return true;
    }
    // SAFETY: an OID's elements hold `length` bytes.
    let der = unsafe { std::slice::from_raw_parts(elements.cast::<u8>(), length as usize) };
    der == SPNEGO_DER || KERBEROS_NAMES.contains(&der)
}

const SPNEGO_DER: &[u8] = b"\x2b\x06\x01\x05\x05\x02";

/// What a Kerberos error says about the sign-in, where it says something.
fn classify(major: u32, minor: u32) -> Option<Failure> {
    if major & ROUTINE_ERROR_MASK == GSS_S_CREDENTIALS_EXPIRED {
        return Some(Failure::Expired);
    }
    // Minor statuses are Kerberos's error codes, which are negative.
    Some(match minor as i32 {
        KRB5KRB_AP_ERR_TKT_EXPIRED
        | KRB5KDC_ERR_TGT_REVOKED
        | KRB5KDC_ERR_CLIENT_REVOKED
        | KRB5KDC_ERR_C_PRINCIPAL_UNKNOWN => Failure::Expired,
        KRB5_KDC_UNREACH | KRB5_REALM_CANT_RESOLVE | KRB5_REALM_UNKNOWN => Failure::Unreachable,
        KRB5KDC_ERR_S_PRINCIPAL_UNKNOWN => Failure::UnknownServer,
        _ => return None,
    })
}

/// The library's own words for a failure, as `kinit` prints them.
fn describe(gss: &'static Gss, major: u32, minor: u32, mechanism: &'static Oid) -> String {
    let mut words = Vec::new();
    for (status, kind) in [(major, GSS_C_GSS_CODE), (minor, GSS_C_MECH_CODE)] {
        if status == 0 {
            continue;
        }
        let mut context = 0;
        // Each call gives one message, and says whether more follow.
        for _ in 0..4 {
            let mut unused = 0;
            let mut text = Buffer::EMPTY;
            // SAFETY: the buffer is released by `take`.
            let shown = unsafe {
                (gss.display_status)(
                    &mut unused,
                    status,
                    kind,
                    mechanism,
                    &mut context,
                    &mut text,
                )
            };
            let text = take(gss, text);
            if failed(shown) {
                break;
            }
            let text = String::from_utf8_lossy(&text).trim().to_owned();
            if !text.is_empty() && !words.contains(&text) {
                words.push(text);
            }
            if context == 0 {
                break;
            }
        }
    }
    if words.is_empty() {
        format!("GSS-API error {major:#x}, {minor:#x}")
    } else {
        words.join(": ")
    }
}

/// The bytes of a buffer the library filled, which it then releases.
fn take(gss: &'static Gss, mut buffer: Buffer) -> Vec<u8> {
    let bytes = if buffer.value.is_null() || buffer.length == 0 {
        Vec::new()
    } else {
        // SAFETY: the library filled `length` bytes at `value`.
        unsafe { std::slice::from_raw_parts(buffer.value.cast::<u8>(), buffer.length) }.to_vec()
    };
    if !buffer.value.is_null() {
        let mut minor = 0;
        // SAFETY: the buffer came from the library and is released once.
        unsafe { (gss.release_buffer)(&mut minor, &mut buffer) };
    }
    bytes
}

/// Delete a security context, if there is one.
fn delete(gss: &'static Gss, context: &mut Context) {
    if !context.is_null() {
        let mut minor = 0;
        // SAFETY: the context came from the library and is deleted once;
        // GSS_C_NO_BUFFER asks for no token.
        unsafe { (gss.delete_sec_context)(&mut minor, context, ptr::null_mut()) };
        *context = ptr::null_mut();
    }
}
