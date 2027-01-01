//! RFC 5035 §5.4.1. The first identifier names the signer's certificate.
//! Further identifiers or policies may constrain the acceptable path.
//! The system's default email policy alone cannot establish that path.

use super::{Failure, Result, trust::Binding};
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

#[derive(Clone, Sequence)]
struct CertificateId {
    algorithm: Option<AlgorithmIdentifierOwned>,
    hash: OctetString,
    issuer_serial: Option<IssuerSerial>,
}

#[derive(Clone, Sequence)]
struct IssuerSerial {
    issuer: GeneralNames,
    serial: SerialNumber,
}

pub(super) fn identifier(cert: &Certificate) -> der::Result<Any> {
    let tbs = cert.tbs_certificate();
    let hash = digest::digest(&digest::SHA256, &cert.to_der()?);
    Any::encode_from(&SigningCertificateV2 {
        certs: vec![CertificateId {
            algorithm: None, // SHA-256 is the DEFAULT.
            hash: OctetString::new(hash.as_ref())?,
            issuer_serial: Some(IssuerSerial {
                issuer: vec![GeneralName::DirectoryName(tbs.issuer().clone())],
                serial: tbs.serial_number().clone(),
            }),
        }],
        policies: None,
    })
}

pub(super) fn check(value: &Any, cert: &Certificate) -> Result<Binding> {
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
    Ok(if ids.certs.len() == 1 && ids.policies.is_none() {
        Binding::Signer
    } else {
        Binding::Restricted
    })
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
        assert_eq!(check_id(&ids), Ok(Binding::Signer));
        ids.certs.push(ids.certs[0].clone());
        assert_eq!(check_id(&ids), Ok(Binding::Restricted));
        ids.certs.pop();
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
