use super::*;
use crate::mime::{ParsedBody, decode_part_text, parse_header_block, parse_message};

/// An encoding, a text and a subject as people write them, and the country
/// they write from.
struct Sample {
    encoding: &'static str,
    text: &'static str,
    subject: &'static str,
    country: &'static str,
}

const SAMPLES: [Sample; 8] = [
    Sample {
        encoding: "windows-1250",
        text: "Dzień dobry, przesyłam zaległą fakturę za styczeń. Proszę o potwierdzenie, \
               że wszystko się zgadza, i życzę miłego dnia. Jeśli będą pytania, proszę śmiało pisać.",
        subject: "Zaległa płatność za styczeń",
        country: "pl",
    },
    Sample {
        encoding: "windows-1251",
        text: "Добрый день! Отправляю вам счёт за январь и прошу подтвердить, что всё в порядке. \
               Если появятся вопросы, пишите в любое время.",
        subject: "Счёт за январь",
        country: "ru",
    },
    Sample {
        encoding: "windows-1252",
        text: "Bonjour, voici la facture du mois passé. Merci de vérifier que tout est réglé et de \
               me répondre dès que possible. À bientôt, et bonne journée à toute l’équipe.",
        subject: "Facture réglée du mois passé",
        country: "fr",
    },
    Sample {
        encoding: "gb18030",
        text: "您好，附件是一月份的发票，请确认金额是否正确。如果有任何问题，请随时与我们联系，谢谢您的支持。",
        subject: "一月份的发票请确认",
        country: "cn",
    },
    Sample {
        encoding: "big5",
        text: "您好，附件是一月份的發票，請確認金額是否正確。如果有任何問題，請隨時與我們聯絡，謝謝您的支持。",
        subject: "一月份的發票請確認",
        country: "tw",
    },
    Sample {
        encoding: "shift_jis",
        text: "お世話になっております。一月分の請求書をお送りしますので、ご確認をお願いいたします。\
               ご不明な点がございましたら、いつでもご連絡ください。",
        subject: "一月分の請求書について",
        country: "jp",
    },
    Sample {
        encoding: "euc-kr",
        text: "안녕하세요. 일월분 청구서를 보내 드리니 금액이 맞는지 확인해 주시기 바랍니다. \
               궁금한 점이 있으시면 언제든지 연락해 주세요. 감사합니다.",
        subject: "일월분 청구서 확인 부탁드립니다",
        country: "kr",
    },
    Sample {
        encoding: "iso-2022-jp",
        text: "お世話になっております。一月分の請求書をお送りしますので、ご確認をお願いいたします。",
        subject: "一月分の請求書について",
        country: "jp",
    },
];

fn encoded(encoding: &str, text: &str) -> Vec<u8> {
    let (bytes, _, lost) = Encoding::for_label(encoding.as_bytes())
        .unwrap()
        .encode(text);
    assert!(!lost, "{encoding} can't write {text}");
    bytes.into_owned()
}

/// A message from `country` with the header fields `fields` and the text
/// `text`, both as bytes.
fn message(country: &str, fields: &[u8], text: &[u8]) -> Vec<u8> {
    let from = format!("From: sender@example.{country}\r\n");
    [from.as_bytes(), fields, b"\r\n", text, b"\r\n"].concat()
}

fn read(raw: &[u8]) -> ParsedBody {
    parse_message(raw).unwrap()
}

fn text(body: &ParsedBody) -> &str {
    body.text.as_deref().unwrap_or_default().trim()
}

fn subject(body: &ParsedBody) -> &str {
    &body.headers.subject
}

#[test]
fn text_that_names_no_encoding_reads_in_its_own() {
    for sample in &SAMPLES {
        let bytes = encoded(sample.encoding, sample.text);
        for fields in [
            "",
            "Content-Type: text/plain\r\n",
            "Content-Type: text/plain; format=fixed; charset=x-unknown\r\n",
            "Content-Type: text/plain;\r\n\tcharset=\"us-ascii\"\r\n",
        ] {
            let body = read(&message(sample.country, fields.as_bytes(), &bytes));
            assert_eq!(text(&body), sample.text, "{} {fields}", sample.encoding);
        }
    }
}

#[test]
fn a_repair_reads_text_that_names_the_wrong_encoding() {
    for sample in &SAMPLES {
        let wrong = if sample.encoding == "windows-1252" {
            "koi8-r"
        } else {
            "iso-8859-1"
        };
        let fields = format!("Content-Type: text/plain; charset={wrong}\r\n");
        let bytes = encoded(sample.encoding, sample.text);
        let body = read(&message(sample.country, fields.as_bytes(), &bytes));
        assert_ne!(text(&body), sample.text, "a known name is believed");
        let repaired = body.repaired.as_deref().expect(sample.encoding);
        assert_eq!(text(repaired), sample.text, "{}", sample.encoding);
    }
}

#[test]
fn text_that_names_its_encoding_has_nothing_to_repair() {
    for sample in &SAMPLES {
        let fields = format!("Content-Type: text/plain; charset={}\r\n", sample.encoding);
        let bytes = encoded(sample.encoding, sample.text);
        let body = read(&message(sample.country, fields.as_bytes(), &bytes));
        assert_eq!(text(&body), sample.text, "{}", sample.encoding);
        assert!(body.repaired.is_none(), "{}", sample.encoding);
    }
    let plain = read(&message(
        "com",
        b"Subject: Hello\r\n",
        b"Nothing but ASCII.",
    ));
    assert!(plain.repaired.is_none() && !plain.headers.reread);
}

#[test]
fn issue_883_a_raw_subject_and_sender_read_in_the_encoding_of_the_text() {
    for sample in &SAMPLES {
        let content_type = format!("Content-Type: text/plain; charset={}\r\n", sample.encoding);
        let word = encoded(sample.encoding, sample.subject);
        let raw = [
            b"From: \"".as_slice(),
            &word,
            b"\" <sender@example.com>\r\nSubject: ",
            &word,
            b"\r\n",
            content_type.as_bytes(),
            b"\r\n",
            &encoded(sample.encoding, sample.text),
        ]
        .concat();
        let body = read(&raw);
        assert_eq!(subject(&body), sample.subject, "{}", sample.encoding);
        let from = body.headers.from.as_ref().unwrap();
        assert_eq!(from.name.as_deref(), Some(sample.subject));
        assert_eq!(from.email, "sender@example.com");
        assert_eq!(text(&body), sample.text, "{}", sample.encoding);
        assert!(body.headers.reread);
    }
}

#[test]
fn a_header_alone_reads_in_the_encoding_it_shows() {
    for sample in &SAMPLES {
        let fields = [
            b"Subject: ".as_slice(),
            &encoded(sample.encoding, sample.subject),
            b"\r\n",
        ]
        .concat();
        let raw = message(sample.country, &fields, b"");
        let headers = parse_header_block(&raw).unwrap();
        assert_eq!(headers.subject, sample.subject, "{}", sample.encoding);
        assert!(headers.reread);
    }
}

#[test]
fn header_text_in_utf_8_stays() {
    let fields = "Subject: Zaległa płatność\r\nContent-Type: text/plain; charset=windows-1250\r\n";
    let raw = message(
        "pl",
        fields.as_bytes(),
        &encoded("windows-1250", "Zażółć gęślą jaźń."),
    );
    let body = read(&raw);
    assert_eq!(subject(&body), "Zaległa płatność");
    assert_eq!(text(&body), "Zażółć gęślą jaźń.");
    assert!(!body.headers.reread);
}

#[test]
fn a_file_name_reads_in_the_encoding_of_the_text() {
    let sample = &SAMPLES[1];
    let raw = [
        b"From: sender@example.com\r\n\
          Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\n\
          Content-Type: text/plain; charset=windows-1251\r\n\r\n"
            .as_slice(),
        &encoded(sample.encoding, sample.text),
        b"\r\n--b\r\nContent-Type: application/pdf\r\n\
          Content-Disposition: attachment; filename=\"",
        &encoded(sample.encoding, "Счёт.pdf"),
        b"\"\r\n\r\n%PDF\r\n--b--\r\n",
    ]
    .concat();
    let body = read(&raw);
    assert_eq!(body.attachments.len(), 1);
    assert_eq!(body.attachments[0].filename.as_deref(), Some("Счёт.pdf"));
    assert_eq!(text(&body), sample.text);
}

#[test]
fn a_repair_reads_the_subject_that_names_the_same_wrong_encoding() {
    let sample = &SAMPLES[0];
    let word = base64(&encoded(sample.encoding, sample.subject));
    let fields = format!(
        "Subject: =?iso-8859-1?B?{word}?=\r\nContent-Type: text/plain; charset=iso-8859-1\r\n"
    );
    let raw = message(
        sample.country,
        fields.as_bytes(),
        &encoded(sample.encoding, sample.text),
    );
    let body = read(&raw);
    assert_ne!(subject(&body), sample.subject);
    let repaired = body.repaired.unwrap();
    assert_eq!(subject(&repaired), sample.subject);
    assert_eq!(text(&repaired), sample.text);
}

#[test]
fn html_reads_in_the_encoding_it_names_inside() {
    // Too few letters to tell the encoding by them.
    let html = [
        b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=iso-8859-2\">\
          </head><body>"
            .as_slice(),
        &encoded("iso-8859-2", "Łąka"),
        b"</body></html>",
    ]
    .concat();
    let raw = message("com", b"Content-Type: text/html\r\n", &html);
    assert!(read(&raw).html.unwrap().contains("Łąka"));
}

#[test]
fn a_byte_order_mark_stands_above_the_name() {
    let raw = message(
        "com",
        b"Content-Type: text/plain; charset=windows-1252\r\n",
        "\u{feff}Zażółć gęślą jaźń".as_bytes(),
    );
    let body = read(&raw);
    assert!(
        text(&body).ends_with("Zażółć gęślą jaźń"),
        "{}",
        text(&body)
    );
}

#[test]
fn text_in_utf_8_that_names_none_stays_though_a_letter_broke() {
    let mut bytes = "Zażółć gęślą jaźń, zażółć gęślą jaźń.".as_bytes().to_vec();
    bytes.push(0xc5);
    let body = read(&message("pl", b"", &bytes));
    assert!(text(&body).starts_with("Zażółć gęślą jaźń, zażółć gęślą jaźń."));
}

#[test]
fn a_quoted_content_type_line_stays_in_the_text() {
    let sample = &SAMPLES[0];
    let quoted = format!(
        "{}\r\n\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}",
        sample.text, sample.text
    );
    for name in ["", "; charset=iso-8859-1"] {
        let raw = message(
            sample.country,
            format!("Content-Type: text/plain{name}\r\n").as_bytes(),
            &encoded(sample.encoding, &quoted),
        );
        let body = read(&raw);
        let body = body.repaired.as_deref().unwrap_or(&body);
        assert_eq!(
            text(body).replace("\r\n", "\n"),
            quoted.replace("\r\n", "\n")
        );
    }
}

#[test]
fn each_text_of_a_message_is_read_on_its_own() {
    let (polish, russian) = (&SAMPLES[0], &SAMPLES[1]);
    let raw = [
        b"From: sender@example.com\r\n\
          Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\n\
          Content-Type: text/plain; charset=windows-1250\r\n\r\n"
            .as_slice(),
        &encoded(polish.encoding, polish.text),
        b"\r\n--b\r\nContent-Type: message/rfc822\r\n\r\n\
          From: other@example.ru\r\nSubject: ",
        &encoded(russian.encoding, russian.subject),
        b"\r\n\r\n",
        &encoded(russian.encoding, russian.text),
        b"\r\n--b--\r\n",
    ]
    .concat();
    let body = read(&raw);
    let shown = body.text.unwrap();
    assert!(shown.contains(polish.text), "{shown}");
    assert!(shown.contains(russian.subject), "{shown}");
    assert!(shown.contains(russian.text), "{shown}");
}

#[test]
fn a_part_on_its_own_reads_as_in_its_message() {
    for sample in &SAMPLES {
        let bytes = encoded(sample.encoding, sample.text);
        let header = b"Content-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        let part = decode_part_text(
            false,
            header,
            base64(&bytes).as_bytes(),
            Some(sample.country),
        )
        .unwrap();
        assert_eq!(part.content.trim(), sample.text, "{}", sample.encoding);
    }
}

#[test]
fn the_country_is_the_last_label_of_the_senders_domain() {
    assert_eq!(country_of("ana@example.PL").as_deref(), Some("pl"));
    assert_eq!(
        country_of("ana@mail.example.com.tw.").as_deref(),
        Some("tw")
    );
    for address in ["", "ana", "ana@", "ana@example.рф"] {
        assert_eq!(country_of(address), None, "{address}");
    }
}
