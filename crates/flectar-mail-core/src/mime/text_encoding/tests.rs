use super::*;
use crate::mime::{
    ParsedBody, decode_part_text, parse_header_block, parse_header_block_with, parse_message,
};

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

/// Both encodings Polish mail is written in, in a short text and in one with
/// few letters that show which it is.
#[test]
fn polish_text_reads_whoever_sent_it() {
    for written in [
        "Cześć, już jadę!",
        "Witam, dokument jest gotowy. Termin mija w piątek, proszę zadzwonić i zapytać o \
         godziny pracy biura. Pozdrawiam, Kuźma",
    ] {
        for encoding in ["iso-8859-2", "windows-1250"] {
            let bytes = encoded(encoding, written);
            let fields = [b"Subject: ".as_slice(), &bytes, b"\r\n"].concat();
            for country in ["pl", "com"] {
                let body = read(&message(country, &fields, &bytes));
                assert_eq!(text(&body), written, "{encoding} {country}");
                assert_eq!(subject(&body), written, "{encoding} {country}");
            }
            // The sender's country speaks for other letters here.
            let body = read(&message("de", b"", &bytes));
            let repaired = body.repaired.as_deref().expect(encoding);
            assert_eq!(text(repaired), written, "{encoding} de");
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

/// Two letters of each subject have the byte of an `@`.
#[test]
fn a_raw_subject_may_have_any_letters() {
    for (encoding, written) in [
        ("shift_jis", "会議の件　日程　変更"),
        ("iso-2022-jp", "先生の誕生日"),
        ("big5", "一月一日放假"),
    ] {
        let word = encoded(encoding, written);
        assert!(word.iter().filter(|byte| **byte == b'@').count() > 1);
        let sample = SAMPLES
            .iter()
            .find(|sample| sample.encoding == encoding)
            .unwrap();
        let fields = |name: &str| {
            let content_type = format!("\r\nContent-Type: text/plain; charset={name}\r\n");
            [b"Subject: ".as_slice(), &word, content_type.as_bytes()].concat()
        };
        let bytes = encoded(encoding, sample.text);
        let named = read(&message(sample.country, &fields(encoding), &bytes));
        assert_eq!(subject(&named), written);
        let misnamed = read(&message(sample.country, &fields("iso-8859-1"), &bytes));
        let repaired = misnamed.repaired.as_deref().expect(encoding);
        assert_eq!(subject(repaired), written);
    }
}

/// Another encoding is for the names beside them.
#[test]
fn addresses_stay_as_they_came() {
    let japanese = encoded("iso-2022-jp", "請求書");
    // Without the return to ASCII at its end.
    let japanese = &japanese[..japanese.len() - 3];
    let fields = [
        b"\x1b$B<first@example.com>  \x1b(B <second@example.org>".to_vec(),
        b"\"\x83\\\" <second@example.org>, \"<first@example.com>".to_vec(),
        [b"First <first@example.com>, ".as_slice(), japanese].concat(),
    ];
    for field in &fields {
        for addresses in addresses_read(field) {
            assert_eq!(
                addresses.first().map(String::as_str),
                Some("first@example.com"),
                "{}",
                String::from_utf8_lossy(field)
            );
        }
    }
    // Here none is found in the field as it came.
    let fields = [
        b"\"\x83\\\" <second@example.org>, \"<\"a>\"@example.com>".as_slice(),
        b"\x1b$B<\"a>\"@example.com>  \x1b(B <second@example.org>",
        b"\x1b$Ba@example.com \x1b(B <second@example.org>",
    ];
    for field in fields {
        for addresses in addresses_read(field) {
            assert!(
                !addresses
                    .iter()
                    .any(|address| address == "second@example.org"),
                "{} reads {addresses:?}",
                String::from_utf8_lossy(field)
            );
        }
    }
}

/// The addresses in From, To, Cc and Reply-To, each with the value `field`:
/// of the whole message, of its repair, and of its header alone.
fn addresses_read(field: &[u8]) -> Vec<Vec<String>> {
    let raw = [
        b"From: ".as_slice(),
        field,
        b"\r\nTo: ",
        field,
        b"\r\nCc: ",
        field,
        b"\r\nReply-To: ",
        field,
        b"\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\r\n",
        &encoded("shift_jis", SAMPLES[5].text),
    ]
    .concat();
    let whole = read(&raw);
    let repaired = whole.repaired.as_deref().expect("a wrong name");
    let japanese = TextEncoding::named("shift_jis");
    let alone = [
        parse_header_block(&raw).unwrap(),
        parse_header_block_with(&raw, japanese.as_ref()).unwrap(),
        parse_header_block_with(&raw, TextEncoding::named("iso-2022-jp").as_ref()).unwrap(),
    ];
    [&whole.headers, &repaired.headers]
        .into_iter()
        .chain(&alone)
        .flat_map(|headers| {
            let from: Vec<_> = headers.from.iter().cloned().collect();
            [
                from,
                headers.to.clone(),
                headers.cc.clone(),
                headers.reply_to.clone(),
            ]
        })
        .map(|list| list.into_iter().map(|address| address.email).collect())
        .collect()
}

/// The second byte of this letter ends the quoted name for whoever doesn't
/// know the encoding, and with it the address is part of the name.
#[test]
fn an_address_comes_from_the_text_when_there_is_none_without_it() {
    let raw = [
        b"From: \"".as_slice(),
        &encoded("shift_jis", "発表"),
        b"\" <sender@example.jp>\r\nContent-Type: text/plain; charset=shift_jis\r\n\r\n",
        &encoded("shift_jis", SAMPLES[5].text),
    ]
    .concat();
    let from = read(&raw).headers.from.unwrap();
    assert_eq!(from.email, "sender@example.jp");
    assert_eq!(from.name.as_deref(), Some("発表"));
}

#[test]
fn a_field_read_again_ends_where_it_ended() {
    // Of two senders the last one counts, unless the subject took its line.
    let raw = b"From: second@example.org\r\nSubject: \x1b$B@A5a=q\r\n\
                From: first@example.com\r\n\
                Content-Type: text/plain; charset=iso-2022-jp\r\n\r\nHello";
    let named = TextEncoding::named("iso-2022-jp");
    for headers in [
        read(raw).headers,
        parse_header_block_with(raw, named.as_ref()).unwrap(),
    ] {
        assert_eq!(headers.from.unwrap().email, "first@example.com");
        assert!(headers.subject.contains("請求書"), "{}", headers.subject);
    }
    // A folded line stays part of its field.
    let sample = &SAMPLES[0];
    let fields = [
        b"Subject: ".as_slice(),
        &encoded(sample.encoding, "Zaległa płatność"),
        b"\r\n\t",
        &encoded(sample.encoding, "za styczeń"),
        b"\r\n",
    ]
    .concat();
    let body = read(&message(sample.country, &fields, b"Hello"));
    let words: Vec<&str> = subject(&body).split_whitespace().collect();
    assert_eq!(words.join(" "), sample.subject);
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
fn a_short_text_in_utf_8_stays_though_a_letter_broke() {
    let whole = "Grüße aus Köln";
    let cut = [whole.as_bytes(), b"\xc3"].concat();
    let mut inside = whole.as_bytes().to_vec();
    let at = find(&inside, b"aus").unwrap();
    inside.insert(at, 0xc3);
    for (bytes, start) in [(&cut, whole), (&inside, "Grüße ")] {
        assert!(is_utf8(bytes));
        let part = decode_part_text(false, b"\r\n", bytes, Some("de")).unwrap();
        assert!(part.content.starts_with(start), "{}", part.content);
    }
    let cut = ["Grüße".as_bytes(), b"\xc3"].concat();
    let body = read(&message("de", b"", &cut));
    assert!(text(&body).starts_with("Grüße"), "{}", text(&body));
    // The last letter of a text in another encoding looks cut off as well.
    assert!(!is_utf8(&encoded("windows-1252", "Olé")));
}

#[test]
fn text_in_another_encoding_is_not_taken_for_utf_8() {
    for sample in SAMPLES
        .iter()
        .filter(|sample| sample.encoding != "iso-2022-jp")
    {
        for text in [sample.text, sample.subject] {
            let count = text.chars().count();
            for length in [2, 4, 6, 8, count] {
                let start: String = text.chars().take(length).collect();
                let bytes = encoded(sample.encoding, &start);
                assert!(
                    bytes.is_ascii() || !is_utf8(&bytes),
                    "{} {start}",
                    sample.encoding
                );
            }
        }
    }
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
fn only_fields_that_show_text_are_read_again() {
    let sample = &SAMPLES[1];
    let word = encoded(sample.encoding, sample.subject);
    let field = |name: &str| [name.as_bytes(), b": ", &word, b"\r\n"].concat();
    let raw = [
        field("Authentication-Results"),
        field("Received"),
        field("X-Topic"),
        field("X-Other"),
        field("Subject"),
        field("Content-Description"),
        b"Content-Type: text/plain; charset=windows-1251\r\n\r\n".to_vec(),
        encoded(sample.encoding, sample.text),
    ]
    .concat();
    let read = |tested: &[String]| -> Vec<String> {
        let fields = crate::mime::header_fields(&raw, tested).into_iter();
        fields
            .filter(|(_, value)| value == sample.subject)
            .map(|(name, _)| name)
            .collect()
    };
    assert_eq!(read(&[]), ["Subject", "Content-Description"]);
    let tested = ["x-topic".to_owned(), "authentication-results".to_owned()];
    assert_eq!(read(&tested), ["X-Topic", "Subject", "Content-Description"]);
    // A message is as it came where nothing of it is shown.
    let raw = [field("X-Topic"), field("Received"), b"\r\nHello".to_vec()].concat();
    assert!(!parse_message(&raw).unwrap().headers.reread);
}

#[test]
fn an_encoded_word_ends_before_a_space() {
    let words = |value: &str| -> Vec<String> {
        let words = encoded_words(value.as_bytes());
        words
            .iter()
            .map(|word| value[word.at.clone()].into())
            .collect()
    };
    let word = "=?iso-8859-2?Q?Za=B6?=";
    for value in [
        format!("=?iso-8859-2?Q?Za {word}"),
        format!("=?iso-8859-2?Q?Za\r\n {word}"),
        format!("=?iso-8859-2 {word}"),
        format!("=?iso-8859-2?Q?Za{word}"),
        format!("=?{word}"),
        format!("{word} and more?="),
    ] {
        assert_eq!(words(&value), [word], "{value}");
    }
    let padded = "=?iso-8859-2?B?WmG2IQ==?=";
    assert_eq!(words(&format!("{padded}{word}")), [padded, word]);
}

/// Sixteen times as much takes about sixteen times as long, and not the
/// square of that. Only the two times of the same machine are compared.
#[test]
fn a_large_header_takes_as_long_as_it_is_large() {
    let sample = encoded("windows-1250", "Zażółć");
    let subject = [b"Subject: ".as_slice(), &sample, b"\r\n"].concat();
    let build = |times: usize| -> [Vec<u8>; 3] {
        let words = "=?a?q?".repeat(times);
        let names = "=?a".repeat(times);
        [
            [b"Subject: ".as_slice(), words.as_bytes(), b"\r\n\r\n"].concat(),
            [b"Subject: ".as_slice(), names.as_bytes(), b"\r\n\r\n"].concat(),
            [b"X-Topic: a\r\n".repeat(times), subject.repeat(times)].concat(),
        ]
    };
    let time = |raw: &[u8]| {
        let spent = (0..3).map(|_| {
            let start = std::time::Instant::now();
            std::hint::black_box(parsed(
                raw,
                Reading::AsNamed,
                ReadPart::Header(None),
                |message| message.parts.len(),
            ));
            start.elapsed()
        });
        spent.min().unwrap()
    };
    for (small, large) in build(2_000).iter().zip(&build(32_000)) {
        let (small, large) = (time(small), time(large));
        assert!(large < small * 64, "{small:?} and {large:?}");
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

/// The encoding a section with the header fields `fields` and the text `text`
/// is read in as it names it and in a repair, each with the name it goes by.
fn section_read_in(fields: &str, text: &[u8], country: Option<&str>) -> [String; 2] {
    let raw = [fields.as_bytes(), b"\r\n\r\n", text].concat();
    [Reading::AsNamed, Reading::Repaired].map(|reading| {
        let part = ReadPart::Section { country };
        let read = parsed(&raw, reading, part, |message| {
            message.body_text(0).unwrap_or_default().into_owned()
        })
        .unwrap();
        match read.section.map(|section| section.of(&read.value)) {
            Some(encoding) => format!(
                "{} for {}{}",
                encoding.read,
                encoding.named.as_deref().unwrap_or("no name"),
                if encoding.shown { "" } else { ", not shown" }
            ),
            None => "none".to_owned(),
        }
    })
}

/// A section's header, its bytes, its sender's country, and what is told of it
/// by its own name and by another.
type Section<'a> = (&'a str, &'a [u8], Option<&'a str>, [&'a str; 2]);

/// The encoding a section is said to be read in is worked out from the bytes
/// that came, also when it is read by another name than its own.
#[test]
fn a_section_tells_the_encoding_it_came_in() {
    let polish = SAMPLES[0].text;
    let japanese = encoded("iso-2022-jp", SAMPLES[7].text);
    let quoted: String = encoded("windows-1250", polish)
        .iter()
        .map(|byte| format!("={byte:02X}"))
        .collect();
    let marked = ["\u{feff}", polish].concat();
    let cases: [Section; 14] = [
        ("Content-Type: text/plain", b"Hello", None, ["none", "none"]),
        (
            "Content-Type: text/plain; charset=utf-8",
            b"Hello",
            None,
            ["UTF-8 for UTF-8, not shown", "none"],
        ),
        (
            "Content-Type: text/plain; charset=utf-8",
            polish.as_bytes(),
            None,
            ["UTF-8 for UTF-8", "UTF-8 for UTF-8"],
        ),
        (
            "Content-Type: text/plain",
            polish.as_bytes(),
            None,
            ["UTF-8 for no name", "UTF-8 for no name"],
        ),
        (
            "Content-Type: text/plain",
            &encoded("windows-1250", polish),
            Some("pl"),
            ["windows-1250 for no name", "windows-1250 for no name"],
        ),
        (
            "Content-Type: text/plain; charset=us-ascii",
            &encoded("windows-1250", polish),
            Some("pl"),
            ["windows-1250 for no name", "windows-1250 for no name"],
        ),
        (
            "Content-Type: text/plain; charset=x-nothing",
            &encoded("windows-1250", polish),
            Some("pl"),
            ["windows-1250 for no name", "windows-1250 for no name"],
        ),
        (
            "Content-Type: text/plain; charset=iso-8859-1",
            &encoded("windows-1250", polish),
            Some("pl"),
            [
                "windows-1252 for windows-1252",
                "windows-1250 for windows-1252",
            ],
        ),
        (
            "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable",
            quoted.as_bytes(),
            Some("pl"),
            ["UTF-8 for UTF-8", "windows-1250 for UTF-8"],
        ),
        (
            "Content-Type: text/plain; charset=iso-8859-1",
            marked.as_bytes(),
            None,
            ["UTF-8 for windows-1252", "UTF-8 for windows-1252"],
        ),
        (
            "Content-Type: text/plain; charset=utf-7",
            b"Za+AXw-",
            None,
            ["utf-7 for utf-7", "none"],
        ),
        (
            "Content-Type: text/plain",
            &japanese,
            None,
            ["ISO-2022-JP for no name", "ISO-2022-JP for no name"],
        ),
        (
            "Content-Type: text/html; charset=utf-8",
            &japanese,
            Some("jp"),
            ["UTF-8 for UTF-8, not shown", "ISO-2022-JP for UTF-8"],
        ),
        (
            "Content-Type: application/octet-stream",
            polish.as_bytes(),
            None,
            ["none", "none"],
        ),
    ];
    for (fields, text, country, expected) in cases {
        assert_eq!(section_read_in(fields, text, country), expected, "{fields}");
    }
}
