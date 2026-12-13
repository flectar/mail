//! NTLM sign-in messages ([MS-NLMP]) as Windows servers check them over
//! HTTP: NTLMv2 responses with a message integrity code, bound to the
//! server's name and to the TLS connection as Extended Protection checks,
//! and without the signing and sealing keys of session security, since TLS
//! protects the connection.
//!
//! The messages name neither this device nor its domain, so nothing about
//! the device goes to the server.
//!
//! [MS-NLMP]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-nlmp/

use hmac::{Hmac, KeyInit, Mac};
use md4::{Digest, Md4};
use md5::Md5;
use std::time::{SystemTime, UNIX_EPOCH};
use upper_case::UPPER_CASE;

const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

// NegotiateFlags (MS-NLMP 2.2.2.5).
const NEGOTIATE_UNICODE: u32 = 0x0000_0001;
const REQUEST_TARGET: u32 = 0x0000_0004;
const NEGOTIATE_NTLM: u32 = 0x0000_0200;
const NEGOTIATE_ALWAYS_SIGN: u32 = 0x0000_8000;
const NEGOTIATE_EXTENDED_SESSIONSECURITY: u32 = 0x0008_0000;
const NEGOTIATE_TARGET_INFO: u32 = 0x0080_0000;
const NEGOTIATE_128: u32 = 0x2000_0000;
const NEGOTIATE_56: u32 = 0x8000_0000;

/// What this client asks for. Without NEGOTIATE_KEY_EXCH, signing or
/// sealing no session key goes out, and without NEGOTIATE_VERSION no
/// version of Windows is claimed.
const FLAGS: u32 = NEGOTIATE_UNICODE
    | REQUEST_TARGET
    | NEGOTIATE_NTLM
    | NEGOTIATE_ALWAYS_SIGN
    | NEGOTIATE_EXTENDED_SESSIONSECURITY
    | NEGOTIATE_128
    | NEGOTIATE_56;

// AvId values of the target information's AV pairs (MS-NLMP 2.2.2.1).
const MSV_AV_EOL: u16 = 0x0000;
const MSV_AV_FLAGS: u16 = 0x0006;
const MSV_AV_TIMESTAMP: u16 = 0x0007;
const MSV_AV_TARGET_NAME: u16 = 0x0009;
const MSV_AV_CHANNEL_BINDINGS: u16 = 0x000a;

/// The MsvAvFlags bit that says the AUTHENTICATE_MESSAGE carries a MIC.
const AV_FLAG_MIC: u32 = 0x0000_0002;

/// The fixed part of a NEGOTIATE_MESSAGE, up to and including its Version
/// field (MS-NLMP 2.2.1.1).
const NEGOTIATE_HEADER: usize = 40;

/// Where an AUTHENTICATE_MESSAGE's MIC goes, after its Version field
/// (MS-NLMP 2.2.1.3). Without a MIC the payload starts there, as in the
/// example of MS-NLMP 4.2.4.3.
const MIC_AT: usize = 72;
const MIC_LEN: usize = 16;

/// The NTLMv2 response around the target information: NTProofStr and the
/// blob's fields before it (MS-NLMP 2.2.2.8, 2.2.2.7), and the four zero
/// bytes ComputeResponse puts after it (MS-NLMP 3.3.2).
const NT_RESPONSE_FRAME: usize = 48;

/// The Version field without NTLMSSP_NEGOTIATE_VERSION: all zero, but
/// present (MS-NLMP 2.2.1.1, 2.2.1.3).
const NO_VERSION: [u8; 8] = [0; 8];

/// Why an NTLM message couldn't be read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NtlmError(pub(super) &'static str);

const CUT_SHORT: NtlmError = NtlmError("its target information is cut short");

/// The NEGOTIATE_MESSAGE that starts a sign-in (MS-NLMP 2.2.1.1). Its
/// domain and workstation fields are empty, and their offsets name where
/// they would start.
pub(super) fn negotiate() -> Vec<u8> {
    let mut message = Vec::with_capacity(NEGOTIATE_HEADER);
    message.extend_from_slice(SIGNATURE);
    message.extend_from_slice(&1_u32.to_le_bytes());
    message.extend_from_slice(&FLAGS.to_le_bytes());
    for _ in 0..2 {
        push_field(&mut message, 0, NEGOTIATE_HEADER as u32);
    }
    message.extend_from_slice(&NO_VERSION);
    message
}

/// A server's CHALLENGE_MESSAGE (MS-NLMP 2.2.1.2), as the answer needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Challenge {
    /// The message as it came, which the MIC covers.
    message: Vec<u8>,
    flags: u32,
    server_challenge: [u8; 8],
    /// The AV pairs the answer repeats as they came: all but MsvAvEOL,
    /// MsvAvFlags and the pairs the client sets itself.
    pairs: Vec<(u16, Vec<u8>)>,
    /// The server's MsvAvFlags, which the answer repeats with its own.
    av_flags: u32,
    /// The server's MsvAvTimestamp, a FILETIME.
    timestamp: Option<[u8; 8]>,
}

impl Challenge {
    pub(super) fn parse(message: &[u8]) -> Result<Self, NtlmError> {
        if message.len() < 48 || &message[..8] != SIGNATURE || u32_at(message, 8) != 2 {
            return Err(NtlmError("it isn't an NTLM challenge"));
        }
        let flags = u32_at(message, 20);
        if flags & NEGOTIATE_UNICODE == 0 {
            return Err(NtlmError("it doesn't offer Unicode user names"));
        }
        // Without target information only NTLMv1 is possible, whose
        // responses can be cracked, so this client doesn't answer.
        let target_info = field(message, 40)?;
        if flags & NEGOTIATE_TARGET_INFO == 0 || target_info.is_empty() {
            return Err(NtlmError("it only allows NTLMv1"));
        }
        let mut challenge = Self {
            message: message.to_vec(),
            flags,
            server_challenge: message[24..32].try_into().expect("8 bytes"),
            pairs: Vec::new(),
            av_flags: 0,
            timestamp: None,
        };
        let mut rest = target_info;
        loop {
            let header = rest.get(..4).ok_or(CUT_SHORT)?;
            let id = u16::from_le_bytes([header[0], header[1]]);
            let len = usize::from(u16::from_le_bytes([header[2], header[3]]));
            let value = rest.get(4..4 + len).ok_or(CUT_SHORT)?;
            rest = &rest[4 + len..];
            match id {
                MSV_AV_EOL => return Ok(challenge),
                MSV_AV_FLAGS => {
                    let value = value
                        .try_into()
                        .map_err(|_| NtlmError("its flags aren't 4 bytes"))?;
                    challenge.av_flags = u32::from_le_bytes(value);
                }
                MSV_AV_TARGET_NAME | MSV_AV_CHANNEL_BINDINGS => {}
                MSV_AV_TIMESTAMP => {
                    challenge.timestamp = Some(
                        value
                            .try_into()
                            .map_err(|_| NtlmError("its timestamp isn't 8 bytes"))?,
                    );
                    challenge.pairs.push((id, value.to_vec()));
                }
                _ => challenge.pairs.push((id, value.to_vec())),
            }
        }
    }
}

/// What a sign-in is bound to (MS-NLMP 3.1.1.2), so that a server with
/// Extended Protection can tell it was meant for that server and came over
/// the connection it arrived on.
pub(super) struct Binding<'a> {
    /// The server's service principal name, as `HTTP/mail.example.com`.
    pub(super) target_name: &'a str,
    /// The TLS connection's channel bindings, a gss_channel_bindings_struct,
    /// or `None` where the server's certificate leaves them undefined.
    pub(super) channel_bindings: Option<&'a [u8]>,
}

/// Who signs in.
pub(super) struct Identity<'a> {
    pub(super) user: &'a str,
    pub(super) domain: &'a str,
    pub(super) password: &'a str,
}

impl<'a> Identity<'a> {
    /// The user and domain of a user name as typed: `DOMAIN\user`, or a
    /// user principal name such as `ana@example.com` or a bare user name,
    /// which go whole with an empty domain, as servers allow
    /// (MS-NLMP 3.2.5.1.2).
    pub(super) fn new(user_name: &'a str, password: &'a str) -> Self {
        let (domain, user) = user_name.split_once('\\').unwrap_or(("", user_name));
        Self {
            user,
            domain,
            password,
        }
    }
}

/// The AUTHENTICATE_MESSAGE (MS-NLMP 2.2.1.3) answering `challenge`, the
/// server's answer to `negotiate`, with an NTLMv2 response.
pub(super) fn authenticate(
    negotiate: &[u8],
    challenge: &Challenge,
    identity: &Identity<'_>,
    binding: &Binding<'_>,
) -> Result<Vec<u8>, NtlmError> {
    answer(
        negotiate,
        challenge,
        identity,
        binding,
        rand::random(),
        filetime_now(),
    )
}

/// `authenticate`, with the client challenge and the time chosen: `now`,
/// a FILETIME, counts when the server didn't send its own time.
fn answer(
    negotiate: &[u8],
    challenge: &Challenge,
    identity: &Identity<'_>,
    binding: &Binding<'_>,
    client_challenge: [u8; 8],
    now: u64,
) -> Result<Vec<u8>, NtlmError> {
    let key = nt_owf_v2(identity.password, identity.user, identity.domain);
    // With the server's time the client SHOULD send a MIC, and leave the
    // LMv2 response out as zeros (MS-NLMP 3.1.5.1.2).
    let mic = challenge.timestamp.is_some();
    let target_info = target_info(challenge, binding, mic);
    if target_info.len() > usize::from(u16::MAX) - NT_RESPONSE_FRAME {
        return Err(NtlmError("its target information is too long"));
    }
    let time = challenge.timestamp.unwrap_or(now.to_le_bytes());
    let (nt_response, session_base_key) = nt_response(
        &key,
        &challenge.server_challenge,
        &client_challenge,
        time,
        &target_info,
    );
    let lm_response = if mic {
        vec![0; 24]
    } else {
        let lm = hmac_md5(&key, &[&challenge.server_challenge, &client_challenge]);
        [&lm[..], &client_challenge].concat()
    };
    let domain = utf16le(identity.domain);
    let user = utf16le(identity.user);
    // LmChallengeResponse, NtChallengeResponse, DomainName, UserName,
    // Workstation and EncryptedRandomSessionKey, in the header's order.
    let payloads: [&[u8]; 6] = [&lm_response, &nt_response, &domain, &user, &[], &[]];
    let header = if mic { MIC_AT + MIC_LEN } else { MIC_AT };
    let mut message =
        Vec::with_capacity(header + payloads.iter().map(|payload| payload.len()).sum::<usize>());
    message.extend_from_slice(SIGNATURE);
    message.extend_from_slice(&3_u32.to_le_bytes());
    let mut offset = header;
    for payload in payloads {
        let len = u16::try_from(payload.len())
            .map_err(|_| NtlmError("the user name or domain is too long"))?;
        push_field(&mut message, len, offset as u32);
        offset += payload.len();
    }
    message.extend_from_slice(&(challenge.flags & FLAGS).to_le_bytes());
    message.extend_from_slice(&NO_VERSION);
    // The MIC's place stays zero until all three messages are complete.
    message.resize(header, 0);
    for payload in payloads {
        message.extend_from_slice(payload);
    }
    if mic {
        // Without key exchange the session key is the key exchange key,
        // which NTLMv2 takes from the session base key (MS-NLMP 3.1.5.1.2,
        // 3.4.5.1).
        let code = hmac_md5(
            &session_base_key,
            &[negotiate, &challenge.message, &message],
        );
        message[MIC_AT..MIC_AT + MIC_LEN].copy_from_slice(&code);
    }
    Ok(message)
}

/// The target information the NTLMv2 response carries: the server's AV
/// pairs, then the MIC flag, the channel bindings and the target name of
/// MS-NLMP 3.1.5.1.2, and MsvAvEOL. An all-zero hash stands for no channel
/// bindings.
fn target_info(challenge: &Challenge, binding: &Binding<'_>, mic: bool) -> Vec<u8> {
    let mut target_info = Vec::new();
    for (id, value) in &challenge.pairs {
        push_pair(&mut target_info, *id, value);
    }
    let av_flags = challenge.av_flags | if mic { AV_FLAG_MIC } else { 0 };
    if av_flags != 0 {
        push_pair(&mut target_info, MSV_AV_FLAGS, &av_flags.to_le_bytes());
    }
    let channel_bindings: [u8; 16] = binding
        .channel_bindings
        .map_or([0; 16], |bindings| Md5::digest(bindings).into());
    push_pair(&mut target_info, MSV_AV_CHANNEL_BINDINGS, &channel_bindings);
    push_pair(
        &mut target_info,
        MSV_AV_TARGET_NAME,
        &utf16le(binding.target_name),
    );
    push_pair(&mut target_info, MSV_AV_EOL, &[]);
    target_info
}

/// The NTLMv2 response to `server_challenge`, NTProofStr and the blob it
/// signs, and the session base key (MS-NLMP 3.3.2).
fn nt_response(
    key: &[u8; 16],
    server_challenge: &[u8; 8],
    client_challenge: &[u8; 8],
    time: [u8; 8],
    target_info: &[u8],
) -> (Vec<u8>, [u8; 16]) {
    let mut temp = Vec::with_capacity(32 + target_info.len());
    temp.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0]);
    temp.extend_from_slice(&time);
    temp.extend_from_slice(client_challenge);
    temp.extend_from_slice(&[0; 4]);
    temp.extend_from_slice(target_info);
    temp.extend_from_slice(&[0; 4]);
    let proof = hmac_md5(key, &[server_challenge, &temp]);
    let session_base_key = hmac_md5(key, &[&proof]);
    ([&proof[..], &temp].concat(), session_base_key)
}

/// NTOWFv2 of MS-NLMP 3.3.2, the key of the NTLMv2 and LMv2 responses.
pub(super) fn nt_owf_v2(password: &str, user: &str, domain: &str) -> [u8; 16] {
    let nt_hash: [u8; 16] = Md4::digest(utf16le(password)).into();
    hmac_md5(&nt_hash, &[&utf16le_upper(user), &utf16le(domain)])
}

pub(super) fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut mac = <Hmac<Md5> as KeyInit>::new_from_slice(key).expect("HMAC takes any key");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// `text` in upper case UTF-16LE as Windows protocols map it, a code unit
/// at a time (MS-UCODEREF 3.1.5.3). Letters the table leaves out, such as
/// ß, ı and ς, stay as they are.
fn utf16le_upper(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .map(upper_unit)
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn upper_unit(unit: u16) -> u16 {
    UPPER_CASE
        .binary_search_by_key(&unit, |&(lower, _)| lower)
        .map_or(unit, |at| UPPER_CASE[at].1)
}

/// The time now as a FILETIME: tenths of a microsecond since 1601.
fn filetime_now() -> u64 {
    const SECONDS_1601_TO_1970: u64 = 11_644_473_600;
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (since.as_secs() + SECONDS_1601_TO_1970) * 10_000_000 + u64::from(since.subsec_nanos()) / 100
}

/// An AV pair (MS-NLMP 2.2.2.1). Every value fits its 16-bit length: the
/// server's came in AV pairs of their own, and the target name holds a host
/// name of at most 253 characters.
fn push_pair(target_info: &mut Vec<u8>, id: u16, value: &[u8]) {
    target_info.extend_from_slice(&id.to_le_bytes());
    target_info.extend_from_slice(&(value.len() as u16).to_le_bytes());
    target_info.extend_from_slice(value);
}

/// A payload field's header: its length twice, as Len and MaxLen, and its
/// offset from the start of the message.
fn push_field(message: &mut Vec<u8>, len: u16, offset: u32) {
    message.extend_from_slice(&len.to_le_bytes());
    message.extend_from_slice(&len.to_le_bytes());
    message.extend_from_slice(&offset.to_le_bytes());
}

/// The payload a field header at `at` points to.
fn field(message: &[u8], at: usize) -> Result<&[u8], NtlmError> {
    let len = usize::from(u16::from_le_bytes([message[at], message[at + 1]]));
    let offset = u32_at(message, at + 4) as usize;
    offset
        .checked_add(len)
        .and_then(|end| message.get(offset..end))
        .ok_or(NtlmError("a field points past its end"))
}

fn u32_at(message: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(message[at..at + 4].try_into().expect("4 bytes"))
}

#[cfg(test)]
pub(super) mod server;
#[cfg(test)]
mod tests;
mod upper_case;
