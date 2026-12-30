//! RFC 5035 §5.4.1. The first identifier names the signer's certificate.
//! Further identifiers and policies are for path validation, which this
//! reader does not perform.

use super::{Failure, Result};
use der::{
    Any, Encode, Sequence,
    asn1::OctetString,
    oid::db::rfc5912::{ID_SHA_256, ID_SHA_384, ID_SHA_512},
};
use ring::digest;
use spki::AlgorithmIdentifierOwned;
use x509_cert::{
    Certificate,
    ext::pkix::{
        CertificatePolicies,
        name::{GeneralName, GeneralNames},
    },
    serial_number::SerialNumber,
};

#[derive(Sequence)]
struct SigningCertificateV2 {
    certs: Vec<CertificateId>,
    policies: Option<CertificatePolicies>,
}

#[derive(Sequence)]
struct CertificateId {
    algorithm: Option<AlgorithmIdentifierOwned>,
    hash: OctetString,
    issuer_serial: Option<IssuerSerial>,
}

#[derive(Sequence)]
struct IssuerSerial {
    issuer: GeneralNames,
    serial: SerialNumber,
}

pub(super) fn check(value: &Any, cert: &Certificate) -> Result<()> {
    let ids = value.decode_as::<SigningCertificateV2>()?;
    let first = ids.certs.first().ok_or(Failure::Malformed)?;
    let algorithm = match &first.algorithm {
        None => &digest::SHA256,
        Some(a) if super::signature::no_params(a) => match a.oid {
            ID_SHA_256 => &digest::SHA256,
            ID_SHA_384 => &digest::SHA384,
            ID_SHA_512 => &digest::SHA512,
            _ => return Err(Failure::Unsupported),
        },
        _ => return Err(Failure::Malformed),
    };
    if digest::digest(algorithm, &cert.to_der()?).as_ref() != first.hash.as_bytes() {
        return Err(Failure::Mismatch);
    }
    if let Some(id) = &first.issuer_serial {
        let tbs = cert.tbs_certificate();
        if &id.serial != tbs.serial_number()
            || !matches!(id.issuer.as_slice(), [GeneralName::DirectoryName(name)] if name == tbs.issuer())
        {
            return Err(Failure::Mismatch);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smime::envelope;
    use cms::{cert::CertificateChoices, content_info::ContentInfo, signed_data::SignedData};
    use der::{Decode, oid::db::rfc5911::ID_AA_SIGNING_CERTIFICATE_V_2};

    #[test]
    fn compare_the_certificate_hash_and_issuer_serial() {
        let input = envelope::read(include_bytes!("examples/cades.eml")).unwrap();
        let data = ContentInfo::from_der(&input.cms)
            .unwrap()
            .content
            .decode_as::<SignedData>()
            .unwrap();
        let certificates = data.certificates.unwrap();
        let CertificateChoices::Certificate(cert) = &certificates.0.as_slice()[0] else {
            panic!()
        };
        let attrs = data.signer_infos.0.as_slice()[0]
            .signed_attrs
            .as_ref()
            .unwrap();
        let attr = attrs
            .iter()
            .find(|a| a.oid == ID_AA_SIGNING_CERTIFICATE_V_2)
            .unwrap();
        let value = &attr.values.as_slice()[0];
        let mut ids = value.decode_as::<SigningCertificateV2>().unwrap();
        let check_id = |ids: &SigningCertificateV2| check(&Any::encode_from(ids).unwrap(), cert);
        assert!(check_id(&ids).is_ok());
        ids.certs[0].issuer_serial = Some(IssuerSerial {
            issuer: vec![GeneralName::DirectoryName(
                cert.tbs_certificate().issuer().clone(),
            )],
            serial: cert.tbs_certificate().serial_number().clone(),
        });
        assert!(check_id(&ids).is_ok());
        ids.certs[0].issuer_serial.as_mut().unwrap().serial = SerialNumber::from(2u32);
        assert_eq!(check_id(&ids), Err(Failure::Mismatch));
        ids.certs[0].issuer_serial = None;
        ids.certs[0].hash = OctetString::new(vec![0; 32]).unwrap();
        assert_eq!(check_id(&ids), Err(Failure::Mismatch));
    }
}
