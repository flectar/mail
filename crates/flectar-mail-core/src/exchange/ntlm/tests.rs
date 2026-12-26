use super::server::{
    NB_DOMAIN_NAME, TIMESTAMP, WINDOWS_FLAGS, av_pairs, challenge_message, verify,
};
use super::*;

/// Bytes from a hex dump, ignoring spaces and line breaks.
fn hex(dump: &str) -> Vec<u8> {
    let digits: Vec<u8> = dump.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// The CHALLENGE_MESSAGE of the NTLMv2 example, MS-NLMP 4.2.4.3.
const SPEC_CHALLENGE: &str = "
    4e 54 4c 4d 53 53 50 00 02 00 00 00 0c 00 0c 00
    38 00 00 00 33 82 8a e2 01 23 45 67 89 ab cd ef
    00 00 00 00 00 00 00 00 24 00 24 00 44 00 00 00
    06 00 70 17 00 00 00 0f 53 00 65 00 72 00 76 00
    65 00 72 00 02 00 0c 00 44 00 6f 00 6d 00 61 00
    69 00 6e 00 01 00 0c 00 53 00 65 00 72 00 76 00
    65 00 72 00 00 00 00 00";

/// The AUTHENTICATE_MESSAGE of the same example.
const SPEC_AUTHENTICATE: &str = "
    4e 54 4c 4d 53 53 50 00 03 00 00 00 18 00 18 00
    6c 00 00 00 54 00 54 00 84 00 00 00 0c 00 0c 00
    48 00 00 00 08 00 08 00 54 00 00 00 10 00 10 00
    5c 00 00 00 10 00 10 00 d8 00 00 00 35 82 88 e2
    05 01 28 0a 00 00 00 0f 44 00 6f 00 6d 00 61 00
    69 00 6e 00 55 00 73 00 65 00 72 00 43 00 4f 00
    4d 00 50 00 55 00 54 00 45 00 52 00 86 c3 50 97
    ac 9c ec 10 25 54 76 4a 57 cc cc 19 aa aa aa aa
    aa aa aa aa 68 cd 0a b8 51 e5 1c 96 aa bc 92 7b
    eb ef 6a 1c 01 01 00 00 00 00 00 00 00 00 00 00
    00 00 00 00 aa aa aa aa aa aa aa aa 00 00 00 00
    02 00 0c 00 44 00 6f 00 6d 00 61 00 69 00 6e 00
    01 00 0c 00 53 00 65 00 72 00 76 00 65 00 72 00
    00 00 00 00 00 00 00 00 c5 da d2 54 4f c9 79 90
    94 ce 1c e9 0b c9 d0 3e";

// Offsets of the AUTHENTICATE_MESSAGE's field headers.
const LM_RESPONSE: usize = 12;
const NT_RESPONSE: usize = 20;
const DOMAIN: usize = 28;
const USER: usize = 36;
const WORKSTATION: usize = 44;
const SESSION_KEY: usize = 52;

fn payload(message: &[u8], at: usize) -> &[u8] {
    field(message, at).unwrap()
}

/// The lowest payload offset of an AUTHENTICATE_MESSAGE, where its fixed
/// part ends.
fn payload_start(message: &[u8]) -> Option<u32> {
    [
        LM_RESPONSE,
        NT_RESPONSE,
        DOMAIN,
        USER,
        WORKSTATION,
        SESSION_KEY,
    ]
    .into_iter()
    .map(|at| u32_at(message, at + 4))
    .min()
}

/// The AV pairs an answer's NTLMv2 response carries, before MsvAvEOL.
fn sent_pairs(message: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut rest = &payload(message, NT_RESPONSE)[16 + 28..];
    let mut pairs = Vec::new();
    loop {
        let id = u16::from_le_bytes([rest[0], rest[1]]);
        let len = usize::from(u16::from_le_bytes([rest[2], rest[3]]));
        if id == MSV_AV_EOL {
            return pairs;
        }
        pairs.push((id, rest[4..4 + len].to_vec()));
        rest = &rest[4 + len..];
    }
}

/// The name of the spec's server, and channel bindings made up for it.
const SPN: &str = "HTTP/server.domain.com";
const BINDINGS: &[u8] = b"made-up gss_channel_bindings_struct";

fn bound() -> Binding<'static> {
    Binding {
        target_name: SPN,
        channel_bindings: Some(BINDINGS),
    }
}

#[test]
fn nt_owf_v2_matches_the_spec() {
    // MS-NLMP 4.2.4.1.1.
    assert_eq!(
        nt_owf_v2("Password", "User", "Domain").to_vec(),
        hex("0c 86 8a 40 3b fd 7a 93 a3 00 1e f2 2e f0 2e 3f")
    );
    // The user name counts in capitals and the domain as it is.
    assert_eq!(
        nt_owf_v2("Password", "user", "Domain"),
        nt_owf_v2("Password", "USER", "Domain")
    );
    assert_ne!(
        nt_owf_v2("Password", "User", "domain"),
        nt_owf_v2("Password", "User", "Domain")
    );
}

#[test]
fn computes_the_specs_ntlmv2_response_and_session_base_key() {
    // MS-NLMP 4.2.4.1.2 and 4.2.4.2.2, with the target information of the
    // spec's challenge as it came.
    let challenge = hex(SPEC_CHALLENGE);
    let (response, session_base_key) = nt_response(
        &nt_owf_v2("Password", "User", "Domain"),
        &[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef],
        &[0xaa; 8],
        [0; 8],
        field(&challenge, 40).unwrap(),
    );
    assert_eq!(response, payload(&hex(SPEC_AUTHENTICATE), NT_RESPONSE));
    assert_eq!(
        session_base_key.to_vec(),
        hex("8d e4 0c ca db c1 4a 82 f1 5c b0 ad 0d e9 5c a3")
    );
}

#[test]
fn answers_the_spec_challenge_bound_to_the_server_and_connection() {
    let negotiate = negotiate();
    let challenge = hex(SPEC_CHALLENGE);
    let identity = Identity::new("Domain\\User", "Password");
    let message = answer(
        &negotiate,
        &Challenge::parse(&challenge).unwrap(),
        &identity,
        &bound(),
        [0xaa; 8],
        0,
    )
    .unwrap();
    let printed = hex(SPEC_AUTHENTICATE);
    // The LMv2 response of 4.2.4.2.1, and the names as given.
    for at in [LM_RESPONSE, DOMAIN, USER] {
        assert_eq!(
            payload(&message, at),
            payload(&printed, at),
            "field at {at}"
        );
    }
    // The blob of 4.2.4.1.3 up to the end of the server's AV pairs, then
    // the channel bindings' hash and the server's name.
    let blob = &payload(&message, NT_RESPONSE)[16..];
    let printed_blob = &payload(&printed, NT_RESPONSE)[16..];
    let servers = printed_blob.len() - 8;
    assert_eq!(blob[..servers], printed_blob[..servers]);
    let bindings: [u8; 16] = Md5::digest(BINDINGS).into();
    assert_eq!(
        sent_pairs(&message)[2..],
        [
            (MSV_AV_CHANNEL_BINDINGS, bindings.to_vec()),
            (MSV_AV_TARGET_NAME, utf16le(SPN)),
        ]
    );
    // No workstation name, and without key exchange no session key.
    assert!(payload(&message, WORKSTATION).is_empty());
    assert!(payload(&message, SESSION_KEY).is_empty());
    assert_eq!(message[..12], printed[..12]);
    assert_eq!(u32_at(&message, 60), 0xe28a_8233 & FLAGS);
    // Without the server's time there is no MIC: the payload follows the
    // Version field, which is there and all zero.
    assert_eq!(message[64..72], [0; 8]);
    assert_eq!(payload_start(&message), Some(72));
    let signed_in = verify(&negotiate, &challenge, &message, "Password").unwrap();
    assert_eq!(
        (signed_in.user.as_str(), signed_in.domain.as_str()),
        ("User", "Domain")
    );
    assert!(!signed_in.mic);
    assert_eq!(signed_in.channel_bindings, Some(bindings));
    assert_eq!(signed_in.target_name.as_deref(), Some(SPN));
}

#[test]
fn with_the_servers_time_a_mic_covers_all_three_messages() {
    let time = 0x01db_4c2a_1234_5678_u64.to_le_bytes();
    let target_info = av_pairs(&[(NB_DOMAIN_NAME, &utf16le("EXAMPLE")), (TIMESTAMP, &time)]);
    let negotiate = negotiate();
    let challenge = challenge_message(WINDOWS_FLAGS, [7; 8], &target_info);
    let identity = Identity::new("ana@example.com", "s3cret");
    let message = answer(
        &negotiate,
        &Challenge::parse(&challenge).unwrap(),
        &identity,
        &bound(),
        [0xaa; 8],
        42,
    )
    .unwrap();
    // The LMv2 response is left out as zeros.
    assert_eq!(payload(&message, LM_RESPONSE), [0; 24]);
    // NTProofStr, then the blob: its header, the server's time, the client
    // challenge, and the server's AV pairs as sent, then MsvAvFlags with
    // the MIC bit.
    let nt_response = payload(&message, NT_RESPONSE);
    assert_eq!(nt_response[24..32], time);
    assert_eq!(nt_response[32..40], [0xaa; 8]);
    let servers = target_info.len() - 4;
    assert_eq!(nt_response[44..44 + servers], target_info[..servers]);
    assert_eq!(
        sent_pairs(&message)[2],
        (MSV_AV_FLAGS, AV_FLAG_MIC.to_le_bytes().to_vec())
    );
    // The MIC sits after the Version field, and the payload after it.
    assert_ne!(message[72..88], [0; 16]);
    assert_eq!(payload_start(&message), Some(88));
    // A user principal name goes with an empty domain.
    assert!(payload(&message, DOMAIN).is_empty());
    assert_eq!(payload(&message, USER), utf16le("ana@example.com"));
    let signed_in = verify(&negotiate, &challenge, &message, "s3cret").unwrap();
    assert!(signed_in.mic);
    assert!(verify(&negotiate, &challenge, &message, "wrong").is_none());
    // Flags changed on the way in any of the messages leave the NTLMv2
    // response right but the MIC wrong.
    let mut downgraded = challenge.clone();
    downgraded[20..24]
        .copy_from_slice(&(WINDOWS_FLAGS & !NEGOTIATE_EXTENDED_SESSIONSECURITY).to_le_bytes());
    assert!(verify(&negotiate, &downgraded, &message, "s3cret").is_none());
    let mut downgraded = negotiate.clone();
    downgraded[12] &= !(NEGOTIATE_UNICODE as u8);
    assert!(verify(&downgraded, &challenge, &message, "s3cret").is_none());
    let mut downgraded = message.clone();
    downgraded[60] &= !(NEGOTIATE_UNICODE as u8);
    assert!(verify(&negotiate, &challenge, &downgraded, "s3cret").is_none());
}

#[test]
fn keeps_the_servers_flags_and_sets_its_own_bindings() {
    let time = 0x01db_4c2a_1234_5678_u64.to_le_bytes();
    let target_info = av_pairs(&[
        (NB_DOMAIN_NAME, &utf16le("EXAMPLE")),
        (MSV_AV_FLAGS, &1_u32.to_le_bytes()),
        (TIMESTAMP, &time),
        (MSV_AV_TARGET_NAME, &utf16le("HTTP/elsewhere.example.com")),
        (MSV_AV_CHANNEL_BINDINGS, &[0xff; 16]),
    ]);
    let challenge = challenge_message(WINDOWS_FLAGS, [7; 8], &target_info);
    let unbound = Binding {
        target_name: SPN,
        channel_bindings: None,
    };
    let message = answer(
        &negotiate(),
        &Challenge::parse(&challenge).unwrap(),
        &Identity::new("ana", "s3cret"),
        &unbound,
        [0xaa; 8],
        0,
    )
    .unwrap();
    // The server's flags with the MIC bit, and an all-zero hash for no
    // channel bindings.
    assert_eq!(
        sent_pairs(&message),
        [
            (NB_DOMAIN_NAME, utf16le("EXAMPLE")),
            (TIMESTAMP, time.to_vec()),
            (MSV_AV_FLAGS, 3_u32.to_le_bytes().to_vec()),
            (MSV_AV_CHANNEL_BINDINGS, vec![0; 16]),
            (MSV_AV_TARGET_NAME, utf16le(SPN)),
        ]
    );
}

#[test]
fn without_the_servers_time_the_blob_carries_the_clients() {
    let challenge = Challenge::parse(&hex(SPEC_CHALLENGE)).unwrap();
    let now = 0x01db_4c2a_8765_4321_u64;
    let identity = Identity::new("User", "Password");
    let message = answer(&negotiate(), &challenge, &identity, &bound(), [1; 8], now).unwrap();
    assert_eq!(payload(&message, NT_RESPONSE)[24..32], now.to_le_bytes());
    assert_eq!(payload(&message, LM_RESPONSE).len(), 24);
    assert_ne!(payload(&message, LM_RESPONSE), [0; 24]);
}

#[test]
fn the_negotiate_message_names_nothing_about_the_device() {
    let message = negotiate();
    assert_eq!(
        message,
        hex("
            4e 54 4c 4d 53 53 50 00 01 00 00 00 05 82 08 a0
            00 00 00 00 28 00 00 00 00 00 00 00 28 00 00 00
            00 00 00 00 00 00 00 00")
    );
}

#[test]
fn reads_the_user_name_as_typed() {
    let split = |name| {
        let identity = Identity::new(name, "");
        (identity.domain, identity.user)
    };
    assert_eq!(split("EXAMPLE\\ana"), ("EXAMPLE", "ana"));
    assert_eq!(split("ana@example.com"), ("", "ana@example.com"));
    assert_eq!(split("ana"), ("", "ana"));
}

#[test]
fn capitalizes_user_names_as_windows_does() {
    let upper = |name| utf16le_upper(name);
    assert_eq!(upper("ana@example.com"), utf16le("ANA@EXAMPLE.COM"));
    // Letters Microsoft's table maps, and those it leaves alone: ß, the
    // dotless ı and the final ς.
    assert_eq!(upper("ştefan"), utf16le("ŞTEFAN"));
    assert_eq!(upper("ștefan"), utf16le("ȘTEFAN"));
    assert_eq!(upper("straße"), utf16le("STRAßE"));
    assert_eq!(upper("aydın"), utf16le("AYDıN"));
    assert_eq!(upper("νίκος"), utf16le("ΝΊΚΟς"));
    assert_eq!(upper("ᾳ"), utf16le("ᾼ"));
    assert_eq!(upper("ნიკა"), utf16le("ნიკა"));
    // Each UTF-16 code unit on its own, so nothing outside the BMP.
    assert_eq!(upper("𐐨"), utf16le("𐐨"));

    // A lookup table needs its keys in order.
    assert!(UPPER_CASE.is_sorted_by(|a, b| a.0 < b.0));
    assert!(UPPER_CASE.iter().all(|&(lower, upper)| lower != upper));
}

#[test]
fn refuses_challenges_it_cant_answer_safely() {
    let target_info = av_pairs(&[(NB_DOMAIN_NAME, &utf16le("EXAMPLE"))]);
    let parse = |message: &[u8]| Challenge::parse(message).map(drop);
    assert_eq!(
        parse(b"HTTP/1.1 401"),
        Err(NtlmError("it isn't an NTLM challenge"))
    );
    assert_eq!(
        parse(&challenge_message(
            WINDOWS_FLAGS & !NEGOTIATE_UNICODE,
            [0; 8],
            &target_info
        )),
        Err(NtlmError("it doesn't offer Unicode user names"))
    );
    // NTLMv1 only: no target information.
    assert_eq!(
        parse(&challenge_message(
            WINDOWS_FLAGS & !NEGOTIATE_TARGET_INFO,
            [0; 8],
            &[]
        )),
        Err(NtlmError("it only allows NTLMv1"))
    );
    // An AV pair longer than what follows, and no MsvAvEOL.
    assert_eq!(
        parse(&challenge_message(
            WINDOWS_FLAGS,
            [0; 8],
            &[2, 0, 9, 0, 1, 2]
        )),
        Err(CUT_SHORT)
    );
    assert_eq!(
        parse(&challenge_message(WINDOWS_FLAGS, [0; 8], &[2, 0, 0, 0])),
        Err(CUT_SHORT)
    );
    let mut pointing_past = challenge_message(WINDOWS_FLAGS, [0; 8], &target_info);
    pointing_past[44] = 0xf0;
    assert_eq!(
        parse(&pointing_past),
        Err(NtlmError("a field points past its end"))
    );
    assert_eq!(
        parse(&challenge_message(
            WINDOWS_FLAGS,
            [0; 8],
            &av_pairs(&[(MSV_AV_FLAGS, &[1, 0])])
        )),
        Err(NtlmError("its flags aren't 4 bytes"))
    );
    // Target information that leaves no room in the NTLMv2 response for
    // the client's AV pairs.
    let huge = vec![0; 65_420];
    let challenge = Challenge::parse(&challenge_message(
        WINDOWS_FLAGS,
        [0; 8],
        &av_pairs(&[(NB_DOMAIN_NAME, &huge)]),
    ))
    .unwrap();
    assert_eq!(
        answer(
            &negotiate(),
            &challenge,
            &Identity::new("ana", "s3cret"),
            &bound(),
            [0; 8],
            0
        ),
        Err(NtlmError("its target information is too long"))
    );
}
