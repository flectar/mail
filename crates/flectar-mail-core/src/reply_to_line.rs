//! The reader's "Reply to" line: where Reply sends an answer, when that
//! isn't plain from the message's sender and recipients (#1111).

use crate::models::{Address, MessageDetail, SenderVerification};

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
/// it names no one, or names only the author or people the message is
/// already to, since the line would add nothing then.
pub fn reply_to_line(message: &MessageDetail) -> Option<ReplyToLine> {
    line(
        &message.from,
        &message.to,
        &message.reply_to,
        message.sender_verification,
        message.is_outgoing || message.is_draft,
    )
}

fn line(
    from: &Address,
    to: &[Address],
    reply_to: &[Address],
    verification: SenderVerification,
    own: bool,
) -> Option<ReplyToLine> {
    let known: Vec<String> = std::iter::once(from)
        .chain(to)
        .filter_map(|address| mailbox_key(&address.email))
        .collect();
    let mut seen = Vec::new();
    let addresses: Vec<Address> = reply_to
        .iter()
        .filter(|address| {
            mailbox_key(&address.email).is_some_and(|key| {
                let new = !seen.contains(&key);
                seen.push(key);
                new
            })
        })
        .cloned()
        .collect();
    if addresses.is_empty() || seen.iter().all(|key| known.contains(key)) {
        return None;
    }
    // Mail one sent oneself carries no receiver's verdict on its sender.
    let warning = !own
        && !verification.is_verified()
        && addresses
            .iter()
            .any(|address| !same_organization(&address.email, &from.email));
    Some(ReplyToLine { addresses, warning })
}

/// An address as compared: its local part with ASCII letters lowercased,
/// as replies compare them, and its domain in its ASCII form. None for an
/// address without both.
fn mailbox_key(email: &str) -> Option<String> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    let domain = ascii_domain(domain)?;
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
/// public suffix and one label more, as DMARC's relaxed alignment compares
/// domains (RFC 7489 section 3.2). A name with no public suffix above it,
/// such as `localhost`, is its own.
fn organizational_domain(domain: &str) -> String {
    psl::domain_str(domain).unwrap_or(domain).to_owned()
}

/// Whether two addresses' domains belong to one organization, as in
/// `help@support.example.com` and `news@example.com`. An address without a
/// domain belongs to none.
fn same_organization(a: &str, b: &str) -> bool {
    let organization = |email: &str| {
        let (_, domain) = email.trim().rsplit_once('@')?;
        ascii_domain(domain).map(|domain| organizational_domain(&domain))
    };
    organization(a)
        .zip(organization(b))
        .is_some_and(|(a, b)| a == b)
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

    #[test]
    fn does_not_emphasize_ones_own_mail() {
        let line = line(
            &address("me@home.test"),
            &[address("ana@example.com")],
            &[address("desk@elsewhere.test")],
            SenderVerification::None,
            true,
        )
        .unwrap();
        assert!(!line.warning);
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
