//! What the answers that list accounts or mail tell agents about sync
//! (#1025): each answer has the state of each account in the scope of the
//! call, and a sentence only when its list can be incomplete. The words of
//! the server, as in `Account::sync_error`, never reach an agent.

use super::{Failure, Scope, date};
use flectar_mail_core::{
    Core,
    agents::sync::{AgentSync, AgentSyncState},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The sync of the accounts that an answer covers.
pub(super) struct SyncReport {
    accounts: Vec<AgentSync>,
    /// For an answer about one folder: its id, and how many of its unread
    /// messages are only on the server, when a sync could tell.
    folder: Option<(i64, Option<i64>)>,
}

impl SyncReport {
    /// The sync of the accounts that agents can read, or only of
    /// `account_id`, for a call that reads `folder_ids`. With `folder_id`,
    /// only its account counts. Read this before the mail, so a sync that ends
    /// between the two makes the answer too careful.
    pub(super) async fn read(
        core: &Core,
        scope: &Scope,
        account_id: Option<i64>,
        folder_id: Option<i64>,
        folder_ids: &[i64],
    ) -> Result<Self, Failure> {
        let folder_account = folder_id
            .and_then(|folder_id| scope.folder(folder_id))
            .map(|folder| folder.account_id);
        let mut accounts = Vec::new();
        for account in &scope.accounts {
            if account_id.is_some_and(|id| id != account.id)
                || folder_account.is_some_and(|id| id != account.id)
            {
                continue;
            }
            let folders = scope
                .folders
                .iter()
                .filter(|folder| folder.account_id == account.id && folder_ids.contains(&folder.id))
                .map(|folder| folder.id)
                .collect();
            accounts.push(core.agent_sync(account.id, folders).await?);
        }
        Ok(Self {
            accounts,
            folder: None,
        })
    }

    /// The sync of the account of `folder_id`, which agents can read, and
    /// the unread messages of the folder that are only on the server.
    pub(super) async fn read_folder(
        core: &Core,
        scope: &Scope,
        folder_id: i64,
    ) -> Result<Self, Failure> {
        let mut report = Self::read(core, scope, None, Some(folder_id), &[folder_id]).await?;
        let only_on_server = core.server_only_unread(vec![folder_id]).await?;
        report.folder = Some((folder_id, only_on_server));
        Ok(report)
    }

    /// The fields of the answer, for each account in the scope of the call.
    pub(super) fn structured(&self) -> Value {
        self.accounts
            .iter()
            .map(|sync| {
                let mut fields = json!({
                    "account_id": sync.account_id,
                    "state": sync.state.name(),
                    "last_complete_sync": sync.last_complete_sync.map(date),
                    "checks_only_when_asked": sync.only_when_asked,
                    "history_from": sync.history_from.map(|from| from.to_string()),
                    "folders_not_synced": sync.folders_not_synced,
                });
                if let Some((folder_id, only_on_server)) = self.folder {
                    fields["folder_id"] = folder_id.into();
                    fields["unread_only_on_server"] = only_on_server.into();
                }
                fields
            })
            .collect()
    }

    /// Whether the answer tells how many unread messages are only on the
    /// server.
    pub(super) fn counts_unread(&self) -> bool {
        matches!(self.folder, Some((_, Some(_))))
    }

    /// The sentences for the accounts whose lists can be incomplete. Empty
    /// when none can. Those of older mail come only when `to_the_end`, for a
    /// list that has all the mail that is here.
    fn text(&self, to_the_end: bool) -> String {
        let mut sentences = self
            .accounts
            .iter()
            .flat_map(|sync| [sentence(sync), folders(sync)])
            .flatten()
            .collect::<Vec<_>>();
        if to_the_end {
            sentences.extend(window(&self.accounts));
        }
        if let Some((_, Some(count @ 1..))) = self.folder {
            sentences.push(if count == 1 {
                "1 unread message of this folder is only on the mail server.".to_owned()
            } else {
                format!("{count} unread messages of this folder are only on the mail server.")
            });
        }
        sentences.join("\n")
    }

    /// Adds the sentences to the text of an answer, after an empty line.
    pub(super) fn add_to(&self, text: &mut String, to_the_end: bool) {
        let sentences = self.text(to_the_end);
        if !sentences.is_empty() {
            text.push_str("\n\n");
            text.push_str(&sentences);
        }
    }
}

fn sentence(sync: &AgentSync) -> Option<String> {
    let account = sync.account_id;
    let last = match sync.last_complete_sync {
        Some(at) => format!("Its last complete sync started at {}.", date(at)),
        None => "It has no complete sync yet.".to_owned(),
    };
    let why = match sync.state {
        AgentSyncState::UpToDate if sync.only_when_asked => {
            return Some(format!(
                "Account {account} checks for new mail only when the user asks. {last}"
            ));
        }
        AgentSyncState::UpToDate => return None,
        AgentSyncState::CatchingUp => {
            format!("Sync did not get all the mail of account {account}")
        }
        AgentSyncState::NotSynced => {
            format!("This device does not sync these folders of account {account}")
        }
        // The account that opens it needs a sign-in, or it is no longer
        // shared.
        AgentSyncState::NeedsSignIn if sync.shared => {
            return Some(format!(
                "Account {account} can't be opened at the moment, so lists of its mail can be \
                 incomplete. The user can see why in Flectar Mail. {last}"
            ));
        }
        AgentSyncState::NeedsSignIn => {
            format!("Account {account} cannot sync until the user signs in again in Flectar Mail")
        }
        AgentSyncState::Offline => {
            format!("Account {account} could not get its mail at the last check")
        }
        AgentSyncState::Waiting => {
            format!("The mail server of account {account} asked Flectar Mail to wait")
        }
    };
    let asked = if sync.only_when_asked {
        " It checks for new mail only when the user asks."
    } else {
        ""
    };
    Some(format!(
        "{why}, so lists of its mail can be incomplete. {last}{asked}"
    ))
}

/// The sentence for the folders of the call that don't sync, unless the state
/// says that none does.
fn folders(sync: &AgentSync) -> Option<String> {
    let account = sync.account_id;
    match sync.folders_not_synced.len() {
        0 => None,
        _ if sync.state == AgentSyncState::NotSynced => None,
        1 => Some(format!(
            "1 folder of account {account} doesn't sync here, so its mail can be out of date."
        )),
        count => Some(format!(
            "{count} folders of account {account} don't sync here, so their mail can be out of \
             date."
        )),
    }
}

/// The sentence for the accounts that download only the mail of their history
/// window: older mail can be only on the server.
fn window(accounts: &[AgentSync]) -> Option<String> {
    let mut windows = BTreeMap::<_, Vec<String>>::new();
    for sync in accounts {
        if let Some(from) = sync.history_from {
            let accounts = windows.entry(from).or_default();
            accounts.push(sync.account_id.to_string());
        }
    }
    if windows.is_empty() {
        return None;
    }
    let windows = windows
        .into_iter()
        .map(|(from, accounts)| {
            let word = if accounts.len() == 1 {
                "account"
            } else {
                "accounts"
            };
            format!("of {word} {} from {from} on", listed(accounts))
        })
        .collect();
    Some(format!(
        "Flectar Mail downloads only the mail {}, so older mail can be only on the mail server.",
        listed(windows)
    ))
}

/// `words` as a sentence lists them.
fn listed(mut words: Vec<String>) -> String {
    let last = words.pop().unwrap_or_default();
    if words.is_empty() {
        last
    } else {
        format!("{} and {last}", words.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: i64 = 1_797_000_000_000;

    fn synced(account_id: i64) -> AgentSync {
        AgentSync {
            account_id,
            state: AgentSyncState::UpToDate,
            last_complete_sync: Some(AT),
            history_from: None,
            folders_not_synced: Vec::new(),
            only_when_asked: false,
            shared: false,
        }
    }

    /// The text for `accounts`, without and with the end of the mail here.
    fn texts(accounts: Vec<AgentSync>) -> [String; 2] {
        let report = SyncReport {
            accounts,
            folder: None,
        };
        [false, true].map(|to_the_end| report.text(to_the_end))
    }

    #[test]
    fn one_sentence_at_the_end_tells_how_far_back_the_mail_goes() {
        let from = |account_id, from: &str| AgentSync {
            history_from: Some(from.parse().unwrap()),
            ..synced(account_id)
        };
        let [before, end] = texts(vec![
            from(1, "2026-06-26"),
            synced(2),
            from(3, "2026-09-26"),
            from(4, "2026-06-26"),
        ]);
        assert_eq!(before, "");
        assert_eq!(
            end,
            "Flectar Mail downloads only the mail of accounts 1 and 4 from 2026-06-26 on and of \
             account 3 from 2026-09-26 on, so older mail can be only on the mail server."
        );
    }

    #[test]
    fn an_account_that_checks_only_when_asked_always_says_so() {
        let asked = AgentSync {
            only_when_asked: true,
            ..synced(2)
        };
        let report = SyncReport {
            accounts: vec![synced(1), asked.clone()],
            folder: None,
        };
        let fields = report.structured();
        assert_eq!(fields[0]["checks_only_when_asked"], false);
        assert_eq!(fields[1]["checks_only_when_asked"], true);
        assert_eq!(fields[1]["state"], "up_to_date");
        let last = format!("Its last complete sync started at {}.", date(AT));
        let [text, _] = texts(vec![asked.clone()]);
        assert_eq!(
            text,
            format!("Account 2 checks for new mail only when the user asks. {last}")
        );
        let [text, _] = texts(vec![AgentSync {
            state: AgentSyncState::Offline,
            ..asked
        }]);
        assert_eq!(
            text,
            format!(
                "Account 2 could not get its mail at the last check, so lists of its mail can be \
                 incomplete. {last} It checks for new mail only when the user asks."
            )
        );
    }

    /// Signing in again changes nothing for a mailbox that is no longer shared.
    #[test]
    fn a_shared_mailbox_that_does_not_open_asks_for_no_sign_in() {
        let [text, _] = texts(vec![AgentSync {
            state: AgentSyncState::NeedsSignIn,
            shared: true,
            ..synced(2)
        }]);
        assert_eq!(
            text,
            format!(
                "Account 2 can't be opened at the moment, so lists of its mail can be incomplete. \
                 The user can see why in Flectar Mail. Its last complete sync started at {}.",
                date(AT)
            )
        );
    }

    #[test]
    fn folders_that_do_not_sync_get_one_sentence() {
        let left_out = |state, folders: &[i64]| {
            let [text, _] = texts(vec![AgentSync {
                state,
                folders_not_synced: folders.to_vec(),
                ..synced(2)
            }]);
            text
        };
        assert_eq!(
            left_out(AgentSyncState::UpToDate, &[7]),
            "1 folder of account 2 doesn't sync here, so its mail can be out of date."
        );
        assert_eq!(
            left_out(AgentSyncState::UpToDate, &[7, 9]),
            "2 folders of account 2 don't sync here, so their mail can be out of date."
        );
        // The state says it already.
        assert!(!left_out(AgentSyncState::NotSynced, &[7]).contains("out of date"));
    }
}
