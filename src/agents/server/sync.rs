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
    /// only its account counts. Read this before the mail: if a sync ends
    /// between the two, the answer is too careful, not wrong.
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
                    "history_from": sync.history_from.map(date),
                });
                if let Some((folder_id, only_on_server)) = self.folder {
                    fields["folder_id"] = folder_id.into();
                    fields["unread_only_on_server"] = only_on_server.into();
                }
                fields
            })
            .collect()
    }

    /// The sentences for the accounts whose lists can be incomplete. Empty
    /// when none can, as far as the state tells: a folder that this device
    /// does not sync adds none when the call also reads a synced folder.
    pub(super) fn text(&self) -> String {
        let mut sentences = self
            .accounts
            .iter()
            .flat_map(|sync| [sentence(sync), window(sync)])
            .flatten()
            .collect::<Vec<_>>();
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
    pub(super) fn add_to(&self, text: &mut String) {
        let sentences = self.text();
        if !sentences.is_empty() {
            text.push_str("\n\n");
            text.push_str(&sentences);
        }
    }
}

fn sentence(sync: &AgentSync) -> Option<String> {
    let account = sync.account_id;
    let why = match sync.state {
        AgentSyncState::UpToDate => return None,
        AgentSyncState::CatchingUp => {
            format!("Sync did not get all the mail of account {account}")
        }
        AgentSyncState::NotSynced => {
            format!("This device does not sync these folders of account {account}")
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
    let last = match sync.last_complete_sync {
        Some(at) => format!("Its last complete sync started at {}.", date(at)),
        None => "It has no complete sync yet.".to_owned(),
    };
    Some(format!(
        "{why}, so lists of its mail can be incomplete. {last}"
    ))
}

/// The sentence for an account that downloads only the mail of its history
/// window: older mail can be only on the server.
fn window(sync: &AgentSync) -> Option<String> {
    let account = sync.account_id;
    sync.history_from.map(|from| {
        format!(
            "Flectar Mail downloads only the mail of account {account} from {} on, so older mail \
             can be only on the mail server.",
            date(from)
        )
    })
}
