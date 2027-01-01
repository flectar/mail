//! Translate only the outcomes of a check. The signed MIME has a view of
//! its own, so words from a message never appear in the report.

use super::*;
use crate::date_format::{self, DateStyle};
use flectar_mail_core::smime::{Address, CertificateStatus, Failure, Signature};
use std::time::Duration;

/// One check across the main window and all detached readers.
pub(super) static CHECK_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub(super) const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Slint polls this future outside the Tokio runtime. Enter it only to
/// register the timer. Dropping the wait leaves a running worker in charge
/// of the slot, so a slow system service cannot start a second check.
pub(super) async fn wait<T>(
    runtime: &tokio::runtime::Handle,
    current: &impl Fn() -> Option<ReaderRef>,
    timeout: Duration,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    let timed = {
        let _entered = runtime.enter();
        tokio::time::timeout(timeout, work)
    };
    match timed.await {
        Ok(value) => Some(value),
        Err(_) => {
            let reader = current()?;
            let ui = reader.global::<MessageSource>();
            ui.set_report(SmimeReport {
                result: "timeout".into(),
                ..Default::default()
            });
            ui.set_loading(false);
            None
        }
    }
}

pub(super) fn show(ui: &MessageSource<'_>, checked: Result<Box<Signature>, Failure>) {
    let report = match checked {
        Ok(mut signature) => {
            let preview = signature.preview.take();
            let mut report = describe(&signature, chrono::Utc::now().timestamp());
            if let Some(preview) = preview {
                ui.set_text(preview.text.into());
                ui.set_partial(preview.partial);
                report.attachments = preview.attachments.join("\n").into();
                report.decoded = true;
            }
            report
        }
        Err(failure) => {
            let result = match failure {
                Failure::NoSignature => "none",
                Failure::NestedSignature => "nested",
                Failure::Unconfirmed => "unconfirmed",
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

pub(super) fn certificate_status(status: CertificateStatus) -> SharedString {
    match status {
        CertificateStatus::NotChecked => "",
        CertificateStatus::Unavailable => "unavailable",
        CertificateStatus::Incomplete => "incomplete",
        CertificateStatus::UnknownIssuer => "unknown-issuer",
        CertificateStatus::OutsideDates => "outside-dates",
        CertificateStatus::Rejected => "rejected",
        CertificateStatus::Revoked => "revoked",
        CertificateStatus::RevocationUnknown => "unknown",
        CertificateStatus::Unbound => "unbound",
        CertificateStatus::Accepted => "accepted",
    }
    .into()
}

pub(super) fn describe(signature: &Signature, now: i64) -> SmimeReport {
    use flectar_mail_core::link_safety::shown_email;

    let formats = date_format::current();
    let local = |seconds| {
        chrono::DateTime::from_timestamp(seconds, 0).map(|d| d.with_timezone(&chrono::Local))
    };
    let date = |seconds| {
        local(seconds)
            .map(|d| formats.date(DateStyle::Medium, d.date_naive()).into())
            .unwrap_or_default()
    };
    let (raw, raw_partial) = shown_text(&signature.signed);
    let from_unsupported = signature.from == Address::Unsupported;
    let sender_unsupported = signature.sender == Address::Unsupported;
    let address = |field: &Address| match field {
        Address::Single { email, listed } => (SharedString::from(shown_email(email)), *listed),
        _ => Default::default(),
    };
    let has_sender = signature.sender != Address::Missing;
    let (from_address, from_listed) = address(&signature.from);
    let (sender_address, sender_listed) = address(&signature.sender);
    let addresses: Vec<_> = signature
        .addresses
        .iter()
        .map(|email| shown_email(email))
        .collect();
    let validity = signature.not_before..=signature.not_after;
    SmimeReport {
        result: "match".into(),
        certificate_status: certificate_status(signature.certificate_status),
        raw: flectar_mail_core::mime::without_bidi_controls(&raw)
            .as_ref()
            .into(),
        raw_partial,
        from_unsupported,
        sender_unsupported,
        international_address: signature.international_address,
        from_address,
        from_listed,
        has_sender,
        sender_address,
        sender_listed,
        first_address: addresses
            .first()
            .map(|email| email.as_str().into())
            .unwrap_or_default(),
        addresses: addresses.join(", ").into(),
        valid_from: date(signature.not_before),
        valid_until: date(signature.not_after),
        expired: now > signature.not_after,
        too_early: now < signature.not_before,
        signed_at: signature
            .signing_time
            .and_then(local)
            .map(|d| formats.date_time(DateStyle::Medium, d.naive_local()).into())
            .unwrap_or_default(),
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
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_check_stops_both_waits_without_starting_another_check() {
        let (inbox, _) = crate::reader_window_tests::inbox_with_events();
        let view = inbox.app.global::<MessageSource>();
        let runtime = &inbox.runtime;
        let current = || Some(ReaderRef::main(&inbox.app));
        let permit = CHECK_SLOT.try_acquire().unwrap();
        let (release, blocked) = std::sync::mpsc::channel();
        let task = runtime.spawn_blocking(move || {
            let _permit = permit;
            let _ = blocked.recv_timeout(Duration::from_secs(10));
        });
        view.set_loading(true);
        assert!(
            runtime
                .block_on(wait(runtime.handle(), &current, Duration::ZERO, task))
                .is_none()
        );
        assert!(!view.get_loading());
        assert!(view.get_signature_note().contains("Couldn't confirm"));
        assert_eq!(CHECK_SLOT.available_permits(), 0);

        view.set_loading(true);
        let queued = || {
            wait(
                runtime.handle(),
                &current,
                Duration::ZERO,
                CHECK_SLOT.acquire(),
            )
        };
        assert!(runtime.block_on(queued()).is_none());
        assert!(!view.get_loading());
        assert!(view.get_signature_note().contains("Couldn't confirm"));
        // A timeout belonging to another message cannot close the new view.
        view.set_loading(true);
        assert!(
            runtime
                .block_on(wait(
                    runtime.handle(),
                    &|| None,
                    Duration::ZERO,
                    CHECK_SLOT.acquire()
                ))
                .is_none()
        );
        assert!(view.get_loading());
        release.send(()).unwrap();
        let next = runtime.block_on(wait(
            runtime.handle(),
            &current,
            Duration::from_secs(5),
            CHECK_SLOT.acquire(),
        ));
        assert!(matches!(next, Some(Ok(_))));
    }

    #[test]
    fn a_queued_check_leaves_the_original_alone_until_its_turn() {
        use crate::reader_window_tests::{
            inbox_with_events, keep_original, list, show_in_main, until,
        };

        let (inbox, events) = inbox_with_events();
        let row = list(&inbox, Scope::UNIFIED_INBOX);
        keep_original(&inbox, 1, "Subject: Original\n\nNo signature\n");
        install(
            &inbox.app,
            &inbox.state,
            inbox.runtime.handle(),
            documents::default_provider(),
        );
        show_in_main(&inbox, &row, 1);
        let view = inbox.app.global::<MessageSource>();
        let busy = inbox.runtime.block_on(CHECK_SLOT.acquire()).unwrap();
        view.invoke_check_smime();
        until(&inbox, &events, || true);
        assert!(view.get_loading());
        assert!(
            with_source(ReaderKey::Main, |s| s.fetch.clone())
                .flatten()
                .is_none()
        );

        // Showing the source supersedes the queued check and doesn't need
        // the slot. A new check should read the original only once admitted.
        view.invoke_show();
        until(&inbox, &events, || !view.get_loading());
        assert!(view.get_text().contains("No signature"));
        view.invoke_check_smime();
        until(&inbox, &events, || true);
        keep_original(
            &inbox,
            1,
            include_str!("../../crates/flectar-mail-core/src/smime/examples/detached.eml"),
        );
        drop(busy);
        until(&inbox, &events, || !view.get_loading());
        assert_eq!(view.get_report().result, "match");
        assert!(view.get_text().contains("Project notes."));
    }

    #[test]
    fn leaving_during_a_fetch_frees_the_slot_for_another_reader() {
        use crate::reader_window_tests::{inbox_with_events, list, show_in_main, until};
        use std::{sync::mpsc, time::Duration};

        let (inbox, events) = inbox_with_events();
        let row = list(&inbox, Scope::UNIFIED_INBOX);
        install(
            &inbox.app,
            &inbox.state,
            inbox.runtime.handle(),
            documents::default_provider(),
        );
        show_in_main(&inbox, &row, 1);
        let view = inbox.app.global::<MessageSource>();

        // Hold the original's first database read until after each check
        // has given up its turn. No network or server timeout is needed.
        let (started, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let core = inbox.core.file_core();
        let hold = inbox.runtime.spawn(async move {
            core.db
                .read(move |_| {
                    started.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(30)).unwrap();
                    Ok(())
                })
                .await
                .unwrap();
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        let start = || {
            view.invoke_check_smime();
            until(&inbox, &events, || {
                with_source(ReaderKey::Main, |s| s.fetch.clone())
                    .flatten()
                    .is_some()
            });
            assert_eq!(CHECK_SLOT.available_permits(), 0);
            assert!(view.get_loading());
            with_source(ReaderKey::Main, |s| s.fetch.clone())
                .flatten()
                .unwrap()
        };
        let cancelled = |fetch: tokio::task::AbortHandle| {
            until(&inbox, &events, || {
                fetch.is_finished() && CHECK_SLOT.available_permits() == 1
            });
        };
        let fetch = start();
        view.invoke_close();
        cancelled(fetch);
        assert!(!view.get_shown());

        let fetch = start();
        view.invoke_show();
        cancelled(fetch);
        assert!(!view.get_smime());
        view.invoke_close();

        let fetch = start();
        assert!(!opened(&ReaderRef::main(&inbox.app), 2));
        cancelled(fetch);
        release.send(()).unwrap();
        inbox.runtime.block_on(hold).unwrap();
        assert!(!view.get_shown());
        assert_eq!(view.get_error(), "");
    }

    #[test]
    fn certificate_details_belong_to_only_the_current_result() {
        let (inbox, _) = crate::reader_window_tests::inbox_with_events();
        let view = inbox.app.global::<MessageSource>();
        let raw = include_str!("../../crates/flectar-mail-core/src/smime/examples/cades.eml")
            .replace("pat@example.test", "other@example.test");
        for (status, words) in [
            (
                CertificateStatus::Accepted,
                "Local records show no revocation",
            ),
            (CertificateStatus::Rejected, "doesn't trust"),
            (CertificateStatus::Incomplete, "complete certificate chain"),
            (
                CertificateStatus::UnknownIssuer,
                "doesn't know the certificate's issuer",
            ),
            (CertificateStatus::OutsideDates, "isn't valid today"),
            (
                CertificateStatus::Unavailable,
                "Couldn't confirm certificate trust",
            ),
            (CertificateStatus::Unbound, "which certificate"),
            (
                CertificateStatus::RevocationUnknown,
                "Revocation not checked",
            ),
            (CertificateStatus::Revoked, "has been revoked"),
            (
                CertificateStatus::NotChecked,
                "trust and revocation not checked",
            ),
        ] {
            let mut signature = flectar_mail_core::smime::check(raw.as_bytes()).unwrap();
            signature.certificate_status = status;
            show(&view, Ok(Box::new(signature)));
            let details = view.invoke_signature_details();
            assert!(details.contains(words), "{details}");
            assert!(view.get_signature_note().contains("doesn't confirm"));
            let address = details.find("doesn't match the certificate").unwrap();
            let issuer = matches!(
                status,
                CertificateStatus::Accepted | CertificateStatus::RevocationUnknown
            );
            assert_eq!(details.contains("Anyone can make"), !issuer);
            assert_eq!(
                details.contains("This computer trusts the certificate's issuer."),
                issuer
            );
            if issuer {
                assert!(address < details.find("This computer trusts").unwrap());
            }
            if status == CertificateStatus::OutsideDates {
                assert!(address < details.find(words).unwrap());
                assert!(!details.contains("doesn't trust"));
            }
            if status == CertificateStatus::Revoked {
                assert!(details.find(words).unwrap() < address);
            }
        }
        show(&view, Err(Failure::NoSignature));
        assert!(view.get_report().certificate_status.is_empty());
        assert!(view.invoke_signature_details().is_empty());
    }

    #[test]
    fn a_matched_international_domain_reads_as_it_does_in_the_header() {
        let address = "pat@xn--mller-kva.de";
        let report = describe(
            &Signature {
                certificate_status: CertificateStatus::Accepted,
                from: Address::Single {
                    email: address.into(),
                    listed: true,
                },
                sender: Address::Missing,
                addresses: vec![address.into(), "team@example.test".into()],
                international_address: false,
                preview: None,
                fingerprint: String::new(),
                not_before: 1_000,
                not_after: 2_000,
                signing_time: None,
                signed: vec![],
            },
            1_500,
        );
        assert_eq!(report.from_address, "pat@müller.de");
        assert_eq!(report.first_address, report.from_address);
        assert_eq!(report.addresses, "pat@müller.de, team@example.test");
    }

    #[test]
    fn expiry_today_is_separate_from_the_date_claimed_by_the_signer() {
        let report = |signing_time| {
            describe(
                &Signature {
                    certificate_status: CertificateStatus::NotChecked,
                    from: Address::Missing,
                    sender: Address::Missing,
                    addresses: vec![],
                    international_address: false,
                    preview: None,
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
