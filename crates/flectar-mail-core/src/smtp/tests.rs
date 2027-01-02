use super::*;
use crate::models::{AuthKind, MailConnectionSettings, MailProtocol, Provider};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// How the stand-in server treats a message.
#[derive(Clone, Copy)]
enum End {
    /// It takes the message.
    Accept,
    /// It refuses the finished message.
    Refuse,
    /// It closes the connection once the message ended, without a reply.
    Vanish,
    /// It closes the connection halfway through the message.
    Drop,
    /// It stops reading the message until a deadline [`DEADLINE_MS`] away
    /// has passed, then reads on.
    Stall,
}

/// How far off the deadline is that [`End::Stall`] lets pass. That's longer
/// than signing in may take, so on a busy machine too the message has started
/// by then, and shorter than [`IDLE_TIMEOUT`], which would end the send too.
const DEADLINE_MS: i64 = 45_000;

/// A plain-text SMTP server that signs anyone in. For each message it
/// reports whether the message reached its end-of-data marker.
async fn server(end: End) -> (u16, mpsc::UnboundedReceiver<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (ended, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tcp);
        stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let verb = line.split([' ', '\r']).next().unwrap_or_default();
            let reply: &[u8] = match verb.to_ascii_uppercase().as_str() {
                "EHLO" => b"250-localhost\r\n250 AUTH PLAIN\r\n",
                "AUTH" => b"235 Authenticated\r\n",
                "DATA" => {
                    stream.write_all(b"354 Continue\r\n").await.unwrap();
                    let mut lines = 0;
                    loop {
                        let mut next = String::new();
                        if stream.read_line(&mut next).await.unwrap_or(0) == 0 {
                            let _ = ended.send(false);
                            return;
                        }
                        if next == ".\r\n" {
                            break;
                        }
                        lines += 1;
                        if matches!(end, End::Drop) && lines == 2 {
                            let _ = ended.send(false);
                            return;
                        }
                        if matches!(end, End::Stall) && lines == 2 {
                            // The clock is paused only for this jump. Paused
                            // for longer, it would advance on its own while
                            // the connection waits and fire other timeouts.
                            tokio::time::pause();
                            tokio::time::advance(Duration::from_millis(DEADLINE_MS as u64)).await;
                            tokio::time::resume();
                        }
                    }
                    let _ = ended.send(true);
                    match end {
                        End::Refuse => b"554 5.7.1 Message refused\r\n",
                        End::Vanish => return,
                        _ => b"250 Queued\r\n",
                    }
                }
                "QUIT" => {
                    let _ = stream.write_all(b"221 Goodbye\r\n").await;
                    return;
                }
                _ => b"250 OK\r\n",
            };
            if stream.write_all(reply).await.is_err() {
                return;
            }
        }
    });
    (port, seen)
}

fn account(port: u16) -> AccountConfig {
    let mut config = AccountConfig {
        id: 1,
        email: "me@example.test".into(),
        display_name: None,
        name: None,
        avatar_url: None,
        provider: Provider::Generic,
        auth_kind: AuthKind::Password,
        mail_protocol: MailProtocol::Imap,
        username: "me".into(),
        jmap_url: String::new(),
        jmap_account_id: None,
        ews_url: String::new(),
        incoming_host: "127.0.0.1".into(),
        incoming_port: 993,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        settings: crate::db::testutil::account_settings(),
    };
    config.settings.connection =
        MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::None);
    config
}

fn message(lines: usize) -> Vec<u8> {
    let mut raw =
        b"From: me@example.test\r\nTo: alice@example.test\r\nSubject: Monday plans\r\n\r\n"
            .to_vec();
    for _ in 0..lines {
        raw.extend_from_slice(&[b'x'; 76]);
        raw.extend_from_slice(b"\r\n");
    }
    raw
}

async fn send(end: End, raw: &[u8], deadline: Option<i64>) -> (Result<()>, Vec<bool>) {
    send_noting(end, raw, deadline, Box::pin(async { Ok(()) })).await
}

/// [`send`], with `before_end` run before the end of the message.
async fn send_noting(
    end: End,
    raw: &[u8],
    deadline: Option<i64>,
    before_end: BeforeEnd,
) -> (Result<()>, Vec<bool>) {
    let (port, mut seen) = server(end).await;
    let result = send_raw_before(
        &account(port),
        &SmtpAuth::Password("secret".into()),
        "me@example.test",
        &["alice@example.test".into()],
        raw,
        deadline,
        before_end,
    )
    .await;
    // The server is done once the client has hung up.
    let mut ends = Vec::new();
    while let Some(ended) = tokio::time::timeout(Duration::from_secs(60), seen.recv())
        .await
        .expect("the client never hung up")
    {
        ends.push(ended);
    }
    (result, ends)
}

#[tokio::test]
async fn an_accepted_message_is_sent() {
    let (result, ends) = send(End::Accept, &message(3), None).await;
    result.unwrap();
    assert_eq!(ends, [true]);
}

#[tokio::test]
async fn a_refused_message_was_not_sent() {
    let (result, ends) = send(End::Refuse, &message(3), None).await;
    match result {
        Err(CoreError::Smtp(error)) => {
            assert!(crate::queue::has_permanent_smtp_reply(&error), "{error}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(ends, [true]);
}

#[tokio::test]
async fn a_reply_lost_after_the_message_leaves_it_uncertain() {
    let (result, ends) = send(End::Vanish, &message(3), None).await;
    assert!(
        matches!(result, Err(CoreError::SendUncertain(_))),
        "{result:?}"
    );
    assert_eq!(ends, [true]);
}

#[tokio::test]
async fn a_connection_lost_mid_message_was_not_sent() {
    // Far more than the connection buffers hold, so the client is still
    // writing when the server hangs up. A message that fit in them would
    // have gone out whole first, and then a missing reply is all the client
    // could know of.
    let (result, ends) = send(End::Drop, &message(300_000), None).await;
    assert!(matches!(result, Err(CoreError::Smtp(_))), "{result:?}");
    assert_eq!(ends, [false]);
}

#[tokio::test]
async fn a_message_not_out_by_its_deadline_is_never_finished() {
    // Far more than the connection buffers hold, so the client still has
    // most of it to write when the server stops reading, and the deadline
    // passes before the server reads on.
    let raw = message(300_000);
    let deadline = crate::models::now_ms() + DEADLINE_MS;
    let (result, ends) = send(End::Stall, &raw, Some(deadline)).await;
    match result {
        Err(CoreError::Smtp(error)) => {
            assert!(error.contains("the time to send this message"), "{error}");
        }
        other => panic!("expected a stop at the deadline, got {other:?}"),
    }
    assert_eq!(ends, [false]);
}

#[tokio::test]
async fn a_send_already_past_its_deadline_writes_nothing() {
    let deadline = crate::models::now_ms() - 1;
    let (result, ends) = send(End::Accept, &message(3), Some(deadline)).await;
    assert!(matches!(result, Err(CoreError::Smtp(_))), "{result:?}");
    assert!(ends.is_empty());
}

/// Sends over TLS, which an OAuth token needs, through an SMTP server that
/// answers every sign-in with `reply`.
async fn send_refused_sign_in(auth: SmtpAuth, reply: &str) -> Result<()> {
    send_refused_sign_in_from(|_| {}, auth, reply).await
}

/// [`send_refused_sign_in`] from the test account as `adjust` leaves it.
async fn send_refused_sign_in_from(
    adjust: impl FnOnce(&mut AccountConfig),
    auth: SmtpAuth,
    reply: &str,
) -> Result<()> {
    use crate::sieve::test_server::{CERT, acceptor};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let reply = format!("{reply}\r\n");
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
        let mut line = String::new();
        while stream.read_line(&mut line).await.unwrap_or(0) != 0 {
            let answer = match line.split([' ', '\r']).next().unwrap_or_default() {
                "EHLO" => "250-localhost\r\n250 AUTH PLAIN XOAUTH2\r\n",
                "AUTH" => reply.as_str(),
                _ => "250 OK\r\n",
            };
            if stream.write_all(answer.as_bytes()).await.is_err() {
                return;
            }
            line.clear();
        }
    });
    let mut config = account(port);
    config.settings.connection.smtp_security = ConnectionSecurity::Tls;
    config.settings.connection.trusted_certificate_pem = CERT.into();
    adjust(&mut config);
    send_raw_before(
        &config,
        &auth,
        "me@example.test",
        &["alice@example.test".into()],
        &message(1),
        None,
        Box::pin(async { Ok(()) }),
    )
    .await
}

/// Exchange Online answers 535 when SMTP AUTH is turned off for the mailbox
/// or its organization. No new password or token changes that, so the send
/// fails for good instead of waiting for the account to sign in again.
#[tokio::test]
async fn smtp_auth_turned_off_fails_the_send_instead_of_asking_for_a_sign_in() {
    for (auth, scope) in [
        (SmtpAuth::XOAuth2("token".into()), "Mailbox"),
        (SmtpAuth::Password("secret".into()), "Tenant"),
    ] {
        let reply = format!(
            "535 5.7.139 Authentication unsuccessful, SmtpClientAuthentication is disabled for the {scope}. Visit https://aka.ms/smtp_auth_disabled for more information."
        );
        match send_refused_sign_in(auth, &reply).await {
            Err(CoreError::Smtp(error)) => {
                assert!(error.contains("Authenticated SMTP turned off"), "{error}");
                assert!(error.contains(&reply[4..]), "{error}");
                assert!(crate::queue::has_permanent_smtp_reply(&error), "{error}");
                // Not taken for being offline, which retries without end.
                assert!(!crate::queue::is_connection_failure(&error), "{error}");
            }
            other => panic!("expected a refusal for good, got {other:?}"),
        }
    }
    // Any other 535 rejects the token, which a new one can fix.
    let result = send_refused_sign_in(
        SmtpAuth::XOAuth2("token".into()),
        "535 5.7.3 Authentication unsuccessful",
    )
    .await;
    assert!(matches!(result, Err(CoreError::Auth(_))), "{result:?}");
}

/// A report with a 502 in it doesn't say which command the server doesn't know
/// unless the error names it. The log keeps the name and the code alone.
#[tokio::test]
async fn a_refused_command_is_named_with_its_code() {
    use crate::sieve::test_server::{CERT, acceptor};
    for (refused, login, named) in [
        ("greeting", LoginMethod::Automatic, None),
        ("EHLO", LoginMethod::Automatic, Some("EHLO")),
        ("AUTH", LoginMethod::Automatic, Some("AUTH PLAIN")),
        ("AUTH", LoginMethod::Login, Some("AUTH LOGIN")),
        ("MAIL", LoginMethod::Automatic, Some("MAIL FROM")),
        ("RCPT", LoginMethod::Automatic, Some("RCPT TO")),
        ("DATA", LoginMethod::Automatic, Some("DATA")),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(acceptor().accept(tcp).await.unwrap());
            let mut command = "greeting".to_owned();
            loop {
                let answer = match command.split([' ', '\r']).next().unwrap_or_default() {
                    word if word == refused => "502 Unimplemented for me@example.test\r\n",
                    "greeting" => "220 localhost ESMTP\r\n",
                    "EHLO" => "250-localhost\r\n250 AUTH PLAIN LOGIN\r\n",
                    "AUTH" => "235 OK\r\n",
                    _ => "250 OK\r\n",
                };
                command.clear();
                if stream.write_all(answer.as_bytes()).await.is_err()
                    || stream.read_line(&mut command).await.unwrap_or(0) == 0
                {
                    return;
                }
            }
        });
        let mut config = account(port);
        config.settings.connection.smtp_security = ConnectionSecurity::Tls;
        config.settings.connection.trusted_certificate_pem = CERT.into();
        config.settings.connection.smtp_login = login;
        let to = ["alice@example.test".to_owned()];
        let auth = SmtpAuth::Password("secret".into());
        let error = send_raw(&config, &auth, "me@example.test", &to, &message(1))
            .await
            .unwrap_err()
            .to_string();
        let (told, logged) = match named {
            Some(command) => (format!(" {command}: "), format!("{command}, ")),
            None => (" ".to_owned(), String::new()),
        };
        let told = format!(":{port}:{told}permanent error (502): Unimplemented");
        assert!(error.contains(&told), "{refused}: {error}");
        assert_eq!(
            crate::log_words::known(&error),
            format!("smtp, {logged}permanent error, reply 502")
        );
    }
}

/// Before the connection is encrypted the app reads the server's replies
/// itself, and its errors name the step as well.
#[tokio::test]
async fn a_step_before_encryption_is_named_when_it_is_refused_or_cut_off() {
    for (step, refusal) in [
        ("greeting", Some("554 No service for me@example.test")),
        ("EHLO", Some("502 Unimplemented for me@example.test")),
        ("STARTTLS", Some("502 Unimplemented for me@example.test")),
        ("greeting", None),
        ("EHLO", None),
        ("STARTTLS", None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(tcp);
            let mut command = "greeting".to_owned();
            loop {
                let answer = match command.split([' ', '\r']).next().unwrap_or_default() {
                    word if word == step => match refusal {
                        Some(refusal) => format!("{refusal}\r\n"),
                        None => return,
                    },
                    "greeting" => "220 localhost ESMTP\r\n".to_owned(),
                    _ => "250-localhost\r\n250 STARTTLS\r\n".to_owned(),
                };
                command.clear();
                if stream.write_all(answer.as_bytes()).await.is_err()
                    || stream.read_line(&mut command).await.unwrap_or(0) == 0
                {
                    return;
                }
            }
        });
        let mut config = account(port);
        config.settings.connection.smtp_security = ConnectionSecurity::Starttls;
        let to = ["alice@example.test".to_owned()];
        let auth = SmtpAuth::Password("secret".into());
        let error = send_raw(&config, &auth, "me@example.test", &to, &message(1))
            .await
            .unwrap_err()
            .to_string();
        let logged = crate::log_words::known(&error);
        if let Some(refusal) = refusal {
            let told = format!("SMTP {step} failed: {refusal}");
            assert!(error.contains(&told), "{step}: {error}");
            assert_eq!(logged, format!("smtp, {step}, reply {}", &refusal[..3]));
        } else {
            assert!(error.contains(&format!("SMTP {step}: ")), "{step}: {error}");
            assert!(logged.starts_with(&format!("smtp, {step}")), "{logged}");
        }
    }
}

/// Google answers 534 in two lines when it asks for an app password. Account
/// setup knows it by its words, and the text around them names no other cause.
#[tokio::test]
async fn googles_534_asks_for_an_app_password_and_names_no_other_cause() {
    let refused = async |reply: &str| {
        let auth = SmtpAuth::Password("secret".into());
        match send_refused_sign_in(auth, reply).await {
            Err(CoreError::Smtp(error)) => {
                assert!(crate::queue::has_permanent_smtp_reply(&error), "{error}");
                error
            }
            other => panic!("expected a refusal for good, got {other:?}"),
        }
    };
    let explained = |error: &str| {
        let mut args = crate::username_fallback_tests::args("jane@example.com");
        args.smtp_host = "smtp.gmail.com".into();
        crate::explain_smtp_sign_in(&args, CoreError::Smtp(error.to_owned()))
    };

    let error = refused(
        "534-5.7.9 Application-specific password required. For more information, go to\r\n534 5.7.9  https://support.google.com/mail/?p=InvalidSecondFactor - gsmtp",
    )
    .await;
    assert!(error.contains("p=InvalidSecondFactor"), "{error}");
    assert!(!error.contains("stronger sign-in method"), "{error}");
    let explained_error = explained(&error);
    assert!(
        matches!(&explained_error, CoreError::AppPasswordNeeded { answer, .. } if *answer == error),
        "{explained_error:?}"
    );

    let error = refused(
        "534-5.7.14 Please log in with your web browser and then try again.\r\n534 5.7.14 https://support.google.com/mail/answer/78754 - gsmtp",
    )
    .await;
    assert!(error.contains("stronger sign-in method"), "{error}");
    assert!(matches!(explained(&error), CoreError::Smtp(_)), "{error}");
}

/// A shared mailbox signs in to SMTP as its Outlook account, which is the
/// one Exchange checks, so that's the account an administrator turns SMTP
/// AUTH on for.
#[tokio::test]
async fn smtp_auth_turned_off_for_a_shared_mailbox_names_its_outlook_account() {
    let reply = "535 5.7.139 Authentication unsuccessful, SmtpClientAuthentication is disabled for the Mailbox. Visit https://aka.ms/smtp_auth_disabled for more information.";
    let shared = |config: &mut AccountConfig| {
        config.provider = Provider::Microsoft;
        config.auth_kind = AuthKind::Oauth2;
        config.email = "sales@contoso.test".into();
        config.username = "sales@contoso.test".into();
        config.settings.connection.oauth_login_email = Some("megan@contoso.test".into());
    };
    match send_refused_sign_in_from(shared, SmtpAuth::XOAuth2("token".into()), reply).await {
        Err(CoreError::Smtp(error)) => {
            assert!(
                error.contains("Authenticated SMTP turned off for megan@contoso.test"),
                "{error}"
            );
            assert!(
                error.contains("turn it on for megan@contoso.test"),
                "{error}"
            );
            assert!(!error.contains("this mailbox"), "{error}");
            assert!(error.contains(&reply[4..]), "{error}");
            assert!(crate::queue::has_permanent_smtp_reply(&error), "{error}");
            assert!(!crate::queue::is_connection_failure(&error), "{error}");
        }
        other => panic!("expected a refusal for good, got {other:?}"),
    }
}

#[tokio::test]
async fn ehlo_never_names_the_device() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (heard, mut ehlo) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tcp);
        stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let _ = heard.send(line);
        let _ = stream.write_all(b"421 Closing\r\n").await;
    });
    let _ = send_raw_before(
        &account(port),
        &SmtpAuth::Password("secret".into()),
        "me@example.test",
        &["alice@example.test".into()],
        &message(1),
        None,
        Box::pin(async { Ok(()) }),
    )
    .await;
    // The server writes the name into the Received field every recipient
    // sees.
    assert_eq!(ehlo.recv().await.unwrap(), "EHLO flectar.local\r\n");
}

/// A note for the end of a message, which records that it ran, after
/// `wait`, and fails if `fail`.
fn note(ran: &Arc<AtomicBool>, wait: Duration, fail: bool) -> BeforeEnd {
    let ran = Arc::clone(ran);
    Box::pin(async move {
        tokio::time::sleep(wait).await;
        ran.store(true, Ordering::Release);
        if fail {
            return Err(CoreError::Other("the disk is full".into()));
        }
        Ok(())
    })
}

#[tokio::test]
async fn the_end_of_a_message_waits_for_its_note() {
    let ran = Arc::new(AtomicBool::new(false));
    let slow = Duration::from_millis(300);
    let (result, ends) = send_noting(End::Accept, &message(3), None, note(&ran, slow, false)).await;
    result.unwrap();
    assert!(ran.load(Ordering::Acquire));
    assert_eq!(ends, [true]);

    // A note that fails stops the message before its end, which waited for
    // it, so the server takes nothing and the note's error is the send's.
    let ran = Arc::new(AtomicBool::new(false));
    let (result, ends) = send_noting(End::Accept, &message(3), None, note(&ran, slow, true)).await;
    assert!(ran.load(Ordering::Acquire));
    assert!(matches!(result, Err(CoreError::Other(_))), "{result:?}");
    assert_eq!(ends, [false]);
}

#[tokio::test]
async fn a_message_that_never_went_out_whole_notes_no_end() {
    // Cut off halfway, as when the server hangs up or the app stops while
    // a large message goes out: the server discards it, so nothing may
    // say it can have gone out.
    let ran = Arc::new(AtomicBool::new(false));
    let (result, ends) = send_noting(
        End::Drop,
        &message(300_000),
        None,
        note(&ran, Duration::ZERO, false),
    )
    .await;
    assert!(matches!(result, Err(CoreError::Smtp(_))), "{result:?}");
    assert_eq!(ends, [false]);
    assert!(!ran.load(Ordering::Acquire));

    // Stopped at its deadline.
    let ran = Arc::new(AtomicBool::new(false));
    let deadline = crate::models::now_ms() + DEADLINE_MS;
    let (result, ends) = send_noting(
        End::Stall,
        &message(300_000),
        Some(deadline),
        note(&ran, Duration::ZERO, false),
    )
    .await;
    assert!(matches!(result, Err(CoreError::Smtp(_))), "{result:?}");
    assert_eq!(ends, [false]);
    assert!(!ran.load(Ordering::Acquire));
}

/// A server that signs anyone in, offering 8BITMIME or not, and reports the
/// MAIL command and the data of the message it takes.
async fn eight_bit_server(
    offers_8bitmime: bool,
) -> (u16, mpsc::UnboundedReceiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (taken, heard) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tcp);
        stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
        let mut mail = String::new();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let verb = line.split([' ', '\r']).next().unwrap_or_default();
            let reply: &[u8] = match verb.to_ascii_uppercase().as_str() {
                "EHLO" if offers_8bitmime => b"250-localhost\r\n250-8BITMIME\r\n250 AUTH PLAIN\r\n",
                "EHLO" => b"250-localhost\r\n250 AUTH PLAIN\r\n",
                "AUTH" => b"235 Authenticated\r\n",
                "MAIL" => {
                    mail = line.trim_end().to_owned();
                    b"250 OK\r\n"
                }
                "DATA" => {
                    stream.write_all(b"354 Continue\r\n").await.unwrap();
                    let mut data = String::new();
                    loop {
                        let mut next = String::new();
                        if stream.read_line(&mut next).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if next == ".\r\n" {
                            break;
                        }
                        data.push_str(&next);
                    }
                    let _ = taken.send((mail.clone(), data));
                    b"250 Queued\r\n"
                }
                "QUIT" => {
                    let _ = stream.write_all(b"221 Goodbye\r\n").await;
                    return;
                }
                _ => b"250 OK\r\n",
            };
            if stream.write_all(reply).await.is_err() {
                return;
            }
        }
    });
    (port, heard)
}

async fn send_eight_bit(offers_8bitmime: bool) -> (String, String) {
    let raw = "From: me@example.test\r\nTo: alice@example.test\r\nSubject: Hi\r\n\
MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8; format=flowed; delsp=no\r\n\
Content-Transfer-Encoding: 8bit\r\n\r\nGrüße aus \r\nBerlin\r\n";
    let (port, mut heard) = eight_bit_server(offers_8bitmime).await;
    send_raw_before(
        &account(port),
        &SmtpAuth::Password("secret".into()),
        "me@example.test",
        &["alice@example.test".into()],
        raw.as_bytes(),
        None,
        Box::pin(async { Ok(()) }),
    )
    .await
    .unwrap();
    heard.recv().await.unwrap()
}

#[tokio::test]
async fn eight_bit_content_goes_as_it_is_where_the_server_takes_it() {
    let (mail, data) = send_eight_bit(true).await;
    assert!(mail.ends_with("BODY=8BITMIME"), "{mail}");
    assert!(data.contains("Content-Transfer-Encoding: 8bit\r\n\r\nGrüße aus \r\nBerlin"));
}

#[tokio::test]
async fn eight_bit_content_goes_as_base64_where_the_server_takes_only_seven_bit() {
    let (mail, data) = send_eight_bit(false).await;
    assert!(!mail.contains("BODY="), "{mail}");
    assert!(data.is_ascii(), "{data}");
    let message = mail_parser::MessageParser::default()
        .parse(data.as_bytes())
        .unwrap();
    assert_eq!(
        message.body_text(0).as_deref(),
        Some("Grüße aus \r\nBerlin\r\n")
    );
}

/// Microsoft 365 refuses a shared mailbox's address as the SMTP sign-in
/// (535 5.7.3). Its mail goes out under the Outlook account it was added
/// from, which also signs in to its own SMTP server with its username.
#[test]
fn a_shared_mailbox_signs_in_to_smtp_as_its_outlook_account() {
    let mut config = account(587);
    config.provider = Provider::Microsoft;
    config.auth_kind = AuthKind::Oauth2;
    config.username = "shared@contoso.test".into();
    let auth = SmtpAuth::XOAuth2("token".into());
    let sign_in = |config: &AccountConfig| {
        let (credentials, mechanisms) = smtp_auth(&auth, config).unwrap();
        assert_eq!(mechanisms, [Mechanism::Xoauth2]);
        Mechanism::Xoauth2.response(&credentials, None).unwrap()
    };
    assert_eq!(
        sign_in(&config),
        "user=shared@contoso.test\x01auth=Bearer token\x01\x01"
    );
    config.settings.connection.oauth_login_email = Some(" delegate@contoso.test ".into());
    assert_eq!(
        sign_in(&config),
        "user=delegate@contoso.test\x01auth=Bearer token\x01\x01"
    );
}

/// Exchange Online follows a refusal with diagnostics for Microsoft, which
/// filled a whole window when Microsoft refused a shared mailbox's message
/// (PR #655). Errors keep only what names the cause.
#[test]
fn smtp_errors_leave_out_exchanges_diagnostics() {
    let send_as_denied = "permanent error (554): 5.2.252 SendAsDenied; megan@contoso.test not allowed to send as sales@contoso.test; STOREDRV.Submission.Exception:SendAsDeniedException.MapiExceptionSendAsDenied; Failed to process message due to a permanent exception with message [BeginDiagnosticData]Cannot submit message. 1.84300:0A000000, 1.84300:0E000000, 1.73948:00000000, 5.50564:00000000532D312D352D32312D3730313433393238312D3334323036333034302D, 1.42738:05000000, 0.37698:81000000 [Hostname=AM0PR04MB1234.eurprd04.prod.outlook.com]";
    assert_eq!(
        without_exchange_diagnostics(send_as_denied),
        "permanent error (554): 5.2.252 SendAsDenied; megan@contoso.test not allowed to send as sales@contoso.test"
    );
    // Exchange's older reply names the cause only in its exception.
    assert_eq!(
        without_exchange_diagnostics(
            "permanent error (554): 5.2.0 STOREDRV.Submission.Exception:SendAsDeniedException.MapiExceptionSendAsDenied; Failed to process message due to a permanent exception with message Cannot submit message. 16.55847:6C0F0000, 0.35180:0A00D681, 255.23226:00000000 [Hostname=BY2PR0101MB1478.prod.exchangelabs.com]"
        ),
        "permanent error (554): 5.2.0 STOREDRV.Submission.Exception:SendAsDeniedException.MapiExceptionSendAsDenied"
    );
    assert_eq!(
        without_exchange_diagnostics(
            "permanent error (550): 5.2.252 SendAsDenied; Sender throttled due to continuous send as denied errors. [Hostname=AM0PR04MB1234.eurprd04.prod.outlook.com]"
        ),
        "permanent error (550): 5.2.252 SendAsDenied; Sender throttled due to continuous send as denied errors."
    );
    // Other replies stay whole.
    for reply in [
        "permanent error (554): 5.7.1 Message refused",
        "permanent error (535): 5.7.139 Authentication unsuccessful, SmtpClientAuthentication is disabled for the Tenant. Visit https://aka.ms/smtp_auth_disabled for more information. [SN4PR0501CA0056.namprd05.prod.outlook.com 2026-12-08T21:00:00.000Z 08DD1A2B3C4D5E6F]",
        "transient error (451): 4.3.0 Try again later;",
    ] {
        assert_eq!(without_exchange_diagnostics(reply), reply);
    }
}

/// Only a connection that never opened counts as never made: a server that
/// turns the app away, or whose certificate isn't trusted, was reached.
#[tokio::test]
async fn a_failure_tells_whether_a_connection_was_made() {
    let failure = async |config: AccountConfig| {
        send_raw_before(
            &config,
            &SmtpAuth::Password("secret".into()),
            "me@example.test",
            &["alice@example.test".into()],
            &message(1),
            None,
            Box::pin(async { Ok(()) }),
        )
        .await
        .unwrap_err()
    };
    let (closed, _port_in_use) = net::closed_loopback_port();
    let error = failure(account(closed)).await;
    assert!(error.never_connected(), "{error:?}");
    assert_eq!(error.code(), "smtp");
    assert!(
        error
            .to_string()
            .starts_with("smtp error: could not connect to 127.0.0.1:"),
        "{error}"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let _ = tcp.write_all(b"421 4.3.2 Closing connection\r\n").await;
        let (tcp, _) = listener.accept().await.unwrap();
        let _ = crate::sieve::test_server::acceptor().accept(tcp).await;
    });
    let error = failure(account(port)).await;
    assert!(!error.never_connected(), "{error:?}");
    let mut untrusted = account(port);
    untrusted.settings.connection.smtp_security = ConnectionSecurity::Tls;
    let error = failure(untrusted).await;
    assert!(!error.never_connected(), "{error:?}");
}
