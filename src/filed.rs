//! The folders that mail to be moved is in already.
//!
//! A list of one folder's mail says so itself: a move takes what that folder
//! has of a conversation. A search, a label or Starred finds mail wherever it
//! is, so there the messages tell.
use super::*;

/// The folders that all of each piece of mail is in.
#[derive(Clone, Debug, Default)]
pub(crate) struct Filed(HashMap<MailTarget, Vec<i64>>);

impl Filed {
    /// Of `mail`, each piece beside the folder its list shows it in, or `None`
    /// in a list that isn't of one folder.
    pub(crate) fn read(
        core: Option<&CoreMailSource>,
        runtime: &tokio::runtime::Handle,
        mail: impl IntoIterator<Item = (MailTarget, Option<i64>)>,
    ) -> Self {
        let mut filed = HashMap::new();
        let mut unknown = Vec::new();
        for (target, folder) in mail {
            match folder {
                Some(folder) => {
                    filed.insert(target, vec![folder]);
                }
                None => unknown.push(target),
            }
        }
        if let Some(core) = core
            && !unknown.is_empty()
        {
            // Nothing comes back when the read fails. Then every folder is
            // offered, and the core leaves alone what is there already.
            let folders = runtime.block_on(core.folders_of_all(&unknown));
            filed.extend(unknown.into_iter().zip(folders));
        }
        Self(filed)
    }

    #[cfg(test)]
    pub(crate) fn of(mail: impl Iterator<Item = (MailTarget, Vec<i64>)>) -> Self {
        Self(mail.collect())
    }

    /// Whether all of `mail` is in the mailbox `scope` already, whose folder
    /// is `folder_id`. A unified mailbox stands for the one of its account.
    pub(crate) fn holds(
        &self,
        state: &InboxState,
        mail: MailTarget,
        scope: Scope,
        folder_id: i64,
    ) -> bool {
        self.0
            .get(&mail)
            .is_some_and(|folders| lie_in(&state.mailboxes, folders, scope, folder_id))
    }

    /// The rows among `rows` for which that goes.
    pub(crate) fn held<'a>(
        &self,
        state: &InboxState,
        rows: impl Iterator<Item = &'a MailMessage>,
        scope: Scope,
        folder_id: i64,
    ) -> Vec<i32> {
        rows.filter(|row| {
            MailTarget::of(row).is_some_and(|mail| self.holds(state, mail, scope, folder_id))
        })
        .map(|row| row.id)
        .collect()
    }

    /// Whether that goes for every piece of the mail.
    pub(crate) fn holds_all(
        &self,
        mailboxes: &[MailboxEntry],
        scope: Scope,
        folder_id: i64,
    ) -> bool {
        !self.0.is_empty()
            && self
                .0
                .values()
                .all(|folders| lie_in(mailboxes, folders, scope, folder_id))
    }
}

fn lie_in(mailboxes: &[MailboxEntry], folders: &[i64], scope: Scope, folder_id: i64) -> bool {
    match scope {
        Scope::Folder(_) | Scope::Account { .. } => folders.contains(&folder_id),
        Scope::Unified(unified) => mailboxes.iter().any(|entry| {
            matches!(entry.scope, Some(Scope::Account { mailbox, .. }) if mailbox == unified)
                && folders.contains(&entry.folder_id)
        }),
        _ => false,
    }
}
