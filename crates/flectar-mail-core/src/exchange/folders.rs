//! Creating, renaming and deleting mail folders on an Exchange server.

use super::client::{EwsClient, ews_url};
use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::error::{CoreError, Result};
use crate::models::AccountConfig;
use ews::create_folder::CreateFolder;
use ews::delete_folder::DeleteFolder;
use ews::update_folder::{FolderChange, FolderChanges, UpdateFolder, Updates};
use ews::{BaseFolderId, DeleteType, Folder, PathToElement};

/// Signs in to the account's Exchange server.
pub(crate) async fn connect(
    credentials: CredentialStoreHandle,
    config: &AccountConfig,
) -> Result<EwsClient> {
    let password = credentials::load_async(credentials, config.id, Slot::Password).await?;
    EwsClient::connect(&ews_url(&config.incoming_host), &config.username, &password).await
}

/// Creates a mail folder under `parent` (an EWS folder id), or at the top of
/// the mailbox, and returns the new folder's EWS id.
pub(crate) async fn create(client: &EwsClient, parent: Option<&str>, name: &str) -> Result<String> {
    let parent_folder_id = match parent {
        Some(id) => BaseFolderId::new_folder(id),
        None => BaseFolderId::new_distinguished("msgfolderroot"),
    };
    let response = client
        .call(CreateFolder {
            parent_folder_id,
            folders: vec![mail_folder(name)],
        })
        .await?;
    response
        .folders
        .inner
        .into_iter()
        .find_map(folder_id)
        .ok_or_else(|| CoreError::Ews("CreateFolder returned no folder id".into()))
}

/// Renames a mail folder on the server.
pub(crate) async fn rename(client: &EwsClient, ews_id: &str, name: &str) -> Result<()> {
    client
        .call(UpdateFolder {
            folder_changes: FolderChanges {
                folder_change: FolderChange {
                    folder_id: BaseFolderId::new_folder(ews_id),
                    updates: Updates::SetFolderField {
                        field_URI: PathToElement::FieldURI {
                            field_URI: "folder:DisplayName".to_owned(),
                        },
                        folder: mail_folder(name),
                    },
                },
            },
        })
        .await?;
    Ok(())
}

/// Deletes a mail folder on the server for good, with everything in it.
pub(crate) async fn delete(client: &EwsClient, ews_id: &str) -> Result<()> {
    client
        .call(DeleteFolder {
            delete_type: DeleteType::HardDelete,
            folder_ids: vec![BaseFolderId::new_folder(ews_id)],
        })
        .await?;
    Ok(())
}

/// The mail folder element a create or update request carries.
fn mail_folder(name: &str) -> Folder {
    Folder::Folder {
        folder_id: None,
        parent_folder_id: None,
        folder_class: None,
        display_name: Some(name.to_owned()),
        total_count: None,
        child_folder_count: None,
        extended_property: None,
        unread_count: None,
    }
}

/// The id of a folder element the server answered with.
fn folder_id(folder: Folder) -> Option<String> {
    match folder {
        Folder::Folder { folder_id, .. } => folder_id.map(|id| id.id),
        _ => None,
    }
}
