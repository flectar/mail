use super::*;
use crate::config::Paths;
use crate::db::testutil;

/// An attachment's name, type and Content-ID.
type Part = (&'static str, &'static str, Option<&'static str>);

/// What a template starts with that is made from a message with this subject,
/// these bodies and these attachments.
async fn template(
    subject: &'static str,
    text: Option<&'static str>,
    html: Option<&'static str>,
    parts: &'static [Part],
) -> Option<TemplateFromMessage> {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let id = core
        .db
        .write(move |conn| {
            testutil::seed_account(conn);
            let (_, id) = testutil::seed_message(conn, "pat@example.com", subject, false);
            repo::messages::store_body(conn, id, text, html, None, !parts.is_empty(), None)?;
            for (name, mime_type, content_id) in parts {
                conn.execute(
                    "INSERT INTO attachments
                     (message_id, filename, mime_type, content_id, size, is_inline)
                     VALUES (?1, ?2, ?3, ?4, 3, ?4 IS NOT NULL)",
                    rusqlite::params![id, name, mime_type, content_id],
                )?;
            }
            Ok(id)
        })
        .await
        .unwrap();
    let made = core.template_from_message(id).await.unwrap();
    assert!(core.list_snippets().await.unwrap().is_empty());
    made
}

#[tokio::test]
async fn a_template_from_a_message_takes_its_subject_and_what_the_sender_wrote() {
    let made = template(
        "Re: Our prices",
        Some("Hi Sam,\n\nthe door is 100.\n\n-- \nPat\n\nOn Monday, Sam wrote:\n> How much?"),
        None,
        &[],
    )
    .await;
    assert_eq!(
        made,
        Some(TemplateFromMessage {
            subject: "Our prices".into(),
            body: "Hi Sam,\n\nthe door is 100.".into(),
            has_pictures: false,
            has_files: false,
        })
    );
}

#[tokio::test]
async fn a_template_from_a_message_tells_what_it_leaves_behind() {
    const DOOR: Part = ("door.png", "image/png", Some("door"));
    const PRICES: Part = ("prices.pdf", "application/pdf", None);
    let shown = Some("<p>The door:</p><img src=\"cid:door\">");
    let quoted = Some("<p>Thanks</p><blockquote><img src=\"cid:door\"></blockquote>");
    let left = async |html: Option<&'static str>, parts: &'static [Part]| {
        let made = template("The door", None, html, parts).await.unwrap();
        (made.has_pictures, made.has_files)
    };
    assert_eq!(left(shown, &[DOOR]).await, (true, false));
    assert_eq!(left(shown, &[DOOR, PRICES]).await, (true, true));
    assert_eq!(left(quoted, &[DOOR]).await, (false, false));
    assert_eq!(left(None, &[PRICES]).await, (false, true));
}

#[tokio::test]
async fn an_encrypted_message_makes_no_template() {
    let armored = "-----BEGIN PGP MESSAGE-----\n\nhQEM\n-----END PGP MESSAGE-----";
    assert_eq!(template("Plans", Some(armored), None, &[]).await, None);
    const ENVELOPED: Part = ("smime.p7m", "application/pkcs7-mime", None);
    assert_eq!(template("Plans", None, None, &[ENVELOPED]).await, None);
}
