use super::*;
use crate::config::Paths;
use crate::models::{ActionTarget, MissingFile};

/// A message with formatting, a picture inside it, a file, Cc, and every
/// field that would mean something in mail from a server.
const MESSAGE: &[u8] =
    b"Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\n\
    From: Anna <anna@example.com>\r\nTo: ben@example.org\r\nCc: Cleo <cleo@example.org>\r\n\
    Reply-To: desk@example.com\r\nDate: Mon, 2 Mar 2026 10:00:00 +0000\r\nSubject: Offer\r\n\
    Message-ID: <offer@example.com>\r\n\
    List-Unsubscribe: <https://example.com/leave>\r\n\
    List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\
    Disposition-Notification-To: anna@example.com\r\n\
    MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=outer\r\n\r\n\
    --outer\r\nContent-Type: multipart/related; boundary=inner\r\n\r\n\
    --inner\r\nContent-Type: text/html\r\n\r\n<p>Hello <b>Ben</b><img src=\"cid:logo\"></p>\r\n\
    --inner\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\nContent-Disposition: inline\r\n\
    Content-Transfer-Encoding: base64\r\n\r\niVBORw==\r\n--inner--\r\n\
    --outer\r\nContent-Type: text/plain; name=prices.txt\r\n\
    Content-Disposition: attachment; filename=prices.txt\r\n\r\nTea 3\r\n--outer--\r\n";

fn read(raw: &[u8]) -> SavedMessage {
    SavedMessage::read(raw.to_vec()).expect("it is a message")
}

#[test]
fn a_saved_message_reads_as_the_reader_shows_mail() {
    let message = read(MESSAGE);
    let detail = &message.detail;
    assert_eq!(detail.from.email, "anna@example.com");
    assert_eq!(detail.to[0].email, "ben@example.org");
    assert_eq!(detail.cc[0].email, "cleo@example.org");
    assert_eq!(detail.reply_to[0].email, "desk@example.com");
    assert_eq!(detail.subject, "Offer");
    assert_eq!(detail.date, 1_772_445_600_000);
    assert_eq!(message.message_id.as_deref(), Some("offer@example.com"));
    assert_eq!(message.sealed, None);

    let html = detail.html_body.as_deref().unwrap();
    assert!(html.contains("<b>Ben</b>"), "{html}");
    assert!(html.contains("data:image/png;base64,iVBORw=="), "{html}");
    let [picture, prices] = &detail.attachments[..] else {
        panic!("{:?}", detail.attachments);
    };
    assert!(picture.in_body);
    assert!(!prices.in_body);
    assert_eq!(prices.filename.as_deref(), Some("prices.txt"));
    assert_eq!(message.file(prices.id).unwrap().trim_ascii(), b"Tea 3");
    assert_eq!(message.file(picture.id).unwrap(), b"\x89PNG");
}

#[test]
fn a_picture_shows_without_a_type_that_says_so() {
    let message = |picture: &str| {
        let text = String::from_utf8(MESSAGE.to_vec()).unwrap();
        let text = text.replace(
            "Content-Type: image/png",
            "Content-Type: application/octet-stream",
        );
        read(text.replace("iVBORw==", picture).as_bytes())
    };
    let png = message("iVBORw0KGgo=");
    let html = png.detail.html_body.as_deref().unwrap();
    assert!(
        html.contains("data:image/png;base64,iVBORw0KGgo="),
        "{html}"
    );
    assert!(png.detail.attachments[0].in_body);
    // These bytes are no picture.
    assert!(!message("VGVh").detail.attachments[0].in_body);
}

#[test]
fn a_picture_over_the_limits_is_named_and_not_drawn() {
    let message = read(MESSAGE);
    let html = message.plain_html.clone().unwrap();
    let limits = InlineImageLimits {
        images: 0,
        ..InlineImageLimits::READER
    };
    let (shown, drawn) = message.with_images(html.clone(), limits);
    let picture = message.detail.attachments[0].id;
    let name = format!("{}=\"{picture}\"", mime::IMAGE_ATTACHMENT_ATTRIBUTE);
    assert!(shown.contains(&name), "{shown}");
    assert!(drawn.is_empty());
    // A reply quotes the message as it is.
    let limits = InlineImageLimits {
        images: 0,
        ..InlineImageLimits::QUOTE
    };
    assert_eq!(message.with_images(html.clone(), limits).0, html);
}

#[test]
fn a_file_confirms_nothing() {
    let detail = read(MESSAGE).detail;
    assert_eq!(detail.sender_verification, SenderVerification::None);
    assert_eq!(detail.list_unsubscribe, None);
    assert_eq!(detail.list_unsubscribe_post, None);
    assert_eq!(detail.receipt_request, None);
}

#[test]
fn a_reply_names_nothing_of_this_device() {
    let message = read(MESSAGE);
    let shown = message.detail.html_body.as_deref().unwrap();
    assert!(shown.contains(mime::IMAGE_ATTACHMENT_ATTRIBUTE));
    let (_, html) = message.written_body();
    let html = html.unwrap();
    assert!(html.contains("data:image/png;base64,iVBORw=="), "{html}");
    assert!(!html.contains(mime::IMAGE_ATTACHMENT_ATTRIBUTE), "{html}");
}

#[test]
fn a_reply_leaves_out_the_messages_a_message_carries() {
    let message = read(
        b"From: anna@example.com\r\nSubject: Fwd\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=outer\r\n\r\n\
        --outer\r\nContent-Type: text/plain\r\n\r\nSee below\r\n\
        --outer\r\nContent-Type: message/rfc822\r\n\r\n\
        From: cleo@example.org\r\nSubject: Lunch\r\n\r\nAt noon\r\n--outer--\r\n",
    );
    assert!(message.detail.shows_messages_inside);
    let shown = message.detail.text_body.as_deref().unwrap();
    assert!(shown.contains("At noon"), "{shown}");
    let text = message.written_body().0.unwrap();
    assert!(
        text.contains("See below") && !text.contains("At noon"),
        "{text}"
    );
}

#[test]
fn numbers_are_never_used_twice() {
    let (first, second) = (read(MESSAGE), read(MESSAGE));
    let numbers = |message: &SavedMessage| {
        let files = message.detail.attachments.iter().map(|file| file.id);
        files.chain([message.detail.id]).collect::<Vec<_>>()
    };
    let mut all = [numbers(&first), numbers(&second)].concat();
    assert!(
        all.iter()
            .all(|number| i32::try_from(*number).is_ok_and(|number| number < 0))
    );
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 6);
    let theirs = second.detail.attachments[1].id;
    assert!(first.file(theirs).is_err());
}

#[test]
fn other_files_give_a_reason() {
    let refused = |raw: &[u8]| SavedMessage::read(raw.to_vec()).unwrap_err();
    assert_eq!(refused(b""), Refused::Empty);
    assert_eq!(refused(b"\r\n \n"), Refused::Empty);
    assert_eq!(refused(b"%PDF-1.7\n1 0 obj"), Refused::NotAMessage);
    assert_eq!(
        refused(b"Dear Ben,\nsee you at noon.\n"),
        Refused::NotAMessage
    );
    // The start of a Word 97 document or an Outlook message file cut short.
    assert_eq!(
        refused(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"),
        Refused::NotAMessage
    );
    assert_eq!(refused(&vec![b'a'; MAX_BYTES + 1]), Refused::TooLarge);
}

#[test]
fn a_message_cut_short_shows_what_is_there() {
    let cut = MESSAGE.len() - 60;
    let message = read(&MESSAGE[..cut]);
    assert!(message.detail.html_body.unwrap().contains("<b>Ben</b>"));
    let headers = read(b"From: anna@example.com\r\nSubject: Off");
    assert_eq!(headers.detail.from.email, "anna@example.com");
}

#[test]
fn a_mark_or_a_mailbox_line_before_the_message_is_skipped() {
    let plain = b"From: anna@example.com\r\nSubject: Offer\r\n\r\nHello".as_slice();
    for before in [
        b"\xEF\xBB\xBF".as_slice(),
        b"From anna@example.com Mon Mar  2 10:00:00 2026\r\n",
    ] {
        let message = read(&[before, plain].concat());
        assert_eq!(message.detail.from.email, "anna@example.com");
        assert_eq!(message.detail.subject, "Offer");
        assert_eq!(message.raw, plain);
    }
}

#[test]
fn messages_whose_text_does_not_show_say_why() {
    let of = |content_type: &str, body: &str| {
        let raw = format!(
            "From: anna@example.com\r\nMIME-Version: 1.0\r\nContent-Type: {content_type}\r\n\r\n{body}"
        );
        read(raw.as_bytes()).sealed
    };
    let armor = "-----BEGIN PGP MESSAGE-----\r\n\r\nAAAA\r\n-----END PGP MESSAGE-----\r\n";
    let parts = format!(
        "--b\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\
        --b\r\nContent-Type: application/octet-stream\r\n\r\n{armor}--b--\r\n"
    );
    let pgp = "multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=b";
    assert_eq!(of(pgp, &parts), Some(Sealed::OpenPgp));
    // The block shows in the text, as in other mail.
    assert_eq!(of("text/plain", armor), None);
    let smime = "application/pkcs7-mime; name=smime.p7m";
    // Without a type the data tells the two apart.
    let data = |cms: &str| {
        of(
            &format!("{smime}\r\nContent-Transfer-Encoding: base64"),
            cms,
        )
    };
    assert_eq!(data("MIAGCSqGSIb3DQEHA6A="), Some(Sealed::Smime));
    assert_eq!(data("MIAGCSqGSIb3DQEHAqA="), Some(Sealed::SmimeSigned));
    let enveloped = format!("{smime}; smime-type=enveloped-data");
    assert_eq!(of(&enveloped, "AAAA"), Some(Sealed::Smime));
    let signed = format!("{smime}; smime-type=signed-data");
    assert_eq!(of(&signed, "AAAA"), Some(Sealed::SmimeSigned));
    let certificates = format!("{smime}; smime-type=certs-only");
    assert_eq!(of(&certificates, "AAAA"), None);
    assert_eq!(of("text/plain", "Hello"), None);
}

#[test]
fn openpgp_gets_the_part_that_is_encrypted() {
    let armor = "-----BEGIN PGP MESSAGE-----\r\n\r\nAAAA\r\n-----END PGP MESSAGE-----";
    let message = |kind: &str, control: &str, file: &str| {
        let raw = format!(
            "From: anna@example.com\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/{kind}; boundary=b\r\n\r\n\
             --b\r\nContent-Type: {control}\r\n\r\nVersion: 1\r\n\
             --b\r\nContent-Type: application/octet-stream; name=encrypted.asc\r\n\
             Content-Disposition: attachment; filename=encrypted.asc\r\n\r\n{file}\r\n--b--\r\n"
        );
        read(raw.as_bytes())
    };
    let control = "application/pgp-encrypted";
    let whole = message(
        "encrypted; protocol=\"application/pgp-encrypted\"",
        control,
        armor,
    );
    assert_eq!(whole.sealed, Some(Sealed::OpenPgp));
    assert_eq!(whole.openpgp_data().unwrap(), whole.raw);

    // A server made the two parts files.
    let files = message("mixed", control, &format!("\r\n{armor}"));
    assert_eq!(files.sealed, Some(Sealed::OpenPgp));
    assert_eq!(
        files.openpgp_data().unwrap().trim_ascii_end(),
        armor.as_bytes()
    );

    // Somebody attached a file of that name.
    assert_eq!(message("mixed", "text/plain", armor).sealed, None);
    assert_eq!(message("mixed", control, "Hello").sealed, None);

    // What is signed is checked whole, whatever files it carries.
    let signed = message(
        "signed; protocol=\"application/pgp-signature\"",
        "text/plain",
        armor,
    );
    assert_eq!(signed.sealed, None);
    assert_eq!(signed.openpgp_data().unwrap(), signed.raw);
}

#[test]
fn a_signed_message_with_encrypted_files_is_not_called_encrypted() {
    let message = read(
        b"From: anna@example.com\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=outer\r\n\r\n\
        --outer\r\nContent-Type: multipart/mixed; boundary=inner\r\n\r\n\
        --inner\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\
        --inner\r\nContent-Type: application/octet-stream; name=encrypted.asc\r\n\
        Content-Disposition: attachment; filename=encrypted.asc\r\n\r\n\
        -----BEGIN PGP MESSAGE-----\r\n\r\nAAAA\r\n-----END PGP MESSAGE-----\r\n--inner--\r\n\
        --outer\r\nContent-Type: application/pgp-signature; name=signature.asc\r\n\r\n\
        -----BEGIN PGP SIGNATURE-----\r\n\r\nAAAA\r\n-----END PGP SIGNATURE-----\r\n--outer--\r\n",
    );
    assert!(message.encrypted_file().is_some());
    assert_eq!(message.sealed, None);
    // Its signature is checked over all of it.
    assert_eq!(message.openpgp_data().unwrap(), message.raw);
}

#[test]
fn a_file_is_read_from_the_disk() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("offer.eml");
    std::fs::write(&path, MESSAGE).unwrap();
    let open = |path: &Path| SavedMessage::open(path, || true);
    assert_eq!(open(&path).unwrap().unwrap().detail.subject, "Offer");
    let missing = open(&folder.path().join("none.eml"));
    assert!(matches!(missing, Err(Refused::Unreadable(_))));
    let large = std::fs::File::create(&path).unwrap();
    large.set_len(MAX_BYTES as u64 + 1).unwrap();
    assert_eq!(open(&path).unwrap_err(), Refused::TooLarge);
}

#[test]
fn a_file_nobody_waits_for_is_not_read_to_its_end() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("offer.eml");
    let long = [MESSAGE, &vec![b'a'; 3 * 1024 * 1024]].concat();
    std::fs::write(&path, long).unwrap();
    let asked = std::cell::Cell::new(0);
    let open_until = |last: usize| {
        asked.set(0);
        SavedMessage::open(&path, || {
            asked.set(asked.get() + 1);
            asked.get() < last
        })
        .unwrap()
    };
    assert!(open_until(usize::MAX).is_some());
    let times = asked.get();
    assert!(times > 3, "{times}");
    // The last time is when all of it is read and none of it parsed.
    for last in 1..=times {
        assert!(open_until(last).is_none(), "read on after {last}");
        assert_eq!(asked.get(), last);
    }
}

#[tokio::test]
async fn an_open_message_answers_for_its_files_until_its_window_closes() {
    let folder = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(folder.path()))
        .await
        .unwrap();
    let hold = core.hold_saved_message(read(MESSAGE));
    let id = hold.message().detail.id;
    let prices = hold.message().detail.attachments[1].id;

    let path = core.get_attachment(prices).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap().trim_ascii(), b"Tea 3");
    assert_eq!(core.get_attachment(prices).await.unwrap(), path);
    assert_eq!(core.message_original(id).await.unwrap(), MESSAGE);

    let forwarded = core
        .forwarded_messages(ActionTarget::Messages(vec![id]))
        .await
        .unwrap();
    assert_eq!(forwarded[0].subject, "Offer");
    let missing = |attachment_id| MissingFile {
        message_id: id,
        header_id: None,
        attachment_id,
        filename: Some("name".into()),
        size: None,
    };
    let fetched = core
        .fetch_missing_files(vec![missing(Some(prices)), missing(None)])
        .await;
    let [(_, Ok(file)), (_, Ok(whole))] = &fetched[..] else {
        panic!("both are here");
    };

    // The window closes while a forward still gets its files.
    let mut fetching = Box::pin(core.fetch_missing_files(vec![
        missing(Some(prices)),
        missing(Some(prices)),
        missing(None),
    ]));
    let started = std::future::poll_fn(|context| {
        std::task::Poll::Ready(fetching.as_mut().poll(context).is_pending())
    });
    assert!(started.await);
    drop(hold);
    let left = fetching.await;
    assert!(left.iter().all(|(_, file)| file.is_ok()));

    // What a forward took stays then, and nothing else.
    assert_eq!(std::fs::read(&file[0].path).unwrap().trim_ascii(), b"Tea 3");
    assert_eq!(std::fs::read(&whole[0].path).unwrap(), MESSAGE);
    assert!(!std::path::Path::new(&path).exists());
    assert!(core.get_attachment(prices).await.is_err());
    assert!(core.message_original(id).await.is_err());
}
