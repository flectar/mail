use super::*;
use crate::db::testutil;

const QUESTION: &str = "<p>Hello Ana,</p><p>would <b>Tuesday</b> or Wednesday suit you? \
    We meet at the station and walk from there.</p><p>Ben</p>";

fn html(html: &str) -> Body {
    Body {
        html: Some(html.to_owned()),
        text: None,
    }
}

/// How the text of `shown` splits into what is new and what it repeats.
fn split(shown: &str, earlier: &str) -> (String, String) {
    let shown = html(shown);
    let whole = shown.compared()[0].clone().unwrap().0;
    let end = repeated_ends(&shown, &[html(earlier)])
        .first()
        .map(|end| end.to_string())
        .unwrap_or_default();
    (whole[..whole.len() - end.len()].to_owned(), end)
}

fn words(text: &str) -> String {
    ComparedText::of_html(text).unwrap().0
}

#[test]
fn a_reply_repeats_the_message_it_answers() {
    let quoted = [
        // Each as another program writes it.
        format!("<blockquote type=\"cite\">{QUESTION}</blockquote>"),
        format!("<div id=\"divRplyFwdMsg\"></div><div>{QUESTION}</div>"),
        "<table><tr><td>Hello Ana,<br><br>would Tuesday or\nWednesday suit you? We meet at \
         the station and walk from there.<br>Ben</td></tr></table>"
            .to_owned(),
    ];
    for quoted in quoted {
        let (new, repeated) = split(
            &format!("<p>Tuesday!</p><p>Ben wrote:</p>{quoted}"),
            QUESTION,
        );
        assert_eq!(new, "Tuesday!Benwrote:");
        assert_eq!(repeated, words(QUESTION));
    }
}

#[test]
fn the_end_of_the_message_may_be_left_out_of_its_quote() {
    let (new, repeated) = split(
        "<p>Yes</p><blockquote><p>Hello Ana,</p><p>would Tuesday or Wednesday suit you?</p></blockquote>",
        QUESTION,
    );
    assert_eq!(new, "Yes");
    assert_eq!(repeated, "HelloAna,wouldTuesdayorWednesdaysuityou?");
}

#[test]
fn new_words_are_never_repeated_ones() {
    let start = "<p>Hello Ana,</p><p>would Tuesday or Wednesday suit you?";
    let end = "We meet at the station and walk from there.</p><p>Ben</p>";
    // Written into the quote: a word of the quote itself, one character, a
    // smiley, a picture.
    for answer in [
        "Wednesday",
        "+1",
        "?",
        "👍",
        ":)",
        "<img src=\"https://example.com/map.png\">",
    ] {
        let shown = format!("<p>See below</p><blockquote>{start} {answer} {end}</blockquote>");
        let (new, _) = split(&shown, QUESTION);
        assert!(
            new.starts_with("SeebelowHelloAna,wouldTuesday"),
            "{answer}: {new}"
        );
        // Below the quote.
        let shown = format!("<p>Hi</p><blockquote>{QUESTION}</blockquote><p>{answer}</p>");
        let (new, _) = split(&shown, QUESTION);
        assert!(new.contains("station"), "{answer}: {new}");
        // Above the quote, and in front of its first word.
        let shown = format!("<p>Hi</p><blockquote>{answer} {QUESTION}</blockquote>");
        let (new, _) = split(&shown, QUESTION);
        assert_eq!(new, format!("Hi{}", words(answer)));
    }
}

#[test]
fn quotes_without_their_pictures_count_and_new_pictures_do_not() {
    let picture = "<img src=\"cid:a\" alt=\"Map\">";
    let earlier = format!("{QUESTION}{picture}<p>The map is above.</p>");
    let reply = |quote: &str| format!("<p>Thanks</p><blockquote>{quote}</blockquote>");
    assert_eq!(split(&reply(&earlier), &earlier).0, "Thanks");
    let bare = format!("{QUESTION}<p>Map The map is above.</p>");
    assert_eq!(split(&reply(&bare), &earlier).0, "Thanks");
    // The words that stand for a picture are words.
    let renamed = earlier.replace("\"Map\"", "\"Call this number\"");
    assert!(split(&reply(&renamed), &earlier).0.contains("station"));
}

#[test]
fn plain_text_repeats_through_its_quote_marks() {
    let body = Body {
        text: Some(
            "Ja, gerne.\n\nAm Montag schrieb Ben:\n> Passt dir Dienstag?\n>\n> > Wann sehen \
             wir\n> > uns?\n"
                .to_owned(),
        ),
        html: None,
    };
    let earlier = Body {
        text: Some("Passt dir Dienstag?\n\n> Wann sehen wir uns?\n".to_owned()),
        html: None,
    };
    let ends = repeated_ends(&body, &[earlier]);
    assert_eq!(ends.len(), 1);
    assert_eq!(&*ends[0], "PasstdirDienstag?Wannsehenwiruns?");
}

#[test]
fn every_script_is_compared() {
    for (reply, message) in [
        ("好的", "星期二还是星期三？我们在车站见面。"),
        (
            "はい",
            "火曜日と水曜日のどちらがよいですか。駅で会いましょう。",
        ),
        ("بالتأكيد", "هل يناسبك الثلاثاء أم الأربعاء؟ نلتقي في المحطة."),
        ("בסדר", "יום שלישי או רביעי? ניפגש בתחנה."),
    ] {
        let shown = format!("<p>{reply}</p><blockquote><p>{message}</p></blockquote>");
        assert_eq!(split(&shown, &format!("<p>{message}</p>")).0, reply);
        let inside = message.chars().count() / 2;
        let (head, tail): (String, String) = (
            message.chars().take(inside).collect(),
            message.chars().skip(inside).collect(),
        );
        let shown = format!("<blockquote>{head}<b>{reply}</b>{tail}</blockquote>");
        assert_ne!(split(&shown, message).1, words(message));
    }
}

#[test]
fn a_message_shown_inside_another_is_no_quote() {
    let shown = format!(
        "<p>Fine</p><blockquote>{QUESTION}</blockquote>\
         <div class=\"{EMBEDDED_CLASS}\"><p>Attached mail</p></div>"
    );
    let (new, repeated) = split(&shown, QUESTION);
    assert_eq!((new.as_str(), repeated), ("Fine", words(QUESTION)));
}

#[test]
fn the_longest_repeated_end_is_found() {
    let naive = |text: &str, earlier: &str| {
        (0..=text.len().min(earlier.len()))
            .rev()
            .find(|&length| text.as_bytes().ends_with(&earlier.as_bytes()[..length]))
            .unwrap()
    };
    // Every pair of short texts of two letters, which overlap in all ways.
    let texts: Vec<String> = (0..=6u32)
        .flat_map(|length| {
            (0..1u32 << length).map(move |bits| {
                (0..length)
                    .map(|bit| if bits >> bit & 1 == 0 { 'a' } else { 'b' })
                    .collect()
            })
        })
        .collect();
    for text in &texts {
        for earlier in &texts {
            assert_eq!(
                repeated_length(text, earlier),
                naive(text, earlier),
                "{text} {earlier}"
            );
        }
    }
}

#[test]
fn a_very_long_message_takes_no_longer_than_reading_it() {
    // Text that starts over all the time is the slowest to compare.
    let earlier = "ab ".repeat(300_000);
    let shown = format!("<p>New</p><blockquote>{earlier}c</blockquote>");
    let started = std::time::Instant::now();
    split(&shown, &earlier);
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}

/// A conversation: a message from Ben to the user, and one that quotes it.
struct Conversation {
    conn: Connection,
    first: i64,
    second: i64,
}

impl Conversation {
    fn new() -> Self {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread, first) = testutil::seed_message(&conn, "ben@example.com", "Meeting", false);
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_draft, is_outgoing)
             VALUES (?1, 1, 1, 500, 'second', 'Re: Meeting', 'ana@example.com', 2000, 0, 0, 0)",
            [thread],
        )
        .unwrap();
        let second = conn.last_insert_rowid();
        let conversation = Self {
            conn,
            first,
            second,
        };
        conversation.set(
            first,
            "to_json",
            &people(&["me@test.dev", "ana@example.com"]),
        );
        conversation.set(
            second,
            "to_json",
            &people(&["ben@example.com", "me@test.dev"]),
        );
        conversation.store(first, QUESTION);
        conversation.store(
            second,
            &format!("<p>Yes</p><blockquote>{QUESTION}</blockquote>"),
        );
        conversation
    }

    fn set(&self, message: i64, column: &str, value: &str) {
        self.conn
            .execute(
                &format!("UPDATE messages SET {column} = ?2 WHERE id = ?1"),
                params![message, value],
            )
            .unwrap();
    }

    fn store(&self, message: i64, html: &str) {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO message_bodies (message_id, html_body) VALUES (?1, ?2)",
                params![message, html],
            )
            .unwrap();
        self.set(message, "body_state", "cached");
    }

    fn repeats(&self) -> bool {
        stored_bodies(&self.conn, self.second)
            .unwrap()
            .is_some_and(|(body, earlier)| !repeated_ends(&body, &earlier).is_empty())
    }
}

fn people(emails: &[&str]) -> String {
    let people: Vec<_> = emails
        .iter()
        .map(|email| Address {
            name: None,
            email: (*email).to_owned(),
        })
        .collect();
    serde_json::to_string(&people).unwrap()
}

#[test]
fn a_reply_in_the_conversation_repeats_its_message() {
    assert!(Conversation::new().repeats());
}

#[test]
fn a_forward_is_shown_whole_though_its_reader_has_the_message() {
    // Its subject says so.
    let conversation = Conversation::new();
    conversation.set(conversation.second, "subject", "Fwd: Meeting");
    assert!(!conversation.repeats());

    // Its subject doesn't, but it goes only to someone who has the message,
    // and to nobody the message would be answered to.
    let conversation = Conversation::new();
    conversation
        .conn
        .execute(
            "INSERT INTO sender_identities (account_id, email, is_primary, verification_status)
             VALUES (1, 'me@test.dev', 1, 'accepted')
             ON CONFLICT DO NOTHING",
            [],
        )
        .unwrap();
    conversation.set(conversation.second, "to_json", &people(&["me@test.dev"]));
    assert!(!conversation.repeats());
}

#[test]
fn a_reply_to_a_list_or_to_a_reply_address_repeats_its_message() {
    let conversation = Conversation::new();
    let list = people(&["walkers@lists.example.com"]);
    conversation.set(conversation.first, "to_json", &list);
    conversation.set(conversation.second, "to_json", &list);
    assert!(conversation.repeats());

    let conversation = Conversation::new();
    let desk = people(&["Desk@example.com"]);
    conversation.set(conversation.first, "reply_to", &desk);
    conversation.set(
        conversation.second,
        "to_json",
        &people(&["desk@example.com"]),
    );
    assert!(conversation.repeats());
}

#[test]
fn only_earlier_messages_that_are_here_count() {
    // The message is later than the one that quotes it, as when it quotes
    // the answers written into this one.
    let conversation = Conversation::new();
    conversation.set(conversation.first, "date", "3000");
    assert!(!conversation.repeats());

    let conversation = Conversation::new();
    conversation.set(conversation.first, "body_state", "none");
    assert!(!conversation.repeats());

    let conversation = Conversation::new();
    conversation.set(conversation.first, "is_draft", "1");
    assert!(!conversation.repeats());

    // The reader hasn't seen what is in the spam folder.
    let conversation = Conversation::new();
    conversation
        .conn
        .execute("UPDATE folders SET role = 'spam' WHERE id = 1", [])
        .unwrap();
    assert!(!conversation.repeats());

    let conversation = Conversation::new();
    conversation
        .conn
        .execute(
            "UPDATE messages SET thread_id = NULL WHERE id = ?1",
            [conversation.second],
        )
        .unwrap();
    assert!(!conversation.repeats());
}

#[test]
fn mail_without_the_marks_of_a_quote_is_not_compared() {
    let conversation = Conversation::new();
    conversation.store(conversation.second, "<p>Yes, Tuesday.</p>");
    assert!(
        stored_bodies(&conversation.conn, conversation.second)
            .unwrap()
            .is_none()
    );
}
