//! The certificate exceptions of the mail account form (#891): a server
//! certificate the user accepts for one of the account's servers although
//! it is issued for other names. A connection test that fails over such a
//! certificate shows it in the form, beside the certificate trusted before
//! for that server, if any, and the user may trust it there. The form keeps
//! the exceptions in `CertificateTrust.exceptions` and saves them with the
//! account.

use super::*;
use flectar_mail_core::models::{AddPasswordAccountArgs, CertificateException, MailProtocol};
use flectar_mail_core::net::tls::{CertificateMismatch, PathAnchor, fingerprint};

/// One of the account's servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Server {
    /// "IMAP", "POP3" or "SMTP".
    protocol: &'static str,
    host: String,
    port: u16,
}

/// The user's choice to trust a certificate, and the account's other servers
/// the form said it also covers if they present that certificate too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Consent {
    sha256: String,
    servers: Vec<Server>,
}

/// The certificate the form shows for the user's choice, and the account's
/// other servers it names.
type Pending = (CertificateMismatch, Vec<Server>);

thread_local! {
    /// What waits for the user's choice.
    static PENDING: RefCell<Option<Box<Pending>>> = const { RefCell::new(None) };
    /// The choice to trust it, until the form connects again with it.
    static CONSENT: RefCell<Option<Consent>> = const { RefCell::new(None) };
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
        let Some((mismatch, servers)) = PENDING.take().map(|pending| *pending) else {
            return;
        };
        let exceptions = trusted(form_exceptions(&app), &mismatch);
        trust.set_exceptions(rows(&exceptions));
        CONSENT.with_borrow_mut(|consent| {
            *consent = Some(Consent {
                sha256: mismatch.certificate.sha256.clone(),
                servers,
            });
        });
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
/// when the user just trusted that very certificate for another of the
/// account's servers, in `consent`, and the form said it would cover this
/// one. The user isn't asked again. The handshake that follows still checks
/// that this server holds the certificate's key. None when the certificate
/// isn't trusted elsewhere, is for this server already, or `consent` didn't
/// name this server.
pub(super) fn trusted_elsewhere(
    exceptions: &[CertificateException],
    mismatch: &CertificateMismatch,
    consent: Option<&Consent>,
) -> Option<Vec<CertificateException>> {
    let same = |exception: &&CertificateException| exception.sha256 == mismatch.certificate.sha256;
    let here = |exception: &CertificateException| exception.is_for(&mismatch.host, mismatch.port);
    let named = consent.is_some_and(|consent| {
        consent.sha256 == mismatch.certificate.sha256
            && consent.servers.iter().any(|server| {
                server.port == mismatch.port && server.host.eq_ignore_ascii_case(&mismatch.host)
            })
    });
    if !named
        || !exceptions
            .iter()
            .filter(same)
            .any(|exception| !here(exception))
        || exceptions.iter().filter(same).any(here)
    {
        return None;
    }
    Some(trusted(exceptions.to_vec(), mismatch))
}

/// The choice to trust a certificate that the form just made, for the
/// connection its Trust button starts now. Every run of the form takes it,
/// so that a later one, as after the user changed a server, asks again.
pub(super) fn take_consent() -> Option<Consent> {
    CONSENT.with_borrow_mut(Option::take)
}

/// The servers of the account `args` sets up other than `mismatch`'s, which
/// trusting its certificate also covers if they present it too. Their hosts
/// are trimmed, as the core trims them before it connects.
pub(super) fn other_servers(
    args: &AddPasswordAccountArgs,
    mismatch: &CertificateMismatch,
) -> Vec<Server> {
    let incoming = match args.mail_protocol {
        MailProtocol::Imap => Some("IMAP"),
        MailProtocol::Pop3 => Some("POP3"),
        _ => None,
    };
    let servers = [
        incoming.map(|protocol| (protocol, args.incoming_host.trim(), args.incoming_port)),
        Some(("SMTP", args.smtp_host.trim(), args.smtp_port)),
    ];
    servers
        .into_iter()
        .flatten()
        .filter(|(_, host, port)| !host.is_empty() && *port != 0)
        .filter(|(_, host, port)| {
            !(*port == mismatch.port && host.eq_ignore_ascii_case(&mismatch.host))
        })
        .map(|(protocol, host, port)| Server {
            protocol,
            host: host.to_owned(),
            port,
        })
        .collect()
}

/// Put `exceptions` in the form, as when the account's setup trusted a
/// certificate for another of its servers.
pub(super) fn set_exceptions(app: &AppWindow, exceptions: &[CertificateException]) {
    app.global::<CertificateTrust>()
        .set_exceptions(rows(exceptions));
}

/// Show `mismatch` in the form for the user's choice, naming the account's
/// other `servers` that trusting it also covers.
pub(super) fn show(app: &AppWindow, mismatch: CertificateMismatch, servers: Vec<Server>) {
    let trusted = form_exceptions(app)
        .into_iter()
        .find(|exception| exception.is_for(&mismatch.host, mismatch.port));
    let trust = app.global::<CertificateTrust>();
    trust.set_certificate(untrusted(&mismatch, trusted.as_ref(), &servers));
    trust.set_pending(true);
    PENDING.with_borrow_mut(|pending| *pending = Some(Box::new((mismatch, servers))));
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
    servers: &[Server],
) -> UntrustedCertificate {
    let certificate = &mismatch.certificate;
    // Only the last certificate of a path that reaches a root or an imported
    // certificate is its root. An issuer that reads as empty, as a name with
    // neither a common name nor an organization does, isn't one.
    let last = certificate.path.len().saturating_sub(1);
    let path: Vec<CertificatePathRow> = certificate
        .path
        .iter()
        .enumerate()
        .map(|(index, step)| CertificatePathRow {
            subject: step.subject.as_str().into(),
            issuer: step.issuer.clone().unwrap_or_default().into(),
            is_root: index == last && certificate.anchor != PathAnchor::NotFound,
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
        also_covers: servers
            .iter()
            .map(|server| format!("{} {}:{}", server.protocol, server.host, server.port))
            .collect::<Vec<_>>()
            .join(", ")
            .into(),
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

    fn args() -> AddPasswordAccountArgs {
        AddPasswordAccountArgs {
            email: "pupil@school.example".into(),
            display_name: None,
            username: "pupil".into(),
            password: String::new(),
            mail_protocol: MailProtocol::Imap,
            jmap_url: String::new(),
            ews_url: String::new(),
            incoming_host: "imap.school.example".into(),
            incoming_port: 993,
            smtp_host: "smtp.school.example".into(),
            smtp_port: 465,
            smtp_password: None,
            connection: flectar_mail_core::models::MailConnectionSettings::new(
                flectar_mail_core::models::ConnectionSecurity::Tls,
                flectar_mail_core::models::ConnectionSecurity::Tls,
            ),
        }
    }

    fn server(protocol: &'static str, host: &str, port: u16) -> Server {
        Server {
            protocol,
            host: host.into(),
            port,
        }
    }

    #[test]
    fn the_panel_names_the_accounts_other_server() {
        let imap = mismatch("IMAP.school.example", 993, &"ab".repeat(32));
        assert_eq!(
            other_servers(&args(), &imap),
            [server("SMTP", "smtp.school.example", 465)]
        );
        let smtp = mismatch("smtp.school.example", 465, &"ab".repeat(32));
        let pop3 = AddPasswordAccountArgs {
            mail_protocol: MailProtocol::Pop3,
            incoming_port: 995,
            ..args()
        };
        assert_eq!(
            other_servers(&pop3, &smtp),
            [server("POP3", "imap.school.example", 995)]
        );
        // An account that only receives mail has no other server.
        let receives = AddPasswordAccountArgs {
            smtp_host: String::new(),
            smtp_port: 0,
            ..args()
        };
        assert!(other_servers(&receives, &imap).is_empty());
        let shown = untrusted(&imap, None, &other_servers(&args(), &imap));
        assert_eq!(shown.also_covers, "SMTP smtp.school.example:465");
        assert_eq!(shown.path_end, CertificatePathEnd::NotFound);
    }

    #[test]
    fn hosts_are_named_as_the_core_connects_to_them() {
        let spaced = AddPasswordAccountArgs {
            incoming_host: " imap.school.example ".into(),
            smtp_host: "smtp.school.example\t".into(),
            ..args()
        };
        let smtp = mismatch("smtp.school.example", 465, &"ab".repeat(32));
        assert_eq!(
            other_servers(&spaced, &smtp),
            [server("IMAP", "imap.school.example", 993)]
        );
        let imap = mismatch("imap.school.example", 993, &"ab".repeat(32));
        assert_eq!(
            other_servers(&spaced, &imap),
            [server("SMTP", "smtp.school.example", 465)]
        );
    }

    /// The panel's path for `mismatch` with `path` and `anchor`, as
    /// (subject, issuer, is root) rows.
    fn shown_path(
        path: &[(&str, Option<&str>)],
        anchor: PathAnchor,
    ) -> Vec<(String, String, bool)> {
        let mut mismatch = mismatch("imap.school.example", 993, &"ab".repeat(32));
        mismatch.certificate.anchor = anchor;
        mismatch.certificate.path = path
            .iter()
            .map(
                |(subject, issuer)| flectar_mail_core::net::tls::PathCertificate {
                    subject: (*subject).into(),
                    issuer: issuer.map(str::to_owned),
                },
            )
            .collect();
        untrusted(&mismatch, None, &[])
            .path
            .iter()
            .map(|row| (row.subject.to_string(), row.issuer.to_string(), row.is_root))
            .collect()
    }

    fn step(subject: &str, issuer: &str, is_root: bool) -> (String, String, bool) {
        (subject.into(), issuer.into(), is_root)
    }

    #[test]
    fn an_issuer_that_reads_as_empty_makes_no_root() {
        // No path: the server's certificate alone, never a root.
        assert_eq!(
            shown_path(&[("server", Some(""))], PathAnchor::NotFound),
            [step("server", "", false)]
        );
        // A path to a root, through an intermediate whose issuer reads as
        // empty: only the last is the root.
        for anchor in [PathAnchor::Bundled, PathAnchor::Imported] {
            assert_eq!(
                shown_path(
                    &[("server", Some("CA")), ("CA", Some("")), ("Root", None)],
                    anchor
                ),
                [
                    step("server", "CA", false),
                    step("CA", "", false),
                    step("Root", "", true)
                ],
                "{anchor:?}"
            );
        }
        // An imported certificate presented as the server's own.
        assert_eq!(
            shown_path(&[("server", None)], PathAnchor::Imported),
            [step("server", "", true)]
        );
    }

    #[test]
    fn one_trust_covers_both_servers_presenting_the_same_certificate() {
        // The user trusted the IMAP server's certificate in a panel that
        // named the SMTP server, and the SMTP server presents the same one.
        let consent = Consent {
            sha256: "ab".repeat(32),
            servers: vec![server("SMTP", "SMTP.school.example", 465)],
        };
        let smtp = mismatch("smtp.school.example", 465, &"ab".repeat(32));
        let exceptions = trusted_elsewhere(&[stored()], &smtp, Some(&consent)).unwrap();
        assert_eq!(exceptions.len(), 2);
        assert_eq!(exceptions[0], stored());
        assert!(exceptions[1].is_for("smtp.school.example", 465));
        assert_eq!(exceptions[1].sha256, "ab".repeat(32));
        // Asked again for that server, the certificate isn't added twice,
        // and another certificate is the user's choice.
        assert_eq!(trusted_elsewhere(&exceptions, &smtp, Some(&consent)), None);
        let other = mismatch("smtp.school.example", 465, &"cd".repeat(32));
        assert_eq!(trusted_elsewhere(&[stored()], &other, Some(&consent)), None);
    }

    #[test]
    fn a_trust_covers_only_the_servers_its_panel_named() {
        let smtp = mismatch("smtp.school.example", 465, &"ab".repeat(32));
        // Trusted before, as in an earlier session, or for another server.
        assert_eq!(trusted_elsewhere(&[stored()], &smtp, None), None);
        let elsewhere = Consent {
            sha256: "ab".repeat(32),
            servers: vec![server("SMTP", "mail.school.example", 465)],
        };
        assert_eq!(
            trusted_elsewhere(&[stored()], &smtp, Some(&elsewhere)),
            None
        );
        let other_port = Consent {
            servers: vec![server("SMTP", "smtp.school.example", 587)],
            ..elsewhere.clone()
        };
        assert_eq!(
            trusted_elsewhere(&[stored()], &smtp, Some(&other_port)),
            None
        );
        // Nor a consent to another certificate.
        let other_certificate = Consent {
            sha256: "cd".repeat(32),
            servers: vec![server("SMTP", "smtp.school.example", 465)],
        };
        assert_eq!(
            trusted_elsewhere(&[stored()], &smtp, Some(&other_certificate)),
            None
        );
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
