//! RFC 5652 §§5.1–5.5. Detached id-data with one issuer-and-serial signer.

use super::{Result, SigningAlgorithm, SigningError, SigningIdentity};
use crate::smime::{ess, signature::CMS_ALGORITHM_PROTECT};
use cms::{
    cert::{CertificateChoices, IssuerAndSerialNumber},
    content_info::{CmsVersion, ContentInfo},
    signed_data::{
        CertificateSet, EncapsulatedContentInfo, SignedAttributes, SignedData, SignerIdentifier,
        SignerInfo, SignerInfos,
    },
};
use der::{
    Any, DateTime, Decode, Encode, Sequence,
    asn1::{ObjectIdentifier, OctetString},
    oid::db::{
        rfc5911::{
            ID_AA_SIGNING_CERTIFICATE_V_2, ID_CONTENT_TYPE, ID_DATA, ID_MESSAGE_DIGEST,
            ID_SIGNED_DATA, ID_SIGNING_TIME,
        },
        rfc5912::{ECDSA_WITH_SHA_256, ID_SHA_256, SHA_256_WITH_RSA_ENCRYPTION},
    },
};
use ring::digest;
use spki::AlgorithmIdentifierOwned;
use std::time::Duration;
use x509_cert::{Certificate, attr::Attribute, time::Time};

// RFC 6211 §3.1. Bind the exact algorithms and parameters used in SignerInfo.
#[derive(Sequence)]
struct AlgorithmProtection {
    digest: AlgorithmIdentifierOwned,
    #[asn1(context_specific = "1", tag_mode = "IMPLICIT", constructed = "true")]
    signature: AlgorithmIdentifierOwned,
}

fn attribute(oid: ObjectIdentifier, value: Any) -> der::Result<Attribute> {
    Ok(Attribute {
        oid,
        values: [value].try_into()?,
    })
}

fn attributes(
    entity: &[u8],
    cert: &Certificate,
    now: Duration,
    algorithms: &AlgorithmProtection,
) -> der::Result<SignedAttributes> {
    let hash = digest::digest(&digest::SHA256, entity);
    let time = Time::from(DateTime::from_unix_duration(now)?);
    [
        attribute(ID_CONTENT_TYPE, Any::encode_from(&ID_DATA)?)?,
        attribute(
            ID_MESSAGE_DIGEST,
            Any::encode_from(&OctetString::new(hash.as_ref())?)?,
        )?,
        attribute(ID_SIGNING_TIME, Any::from_der(&time.to_der()?)?)?,
        attribute(ID_AA_SIGNING_CERTIFICATE_V_2, ess::identifier(cert)?)?,
        attribute(CMS_ALGORITHM_PROTECT, Any::encode_from(algorithms)?)?,
    ]
    .try_into()
}

pub(super) fn create(
    entity: &[u8],
    cert: Certificate,
    chain: Vec<Certificate>,
    now: Duration,
    algorithm: SigningAlgorithm,
    identity: &dyn SigningIdentity,
) -> Result<Vec<u8>> {
    let algorithms = AlgorithmProtection {
        digest: AlgorithmIdentifierOwned {
            oid: ID_SHA_256,
            parameters: None,
        },
        signature: match algorithm {
            SigningAlgorithm::RsaPkcs1Sha256 => AlgorithmIdentifierOwned {
                oid: SHA_256_WITH_RSA_ENCRYPTION,
                parameters: Some(Any::null()),
            },
            SigningAlgorithm::EcdsaP256Sha256 => AlgorithmIdentifierOwned {
                oid: ECDSA_WITH_SHA_256,
                parameters: None,
            },
        },
    };
    let attrs = attributes(entity, &cert, now, &algorithms)?;
    // Sign the SET OF encoding, never the context-specific [0] on the wire.
    let bytes = identity.sign_sha256(algorithm, &attrs.to_der()?)?;
    if bytes.is_empty() || bytes.len() > 1024 {
        return Err(SigningError::Failed);
    }
    let tbs = cert.tbs_certificate();
    let signer = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer().clone(),
            serial_number: tbs.serial_number().clone(),
        }),
        digest_alg: algorithms.digest.clone(),
        signed_attrs: Some(attrs),
        signature_algorithm: algorithms.signature,
        signature: OctetString::new(bytes)?,
        unsigned_attrs: None,
    };
    let certs: Vec<_> = std::iter::once(cert)
        .chain(chain)
        .map(CertificateChoices::Certificate)
        .collect();
    let data = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: [algorithms.digest].try_into()?,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: ID_DATA,
            econtent: None,
        },
        certificates: Some(CertificateSet(certs.try_into()?)),
        crls: None,
        signer_infos: SignerInfos([signer].try_into()?),
    };
    Ok(ContentInfo {
        content_type: ID_SIGNED_DATA,
        content: Any::encode_from(&data)?,
    }
    .to_der()?)
}
