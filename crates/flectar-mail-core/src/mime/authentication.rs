//! Reads an Authentication-Results field as RFC 8601 section 2.2 defines it.
//!
//! A server may pass on text the sender chose, such as an envelope address,
//! in a comment or a quoted string. So the field is read once from its start,
//! and semicolons, methods and properties count only outside both. A field
//! that doesn't read that way to its end gives no result at all.

use std::borrow::Cow;

/// Methods a server reports once for a message. Which of two would be the
/// server's can't be told, so a field with two of one gives no result.
const REPORTED_ONCE: [&str; 4] = ["dmarc", "bimi", "compauth", "spf"];

/// Limits far above what servers write. A field over one gives no result,
/// so a sender's can't take long to read.
const MAX_FIELD_BYTES: usize = 64 * 1024;
const MAX_RESULTS: usize = 128;
const MAX_PROPERTIES: usize = 32;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct AuthenticationResults<'a> {
    /// The server's name for itself, or None when the field opens with a
    /// result instead, as Microsoft's servers long wrote theirs.
    pub(super) authserv_id: Option<Cow<'a, str>>,
    pub(super) results: Vec<AuthenticationResult<'a>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct AuthenticationResult<'a> {
    method: &'a str,
    result: &'a str,
    /// The comments right after the result, as they stand in the field.
    pub(super) comment: &'a str,
    /// Names such as "header.from" with their values, without quotes.
    properties: Vec<(&'a str, Cow<'a, str>)>,
}

impl AuthenticationResult<'_> {
    /// Whether it reports on `method`, whose version may follow it.
    pub(super) fn is(&self, method: &str) -> bool {
        let name = self.method.split('/').next().unwrap_or_default();
        name.eq_ignore_ascii_case(method)
    }

    pub(super) fn passed(&self, method: &str) -> bool {
        self.gave(method, "pass")
    }

    /// Whether it says that `method` gave `outcome`.
    pub(super) fn gave(&self, method: &str, outcome: &str) -> bool {
        self.is(method) && self.result.eq_ignore_ascii_case(outcome)
    }

    pub(super) fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_ref())
    }
}

/// Who wrote `field` by its opening alone, as [`AuthenticationResults`] has
/// it, also when the rest doesn't read. None when the opening doesn't either.
pub(super) fn opening(field: &str) -> Option<Option<String>> {
    let mut reader = Reader { rest: field };
    reader.skip_space()?;
    let name = if reader.rest.starts_with('"') {
        reader.quoted()?
    } else {
        let name = reader.name()?;
        if reader.take('=') {
            return Some(None);
        }
        name.to_owned()
    };
    reader.skip_space()?;
    reader.version()?;
    Some(Some(name))
}

impl<'a> AuthenticationResults<'a> {
    /// The field's results, or None when any of it doesn't read.
    pub(super) fn read(field: &'a str) -> Option<Self> {
        Self::read_clauses(field, false)
    }

    /// The same for a field without a server's name that has the domain the
    /// message came to between its results, as in Microsoft's examples:
    /// "spf=none smtp.mailfrom=fabrikam.com; contoso.com; dkim=none".
    /// https://learn.microsoft.com/en-us/defender-office-365/email-authentication-about
    /// Not for who counts as confirmed, where such a word stops the reading.
    pub(super) fn read_past_receiver(field: &'a str) -> Option<Self> {
        Self::read_clauses(field, true)
    }

    fn read_clauses(field: &'a str, past_receiver: bool) -> Option<Self> {
        if field.len() > MAX_FIELD_BYTES {
            return None;
        }
        let mut reader = Reader { rest: field };
        let mut read = Self::default();
        reader.skip_space()?;
        if reader.rest.starts_with('"') {
            read.authserv_id = Some(Cow::Owned(reader.quoted()?));
            reader.skip_space()?;
            reader.version()?;
        } else {
            let opening = reader.name()?;
            if reader.take('=') {
                read.results.push(reader.result(opening)?);
            } else {
                read.authserv_id = Some(Cow::Borrowed(opening));
                reader.version()?;
            }
        }
        let past_receiver = past_receiver && read.authserv_id.is_none();
        let mut receiver = None;
        while !reader.rest.is_empty() {
            if !reader.take(';') {
                return None;
            }
            if past_receiver && let Some(host) = reader.lone_host() {
                if !receiver.get_or_insert(host).eq_ignore_ascii_case(host) {
                    return None;
                }
                continue;
            }
            reader.skip_space()?;
            // Many servers end the field with a semicolon.
            if reader.at_clause_end() {
                continue;
            }
            let method = reader.name()?;
            if method.eq_ignore_ascii_case("none") && reader.at_clause_end() {
                continue;
            }
            if !reader.take('=') || read.results.len() == MAX_RESULTS {
                return None;
            }
            read.results.push(reader.result(method)?);
        }
        let repeated = REPORTED_ONCE.iter().any(|method| {
            let reports = read.results.iter().filter(|result| result.is(method));
            reports.count() > 1
        });
        (!repeated).then_some(read)
    }
}

/// What is left of the field. Each step takes what it reads from the start,
/// and gives None when something else is there.
struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    fn take(&mut self, wanted: char) -> bool {
        let rest = self.rest.strip_prefix(wanted);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn at_clause_end(&self) -> bool {
        self.rest.is_empty() || self.rest.starts_with(';')
    }

    /// Take the clause ahead when it is a host name and nothing else.
    fn lone_host(&mut self) -> Option<&'a str> {
        let end = self.rest.find(';').unwrap_or(self.rest.len());
        let (clause, rest) = self.rest.split_at(end);
        let host = clause.trim_matches([' ', '\t', '\r', '\n']);
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-.".contains(&byte);
        if !host.contains('.') || !host.bytes().all(plain) {
            return None;
        }
        self.rest = rest;
        Some(host)
    }

    /// Skip whitespace and comments (RFC 5322 section 3.2.2). Only ASCII
    /// whitespace separates words: an address may hold other kinds.
    fn skip_space(&mut self) -> Option<()> {
        loop {
            self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
            if !self.rest.starts_with('(') {
                return Some(());
            }
            self.skip_comment()?;
        }
    }

    /// Skip a comment, which may hold others. In an address, only a quoted
    /// local part can have a parenthesis, so one that closes the comment
    /// after a lone quotation mark may be the sender's: such a comment
    /// doesn't read, though RFC 5322 allows it.
    fn skip_comment(&mut self) -> Option<()> {
        let mut depth = 0_usize;
        let mut in_quotes = false;
        let mut characters = self.rest.char_indices();
        while let Some((at, character)) = characters.next() {
            match character {
                '\\' => {
                    characters.next()?;
                }
                '"' => in_quotes = !in_quotes,
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.rest = &self.rest[at + 1..];
                        return (!in_quotes).then_some(());
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The text up to whitespace or a character that has a meaning of its
    /// own, among them those in `also`.
    fn word(&mut self, also: &[char]) -> &'a str {
        let end = self
            .rest
            .find(|character: char| {
                matches!(
                    character,
                    ' ' | '\t' | '\r' | '\n' | ';' | '(' | ')' | '"' | '\\'
                ) || also.contains(&character)
            })
            .unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        word
    }

    /// A name, and the space after it.
    fn name(&mut self) -> Option<&'a str> {
        let name = self.word(&['=']);
        self.skip_space()?;
        (!name.is_empty()).then_some(name)
    }

    /// The version that may follow the server's name.
    fn version(&mut self) -> Option<()> {
        if self.at_clause_end() {
            return Some(());
        }
        let version = self.word(&[]);
        self.skip_space()?;
        let digits = !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit());
        (digits && self.at_clause_end()).then_some(())
    }

    /// The outcome of `method` and its properties, up to the clause's end.
    fn result(&mut self, method: &'a str) -> Option<AuthenticationResult<'a>> {
        self.skip_space()?;
        let result = self.word(&[]);
        if result.is_empty() || !self.at_word_end() {
            return None;
        }
        let after = self.rest;
        self.skip_space()?;
        let comment = &after[..after.len() - self.rest.len()];
        let mut properties: Vec<(&str, Cow<str>)> = Vec::new();
        while !self.at_clause_end() {
            let name = self.name()?;
            // Which value of a property given twice counts can't be told.
            let given = |(known, _): &(&str, _)| known.eq_ignore_ascii_case(name);
            if !self.take('=') || properties.len() == MAX_PROPERTIES || properties.iter().any(given)
            {
                return None;
            }
            self.skip_space()?;
            properties.push((name, self.value()?));
            self.skip_space()?;
        }
        let read = AuthenticationResult {
            method,
            result,
            comment,
            properties,
        };
        // What a mail server was told is SPF's to report. After another
        // result, it shows that the sender's text ended the SPF one early.
        let told = |(name, _): &(&str, _)| {
            name.get(..5)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("smtp."))
        };
        (read.is("spf") || !read.properties.iter().any(told)).then_some(read)
    }

    /// A property's value: a word, a quoted string, or an address whose
    /// local part is one.
    fn value(&mut self) -> Option<Cow<'a, str>> {
        let value = if self.rest.starts_with('"') {
            let mut value = self.quoted()?;
            if self.rest.starts_with('@') {
                value.push_str(self.word(&[]));
            }
            Cow::Owned(value)
        } else {
            Cow::Borrowed(self.word(&[]))
        };
        self.at_word_end().then_some(value)
    }

    fn at_word_end(&self) -> bool {
        self.rest.is_empty() || self.rest.starts_with([' ', '\t', '\r', '\n', ';', '('])
    }

    /// The text of a quoted string (RFC 5322 section 3.2.4).
    fn quoted(&mut self) -> Option<String> {
        let mut text = String::new();
        let mut characters = self.rest.char_indices().skip(1);
        while let Some((at, character)) = characters.next() {
            match character {
                '"' => {
                    self.rest = &self.rest[at + 1..];
                    return Some(text);
                }
                '\\' => text.push(characters.next()?.1),
                // The line breaks of folding aren't part of it.
                '\r' | '\n' => {}
                _ => text.push(character),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::{one_click_signed, parse_message};
    use super::*;
    use crate::models::SenderVerification;

    /// What the badge says of mail from news@shop.example with `field`.
    fn verification(field: &str) -> SenderVerification {
        let raw = format!(
            "Authentication-Results: {field}\r\n\
             From: Shop <news@shop.example>\r\nSubject: hi\r\n\r\nbody"
        );
        parse_message(raw.as_bytes())
            .unwrap()
            .headers
            .sender_verification
    }

    /// Those of `fields` that verify the sender.
    fn accepted<'a>(fields: &[&'a str]) -> Vec<&'a str> {
        let verifies = |field: &&&str| verification(field) != SenderVerification::None;
        fields.iter().filter(verifies).copied().collect()
    }

    const NONE: &[&str] = &[];

    #[test]
    fn text_the_sender_chose_is_no_result() {
        let forged = [
            // A quoted local part.
            r#"mx.google.com; spf=pass smtp.mailfrom="a; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; b"@evil.example; dmarc=fail header.from=shop.example"#,
            r#"mx.google.com; spf=pass smtp.mailfrom="a; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; b"@evil.example"#,
            // The whole address quoted, and its own quotes escaped.
            r#"mx.google.com; spf=pass smtp.mailfrom="\"a; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; b\"@evil.example"; dmarc=fail header.from=shop.example"#,
            r#"mx.google.com; spf=pass smtp.mailfrom="\"a; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; b\"@evil.example""#,
            // The identity of a signature.
            r#"mx.google.com; dkim=pass header.i="a; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; b"@evil.example; dmarc=fail header.from=shop.example"#,
            r#"mx.google.com; dkim=pass header.i="a header.d=shop.example b"@evil.example; dmarc=pass header.from=shop.example"#,
            // A parenthesis the server didn't escape in a comment.
            r#"mx.google.com; spf=pass (google.com: domain of "a); dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; b"@evil.example designates 192.0.2.1 as permitted sender) smtp.mailfrom=evil.example; dmarc=fail header.from=shop.example"#,
            r#"mx.google.com; spf=pass (google.com: domain of "a); dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; spf=pass ("@evil.example designates 192.0.2.1 as permitted sender) smtp.mailfrom=evil.example"#,
            // A parenthesis in quotes opens no comment that hides the rest.
            r#"mx.google.com; spf=pass smtp.mailfrom="a; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; ("@evil.example; dmarc=fail header.from=shop.example"#,
            // The same without any quotation mark.
            "mx.google.com; spf=pass (google.com: domain of a); dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; spf=pass (b@evil.example designates 192.0.2.1 as permitted sender) smtp.mailfrom=evil.example",
            "mx.google.com; spf=pass (google.com: domain of a); dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example (b@evil.example designates 192.0.2.1 as permitted sender) smtp.mailfrom=evil.example",
            // Whitespace an address may hold.
            "mx.google.com; dkim=pass header.i=a\u{a0}header.d=shop.example\u{a0}b=c@evil.example; dmarc=pass header.from=shop.example",
        ];
        assert_eq!(accepted(&forged), NONE);
    }

    #[test]
    fn a_field_that_does_not_read_to_its_end_gives_no_result() {
        let passed =
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example";
        assert_eq!(verification(passed), SenderVerification::Domain);
        let broken = [
            r#"; spf=pass smtp.mailfrom="a@evil.example"#,
            r#"; spf=pass smtp.mailfrom="a\"#,
            "; spf=pass (a",
            "; spf=pass (a (b)",
            r"; spf=pass (a\)",
            r#"; spf=pass (a "b) smtp.mailfrom=evil.example"#,
            r#"; spf=pass smtp.mailfrom="a"b"#,
            r"; spf=pass smtp.mailfrom=a\b",
            "; spf=pass) smtp.mailfrom=evil.example",
            "; spf",
            "; spf=pass evil.example",
        ]
        .map(|rest| format!("{passed}{rest}"));
        assert_eq!(accepted(&broken.each_ref().map(String::as_str)), NONE);
    }

    #[test]
    fn a_result_reported_twice_counts_for_nothing() {
        let twice = [
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; dmarc=fail header.from=shop.example",
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=fail header.from=shop.example; dmarc=pass header.from=shop.example",
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; dmarc=pass header.from=shop.example",
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; dmarc/1=fail header.from=shop.example",
            "dkim=none; dmarc=none; compauth=pass reason=109; compauth=fail reason=001",
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example; spf=fail; spf=pass",
            "mx.google.com; dkim=pass header.d=shop.example header.d=evil.example; dmarc=pass header.from=shop.example",
        ];
        assert_eq!(accepted(&twice), NONE);
    }

    #[test]
    fn a_field_over_a_limit_gives_no_result() {
        let passed =
            "mx.google.com; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example";
        let properties = |count: usize| -> String {
            let properties = (0..count).map(|number| format!(" x.p{number}=1"));
            format!("{passed}; arc=none{}", properties.collect::<String>())
        };
        let results = |count: usize| format!("{passed}{}", "; dkim=none".repeat(count - 2));
        let comment = |length: usize| {
            let filler = "a".repeat(length - passed.len() - 2);
            format!("{passed}({filler})")
        };
        for (at_the_limit, over_it) in [
            (properties(MAX_PROPERTIES), properties(MAX_PROPERTIES + 1)),
            (results(MAX_RESULTS), results(MAX_RESULTS + 1)),
            (comment(MAX_FIELD_BYTES), comment(MAX_FIELD_BYTES + 1)),
        ] {
            assert_eq!(verification(&at_the_limit), SenderVerification::Domain);
            assert_eq!(verification(&over_it), SenderVerification::None);
        }
    }

    #[test]
    fn a_long_field_is_read_quickly() {
        // About a megabyte of each: the first took over 20 seconds when every
        // property was compared with all before it.
        let properties: String = (0..90_000).map(|number| format!(" x.{number}=1")).collect();
        let started = std::time::Instant::now();
        for field in [
            format!("mx.google.com; dkim=pass{properties}"),
            format!("mx.google.com{}", "; dkim=pass".repeat(90_000)),
            format!("mx.google.com; dkim=pass {}", "(".repeat(1_000_000)),
            format!("mx.google.com; dkim=pass a=\"{}", "\\a".repeat(500_000)),
        ] {
            assert_eq!(verification(&field), SenderVerification::None);
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn one_click_reads_no_result_from_the_senders_text() {
        let signed = |field: &str| {
            let raw = format!(
                "Authentication-Results: {field}\r\n\
                 DKIM-Signature: v=1; a=rsa-sha256; d=shop.example; s=s1; bh=x; b=AbCdEfGh123;\r\n\
                 \th=From:List-Unsubscribe:List-Unsubscribe-Post\r\n\
                 From: Shop <news@shop.example>\r\n\
                 List-Unsubscribe: <https://shop.example/u/1>\r\n\
                 List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\nbody"
            );
            one_click_signed(raw.as_bytes())
        };
        assert!(signed(
            r#"mx.google.com; dkim=pass header.i=@shop.example header.b="AbCdEfGh""#
        ));
        assert!(!signed(
            r#"mx.google.com; dkim=fail header.b=AbCdEfGh; spf=pass smtp.mailfrom="a; dkim=pass header.b=AbCdEfGh; b"@evil.example"#
        ));
    }

    #[test]
    fn what_gmail_and_microsoft_write_still_verifies() {
        for field in [
            // Gmail, on several lines, with a signature for each domain.
            "mx.google.com;\r\n       dkim=pass header.i=@shop.example header.s=s1 header.b=NaHRSJOb;\r\n       dkim=pass header.i=@esp.example header.s=s2 header.b=\"Pn/Bz+oU\";\r\n       spf=pass (google.com: domain of news@shop.example designates 192.0.2.1 as permitted sender) smtp.mailfrom=news@shop.example;\r\n       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=shop.example",
            r#"mx.google.com; dkim=pass header.i="@shop.example" header.s=s1 header.b="NaH/SJOb"; arc=pass (i=1 spf=pass spfdomain=shop.example dkim=pass dkdomain=shop.example dmarc=pass fromdomain=shop.example); spf=pass (google.com: domain of "bounce+1=me; x"@shop.example designates 192.0.2.1 as permitted sender) smtp.mailfrom="bounce+1=me; x"@shop.example; dmarc=pass (p=NONE sp=NONE dis=NONE) header.from="shop.example""#,
            // Microsoft, with its name and without.
            "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=shop.example; dkim=pass (signature was verified) header.d=shop.example;dmarc=pass action=none header.from=shop.example;compauth=pass reason=100",
            "mx.microsoft.com 1; spf=pass (sender ip is 192.0.2.1) smtp.rcpttodomain=test.dev smtp.mailfrom=shop.example; dmarc=pass (p=reject sp=reject pct=100) action=none header.from=shop.example; dkim=pass (signature was verified) header.d=shop.example; arc=none (0)",
            // Quotes in a comment, and parentheses in quotes.
            r#"mx.google.com; spf=pass ("a; dmarc=fail (\")" b) smtp.mailfrom="a(b"@shop.example; dkim=pass header.d=shop.example; dmarc=pass header.from=shop.example"#,
            // Space and comments around what they may surround.
            "(a) mx.google.com (b) 1 (c); dkim/1 (d) = (e) pass (f (g)) header.d (h) = (i) shop.example; dmarc=pass header.from=shop.example;",
        ] {
            assert_eq!(verification(field), SenderVerification::Domain, "{field}");
        }
        assert_eq!(
            verification(
                "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=shop.example; dkim=none (message not signed) header.d=none;dmarc=none action=none header.from=shop.example;compauth=pass reason=109"
            ),
            SenderVerification::Microsoft
        );
    }

    #[test]
    fn reads_names_and_values() {
        let field =
            r#""mx.example" 1; none; dkim=pass reason="a \"b\"; c" header.i="d e"@shop.example"#;
        let read = AuthenticationResults::read(field).unwrap();
        assert_eq!(read.authserv_id.as_deref(), Some("mx.example"));
        assert_eq!(read.results.len(), 1);
        assert_eq!(read.results[0].property("reason"), Some(r#"a "b"; c"#));
        assert_eq!(
            read.results[0].property("header.i"),
            Some("d e@shop.example")
        );
        for field in [
            "",
            ";",
            "mx.example a",
            "\"mx.example",
            "mx.example; ;=pass",
        ] {
            assert_eq!(AuthenticationResults::read(field), None, "{field}");
        }
    }
}
