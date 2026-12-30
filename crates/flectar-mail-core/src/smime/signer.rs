//! RFC 8550 §3. Only compare actual mailboxes. A name from the subject,
//! including the common name, cannot serve as a sender address.

use super::{Address, Failure, Result, Signature, signature::Checked};
use cms::{
    der::{
        Encode,
        asn1::Ia5StringRef,
        oid::db::{
            rfc3280::EMAIL_ADDRESS,
            rfc5280::{
                ANY_EXTENDED_KEY_USAGE, ID_CE_BASIC_CONSTRAINTS, ID_CE_EXT_KEY_USAGE,
                ID_CE_KEY_USAGE, ID_CE_SUBJECT_ALT_NAME, ID_KP_EMAIL_PROTECTION,
            },
        },
    },
    x509_cert::ext::pkix::{
        BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAltName, name::GeneralName,
    },
};
use mail_parser::{HeaderName, Message};
use sha2::{Digest, Sha256};

pub(super) fn describe(headers: &Message<'_>, checked: Checked) -> Result<Signature> {
    let tbs = checked.certificate.tbs_certificate();
    if tbs.extensions().is_some_and(|exts| {
        exts.iter().any(|e| {
            e.critical
                && !matches!(
                    e.extn_id,
                    ID_CE_BASIC_CONSTRAINTS
                        | ID_CE_EXT_KEY_USAGE
                        | ID_CE_KEY_USAGE
                        | ID_CE_SUBJECT_ALT_NAME
                )
        })
    }) {
        return Err(Failure::Unsupported);
    }
    let mut addresses = Vec::new();
    if let Some((_, names)) = tbs.get_extension::<SubjectAltName>()? {
        for name in names.0 {
            if let GeneralName::Rfc822Name(address) = name {
                add(&mut addresses, address.as_str())?;
            }
        }
    }
    if addresses.is_empty() {
        for field in tbs.subject().iter().filter(|a| a.oid == EMAIL_ADDRESS) {
            add(
                &mut addresses,
                field.value.decode_as::<Ia5StringRef<'_>>()?.as_str(),
            )?;
        }
    }
    let email_signing = !tbs
        .get_extension::<BasicConstraints>()?
        .is_some_and(|(_, c)| c.ca)
        && tbs
            .get_extension::<KeyUsage>()?
            .is_none_or(|(_, k)| k.digital_signature() || k.non_repudiation())
        && tbs
            .get_extension::<ExtendedKeyUsage>()?
            .is_none_or(|(_, k)| {
                k.0.contains(&ID_KP_EMAIL_PROTECTION) || k.0.contains(&ANY_EXTENDED_KEY_USAGE)
            });
    if !email_signing {
        return Err(Failure::WrongUsage);
    }
    let validity = tbs.validity();
    Ok(Signature {
        from: compare(headers, HeaderName::From, &addresses),
        sender: compare(headers, HeaderName::Sender, &addresses),
        addresses,
        fingerprint: format!("{:X}", Sha256::digest(checked.certificate.to_der()?)),
        not_before: validity.not_before.to_unix_duration().as_secs() as i64,
        not_after: validity.not_after.to_unix_duration().as_secs() as i64,
        signing_time: checked.signing_time,
        signed: checked.signed,
    })
}

fn mailbox(value: &str) -> bool {
    value.len() <= 255
        && value.bytes().all(|b| b.is_ascii_graphic())
        && value.parse::<lettre::Address>().is_ok()
}

fn add(addresses: &mut Vec<String>, email: &str) -> Result<()> {
    if !mailbox(email) {
        return Err(Failure::Unsupported);
    }
    if addresses.len() >= 16 {
        return Err(Failure::Limit);
    }
    addresses.push(email.to_owned());
    Ok(())
}

fn compare(headers: &Message<'_>, name: HeaderName<'static>, addresses: &[String]) -> Address {
    let mut values = headers.header_values(name);
    let Some(value) = values.next() else {
        return Address::Missing;
    };
    let Some([one]) = value.as_address().and_then(|a| a.as_list()) else {
        return Address::Ambiguous;
    };
    let Some(email) = one.address().filter(|s| mailbox(s)) else {
        return Address::Ambiguous;
    };
    if values.next().is_some() {
        return Address::Ambiguous;
    }
    Address::Single {
        email: email.to_owned(),
        listed: addresses.iter().any(|a| a.eq_ignore_ascii_case(email)),
    }
}
