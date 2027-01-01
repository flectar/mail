//! What the folders of some mail don't let the user do with it, as in a
//! mailbox someone shares to be read, so that the windows offer only what can
//! be done. The core has the last word on each change: it leaves alone what a
//! folder doesn't allow, and says so (`Acted`).

use super::*;

/// What the windows leave out for mail with these rights.
pub(super) fn limits(rights: RowRights) -> MailLimits {
    MailLimits {
        no_archive: !rights.archive,
        no_spam: !rights.spam,
        no_trash: !rights.trash,
        no_moving: !rights.remove,
        no_copying: rights.unsent,
        no_marking: !rights.mark_read,
        no_starring: !rights.set_keywords,
        deletes_for_good: false,
        archives_nothing: false,
    }
}

/// What the windows leave out for a row, and what Delete does to it.
pub(super) fn of(row: &MailMessage) -> MailLimits {
    let archives_nothing = row.archives().is_none();
    MailLimits {
        deletes_for_good: row.deletes_for_good(),
        no_archive: archives_nothing || !row.rights.archive,
        archives_nothing,
        ..limits(row.rights)
    }
}

/// What some mail allows, given the rights of each: what any of it does, and
/// everything when there is none. What only some of it allows is done to that,
/// and the rest stays as it is.
pub(super) fn any_of(mut mail: impl Iterator<Item = RowRights>) -> RowRights {
    let mut any = mail.next().unwrap_or(RowRights::ALL);
    for rights in mail {
        // Nearly all mail allows everything.
        if any == RowRights::ALL {
            break;
        }
        any = RowRights {
            archive: any.archive || rights.archive,
            spam: any.spam || rights.spam,
            trash: any.trash || rights.trash,
            remove: any.remove || rights.remove,
            mark_read: any.mark_read || rights.mark_read,
            set_keywords: any.set_keywords || rights.set_keywords,
            edit_drafts: any.edit_drafts || rights.edit_drafts,
            unsent: any.unsent && rights.unsent,
        };
    }
    any
}

/// Leave out of what is offered for the mail selected in the list what none
/// of it allows.
pub(super) fn show_checked(app: &AppWindow, state: &InboxState) {
    app.global::<MailLimitsUi>()
        .set_checked(state.selected_limits());
    crate::ignored_mail::show_checked(app, state);
}

/// Leave out of a reader's window what the conversation it shows, or the one
/// message of it that its actions take, doesn't allow.
pub(super) fn show_selected(reader: &ReaderRef, selected: Option<&MailMessage>) {
    let limits = selected.map_or_else(MailLimits::default, of);
    let ui = reader.global::<MailLimitsUi>();
    ui.set_selected(limits);
    ui.set_selected_one_message(selected.is_some_and(|row| row.message_id.is_some()));
    crate::quick_reply::archive_changed(reader);
}

/// The accounts with a Trash among `mailboxes` that can be emptied.
pub(super) fn emptied(mailboxes: &[MailboxEntry]) -> Vec<i64> {
    mailboxes
        .iter()
        .filter(|entry| entry.folder_id >= 0 && entry.mail_rights.remove)
        .filter_map(|entry| match entry.scope {
            Some(Scope::Account {
                account_id,
                mailbox: StandardMailbox::Trash,
            }) => Some(account_id),
            _ => None,
        })
        .collect()
}

/// Tell the main window whether the list shows Trash, which can be emptied
/// there, and whether that Trash keeps its mail.
pub(super) fn show_trash(app: &AppWindow, state: &InboxState) {
    app.set_trash_view(crate::mail_view_model::is_trash_scope(state.scope));
    app.global::<MailLimitsUi>()
        .set_trash_kept(trash_kept(&state.mailboxes, state.scope));
}

/// Whether nothing can be deleted from the Trash that `scope` shows, of one
/// account or of every account, so that it can't be emptied.
pub(super) fn trash_kept(mailboxes: &[MailboxEntry], scope: Scope) -> bool {
    let mut shown = mailboxes
        .iter()
        .filter(|entry| match (entry.scope, scope) {
            (Some(trash), Scope::Account { .. }) => trash == scope,
            (Some(Scope::Account { mailbox, .. }), Scope::Unified(StandardMailbox::Trash)) => {
                mailbox == StandardMailbox::Trash
            }
            _ => false,
        })
        .peekable();
    shown.peek().is_some() && shown.all(|trash| !trash.mail_rights.remove)
}

/// Whether mail with these rights allows an action, named as the windows and
/// the core name it.
pub(super) fn allows(rights: RowRights, action: &str) -> bool {
    match action {
        "archive" => rights.archive,
        "spam" => rights.spam,
        "trash" => rights.trash,
        "not_spam" | "unarchive" | "move" | "delete_permanently" => rights.remove,
        "mark_read" | "mark_unread" | "toggle_read" => rights.mark_read,
        "star" | "unstar" | "toggle_star" => rights.set_keywords,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mail in a folder that is only shared to be read.
    const READ_ONLY: RowRights = RowRights {
        archive: false,
        spam: false,
        trash: false,
        remove: false,
        mark_read: false,
        set_keywords: false,
        edit_drafts: false,
        unsent: false,
    };

    #[test]
    fn mail_allows_what_any_of_it_does() {
        let marks = RowRights {
            mark_read: true,
            ..READ_ONLY
        };
        let all = RowRights::ALL;
        let drafts = all.for_drafts(false);
        for (mail, any) in [
            (&[READ_ONLY] as &[_], READ_ONLY),
            (&[READ_ONLY, marks], marks),
            (&[marks, READ_ONLY], marks),
            (&[READ_ONLY, marks, all], all),
            (&[all, READ_ONLY], all),
            (&[drafts, all], all),
            (&[drafts, drafts], drafts),
            // With nothing selected there is nothing to leave out.
            (&[], all),
        ] {
            assert_eq!(any_of(mail.iter().copied()), any, "{mail:?}");
        }
        assert_eq!(limits(all), MailLimits::default());
    }

    #[test]
    fn a_trash_that_keeps_its_mail_cant_be_emptied() {
        let trash = |account_id| Scope::Account {
            account_id,
            mailbox: StandardMailbox::Trash,
        };
        let mut mailboxes = crate::mail_render_projection::fixture_mailboxes(&fixture_messages());
        let mut entry = mailboxes.remove(0);
        entry.is_account = false;
        entry.folder_id = 5;
        entry.scope = Some(trash(1));
        entry.mail_rights.remove = false;
        let mut other = entry.clone();
        other.scope = Some(trash(2));
        other.mail_rights.remove = true;
        let unified = Scope::Unified(StandardMailbox::Trash);

        let shared = [entry.clone()];
        assert!(trash_kept(&shared, trash(1)));
        assert!(trash_kept(&shared, unified));
        // Every account's Trash can be emptied for the ones that allow it.
        let both = [entry, other];
        assert!(trash_kept(&both, trash(1)));
        assert!(!trash_kept(&both, trash(2)));
        assert!(!trash_kept(&both, unified));
        // Another list, or an account without a Trash.
        assert!(!trash_kept(&both, Scope::Unified(StandardMailbox::Spam)));
        assert!(!trash_kept(&both, trash(3)));

        // That account has none yet, so there is only the second's to empty.
        let mut none_yet = both[1].clone();
        none_yet.scope = Some(trash(3));
        none_yet.folder_id = -1;
        let [kept, other] = both;
        assert_eq!(emptied(&[kept, other, none_yet]), [2]);
    }

    #[test]
    fn actions_follow_the_rights() {
        let actions = [
            "archive",
            "spam",
            "trash",
            "not_spam",
            "unarchive",
            "move",
            "delete_permanently",
            "mark_read",
            "mark_unread",
            "toggle_read",
            "star",
            "unstar",
            "toggle_star",
        ];
        for action in actions {
            assert!(allows(RowRights::ALL, action), "{action}");
            assert!(!allows(READ_ONLY, action), "{action}");
        }
        // Snoozing stays on this side, and answering changes nothing there.
        for action in ["snooze", "reply", "copy"] {
            assert!(allows(READ_ONLY, action), "{action}");
        }
    }
}
