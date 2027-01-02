//! RFC 8550 §3. Only compare actual mailboxes. A name from the subject,
//! including the common name, cannot serve as a sender address.

use super::{Address, CertificateStatus, Failure, Result, Signature, signature::Checked, trust};
use cms::{
    der::{
        Encode,
        asn1::{Ia5StringRef, ObjectIdentifier},
        oid::db::{
            rfc3280::EMAIL_ADDRESS,
            rfc5280::{
                ANY_EXTENDED_KEY_USAGE, ID_CE_BASIC_CONSTRAINTS, ID_CE_EXT_KEY_USAGE,
                ID_CE_KEY_USAGE, ID_CE_SUBJECT_ALT_NAME, ID_KP_EMAIL_PROTECTION,
            },
        },
    },
    x509_cert::Certificate,
    x509_cert::ext::pkix::{ExtendedKeyUsage, KeyUsage, SubjectAltName, name::GeneralName},
};
use mail_parser::{HeaderName, Message};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

pub(super) fn permits_mail(usage: &ExtendedKeyUsage) -> bool {
    usage.0.contains(&ID_KP_EMAIL_PROTECTION) || usage.0.contains(&ANY_EXTENDED_KEY_USAGE)
}

// RFC 8550 §4.4. The operation must also be allowed by keyUsage.
pub(super) fn mail_usage(cert: &Certificate) -> Result<Option<KeyUsage>> {
    let tbs = cert.tbs_certificate();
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
    if tbs
        .get_extension::<ExtendedKeyUsage>()?
        .is_some_and(|(_, k)| !permits_mail(&k))
    {
        return Err(Failure::WrongUsage);
    }
    Ok(tbs.get_extension::<KeyUsage>()?.map(|(_, usage)| usage))
}

pub(super) fn signing_usage(cert: &Certificate) -> Result<Option<KeyUsage>> {
    let usage = mail_usage(cert)?;
    if usage
        .as_ref()
        .is_some_and(|k| !k.digital_signature() && !k.non_repudiation())
    {
        return Err(Failure::WrongUsage);
    }
    Ok(usage)
}

pub(super) fn describe(
    headers: &Message<'_>,
    checked: Checked,
    policy: impl FnOnce(&[u8], &[Vec<u8>]) -> CertificateStatus,
    preview: impl FnOnce(&[u8]) -> Result<Option<super::Preview>>,
) -> Result<Signature> {
    let tbs = checked.certificate.tbs_certificate();
    let usage = signing_usage(&checked.certificate)?;
    let (addresses, international_address) = addresses(&checked.certificate)?;
    let validity = tbs.validity();
    let preview = preview(&checked.signed)?;
    let leaf = checked.certificate.to_der()?;
    let certificate_status = trust::evaluate(
        checked.binding,
        usage.as_ref(),
        policy(&leaf, &checked.issuers),
    );
    Ok(Signature {
        from: compare(headers, HeaderName::From, &addresses),
        sender: compare(headers, HeaderName::Sender, &addresses),
        addresses,
        international_address,
        fingerprint: format!("{:X}", Sha256::digest(leaf)),
        certificate_status,
        not_before: validity.not_before.to_unix_duration().as_secs() as i64,
        not_after: validity.not_after.to_unix_duration().as_secs() as i64,
        signing_time: checked.signing_time,
        preview,
        signed: checked.signed,
    })
}

pub(super) fn addresses(cert: &Certificate) -> Result<(Vec<String>, bool)> {
    let tbs = cert.tbs_certificate();
    let names = tbs
        .get_extension::<SubjectAltName>()?
        .map(|(_, names)| names);
    let (mut addresses, international_address) = mailboxes(names)?;
    if addresses.is_empty() && !international_address {
        for field in tbs.subject().iter().filter(|a| a.oid == EMAIL_ADDRESS) {
            if let Ok(email) = field.value.decode_as::<Ia5StringRef<'_>>() {
                add(&mut addresses, email.as_str())?;
            }
        }
    }
    Ok((addresses, international_address))
}

fn mailboxes(names: Option<SubjectAltName>) -> Result<(Vec<String>, bool)> {
    // RFC 9598 §3. Until we support comparison of international mailboxes,
    // their presence precludes falling back to an address from the subject.
    const SMTP_UTF8: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.8.9");
    let mut addresses = Vec::new();
    let mut international = false;
    if let Some(names) = names {
        for name in names.0 {
            match name {
                GeneralName::Rfc822Name(address) => add(&mut addresses, address.as_str())?,
                GeneralName::OtherName(other) if other.type_id == SMTP_UTF8 => international = true,
                _ => (),
            }
        }
    }
    Ok((addresses, international))
}

fn mailbox(value: &str) -> bool {
    value.len() <= 255
        && value.bytes().all(|b| b.is_ascii_graphic())
        && value.parse::<lettre::Address>().is_ok()
}

fn add(addresses: &mut Vec<String>, email: &str) -> Result<()> {
    if !mailbox(email) {
        return Ok(());
    }
    if addresses.len() >= 16 {
        return Err(Failure::Limit);
    }
    addresses.push(email.to_owned());
    Ok(())
}

// RFC 9598 §§3–5. An ASCII local part uses rfc822Name even with an
// international domain. Compare A-labels before any display formatting.
// Reject other mappings (including characters UTS #46 would drop).
pub(super) fn ascii_domain(domain: &str) -> Option<Cow<'_, str>> {
    if domain.is_empty() || domain.ends_with('.') || domain.len() > 255 {
        return None;
    }
    // Plain ASCII mailboxes keep the usual address validation. In particular,
    // two hyphens in positions 3 and 4 don't by themselves make an A-label.
    if domain.is_ascii()
        && !domain.split('.').any(|label| {
            label
                .get(..4)
                .is_some_and(|s| s.eq_ignore_ascii_case("xn--"))
        })
    {
        return Some(Cow::Borrowed(domain));
    }
    let ascii = idna::domain_to_ascii_strict(domain).ok()?;
    for label in domain.split('.').filter(|label| !label.is_ascii()) {
        let (unicode, valid) = idna::domain_to_unicode(label);
        if valid.is_err() || !unicode.eq_ignore_ascii_case(label) {
            return None;
        }
    }
    Some(Cow::Owned(ascii))
}

pub(super) fn header_mailbox(value: &str) -> Option<String> {
    let (local, domain) = value.rsplit_once('@')?;
    if value.len() > 255 || !local.is_ascii() {
        return None;
    }
    let domain = ascii_domain(domain)?;
    let email = format!("{local}@{domain}");
    mailbox(&email).then_some(email)
}

pub(super) fn compare(
    headers: &Message<'_>,
    name: HeaderName<'static>,
    addresses: &[String],
) -> Address {
    let mut values = headers.header_values(name);
    let Some(value) = values.next() else {
        return Address::Missing;
    };
    let Some([one]) = value.as_address().and_then(|a| a.as_list()) else {
        return Address::Ambiguous;
    };
    if values.next().is_some() {
        return Address::Ambiguous;
    }
    let Some(email) = one.address().and_then(header_mailbox) else {
        return Address::Unsupported;
    };
    Address::Single {
        listed: addresses.iter().any(|a| a.eq_ignore_ascii_case(&email)),
        email,
    }
}
