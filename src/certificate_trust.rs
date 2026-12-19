//! The certificate exceptions of the mail account form (#891): a server
//! certificate the user accepts for one of the account's servers although
//! it is issued for other names. A connection test that fails over such a
//! certificate shows it in the form, beside the certificate trusted before
//! for that server, if any, and the user may trust it there. The form keeps
//! the exceptions in `CertificateTrust.exceptions` and saves them with the
//! account.

use super::*;
use flectar_mail_core::models::CertificateException;
use flectar_mail_core::net::tls::{CertificateMismatch, PathAnchor, fingerprint};

thread_local! {
    /// The certificate the form shows for the user's choice.
    static PENDING: RefCell<Option<CertificateMismatch>> = const { RefCell::new(None) };
}

pub(super) fn register(app: &AppWindow) {
    let trust = app.global::<CertificateTrust>();
    let weak = app.as_weak();
    trust.on_trust(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let trust = app.global::<CertificateTrust>();
        trust.set_pending(false);
        let Some(mismatch) = PENDING.with_borrow_mut(Option::take) else {
            return;
        };
        let exceptions = trusted(form_exceptions(&app), &mismatch);
        trust.set_exceptions(rows(&exceptions));
    });
    let weak = app.as_weak();
    trust.on_remove(move |index| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let mut exceptions = form_exceptions(&app);
        if let Some(index) = usize::try_from(index)
            .ok()
            .filter(|index| *index < exceptions.len())
        {
            exceptions.remove(index);
            app.global::<CertificateTrust>()
                .set_exceptions(rows(&exceptions));
        }
    });
}

/// `exceptions` with the one that trusts `mismatch`'s certificate for its
/// server, in place of an earlier one for that server.
fn trusted(
    mut exceptions: Vec<CertificateException>,
    mismatch: &CertificateMismatch,
) -> Vec<CertificateException> {
    let accepted = mismatch.exception();
    exceptions.retain(|exception| !exception.is_for(&accepted.host, accepted.port));
    exceptions.push(accepted);
    exceptions
}

/// `exceptions` with `mismatch`'s certificate trusted for its server too,
/// when the user already trusted that very certificate for another of the
/// account's servers: the server presenting it holds the same key, so the
/// user isn't asked again. None when it isn't trusted elsewhere, or is for
/// this server already.
pub(super) fn trusted_elsewhere(
    exceptions: &[CertificateException],
    mismatch: &CertificateMismatch,
) -> Option<Vec<CertificateException>> {
    let same = |exception: &&CertificateException| exception.sha256 == mismatch.certificate.sha256;
    let here = |exception: &CertificateException| exception.is_for(&mismatch.host, mismatch.port);
    if !exceptions
        .iter()
        .filter(same)
        .any(|exception| !here(exception))
        || exceptions.iter().filter(same).any(here)
    {
        return None;
    }
    Some(trusted(exceptions.to_vec(), mismatch))
}

/// Put `exceptions` in the form, as when the account's setup trusted a
/// certificate for another of its servers.
pub(super) fn set_exceptions(app: &AppWindow, exceptions: &[CertificateException]) {
    app.global::<CertificateTrust>()
        .set_exceptions(rows(exceptions));
}

/// Show `mismatch` in the form for the user's choice.
pub(super) fn show(app: &AppWindow, mismatch: CertificateMismatch) {
    let trusted = form_exceptions(app)
        .into_iter()
        .find(|exception| exception.is_for(&mismatch.host, mismatch.port));
    let trust = app.global::<CertificateTrust>();
    trust.set_certificate(untrusted(&mismatch, trusted.as_ref()));
    trust.set_pending(true);
    PENDING.with_borrow_mut(|pending| *pending = Some(mismatch));
}

/// Take the certificate shown away, as when the form connects again.
pub(super) fn dismiss(app: &AppWindow) {
    app.global::<CertificateTrust>().set_pending(false);
    PENDING.with_borrow_mut(|pending| *pending = None);
}

/// The exceptions the form holds.
pub(super) fn form_exceptions(app: &AppWindow) -> Vec<CertificateException> {
    app.global::<CertificateTrust>()
        .get_exceptions()
        .iter()
        .map(|row| exception(&row))
        .collect()
}

/// `exceptions` as the form shows them.
pub(super) fn rows(exceptions: &[CertificateException]) -> ModelRc<CertificateExceptionRow> {
    ModelRc::new(VecModel::from(
        exceptions.iter().map(row).collect::<Vec<_>>(),
    ))
}

fn row(exception: &CertificateException) -> CertificateExceptionRow {
    CertificateExceptionRow {
        host: exception.host.as_str().into(),
        port: i32::from(exception.port),
        sha256: exception.sha256.as_str().into(),
        names: exception.names.join(", ").into(),
        organization: exception.organization.clone().unwrap_or_default().into(),
        issuer: exception.issuer.as_str().into(),
        not_after: exception
            .not_after
            .map(|seconds| seconds.to_string())
            .unwrap_or_default()
            .into(),
        expires: date(exception.not_after).into(),
    }
}

fn exception(row: &CertificateExceptionRow) -> CertificateException {
    CertificateException {
        host: row.host.to_string(),
        port: u16::try_from(row.port).unwrap_or_default(),
        sha256: row.sha256.to_string(),
        names: row
            .names
            .split(", ")
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        organization: Some(row.organization.to_string()).filter(|name| !name.is_empty()),
        issuer: row.issuer.to_string(),
        not_after: row.not_after.parse().ok(),
    }
}

fn untrusted(
    mismatch: &CertificateMismatch,
    trusted: Option<&CertificateException>,
) -> UntrustedCertificate {
    let certificate = &mismatch.certificate;
    let path: Vec<CertificatePathRow> = certificate
        .path
        .iter()
        .map(|step| CertificatePathRow {
            subject: step.subject.as_str().into(),
            issuer: step.issuer.clone().unwrap_or_default().into(),
        })
        .collect();
    // Compared with the trusted one's as it's kept: at most so many names.
    let kept = mismatch.exception();
    UntrustedCertificate {
        protocol: mismatch.protocol.into(),
        host: mismatch.host.as_str().into(),
        port: i32::from(mismatch.port),
        names: kept.names.join(", ").into(),
        organization: kept.organization.unwrap_or_default().into(),
        issuer: kept.issuer.into(),
        valid_from: date(certificate.not_before).into(),
        valid_until: date(certificate.not_after).into(),
        fingerprint: four_lines(&certificate.fingerprint()).into(),
        path: ModelRc::new(VecModel::from(path)),
        path_end: match certificate.anchor {
            PathAnchor::Bundled => CertificatePathEnd::Bundled,
            PathAnchor::Imported => CertificatePathEnd::Imported,
            PathAnchor::NotFound => CertificatePathEnd::NotFound,
        },
        changed: mismatch.changed && trusted.is_some(),
        previous_names: trusted
            .map(|trusted| trusted.names.join(", "))
            .unwrap_or_default()
            .into(),
        previous_organization: trusted
            .and_then(|trusted| trusted.organization.clone())
            .unwrap_or_default()
            .into(),
        previous_issuer: trusted
            .map(|trusted| trusted.issuer.clone())
            .unwrap_or_default()
            .into(),
        previous_valid_until: date(trusted.and_then(|trusted| trusted.not_after)).into(),
        previous_fingerprint: trusted
            .map(|trusted| four_lines(&fingerprint(&trusted.sha256)))
            .unwrap_or_default()
            .into(),
    }
}

/// A SHA-256 fingerprint's 32 pairs in four lines of 8, so that two fit
/// beside each other.
fn four_lines(fingerprint: &str) -> String {
    fingerprint
        .split(':')
        .collect::<Vec<_>>()
        .chunks(8)
        .map(|pairs| pairs.join(":"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `seconds` since 1970 as a date in the app's language, or nothing.
fn date(seconds: Option<i64>) -> String {
    seconds
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|time| date_format::current().date(DateStyle::Medium, time.date_naive()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> CertificateException {
        CertificateException {
            host: "imap.school.example".into(),
            port: 993,
            sha256: "ab".repeat(32),
            names: vec!["*.provider.example".into(), "provider.example".into()],
            organization: Some("Provider Ltd".into()),
            issuer: "Example TLS CA (Example Trust)".into(),
            not_after: Some(1_798_675_199),
        }
    }

    #[test]
    fn the_form_saves_what_it_was_given() {
        let exception = stored();
        assert_eq!(super::exception(&row(&exception)), exception);
        let bare = CertificateException {
            names: Vec::new(),
            organization: None,
            not_after: None,
            ..stored()
        };
        assert_eq!(super::exception(&row(&bare)), bare);
    }

    fn mismatch(host: &str, port: u16, sha256: &str) -> CertificateMismatch {
        CertificateMismatch {
            protocol: "SMTP",
            host: host.into(),
            port,
            certificate: flectar_mail_core::net::tls::PresentedCertificate {
                sha256: sha256.into(),
                names: vec!["*.provider.example".into()],
                organization: None,
                issuer: "Example TLS CA".into(),
                not_before: None,
                not_after: None,
                path: Vec::new(),
                anchor: PathAnchor::NotFound,
            },
            changed: false,
        }
    }

    #[test]
    fn trusting_replaces_the_servers_earlier_certificate_alone() {
        let smtp = CertificateException {
            host: "smtp.school.example".into(),
            port: 465,
            ..stored()
        };
        let exceptions = trusted(
            vec![stored(), smtp.clone()],
            &mismatch("IMAP.school.example", 993, &"cd".repeat(32)),
        );
        assert_eq!(exceptions.len(), 2);
        assert_eq!(exceptions[0], smtp);
        assert_eq!(exceptions[1].host, "IMAP.school.example");
        assert_eq!(exceptions[1].sha256, "cd".repeat(32));
    }

    #[test]
    fn one_trust_covers_both_servers_presenting_the_same_certificate() {
        // The user trusted the IMAP server's certificate, and the SMTP
        // server presents the same one.
        let smtp = mismatch("smtp.school.example", 465, &"ab".repeat(32));
        let exceptions = trusted_elsewhere(&[stored()], &smtp).unwrap();
        assert_eq!(exceptions.len(), 2);
        assert_eq!(exceptions[0], stored());
        assert!(exceptions[1].is_for("smtp.school.example", 465));
        assert_eq!(exceptions[1].sha256, "ab".repeat(32));
        // Asked again for that server, the certificate isn't added twice,
        // and another certificate is the user's choice.
        assert_eq!(trusted_elsewhere(&exceptions, &smtp), None);
        let other = mismatch("smtp.school.example", 465, &"cd".repeat(32));
        assert_eq!(trusted_elsewhere(&[stored()], &other), None);
    }

    #[test]
    fn fingerprints_take_four_lines() {
        let fingerprint = fingerprint(&"ab".repeat(32));
        let text = four_lines(&fingerprint);
        let lines: Vec<&str> = text.lines().collect();
        let line = ["AB"; 8].join(":");
        assert_eq!(lines, [line.as_str(); 4]);
    }
}
