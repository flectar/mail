//! The channel bindings that tie an NTLM sign-in to its TLS connection, so
//! that a server with Extended Protection turns away a sign-in relayed from
//! another connection: the `tls-server-end-point` binding of RFC 5929, in a
//! gss_channel_bindings_struct (RFC 2744 3.11) written out as RFC 4121
//! 4.1.1.2 does for hashing.

use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

/// The application data's prefix: the binding type's name and a colon
/// (RFC 5056 2.1).
const PREFIX: &[u8] = b"tls-server-end-point:";

/// ClientChannelBindingsUnhashed (MS-NLMP 3.1.1.2) of a TLS connection
/// whose server sent `certificate` first, or `None` where its signature
/// algorithm leaves the binding undefined. The struct names no addresses,
/// so their types and lengths are zero, and its application data is the
/// prefix and the certificate's hash.
pub(super) fn tls_server_end_point(certificate: &[u8]) -> Option<Vec<u8>> {
    let hash = end_point_hash(certificate)?;
    let len = (PREFIX.len() + hash.len()) as u32;
    let mut bindings = vec![0; 16];
    bindings.extend_from_slice(&len.to_le_bytes());
    bindings.extend_from_slice(PREFIX);
    bindings.extend_from_slice(&hash);
    Some(bindings)
}

/// The certificate's hash as RFC 5929 4.1 picks it: with the hash function
/// of its signature algorithm, but SHA-256 in place of MD5 and SHA-1.
fn end_point_hash(certificate: &[u8]) -> Option<Vec<u8>> {
    Some(match signature_hash(certificate)? {
        Hash::Md5 | Hash::Sha1 | Hash::Sha256 => Sha256::digest(certificate).to_vec(),
        Hash::Sha224 => Sha224::digest(certificate).to_vec(),
        Hash::Sha384 => Sha384::digest(certificate).to_vec(),
        Hash::Sha512 => Sha512::digest(certificate).to_vec(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hash {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

// DER tags (X.690 8.1.2).
const SEQUENCE: u8 = 0x30;
const OBJECT_IDENTIFIER: u8 = 0x06;
/// The [0] that holds the hashAlgorithm of RSASSA-PSS parameters.
const PSS_HASH_ALGORITHM: u8 = 0xa0;

/// id-RSASSA-PSS, whose parameters name its hash (RFC 4055 3.1).
const RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];

/// Signature algorithms that use a single hash function, by the contents of
/// their object identifiers: RSA (RFC 3279 2.2.1, RFC 4055 5), DSA
/// (RFC 3279 2.2.2, RFC 5758 3.1) and ECDSA (RFC 3279 2.2.3, RFC 5758 3.2).
const SIGNATURE_HASHES: &[(&[u8], Hash)] = &[
    (
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x04],
        Hash::Md5,
    ),
    (
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x05],
        Hash::Sha1,
    ),
    (
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0e],
        Hash::Sha224,
    ),
    (
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b],
        Hash::Sha256,
    ),
    (
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c],
        Hash::Sha384,
    ),
    (
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d],
        Hash::Sha512,
    ),
    (&[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x03], Hash::Sha1),
    (
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x01],
        Hash::Sha224,
    ),
    (
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x02],
        Hash::Sha256,
    ),
    (&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x01], Hash::Sha1),
    (
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x01],
        Hash::Sha224,
    ),
    (
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02],
        Hash::Sha256,
    ),
    (
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03],
        Hash::Sha384,
    ),
    (
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04],
        Hash::Sha512,
    ),
];

/// Hash functions by the contents of their object identifiers: those that
/// RSASSA-PSS parameters may name (RFC 4055 2.1, 3.1).
const HASHES: &[(&[u8], Hash)] = &[
    (&[0x2b, 0x0e, 0x03, 0x02, 0x1a], Hash::Sha1),
    (
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x04],
        Hash::Sha224,
    ),
    (
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01],
        Hash::Sha256,
    ),
    (
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02],
        Hash::Sha384,
    ),
    (
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03],
        Hash::Sha512,
    ),
];

/// The hash function of the certificate's signatureAlgorithm (RFC 5280
/// 4.1.1.2), when it has a single one.
fn signature_hash(certificate: &[u8]) -> Option<Hash> {
    let (SEQUENCE, certificate, _) = element(certificate)? else {
        return None;
    };
    // tbsCertificate, then signatureAlgorithm.
    let (SEQUENCE, _, rest) = element(certificate)? else {
        return None;
    };
    let (SEQUENCE, algorithm, _) = element(rest)? else {
        return None;
    };
    let (OBJECT_IDENTIFIER, oid, parameters) = element(algorithm)? else {
        return None;
    };
    if oid == RSASSA_PSS {
        return pss_hash(parameters);
    }
    known(SIGNATURE_HASHES, oid)
}

/// The hash function of RSASSA-PSS parameters: their hashAlgorithm, which
/// is SHA-1 when left out (RFC 4055 3.1).
fn pss_hash(parameters: &[u8]) -> Option<Hash> {
    let (SEQUENCE, parameters, _) = element(parameters)? else {
        return None;
    };
    let Some((PSS_HASH_ALGORITHM, hash_algorithm, _)) = element(parameters) else {
        return Some(Hash::Sha1);
    };
    let (SEQUENCE, algorithm, _) = element(hash_algorithm)? else {
        return None;
    };
    let (OBJECT_IDENTIFIER, oid, _) = element(algorithm)? else {
        return None;
    };
    known(HASHES, oid)
}

fn known(table: &[(&[u8], Hash)], oid: &[u8]) -> Option<Hash> {
    table
        .iter()
        .find(|(known, _)| *known == oid)
        .map(|&(_, hash)| hash)
}

/// The DER element `der` starts with: its tag, its contents and what
/// follows it (X.690 8.1). Lengths of up to four bytes are read, which
/// covers any certificate.
fn element(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = der.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if !(1..=4).contains(&count) {
            return None;
        }
        let (bytes, rest) = rest.split_at_checked(count)?;
        let len = bytes
            .iter()
            .fold(0, |len, &byte| (len << 8) | usize::from(byte));
        (len, rest)
    };
    let (contents, rest) = rest.split_at_checked(len)?;
    Some((tag, contents, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;

    /// The test servers' certificate, signed with sha256WithRSAEncryption.
    const CERT: &str = include_str!("../../tests/fixtures/tls/server.pem");

    fn der(pem: &str) -> Vec<u8> {
        let base64: String = pem
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        BASE64.decode(base64).unwrap()
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// A DER element with short contents.
    fn short(tag: u8, contents: &[u8]) -> Vec<u8> {
        [&[tag, contents.len() as u8][..], contents].concat()
    }

    /// The outline of a certificate signed with `oid` and `parameters`: an
    /// empty tbsCertificate, the signatureAlgorithm and an empty signature.
    fn signed_with(oid: &[u8], parameters: &[u8]) -> Vec<u8> {
        let algorithm = short(
            SEQUENCE,
            &[&short(OBJECT_IDENTIFIER, oid)[..], parameters].concat(),
        );
        short(
            SEQUENCE,
            &[&short(SEQUENCE, &[])[..], &algorithm, &short(0x03, &[0])].concat(),
        )
    }

    #[test]
    fn binds_to_the_certificate_the_server_sent() {
        let certificate = der(CERT);
        let bindings = tls_server_end_point(&certificate).unwrap();
        // Two unspecified, empty addresses: their types and lengths.
        assert_eq!(bindings[..16], [0; 16]);
        assert_eq!(bindings[16..20], 53_u32.to_le_bytes());
        assert_eq!(&bindings[20..41], b"tls-server-end-point:");
        // As `openssl x509 -outform der | sha256sum` prints it.
        assert_eq!(
            bindings[41..],
            hex("8f6ad8e366784bf4d887caa67fc7d6e5919328ff76eac1aac1e1c2713603f75d")
        );
    }

    #[test]
    fn hashes_with_the_signature_algorithms_hash() {
        const SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
        const SHA1_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x05];
        const DSA_WITH_SHA224: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x01];
        const ECDSA_WITH_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
        const ECDSA_WITH_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
        const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
        const ED25519: &[u8] = &[0x2b, 0x65, 0x70];
        const NULL: &[u8] = &[0x05, 0x00];

        let hash = |certificate: &[u8]| end_point_hash(certificate);
        let certificate = signed_with(SHA256_WITH_RSA, NULL);
        assert_eq!(
            hash(&certificate),
            Some(Sha256::digest(&certificate).to_vec())
        );
        // SHA-256 in place of SHA-1.
        let certificate = signed_with(SHA1_WITH_RSA, NULL);
        assert_eq!(
            hash(&certificate),
            Some(Sha256::digest(&certificate).to_vec())
        );
        let certificate = signed_with(DSA_WITH_SHA224, &[]);
        assert_eq!(
            hash(&certificate),
            Some(Sha224::digest(&certificate).to_vec())
        );
        let certificate = signed_with(ECDSA_WITH_SHA384, &[]);
        assert_eq!(
            hash(&certificate),
            Some(Sha384::digest(&certificate).to_vec())
        );
        let certificate = signed_with(ECDSA_WITH_SHA512, &[]);
        assert_eq!(
            hash(&certificate),
            Some(Sha512::digest(&certificate).to_vec())
        );

        // RSASSA-PSS names its hash in its parameters, and SHA-1 by leaving
        // it out.
        let sha384 = short(
            PSS_HASH_ALGORITHM,
            &short(
                SEQUENCE,
                &[&short(OBJECT_IDENTIFIER, SHA384)[..], NULL].concat(),
            ),
        );
        let salt = short(0xa2, &short(0x02, &[48]));
        let certificate = signed_with(RSASSA_PSS, &short(SEQUENCE, &[&sha384[..], &salt].concat()));
        assert_eq!(
            hash(&certificate),
            Some(Sha384::digest(&certificate).to_vec())
        );
        let certificate = signed_with(RSASSA_PSS, &short(SEQUENCE, &salt));
        assert_eq!(
            hash(&certificate),
            Some(Sha256::digest(&certificate).to_vec())
        );

        // EdDSA signs without a separate hash, which leaves the binding
        // undefined, and so does anything that isn't a certificate.
        assert_eq!(tls_server_end_point(&signed_with(ED25519, &[])), None);
        let certificate = der(CERT);
        let broken: [&[u8]; 3] = [&certificate[..40], b"not a certificate", &[]];
        for broken in broken {
            assert_eq!(tls_server_end_point(broken), None);
        }
    }
}
