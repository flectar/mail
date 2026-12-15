//! Which key signed an Android copy of the app.
use super::AppSigning;
use base64::Engine;

/// Flectar's release certificate, by the SHA-256 of its DER encoding.
const FLECTAR_CERTIFICATE_SHA256: &str =
    include_str!("../../platform/android/app-signing-certificate.sha256");

impl AppSigning {
    /// A certificate, from the SHA-1 and SHA-256 digests of its DER encoding.
    pub fn from_digests(sha1: &[u8], sha256: &[u8]) -> Self {
        let sha256 = sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Self {
            flectar_key: sha256 == FLECTAR_CERTIFICATE_SHA256.trim().to_ascii_lowercase(),
            sha1: sha1
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
            microsoft_hash: base64::engine::general_purpose::STANDARD.encode(sha1),
        }
    }

    /// When Android didn't say which key signed the app. It is taken for
    /// Flectar's, so a sign-in never reaches a project that didn't ask for it.
    pub const fn unknown() -> Self {
        Self {
            flectar_key: true,
            sha1: String::new(),
            microsoft_hash: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn flectar_certificate_is_known_by_its_pin() {
        let signing = AppSigning::from_digests(
            &bytes("452f533678854ad801680fdf3e3b621835763c64"),
            &bytes(FLECTAR_CERTIFICATE_SHA256.trim()),
        );
        assert!(signing.flectar_key);
        // As keytool and Google Cloud show it, and as Microsoft Entra asks
        // for the redirect msauth://com.flectar.mail/<hash>.
        assert_eq!(
            signing.sha1,
            "45:2F:53:36:78:85:4A:D8:01:68:0F:DF:3E:3B:62:18:35:76:3C:64"
        );
        assert_eq!(signing.microsoft_hash, "RS9TNniFStgBaA/fPjtiGDV2PGQ=");
    }

    #[test]
    fn another_certificate_is_the_signers_own() {
        let signing = AppSigning::from_digests(&[0xfa; 20], &[0x72; 32]);
        assert!(!signing.flectar_key);
        assert_eq!(signing.sha1, ["FA"; 20].join(":"));
    }

    #[test]
    fn fingerprint_wraps_only_between_pairs() {
        let signing = AppSigning::from_digests(&[0xfa, 0x72, 0x01], &[0; 32]);
        assert_eq!(signing.sha1_shown(), "FA:\u{200B}72:\u{200B}01");
        assert_eq!(signing.sha1_shown().replace('\u{200B}', ""), signing.sha1);
    }

    #[test]
    fn an_unknown_key_is_taken_for_flectars() {
        assert!(AppSigning::unknown().flectar_key);
    }
}
