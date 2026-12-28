//! Whom the mail server refused of a message that went out to the others: what
//! the open message and the notice say of them.

use super::*;
use crate::mail::MailMessage;
use flectar_mail_core::{display, link_safety::shown_email, models::RefusedRecipient};
use slint::SharedString;

/// The most addresses the notice names. The open message has all of them.
const NAMED: usize = 3;

fn address(one: &RefusedRecipient) -> String {
    display::address(&shown_email(&one.email)).into_owned()
}

/// Several of them in a row.
fn row(addresses: &[String]) -> SharedString {
    let addresses = addresses.iter().map(String::as_str).collect::<Vec<_>>();
    crate::direction::join(&addresses, ", ")
}

/// One block for each reason, in the order the reasons first come up.
fn groups(refused: &[RefusedRecipient]) -> Vec<RefusedForReason> {
    let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
    for one in refused {
        let name = address(one);
        match groups.iter_mut().find(|(reason, _)| *reason == one.reason) {
            Some((_, names)) => names.push(name),
            None => groups.push((&one.reason, vec![name])),
        }
    }
    groups
        .into_iter()
        .map(|(reason, names)| RefusedForReason {
            names: row(&names),
            reason: undo::shown_words(reason, undo::MAX_WORDS).into(),
        })
        .collect()
}

/// What the notice says. It gives the reason when that is the same for all.
pub(super) fn notice(refused: &[RefusedRecipient]) -> UiMessage {
    let mut names = row(&refused.iter().take(NAMED).map(address).collect::<Vec<_>>());
    if refused.len() > NAMED {
        names.push_str("…");
    }
    match groups(refused).as_slice() {
        [only] if !only.reason.is_empty() => {
            UiMessage::arguments("Not delivered to {}: {}", names, only.reason.as_str())
        }
        _ => UiMessage::detail("Not delivered to {}", names),
    }
}

pub(super) fn project(reader: &ReaderRef, email: &MailMessage) {
    show(reader, groups(&email.refused_recipients));
}

pub(super) fn clear(reader: &ReaderRef) {
    show(reader, Vec::new());
}

fn show(reader: &ReaderRef, groups: Vec<RefusedForReason>) {
    let ui = reader.global::<RefusedRecipients>();
    if !ui.get_groups().iter().eq(groups.iter().cloned()) {
        ui.set_groups(ModelRc::new(VecModel::from(groups)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(all: &[(&str, &str)]) -> Vec<RefusedRecipient> {
        all.iter()
            .map(|(name, reason)| RefusedRecipient {
                email: format!("{name}@example.com"),
                reason: (*reason).into(),
            })
            .collect()
    }

    #[test]
    fn the_notice_names_three_and_a_reason_they_share() {
        let said = |all: &[(&str, &str)]| notice(&refused(all));
        let shared = |names: &str, reason: &str| {
            UiMessage::arguments("Not delivered to {}: {}", names, reason)
        };
        let (none, full) = ("550 5.1.1 No such user", "452 4.5.3 Too many recipients");
        assert_eq!(said(&[("ana", none)]), shared("ana@example.com", none));
        let three = "ana@example.com, ben@example.com, cem@example.com";
        let all = [("ana", full), ("ben", full), ("cem", full), ("eva", full)];
        assert_eq!(said(&all[..3]), shared(three, full));
        assert_eq!(said(&all), shared(&format!("{three}…"), full));
        // Two reasons, or none at all.
        for (one, other) in [(none, full), ("", "")] {
            assert_eq!(
                said(&[("ana", one), ("ben", other)]),
                UiMessage::detail("Not delivered to {}", "ana@example.com, ben@example.com")
            );
        }
    }

    #[test]
    fn the_open_message_has_a_block_for_each_reason() {
        let all = [
            ("ana", "550 a"),
            ("ben", "550 b\u{202e}\n"),
            ("cem", "550 a"),
        ];
        let blocks = groups(&refused(&all))
            .into_iter()
            .map(|group| (group.names.to_string(), group.reason.to_string()))
            .collect::<Vec<_>>();
        let block = |names: &str, reason: &str| (names.to_owned(), reason.to_owned());
        assert_eq!(
            blocks,
            [
                block("ana@example.com, cem@example.com", "550 a"),
                block("ben@example.com", "550 b ")
            ]
        );
    }
}
