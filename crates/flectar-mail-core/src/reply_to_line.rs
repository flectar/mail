//! The reader's "Reply to" line: where Reply sends an answer, when that
//! isn't plain from the message's sender and recipients (#1111).

use crate::models::{Address, MessageDetail, SenderVerification};
use std::collections::HashSet;

/// The addresses a message asks replies to go to, as the reader shows them
/// under its sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyToLine {
    pub addresses: Vec<Address>,
    /// Replies leave the sender's organization, and nothing vouches for the
    /// sender: a forged From with a Reply-To that collects the answers
    /// looks like this.
    pub warning: bool,
}

/// The line a message's Reply-To (RFC 5322 section 3.6.2) earns. None when
/// Reply doesn't use it, or when it names no one, or names only the author
/// or people the message is already to, since the line would add nothing
/// then. `is_own` tells the account's own addresses, as Reply tells them.
pub fn reply_to_line(
    message: &MessageDetail,
    is_own: impl Fn(&str) -> bool,
) -> Option<ReplyToLine> {
    // Reply follows up one's own message with the people it went to and
    // leaves its Reply-To out, unless it went to no one else. A From with
    // one's own address is otherwise checked like any other, since anyone
    // can write it.
    if is_own(&message.from.email)
        && message
            .to
            .iter()
            .chain(&message.cc)
            .any(|address| !address.email.trim().is_empty() && !is_own(&address.email))
    {
        return None;
    }
    // Reply leaves one's own addresses out.
    let reply_to: Vec<Address> = message
        .reply_to
        .iter()
        .filter(|address| !is_own(&address.email))
        .cloned()
        .collect();
    line(
        &message.from,
        &message.to,
        &reply_to,
        message.sender_verification,
        message.is_draft,
    )
}

fn line(
    from: &Address,
    to: &[Address],
    reply_to: &[Address],
    verification: SenderVerification,
    draft: bool,
) -> Option<ReplyToLine> {
    let known: HashSet<String> = std::iter::once(from)
        .chain(to)
        .filter_map(|address| mailbox_key(&address.email))
        .collect();
    let mut seen = HashSet::new();
    let addresses: Vec<Address> = reply_to
        .iter()
        .filter(|address| mailbox_key(&address.email).is_some_and(|key| seen.insert(key)))
        .cloned()
        .collect();
    if seen.is_subset(&known) {
        return None;
    }
    // A draft is one's own words, not yet anyone's mail.
    let warning = !draft
        && !verification.is_verified()
        && organization(&from.email).is_none_or(|sender| {
            addresses
                .iter()
                .any(|address| organization(&address.email).as_ref() != Some(&sender))
        });
    Some(ReplyToLine { addresses, warning })
}

/// An address as compared: its local part with ASCII letters lowercased,
/// as replies compare them, and its domain in its ASCII form, or as written
/// when IDNA refuses it, since Reply still sends there. None for an address
/// without both, which Reply can't send to.
fn mailbox_key(email: &str) -> Option<String> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    let domain = ascii_domain(domain).or_else(|| {
        let domain = domain.trim().trim_end_matches('.');
        (!domain.is_empty()).then(|| domain.to_lowercase())
    })?;
    (!local.is_empty()).then(|| format!("{}@{domain}", local.to_ascii_lowercase()))
}

/// A domain in its lowercase ASCII form (IDNA2008 with UTS #46 mapping), so
/// `Bücher.example`, `bücher.example` and `xn--bcher-kva.example` are one.
fn ascii_domain(domain: &str) -> Option<String> {
    let domain = domain.trim().trim_end_matches('.');
    if domain.is_empty() {
        return None;
    }
    idna::domain_to_ascii(domain)
        .ok()
        .filter(|domain| !domain.is_empty())
}

/// The domain an organization registered, which its subdomains share: the
/// public suffix and one label more, as RFC 7489 section 3.2 found the
/// Organizational Domain for relaxed alignment. RFC 9989, which obsoletes
/// it, finds it with a DNS tree walk instead (section 4.10), which would
/// take DNS lookups for every message shown, so the list stands in offline.
/// A name with no public suffix above it, such as `localhost`, is its own.
fn organizational_domain(domain: &str) -> String {
    psl::domain_str(domain).unwrap_or(domain).to_owned()
}

/// The organization an address belongs to, the same one for
/// `help@support.example.com` and `news@example.com`. An address without a
/// domain, or with one IDNA refuses, belongs to none.
fn organization(email: &str) -> Option<String> {
    let (_, domain) = email.trim().rsplit_once('@')?;
    ascii_domain(domain).map(|domain| organizational_domain(&domain))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(email: &str) -> Address {
        Address {
            name: None,
            email: email.to_owned(),
        }
    }

    fn shown(
        from: &str,
        to: &[&str],
        reply_to: &[&str],
        verification: SenderVerification,
    ) -> Option<bool> {
        let to: Vec<_> = to.iter().map(|email| address(email)).collect();
        let reply_to: Vec<_> = reply_to.iter().map(|email| address(email)).collect();
        line(&address(from), &to, &reply_to, verification, false).map(|line| line.warning)
    }

    #[test]
    fn hides_without_a_reply_to() {
        assert_eq!(
            shown(
                "ana@example.com",
                &["me@home.test"],
                &[],
                SenderVerification::None
            ),
            None
        );
    }

    #[test]
    fn hides_a_reply_to_that_is_only_the_sender() {
        for reply_to in ["ana@example.com", " Ana@EXAMPLE.com ", "ana@example.com."] {
            assert_eq!(
                shown(
                    "ana@example.com",
                    &["me@home.test"],
                    &[reply_to],
                    SenderVerification::None
                ),
                None,
                "{reply_to}"
            );
        }
    }

    #[test]
    fn hides_a_reply_to_that_only_names_people_the_message_is_to() {
        // A mailing list that asks replies to go to itself.
        assert_eq!(
            shown(
                "ana@example.com",
                &["users@lists.example.org", "me@home.test"],
                &["Users@Lists.Example.org"],
                SenderVerification::None,
            ),
            None
        );
        assert_eq!(
            shown(
                "ana@example.com",
                &["users@lists.example.org"],
                &["users@lists.example.org", "ana@example.com"],
                SenderVerification::None,
            ),
            None
        );
    }

    #[test]
    fn hides_an_internationalized_domain_in_either_form() {
        assert_eq!(
            shown(
                "ana@bücher.example",
                &[],
                &["ana@xn--bcher-kva.example"],
                SenderVerification::None
            ),
            None
        );
        assert_eq!(
            shown(
                "ana@xn--bcher-kva.example",
                &[],
                &["ana@BÜCHER.example"],
                SenderVerification::None
            ),
            None
        );
    }

    #[test]
    fn shows_another_address_and_lists_it_once() {
        let line = line(
            &address("ana@example.com"),
            &[address("me@home.test")],
            &[
                address("desk@example.com"),
                address("DESK@example.com"),
                address("not an address"),
            ],
            SenderVerification::None,
            false,
        )
        .unwrap();
        assert_eq!(line.addresses, vec![address("desk@example.com")]);
        assert!(!line.warning);
    }

    #[test]
    fn many_addresses_and_a_long_sender_are_read_quickly() {
        let from = address(&format!("news@{}example.com", "a.".repeat(40_000)));
        let to: Vec<_> = (0..30_000)
            .map(|number| address(&format!("{number}@example.com")))
            .collect();
        let line = |reply_to: &[Address]| {
            super::line(&from, &to, reply_to, SenderVerification::None, false)
        };
        let started = std::time::Instant::now();
        assert_eq!(line(&to), None);
        let mut reply_to = to.clone();
        reply_to.push(address("desk@example.com"));
        let shown = line(&reply_to).unwrap();
        assert!(shown.addresses == reply_to);
        assert!(!shown.warning);
        reply_to.push(address("collect@elsewhere.test"));
        assert!(line(&reply_to).unwrap().warning);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_sender_or_address_of_no_organization_is_emphasized() {
        // IDNA refuses this domain, on both sides alike.
        let refused = "ana@xn--a.example";
        for (from, reply_to) in [
            ("ana", "desk@example.com"),
            (refused, "desk@example.com"),
            ("ana@example.com", refused),
            (refused, "desk@xn--a.example"),
        ] {
            assert_eq!(
                shown(from, &[], &[reply_to], SenderVerification::None),
                Some(true),
                "{from} {reply_to}"
            );
        }
    }

    #[test]
    fn emphasizes_another_domain_for_an_unverified_sender() {
        assert_eq!(
            shown(
                "billing@bank.example",
                &["me@home.test"],
                &["collect@elsewhere.test"],
                SenderVerification::None
            ),
            Some(true)
        );
        // One stranger among people the message is to is enough.
        assert_eq!(
            shown(
                "billing@bank.example",
                &["me@home.test"],
                &["me@home.test", "collect@elsewhere.test"],
                SenderVerification::None,
            ),
            Some(true)
        );
    }

    #[test]
    fn does_not_emphasize_a_domain_of_the_same_organization() {
        for reply_to in [
            "help@support.example.com",
            "help@a.support.example.com",
            "help@EXAMPLE.COM",
        ] {
            assert_eq!(
                shown(
                    "news@mail.example.com",
                    &["me@home.test"],
                    &[reply_to],
                    SenderVerification::None
                ),
                Some(false),
                "{reply_to}"
            );
        }
        // Under a public suffix of more than one label, the organization is
        // one label more than it.
        assert_eq!(
            shown(
                "news@shop.example.co.uk",
                &[],
                &["help@example.co.uk"],
                SenderVerification::None
            ),
            Some(false)
        );
    }

    #[test]
    fn emphasizes_different_organizations_under_one_public_suffix() {
        // Two registrations under co.uk, or two sites under a hosting
        // suffix on the list, are different organizations.
        assert_eq!(
            shown(
                "news@example.co.uk",
                &[],
                &["help@other.co.uk"],
                SenderVerification::None
            ),
            Some(true)
        );
        assert_eq!(
            shown(
                "news@alice.github.io",
                &[],
                &["help@mallory.github.io"],
                SenderVerification::None
            ),
            Some(true)
        );
        // A look-alike that merely ends the same way.
        assert_eq!(
            shown(
                "news@example.com",
                &[],
                &["help@badexample.com"],
                SenderVerification::None
            ),
            Some(true)
        );
    }

    #[test]
    fn does_not_emphasize_for_a_verified_sender() {
        for verification in [
            SenderVerification::Domain,
            SenderVerification::Microsoft,
            SenderVerification::Bimi,
            SenderVerification::Brand,
        ] {
            assert_eq!(
                shown(
                    "billing@bank.example",
                    &[],
                    &["collect@elsewhere.test"],
                    verification
                ),
                Some(false),
                "{verification:?}"
            );
        }
    }

    fn detail(from: &str, to: &[&str], reply_to: &[&str]) -> MessageDetail {
        MessageDetail {
            id: 1,
            thread_id: 1,
            account_id: 1,
            from: address(from),
            to: to.iter().map(|email| address(email)).collect(),
            cc: Vec::new(),
            reply_to: reply_to.iter().map(|email| address(email)).collect(),
            subject: String::new(),
            date: 0,
            is_read: true,
            is_starred: false,
            is_draft: false,
            is_outgoing: false,
            snippet: String::new(),
            body_state: "cached".into(),
            body_failure: None,
            text_body: None,
            html_body: None,
            automation_note: None,
            attachments: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            via: None,
            sender_verification: SenderVerification::None,
            send_state: None,
            send_error: None,
            in_spam: false,
            in_shared_mailbox: false,
            sender_blocked: false,
            receipt_request: None,
            returned_receipts: Vec::new(),
            shows_messages_inside: false,
            text_repair: Default::default(),
        }
    }

    fn me(email: &str) -> bool {
        email.trim().eq_ignore_ascii_case("me@home.test")
    }

    #[test]
    fn a_forged_own_address_is_checked_like_any_sender() {
        let mut message = detail(
            "me@home.test",
            &["me@home.test"],
            &["collect@elsewhere.test"],
        );
        // As ingest marks a From of one's own.
        message.is_outgoing = true;
        let line = reply_to_line(&message, me).unwrap();
        assert_eq!(line.addresses, vec![address("collect@elsewhere.test")]);
        assert!(line.warning);
    }

    #[test]
    fn ones_own_message_to_others_shows_no_line() {
        let mut message = detail(
            "me@home.test",
            &["ana@example.com"],
            &["desk@elsewhere.test"],
        );
        message.is_outgoing = true;
        assert_eq!(reply_to_line(&message, me), None);
        // Someone else on Cc is someone else too.
        let mut message = detail("me@home.test", &["me@home.test"], &["desk@elsewhere.test"]);
        message.cc = vec![address("ana@example.com")];
        assert_eq!(reply_to_line(&message, me), None);
    }

    #[test]
    fn leaves_ones_own_addresses_out_of_the_reply_to() {
        let message = detail("ana@example.com", &["team@example.com"], &["ME@home.test"]);
        assert_eq!(reply_to_line(&message, me), None);
        let message = detail(
            "ana@example.com",
            &["team@example.com"],
            &["me@home.test", "desk@example.com"],
        );
        let line = reply_to_line(&message, me).unwrap();
        assert_eq!(line.addresses, vec![address("desk@example.com")]);
        assert!(!line.warning);
    }

    #[test]
    fn a_draft_never_warns_and_sent_mail_does_not_skip_the_check() {
        let mut message = detail(
            "ana@example.com",
            &["me@home.test"],
            &["collect@elsewhere.test"],
        );
        message.is_outgoing = true;
        assert!(reply_to_line(&message, |_| false).unwrap().warning);
        message.is_draft = true;
        assert!(!reply_to_line(&message, |_| false).unwrap().warning);
    }

    #[test]
    fn a_verified_sender_reaches_the_line_unemphasized() {
        let mut message = detail(
            "billing@bank.example",
            &["me@home.test"],
            &["collect@elsewhere.test"],
        );
        message.sender_verification = SenderVerification::Domain;
        assert!(!reply_to_line(&message, me).unwrap().warning);
    }

    #[test]
    fn emphasizes_a_domain_idna_refuses() {
        for reply_to in [
            "collect@xn--a.elsewhere.test",
            "collect@xn--0.elsewhere.test",
        ] {
            assert_eq!(
                shown(
                    "billing@bank.example",
                    &["me@home.test"],
                    &[reply_to],
                    SenderVerification::None
                ),
                Some(true),
                "{reply_to}"
            );
        }
        // A label IDNA refuses is no part of the sender's organization,
        // even under the sender's own domain.
        assert_eq!(
            shown(
                "billing@bank.example",
                &[],
                &["help@xn--a.bank.example"],
                SenderVerification::None
            ),
            Some(true)
        );
    }

    #[test]
    fn keeps_an_address_idna_refuses_beside_ones_it_reads() {
        let line = line(
            &address("billing@bank.example"),
            &[address("me@home.test")],
            &[
                address("help@bank.example"),
                address("Collect@XN--A.elsewhere.test"),
                address("collect@xn--a.elsewhere.test."),
                address("not an address"),
            ],
            SenderVerification::None,
            false,
        )
        .unwrap();
        assert_eq!(
            line.addresses,
            vec![
                address("help@bank.example"),
                address("Collect@XN--A.elsewhere.test")
            ]
        );
        assert!(line.warning);
        // Known addresses written alike still hide the line.
        assert_eq!(
            shown(
                "billing@xn--a.bank.example",
                &[],
                &["BILLING@xn--a.bank.example"],
                SenderVerification::None
            ),
            None
        );
    }

    #[test]
    fn a_sender_without_a_domain_shares_no_organization() {
        assert_eq!(
            shown(
                "undisclosed",
                &[],
                &["collect@elsewhere.test"],
                SenderVerification::None
            ),
            Some(true)
        );
    }
}
