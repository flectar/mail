//! Opening encrypted mail is an explicit, one-message operation. Do not
//! put its text into the ordinary reader, clipboard or source/save buffer.
use super::*;
use crate::{
    date_format::{self, DateStyle},
    reader_host::shown_target,
};
use flectar_mail_core::smime::{
    DecryptionError, DecryptionRequest, Failure, OpenedMail, PersonalCertificate,
};
use std::time::Duration;

pub(super) struct Pending {
    target: MailTarget,
    request: DecryptionRequest,
}

pub(super) fn attach(reader: &ReaderRef, env: &Rc<Env>) {
    let ui = reader.global::<MessageSource>();
    ui.set_decrypt_available(true);
    let host = reader.host();
    let prepare = Rc::clone(env);
    ui.on_decrypt_smime(move || {
        let Some(reader) = host.upgrade() else { return };
        let target = shown_target(&prepare.state, reader.key());
        let core = prepare
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core);
        // Never guess the newest message in a conversation that is loading.
        let (Some(target @ MailTarget::Message { id, .. }), Some(core)) = (target, core) else {
            hide(&reader);
            show_phase(&reader, "changed");
            return;
        };
        run(&reader, &prepare, target, "finding", async move {
            let request = core.prepare_smime_decryption(id).await.map_err(problem)?;
            Ok(Answer::Choose(Box::new(Pending { target, request })))
        });
    });

    let host = reader.host();
    let env = Rc::clone(env);
    ui.on_open_certificate(move |fingerprint| {
        let Some(reader) = host.upgrade() else { return };
        let key = reader.key();
        let Some(pending) = with_source(key, |s| s.pending.take()).flatten() else {
            return;
        };
        if shown_target(&env.state, key) != Some(pending.target) {
            hide(&reader);
            show_phase(&reader, "changed");
            return;
        }
        let fingerprint = fingerprint.to_string();
        run(&reader, &env, pending.target, "opening", async move {
            // Reserve the check before opening anything so several windows
            // cannot queue buffers of plaintext behind a slow trust check.
            let permit = smime::CHECK_SLOT.acquire().await.map_err(|_| "failed")?;
            pending
                .request
                .open_with(&fingerprint, |opened| async move {
                    tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        opened.preview()
                    })
                    .await
                    .map_err(|_| "failed")?
                    .map(Box::new)
                    .map(Answer::Read)
                    .map_err(|error| match error {
                        Failure::Encrypted => "nested",
                        Failure::Limit => "limit",
                        _ => "failed",
                    })
                })
                .await
                .map_err(problem)?
        });
    });
}

fn problem(error: DecryptionError) -> &'static str {
    match error {
        DecryptionError::Cancelled => "",
        DecryptionError::Changed => "changed",
        DecryptionError::Busy => "busy",
        DecryptionError::Limit => "limit",
        DecryptionError::OriginalUnavailable => "original",
        DecryptionError::Unavailable => "unavailable",
        DecryptionError::NotRecipient => "missing",
        DecryptionError::AccountMismatch => "address",
        DecryptionError::SignedData => "signed",
        DecryptionError::LegacyEnvelope
        | DecryptionError::Unsupported
        | DecryptionError::WrongUsage => "unsupported",
        DecryptionError::Malformed | DecryptionError::Failed => "failed",
    }
}

enum Answer {
    Choose(Box<Pending>),
    Read(Box<OpenedMail>),
}

fn show_phase(reader: &ReaderRef, phase: &str) {
    let ui = reader.global::<MessageSource>();
    ui.set_encrypted(SmimeReader {
        phase: phase.into(),
        ..Default::default()
    });
    ui.set_shown(true);
}

// Leave the target and the cancellation handle in the same slot as
// Show source. Either command replaces, and cancels, the other.
fn run(
    reader: &ReaderRef,
    env: &Rc<Env>,
    target: MailTarget,
    phase: &str,
    work: impl Future<Output = Result<Answer, &'static str>> + Send + 'static,
) {
    let MailTarget::Message { id, .. } = target else {
        return;
    };
    let key = reader.key();
    let asked = replace(key, Some(id));
    clear(&reader.global::<MessageSource>());
    show_phase(reader, phase);
    let host = reader.host();
    let state = Rc::clone(&env.state);
    let runtime = env.runtime.clone();
    if slint::spawn_local(async move {
        if request_number(key) != asked {
            return;
        }
        if shown_target(&state, key) != Some(target) {
            if let Some(reader) = host.upgrade() {
                hide(&reader);
            }
            return;
        }
        let task = runtime.spawn(work);
        update_source(key, |s| s.fetch = Some(task.abort_handle()));
        let result = wait(&runtime, task, smime::CHECK_TIMEOUT).await;
        let Some(reader) = host.upgrade() else { return };
        if request_number(key) != asked {
            return;
        }
        if shown_target(&state, key) != Some(target) {
            hide(&reader);
            return;
        }
        update_source(key, |s| s.fetch = None);
        let ui = reader.global::<MessageSource>();
        match result {
            Ok(Answer::Choose(pending)) => {
                let choices: Vec<_> = pending.request.certificates().iter().map(choice).collect();
                update_source(key, |s| s.pending = Some(pending));
                ui.set_encrypted(SmimeReader {
                    phase: "choose".into(),
                    choices: ModelRc::new(VecModel::from(choices)),
                    ..Default::default()
                });
            }
            Ok(Answer::Read(view)) => {
                ui.set_encrypted(display(&view, &reader.ui().get_selected_address()))
            }
            Err("") => hide(&reader),
            Err(reason) => show_phase(&reader, reason),
        }
    })
    .is_err()
    {
        hide(reader);
    }
}

async fn wait<T>(
    runtime: &tokio::runtime::Handle,
    mut task: tokio::task::JoinHandle<Result<T, &'static str>>,
    timeout: Duration,
) -> Result<T, &'static str> {
    let timed = {
        let _entered = runtime.enter();
        tokio::time::timeout(timeout, &mut task)
    };
    match timed.await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => Err("failed"),
        Err(_) => {
            task.abort();
            Err("timeout")
        }
    }
}

fn choice(certificate: &PersonalCertificate) -> SmimeChoice {
    let formats = date_format::current();
    let date = |seconds| {
        chrono::DateTime::from_timestamp(seconds, 0)
            .map(|d| {
                formats
                    .date(
                        DateStyle::Medium,
                        d.with_timezone(&chrono::Local).date_naive(),
                    )
                    .into()
            })
            .unwrap_or_default()
    };
    SmimeChoice {
        address: certificate.address.as_str().into(),
        issuer: certificate.issuer.as_str().into(),
        serial: certificate.serial.as_str().into(),
        fingerprint: certificate.fingerprint.as_str().into(),
        label: certificate
            .fingerprint
            .as_bytes()
            .chunks(8)
            .map(|chunk| String::from_utf8_lossy(chunk))
            .collect::<Vec<_>>()
            .join(" ")
            .into(),
        valid_from: date(certificate.not_before),
        valid_until: date(certificate.not_after),
        expired: chrono::Utc::now().timestamp() > certificate.not_after,
    }
}

fn display(view: &OpenedMail, shown: &str) -> SmimeReader {
    let date = view
        .date
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|date| {
            date_format::current().date_time(
                DateStyle::Medium,
                date.with_timezone(&chrono::Local).naive_local(),
            )
        })
        .unwrap_or_default();
    SmimeReader {
        phase: "read".into(),
        text: view.text.as_str().into(),
        partial: view.partial,
        attachments: view.attachments.join("\n").into(),
        signed: view.signature.is_some(),
        confirmed: view.confirms(shown),
        unconfirmed: view.unconfirmed,
        nested_signature: view.nested_signature,
        signer: view
            .signature
            .as_ref()
            .map(|s| smime::describe(s, chrono::Utc::now().timestamp()))
            .unwrap_or_default(),
        subject: view.subject.as_str().into(),
        date: date.into(),
        outer_from: view.outer_from.as_str().into(),
        inner_from: view.from.as_str().into(),
        from_differs: view.from_differs,
        from_listed: view.from_listed,
        sender_differs: view.different_sender.is_some(),
        inner_sender: match &view.different_sender {
            Some(flectar_mail_core::smime::Address::Single { email, .. }) => {
                flectar_mail_core::link_safety::shown_email(email).into()
            }
            _ => Default::default(),
        },
        inner_to: view.to.as_str().into(),
        inner_cc: view.cc.as_str().into(),
        omitted: view.omitted as i32,
        incomplete: view.incomplete,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader_window_tests::{inbox_with_events, list, show_in_main, until};

    #[test]
    fn closing_or_replacing_a_wait_discards_the_result() {
        let (inbox, events) = inbox_with_events();
        let row = list(&inbox, Scope::UNIFIED_INBOX);
        install(
            &inbox.app,
            &inbox.state,
            inbox.runtime.handle(),
            documents::default_provider(),
        );
        show_in_main(&inbox, &row, 1);
        let env = ENV.with_borrow(Clone::clone).unwrap();
        let reader = ReaderRef::main(&inbox.app);
        let ui = reader.global::<MessageSource>();
        let target = shown_target(&inbox.state, reader.key()).unwrap();
        let (send, receive) = tokio::sync::oneshot::channel();
        run(&reader, &env, target, "opening", async move {
            let _ = receive.await;
            Err("failed")
        });
        until(&inbox, &events, || {
            with_source(reader.key(), |s| s.fetch.is_some()) == Some(true)
        });
        ui.invoke_close();
        let _ = send.send(());
        until(&inbox, &events, || true);
        assert!(ui.get_encrypted().phase.is_empty());
        assert!(!ui.get_shown());

        // Replacing a request before the event loop picks it up must
        // discard it without touching the key provider.
        run(&reader, &env, target, "opening", async {
            panic!("stale request")
        });
        run(&reader, &env, target, "finding", async { Err("missing") });
        until(&inbox, &events, || ui.get_encrypted().phase == "missing");
        ui.invoke_close();
        assert!(ui.get_encrypted().phase.is_empty());
    }

    #[tokio::test]
    async fn a_timeout_cancels_the_waiter() {
        let runtime = tokio::runtime::Handle::current();
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        let task = runtime.spawn(async move { receive.await.map_err(|_| "failed") });
        assert_eq!(wait(&runtime, task, Duration::ZERO).await, Err("timeout"));
        tokio::task::yield_now().await;
        assert!(send.is_closed());
    }
}
