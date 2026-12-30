//! Translate only the outcomes of a check. The signed MIME has a view of
//! its own, so words from a message never appear in the report.

use super::*;
use flectar_mail_core::smime::{Address, Failure, Signature};

pub(super) fn show(ui: &MessageSource<'_>, checked: Result<Signature, Failure>) {
    let report = match checked {
        Ok(signature) => {
            let (preview, partial) = shown_text(&signature.signed);
            ui.set_text(
                flectar_mail_core::mime::without_bidi_controls(&preview)
                    .as_ref()
                    .into(),
            );
            ui.set_partial(partial);
            describe(signature, chrono::Utc::now().timestamp())
        }
        Err(failure) => {
            let result = match failure {
                Failure::NoSignature => "none",
                Failure::Encrypted => "encrypted",
                Failure::Limit => "limit",
                Failure::Malformed => "malformed",
                Failure::Unsupported => "unsupported",
                Failure::MultipleSigners => "multiple",
                Failure::MissingCertificate => "missing",
                Failure::WrongUsage => "usage",
                Failure::Mismatch => "mismatch",
            };
            SmimeReport {
                result: result.into(),
                ..Default::default()
            }
        }
    };
    ui.set_report(report);
}

fn describe(signature: Signature, now: i64) -> SmimeReport {
    let time = |seconds| {
        chrono::DateTime::from_timestamp(seconds, 0)
            .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string().into())
            .unwrap_or_default()
    };
    let address = |field| match field {
        Address::Single { email, listed } => (SharedString::from(email), listed),
        _ => Default::default(),
    };
    let has_sender = signature.sender != Address::Missing;
    let (from_address, from_listed) = address(signature.from);
    let (sender_address, sender_listed) = address(signature.sender);
    let validity = signature.not_before..=signature.not_after;
    SmimeReport {
        result: "match".into(),
        from_address,
        from_listed,
        has_sender,
        sender_address,
        sender_listed,
        addresses: signature.addresses.join(", ").into(),
        valid_from: time(signature.not_before),
        valid_until: time(signature.not_after),
        expired: now > signature.not_after,
        too_early: now < signature.not_before,
        signed_at: signature.signing_time.map(time).unwrap_or_default(),
        outside_dates: signature
            .signing_time
            .is_some_and(|time| !validity.contains(&time)),
        fingerprint: signature
            .fingerprint
            .as_bytes()
            .chunks(8)
            .map(|chunk| String::from_utf8_lossy(chunk))
            .collect::<Vec<_>>()
            .join(" ")
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_today_is_separate_from_the_date_claimed_by_the_signer() {
        let report = |signing_time| {
            describe(
                Signature {
                    from: Address::Missing,
                    sender: Address::Missing,
                    addresses: vec![],
                    fingerprint: String::new(),
                    not_before: 1_000,
                    not_after: 2_000,
                    signing_time,
                    signed: vec![],
                },
                3_000,
            )
        };
        let old_mail = report(Some(1_500));
        assert!(old_mail.expired && !old_mail.outside_dates);
        assert!(report(Some(2_001)).outside_dates);
        assert!(report(Some(999)).outside_dates);
        let undated = report(None);
        assert!(undated.signed_at.is_empty() && !undated.outside_dates);
    }
}
