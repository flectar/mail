//! Windows returns a P-256 signature as two fixed-width fields. CMS
//! carries the same integers as an ECDSA-Sig-Value (RFC 5753 §7.2).
use super::{Result, SigningError};
use der::{Encode, Sequence, asn1::UintRef};

#[derive(Sequence)]
struct Ecdsa<'a> {
    r: UintRef<'a>,
    s: UintRef<'a>,
}

pub(super) fn p256_der(bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() != 64 {
        return Err(SigningError::Failed);
    }
    let (r, s) = bytes.split_at(32);
    Ecdsa {
        r: UintRef::new(r).map_err(|_| SigningError::Failed)?,
        s: UintRef::new(s).map_err(|_| SigningError::Failed)?,
    }
    .to_der()
    .map_err(|_| SigningError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_both_fields_as_positive_minimal_integers() {
        let mut fields = [0; 64];
        fields[31] = 128;
        fields[63] = 1;
        assert_eq!(p256_der(&fields).unwrap(), [0x30, 7, 2, 2, 0, 128, 2, 1, 1]);
        fields.swap(31, 63);
        assert_eq!(p256_der(&fields).unwrap(), [0x30, 7, 2, 1, 1, 2, 2, 0, 128]);
        assert_eq!(p256_der(&fields[..63]), Err(SigningError::Failed));
        assert_eq!(p256_der(&[0; 65]), Err(SigningError::Failed));
    }
}
