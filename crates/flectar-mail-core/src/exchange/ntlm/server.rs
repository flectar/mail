//! The server's half of NTLM, for tests: challenges as Windows sends them,
//! and answers checked as a domain controller checks them.

use super::{
    MSV_AV_CHANNEL_BINDINGS, MSV_AV_FLAGS, MSV_AV_TARGET_NAME, SIGNATURE, field, hmac_md5,
    nt_owf_v2, u32_at, utf16le,
};

/// The flags of a Windows server's CHALLENGE_MESSAGE.
pub(in crate::exchange) const WINDOWS_FLAGS: u32 = 0xa289_8205;

// AvId values (MS-NLMP 2.2.2.1).
pub(in crate::exchange) const NB_COMPUTER_NAME: u16 = 1;
pub(in crate::exchange) const NB_DOMAIN_NAME: u16 = 2;
pub(in crate::exchange) const TIMESTAMP: u16 = 7;

/// AV pairs, ended by MsvAvEOL.
pub(in crate::exchange) fn av_pairs(pairs: &[(u16, &[u8])]) -> Vec<u8> {
    let mut target_info = Vec::new();
    for (id, value) in pairs {
        target_info.extend_from_slice(&id.to_le_bytes());
        target_info.extend_from_slice(&(value.len() as u16).to_le_bytes());
        target_info.extend_from_slice(value);
    }
    target_info.extend_from_slice(&[0; 4]);
    target_info
}

/// A Windows server's names and time, as its challenges carry them.
pub(in crate::exchange) fn windows_target_info(filetime: u64) -> Vec<u8> {
    av_pairs(&[
        (NB_DOMAIN_NAME, &utf16le("EXAMPLE")),
        (NB_COMPUTER_NAME, &utf16le("MAIL")),
        (TIMESTAMP, &filetime.to_le_bytes()),
    ])
}

/// A CHALLENGE_MESSAGE (MS-NLMP 2.2.1.2) naming the domain EXAMPLE.
pub(in crate::exchange) fn challenge_message(
    flags: u32,
    server_challenge: [u8; 8],
    target_info: &[u8],
) -> Vec<u8> {
    const HEADER: usize = 56;
    let target_name = utf16le("EXAMPLE");
    let mut message = Vec::new();
    message.extend_from_slice(SIGNATURE);
    message.extend_from_slice(&2_u32.to_le_bytes());
    super::push_field(&mut message, target_name.len() as u16, HEADER as u32);
    message.extend_from_slice(&flags.to_le_bytes());
    message.extend_from_slice(&server_challenge);
    message.extend_from_slice(&[0; 8]);
    super::push_field(
        &mut message,
        target_info.len() as u16,
        (HEADER + target_name.len()) as u32,
    );
    message.extend_from_slice(&[0; 8]);
    message.extend_from_slice(&target_name);
    message.extend_from_slice(target_info);
    message
}

/// The message type of an NTLM message, or `None` for something else.
pub(in crate::exchange) fn message_type(message: &[u8]) -> Option<u32> {
    (message.len() >= 12 && &message[..8] == SIGNATURE).then(|| u32_at(message, 8))
}

/// What an AUTHENTICATE_MESSAGE that a domain controller accepted said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::exchange) struct SignedIn {
    pub(in crate::exchange) user: String,
    pub(in crate::exchange) domain: String,
    /// Whether it carried a MIC, which matched.
    pub(in crate::exchange) mic: bool,
    /// Its MsvAvChannelBindings.
    pub(in crate::exchange) channel_bindings: Option<[u8; 16]>,
    /// Its MsvAvTargetName.
    pub(in crate::exchange) target_name: Option<String>,
}

/// What `authenticate`, the answer to `challenge`, says when its NTLMv2
/// response answers the challenge with `password`, as a domain controller
/// checks it: with the user and domain the message names, and with the
/// MIC its MsvAvFlags announce (MS-NLMP 3.2.5.1.2). The service checks the
/// channel bindings and target name itself.
pub(in crate::exchange) fn verify(
    negotiate: &[u8],
    challenge: &[u8],
    authenticate: &[u8],
    password: &str,
) -> Option<SignedIn> {
    if message_type(authenticate) != Some(3) || authenticate.len() < 72 {
        return None;
    }
    let user = utf16(field(authenticate, 36).ok()?)?;
    let domain = utf16(field(authenticate, 28).ok()?)?;
    let nt_response = field(authenticate, 20).ok()?;
    if nt_response.len() < 16 + 28 {
        return None;
    }
    let (proof, temp) = nt_response.split_at(16);
    let key = nt_owf_v2(password, &user, &domain);
    if hmac_md5(&key, &[challenge.get(24..32)?, temp]) != proof {
        return None;
    }
    let pairs = pairs(&temp[28..])?;
    let pair = |id| {
        pairs
            .iter()
            .find(|(found, _)| *found == id)
            .map(|(_, value)| *value)
    };
    let av_flags = match pair(MSV_AV_FLAGS) {
        Some(value) => u32::from_le_bytes(value.try_into().ok()?),
        None => 0,
    };
    let mic = av_flags & 0x2 != 0;
    if mic {
        let mut zeroed = authenticate.to_vec();
        zeroed.get_mut(72..88)?.fill(0);
        let session_base_key = hmac_md5(&key, &[proof]);
        if hmac_md5(&session_base_key, &[negotiate, challenge, &zeroed]) != authenticate[72..88] {
            return None;
        }
    }
    let channel_bindings = match pair(MSV_AV_CHANNEL_BINDINGS) {
        Some(value) => Some(value.try_into().ok()?),
        None => None,
    };
    let target_name = match pair(MSV_AV_TARGET_NAME) {
        Some(value) => Some(utf16(value)?),
        None => None,
    };
    Some(SignedIn {
        user,
        domain,
        mic,
        channel_bindings,
        target_name,
    })
}

fn utf16(bytes: &[u8]) -> Option<String> {
    let (units, []) = bytes.as_chunks::<2>() else {
        return None;
    };
    let units: Vec<u16> = units.iter().map(|&unit| u16::from_le_bytes(unit)).collect();
    String::from_utf16(&units).ok()
}

/// The AV pairs of target information before MsvAvEOL.
fn pairs(mut target_info: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut pairs = Vec::new();
    loop {
        let id = u16::from_le_bytes(target_info.get(..2)?.try_into().ok()?);
        let len = usize::from(u16::from_le_bytes(target_info.get(2..4)?.try_into().ok()?));
        let value = target_info.get(4..4 + len)?;
        if id == 0 {
            return Some(pairs);
        }
        pairs.push((id, value));
        target_info = &target_info[4 + len..];
    }
}
