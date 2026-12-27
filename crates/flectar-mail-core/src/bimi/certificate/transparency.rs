//! Certificate Transparency (RFC 6962): a mark certificate carries proof that
//! it was entered in a public log, where anyone can find one that an
//! authority should never have issued. One without it counts for nothing.

use super::*;
use sha2::{Digest, Sha256};

/// The logs that mark certificates are entered in, by their public keys
/// (ECDSA P-256). Appendix F of the BIMI Group's requirements for mark
/// certificates names one, <https://gorgon.ct.digicert.com/log>.
const LOGS: [&[u8]; 1] = [&[
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04, 0x6c, 0x48, 0x96, 0x96, 0xe2,
    0x43, 0x22, 0xa5, 0xa2, 0xf0, 0x96, 0xde, 0x09, 0x27, 0xd1, 0xdd, 0x5d, 0xa4, 0xfd, 0xae, 0x6c,
    0xf5, 0x7b, 0x59, 0xbf, 0xe1, 0xd4, 0xe6, 0xef, 0xe0, 0x53, 0xd3, 0x52, 0x62, 0x75, 0x86, 0xc0,
    0x4a, 0x04, 0x5b, 0xa2, 0x0a, 0xee, 0x7e, 0x8b, 0x7a, 0x17, 0xeb, 0x24, 0xbd, 0xf3, 0x9c, 0x25,
    0x00, 0x0b, 0x46, 0xb2, 0x11, 0xa7, 0xa2, 0x15, 0x0b, 0xa2, 0x6c,
]];
/// How much of such a key comes before the point on the curve.
const KEY_HEAD: usize = 26;

/// The certificate's proofs, 1.3.6.1.4.1.11129.2.4.2.
const PROOFS: &[u8] = &[43, 6, 1, 4, 1, 0xd6, 0x79, 2, 4, 2];

/// Whether a log has signed that it holds `certificate`, which one of
/// `issuers` issued.
pub(super) fn is_logged(certificate: &[u8], issuers: &[&[u8]], now: UnixTime) -> bool {
    let Some(proofs) = extension(certificate, PROOFS)
        .and_then(|proofs| inside(proofs, OCTET_STRING))
        .and_then(|list| prefixed(list, 2))
        .map(|(list, _)| list)
    else {
        return false;
    };
    let Some(entry) = without_proofs(certificate) else {
        return false;
    };
    let mut rest = proofs;
    std::iter::from_fn(|| {
        let (proof, after) = prefixed(rest, 2)?;
        rest = after;
        Some(proof)
    })
    .any(|proof| {
        issuers
            .iter()
            .filter_map(|issuer| public_key(issuer))
            .any(|issuer| holds(proof, &entry, issuer, now).is_some())
    })
}

/// Checks one proof (RFC 6962 section 3.2) for what the log was given.
fn holds(proof: &[u8], entry: &[u8], issuer: &[u8], now: UnixTime) -> Option<()> {
    let (version, rest) = proof.split_at_checked(1)?;
    let (log, rest) = rest.split_at_checked(32)?;
    let (time, rest) = rest.split_at_checked(8)?;
    let (extensions, rest) = prefixed(rest, 2)?;
    // SHA-256 with ECDSA.
    let signature = prefixed(rest.strip_prefix(&[4, 3])?, 2)?.0;
    let entered = u64::from_be_bytes(time.try_into().ok()?);
    if version != [0] || entered / 1000 > now.as_secs() {
        return None;
    }
    let key = LOGS
        .into_iter()
        .find(|key| Sha256::digest(key).as_slice() == log)?;

    // Version 1, a proof, when, and an entry made before the certificate.
    let mut signed = vec![0, 0];
    signed.extend(time);
    signed.extend([0, 1]);
    signed.extend(Sha256::digest(issuer));
    signed.extend(&u32::try_from(entry.len()).ok()?.to_be_bytes()[1..]);
    signed.extend(entry);
    signed.extend(u16::try_from(extensions.len()).ok()?.to_be_bytes());
    signed.extend(extensions);
    ring::signature::UnparsedPublicKey::new(
        &ring::signature::ECDSA_P256_SHA256_ASN1,
        &key[KEY_HEAD..],
    )
    .verify(&signed, signature)
    .ok()
}

/// What follows its own length in `bytes` bytes, and what comes after it.
fn prefixed(data: &[u8], bytes: usize) -> Option<(&[u8], &[u8])> {
    let (length, rest) = data.split_at_checked(bytes)?;
    let length = length
        .iter()
        .fold(0, |length, byte| length << 8 | usize::from(*byte));
    rest.split_at_checked(length)
}

/// The certificate's signed part as the log saw it, before the proofs were
/// put in.
fn without_proofs(certificate: &[u8]) -> Option<Vec<u8>> {
    let signed = inside(inside(certificate, SEQUENCE)?, SEQUENCE)?;
    let mut fields = Vec::new();
    for (tag, whole, contents) in parts(signed) {
        if tag != EXTENSIONS {
            fields.extend(whole);
            continue;
        }
        let mut kept = Vec::new();
        for (_, whole, contents) in parts(inside(contents, SEQUENCE)?) {
            if inside(contents, OBJECT_IDENTIFIER)? != PROOFS {
                kept.extend(whole);
            }
        }
        fields.extend(wrapped(EXTENSIONS, &wrapped(SEQUENCE, &kept)));
    }
    Some(wrapped(SEQUENCE, &fields))
}

/// The values inside a constructed one, each with its tag, whole and as its
/// contents.
fn parts(mut der: &[u8]) -> impl Iterator<Item = (u8, &[u8], &[u8])> {
    std::iter::from_fn(move || {
        let (tag, contents, rest) = value(der)?;
        let whole = &der[..der.len() - rest.len()];
        der = rest;
        Some((tag, whole, contents))
    })
}

/// `contents` as a DER value.
fn wrapped(tag: u8, contents: &[u8]) -> Vec<u8> {
    let length = contents.len().to_be_bytes();
    let first = length.iter().position(|byte| *byte != 0);
    let length = &length[first.unwrap_or(length.len() - 1)..];
    let mut der = vec![tag];
    if contents.len() >= 0x80 {
        der.push(0x80 | length.len() as u8);
    }
    der.extend(length);
    der.extend(contents);
    der
}

/// A certificate's subjectPublicKeyInfo, whole.
fn public_key(certificate: &[u8]) -> Option<&[u8]> {
    let signed = inside(inside(certificate, SEQUENCE)?, SEQUENCE)?;
    // After the signature's algorithm, the issuer, the dates and the name.
    parts(signed)
        .filter(|(tag, ..)| *tag == SEQUENCE)
        .nth(4)
        .map(|(_, whole, _)| whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEN: u64 = 1_798_070_400;

    fn at(seconds: u64) -> UnixTime {
        UnixTime::since_unix_epoch(Duration::from_secs(seconds))
    }

    #[test]
    fn a_log_vouches_for_the_certificate_it_holds_alone() {
        let chain =
            Chain::from_pem(include_bytes!("../../../tests/fixtures/bimi/digicert.pem")).unwrap();
        let (certificate, issuer) = (
            chain.certificates[0].as_ref(),
            chain.certificates[1].as_ref(),
        );
        assert!(is_logged(certificate, &[issuer], at(THEN)));
        assert!(!is_logged(certificate, &[], at(THEN)));
        // Issued by someone else, or before the log could have signed.
        assert!(!is_logged(certificate, &[certificate], at(THEN)));
        assert!(!is_logged(certificate, &[issuer], at(1_500_000_000)));
        // The issuer's own certificate has no proof.
        assert!(!is_logged(issuer, &[issuer], at(THEN)));

        // One byte of the proof, then one of the certificate itself.
        let proofs = extension(certificate, PROOFS).unwrap();
        let start = proofs.as_ptr() as usize - certificate.as_ptr() as usize;
        for place in [
            start + 10,
            start + 40,
            start + proofs.len() - 1,
            certificate.len() / 2,
        ] {
            let mut changed = certificate.to_vec();
            changed[place] ^= 1;
            assert!(!is_logged(&changed, &[issuer], at(THEN)), "{place}");
        }
    }

    #[test]
    fn lengths_are_written_as_they_are_read() {
        for length in [0, 1, 127, 128, 255, 256, 70_000] {
            let contents = vec![7; length];
            let der = wrapped(SEQUENCE, &contents);
            assert_eq!(value(&der), Some((SEQUENCE, &contents[..], &[][..])));
        }
    }
}
