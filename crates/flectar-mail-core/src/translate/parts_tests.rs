use super::*;
use crate::translate::Slot;

fn piece(text: &str) -> Piece {
    Piece {
        text: text.to_owned(),
        tagged: text.contains('<'),
        slot: Slot::Run(0),
    }
}

fn cut_up(text: &str, limit: usize) -> Vec<Part> {
    let parts = split(&[piece(text)], limit, Measure::Characters, |_| false);
    // Whatever the text, no part is too long, and a service that gives each
    // back as it came gives the whole back.
    for part in &parts {
        assert!(Measure::Characters.of(&part.text) <= limit, "{part:?}");
    }
    let same: Vec<String> = parts.iter().map(|part| part.text.clone()).collect();
    assert_eq!(join(1, &parts, &same), [text]);
    parts
}

fn texts(parts: &[Part]) -> Vec<&str> {
    parts.iter().map(|part| part.text.as_str()).collect()
}

/// `text` cut and each of its parts translated with `translate`.
fn translated(text: &str, limit: usize, translate: impl Fn(&str) -> String) -> String {
    let parts = cut_up(text, limit);
    assert!(parts.len() > 1, "{parts:?}");
    let translated: Vec<String> = parts.iter().map(|part| translate(&part.text)).collect();
    join(1, &parts, &translated).remove(0)
}

#[test]
fn parts_end_with_a_sentence_or_else_at_a_space() {
    let text = "Первая фраза тут. Вторая фраза длиннее первой на слово. Третья.";
    assert_eq!(
        texts(&cut_up(text, 25)),
        [
            "Первая фраза тут.",
            "Вторая фраза длиннее",
            "первой на слово. Третья."
        ]
    );
    // A dot within a number or a name ends no sentence.
    assert_eq!(
        texts(&cut_up("It costs 3.50 at example.com now. Thanks.", 36)),
        ["It costs 3.50 at example.com now.", "Thanks."]
    );
}

#[test]
fn sentences_end_as_their_script_ends_them() {
    // Chinese, with a closing quote that belongs to the sentence.
    assert_eq!(
        texts(&cut_up("他说：“我们明天见。”然后他走了。再见！", 13)),
        ["他说：“我们明天见。”", "然后他走了。再见！"]
    );
    // Japanese.
    assert_eq!(
        texts(&cut_up("お元気ですか？明日の会議は十時です。", 14)),
        ["お元気ですか？", "明日の会議は十時です。"]
    );
    // Arabic and Urdu.
    assert_eq!(
        texts(&cut_up("هل وصلت الرسالة؟ نعم وصلت أمس.", 22)),
        ["هل وصلت الرسالة؟", "نعم وصلت أمس."]
    );
    assert_eq!(
        texts(&cut_up("یہ پہلا جملہ ہے۔ یہ دوسرا ہے۔", 20)),
        ["یہ پہلا جملہ ہے۔", "یہ دوسرا ہے۔"]
    );
    // Hindi.
    assert_eq!(
        texts(&cut_up("यह पहला है। यह दूसरा है।", 16)),
        ["यह पहला है।", "यह दूसरा है।"]
    );
    // Thai has a space there, and a vowel stays with its consonant.
    assert_eq!(
        texts(&cut_up("สวัสดีครับ ประชุมพรุ่งนี้สิบโมง", 22)),
        ["สวัสดีครับ", "ประชุมพรุ่งนี้สิบโมง"]
    );
    for part in cut_up(&"ที่นี่".repeat(20), 10) {
        assert!(part.text.starts_with('ท') || part.text.starts_with('น'));
    }
}

#[test]
fn a_text_without_an_end_is_cut_all_the_same() {
    assert_eq!(
        texts(&cut_up(&"字".repeat(25), 10)),
        ["字".repeat(10), "字".repeat(10), "字".repeat(5)]
    );
    // Rather after a comma.
    assert_eq!(
        texts(&cut_up("我们先吃饭，然后去公园走走", 10)),
        ["我们先吃饭，", "然后去公园走走"]
    );
    // An emoji of several characters stays whole.
    let family = "👩\u{200d}👩\u{200d}👧";
    assert_eq!(cut_up(&family.repeat(4), 12).len(), 2);
}

#[test]
fn the_white_space_at_a_cut_comes_back() {
    for text in [
        "One here.  Two here.",
        "One here.\u{a0}Two here.",
        "One here.\n\nTwo here.",
        "一句话在这里。\u{3000}又一句话。",
        "<g1>One here. </g1>Two here.",
    ] {
        let limit = Measure::Characters.of(text) - 2;
        let parts = split(&[piece(text)], limit, Measure::Characters, |_| false);
        assert_eq!(parts.len(), 2, "{parts:?}");
        let upper: Vec<String> = parts.iter().map(|part| part.text.to_uppercase()).collect();
        let whole = join(1, &parts, &upper).remove(0);
        // The space moves out of the tag.
        let wanted = text.replace(" </g1>", "</g1> ");
        assert_eq!(whole, wanted.to_uppercase());
    }
}

#[test]
fn spaces_follow_the_language_translated_into() {
    let chinese = "第一句话在这里。第二句话在这里。";
    assert_eq!(
        translated(chinese, 10, |text| match text {
            "第一句话在这里。" => "The first is here.".into(),
            _ => " The second is here. ".into(),
        }),
        "The first is here. The second is here. "
    );
    let english = "The first is here. The second is here.";
    assert_eq!(
        translated(english, 25, |text| match text {
            "The first is here." => "第一句话在这里。".into(),
            _ => "第二句话在这里。".into(),
        }),
        "第一句话在这里。第二句话在这里。"
    );
    // The mark that ends the sentence can stand before a quote.
    assert_eq!(
        translated(
            "他说：“我们明天见。”然后他走了。再见！",
            13,
            |text| match text {
                "他说：“我们明天见。”" => "He said, “See you tomorrow.”".into(),
                _ => "“Bye!” Then he left.".into(),
            }
        ),
        "He said, “See you tomorrow.” “Bye!” Then he left."
    );
    assert_eq!(
        translated("He said, “See you.” Then he left.", 25, |text| match text {
            "He said, “See you.”" => "他说：“再见。”".into(),
            _ => "然后他走了。".into(),
        }),
        "他说：“再见。”然后他走了。"
    );
    // Thai has no space between words, where a long sentence is cut.
    let thai = "ประชุมพรุ่งนี้สิบโมงเช้า";
    assert_eq!(
        translated(thai, 14, |_| "The meeting".into()),
        "The meeting The meeting"
    );
    assert_eq!(translated(thai, 14, |_| "ประชุม".into()), "ประชุมประชุม");
    // But one between sentences.
    assert_eq!(translated(chinese, 10, |_| "ประชุม".into()), "ประชุม ประชุม");
    // Korean has spaces.
    assert_eq!(
        translated(english, 25, |_| "여기 있습니다.".into()),
        "여기 있습니다. 여기 있습니다."
    );
}

#[test]
fn a_link_across_a_cut_stays_one_link() {
    let text = "<g1>See <g2>the first page. And the second</g2> page.</g1> Bye <x3/> now.";
    let parts = cut_up(text, 45);
    assert_eq!(
        texts(&parts),
        [
            "<g1>See <g2>the first page.</g2></g1>",
            "<g1><g2>And the second</g2> page.</g1>",
            "Bye <x3/> now."
        ]
    );
    // Services write tags in their own way.
    let upper: Vec<String> = parts
        .iter()
        .map(|part| part.text.to_uppercase().replace("</G1>", " </G1 >"))
        .collect();
    assert_eq!(
        join(1, &parts, &upper),
        ["<G1>SEE <G2>THE FIRST PAGE. AND THE SECOND</G2> PAGE. </G1 > BYE <X3/> NOW."]
    );
    // Where one moved words out of the tag, the tags are left as they came,
    // so that they don't match and the caller sees it.
    let moved = [
        "<g1>Seite <g2>eins</g2></g1>.".to_owned(),
        parts[1].text.clone(),
        parts[2].text.clone(),
    ];
    assert_eq!(join(1, &parts, &moved)[0].matches("<g1>").count(), 2);
}

#[test]
fn entities_and_tags_are_never_cut() {
    let text = "&amp;&lt;&gt;<x1/>".repeat(30);
    for limit in 5..40 {
        for part in cut_up(&text, limit) {
            let left = ["&amp;", "&lt;", "&gt;", "<x1/>"]
                .iter()
                .fold(part.text.clone(), |text, whole| text.replace(whole, ""));
            assert_eq!(left, "");
        }
    }
}

#[test]
fn a_part_that_did_not_come_back_stays_as_it_was() {
    let pieces = [piece("Eins ist hier. Zwei ist hier."), piece("Drei.")];
    let parts = split(&pieces, 16, Measure::Characters, |_| false);
    assert_eq!(parts.len(), 3);
    let some = ["One is here.".to_owned(), String::new(), String::new()];
    assert_eq!(join(2, &parts, &some), ["One is here. Zwei ist hier.", ""]);
}

#[test]
fn only_words_a_reader_would_miss_count_as_left_out() {
    let left_out = |text: &str| {
        let parts = split(&[piece(text)], 100, Measure::Characters, |_| false);
        super::left_out(1, &parts, &vec![String::new(); parts.len()])[0]
    };
    for same in [
        "anna@example.de",
        "https://example.de/bericht?id=17",
        "<g1>www.example.de</g1>",
        "(Rechnung_Mai.pdf)",
        "RE-2025-0017",
        "17 &amp; 4<x1/>--",
    ] {
        assert!(!left_out(same), "{same}");
    }
    for words in [
        "Hallo",
        "<g1>Bericht</g1>: https://example.de/",
        "Tom &amp; Anna",
        "请看https://example.cn/1",
        "10月5日开会",
    ] {
        assert!(left_out(words), "{words}");
    }
}

#[test]
fn a_part_left_out_of_a_long_piece_is_known() {
    let text = "Ein erster Satz. Ein zweiter Satz.";
    let parts = cut_up(text, 20);
    assert_eq!(parts.len(), 2);
    let texts = ["A first sentence.".to_owned(), String::new()];
    assert_eq!(left_out(1, &parts, &texts), [true]);
    let texts = ["A first sentence.".to_owned(), "A second one.".to_owned()];
    assert_eq!(left_out(1, &parts, &texts), [false]);
}
