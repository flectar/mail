//! Carrying queued mail actions out on an Exchange server.
//!
//! The app changes its own copy at once and queues the server's side as a
//! pending action. This module runs those actions over EWS: read and flag
//! changes as `UpdateItem`, moves as `MoveItem`, deletions as `DeleteItem`,
//! and emptying Trash as `EmptyFolder`.

use super::client::EwsClient;
use crate::db::repo;
use crate::error::Result;
use crate::models::{AccountConfig, now_ms, roles};
use crate::sync::engine::SyncCtx;
use ews::delete_item::DeleteItem;
use ews::empty_folder::EmptyFolder;
use ews::mark_all_read::MarkAllItemsAsRead;
use ews::move_item::MoveItem;
use ews::update_item::{ConflictResolution, ItemChange, ItemChangeDescription, ItemChangeInner, UpdateItem, Updates};
use ews::{
    BaseFolderId, BaseItemId, CopyMoveItemData, DeleteType, Flag, FlagStatus, Message,
    MessageDisposition, OperationResponse, PathToElement,
};

/// One Exchange item: its id and the change key operations require.
struct ItemRef {
    id: String,
    change_key: Option<String>,
}

/// The most actions one turn carries out.
const ACTIONS_PER_TURN: usize = 50;
/// A failed action waits this long before another try.
const RETRY_AFTER_MS: i64 = 5 * 60 * 1000;

/// Runs the account's due actions over EWS.
pub(crate) async fn run_due_actions(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &EwsClient,
) -> Result<()> {
    let account_id = config.id;
    loop {
        let due = ctx
            .db
            .read(move |conn| {
                repo::actions::due_except_send(conn, account_id, now_ms(), ACTIONS_PER_TURN as i64)
            })
            .await?;
        if due.is_empty() {
            return Ok(());
        }
        for action in due {
            let action_id = action.id;
            let claimed = ctx
                .db
                .write(move |conn| repo::actions::try_claim(conn, action_id))
                .await?;
            if !claimed {
                continue;
            }
            match execute(ctx, config, client, &action).await {
                Ok(()) => {
                    ctx.db
                        .write(move |conn| repo::actions::set_state(conn, action_id, "done", None))
                        .await?;
                }
                Err(error) => {
                    tracing::warn!(
                        account_id,
                        action_id,
                        kind = %action.kind,
                        %error,
                        "Exchange action failed"
                    );
                    let message = error.to_string();
                    ctx.db
                        .write(move |conn| {
                            repo::actions::bump_attempt(
                                conn,
                                action_id,
                                now_ms() + RETRY_AFTER_MS,
                                &message,
                            )
                        })
                        .await?;
                }
            }
        }
    }
}

/// Carries out one action. Kinds Exchange has no place for are finished
/// here, as they are on the device.
async fn execute(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &EwsClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    match action.kind.as_str() {
        "mark_read" | "mark_unread" | "star" | "unstar" => {
            let Some(message_id) = action.message_id else {
                return Ok(());
            };
            let Some((id, change_key)) = item_id(ctx, message_id, None).await? else {
                return Ok(());
            };
            let mut item = ItemRef { id, change_key };
            ensure_change_key(ctx, client, config, &mut item).await?;
            match action.kind.as_str() {
                "mark_read" => set_read(client, &item, true).await,
                "mark_unread" => set_read(client, &item, false).await,
                "star" => set_flag(client, &item, FlagStatus::Flagged).await,
                _ => set_flag(client, &item, FlagStatus::NotFlagged).await,
            }
        }
        "archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move" => {
            let Some(message_id) = action.message_id else {
                return Ok(());
            };
            let source = action.payload["srcFolderId"].as_i64();
            let row = ctx
                .db
                .read(move |conn| repo::messages::get_row(conn, message_id))
                .await?;
            let Some(row) = row else {
                return Ok(());
            };
            // The local row already points at where the mail goes; the
            // server's copy is still in the source folder.
            let Some(target_folder_id) = row.folder_id else {
                return Ok(());
            };
            let Some((id, change_key)) = item_id(ctx, message_id, source).await? else {
                return Ok(());
            };
            let mut item = ItemRef { id, change_key };
            ensure_change_key(ctx, client, config, &mut item).await?;
            let Some(target) = folder_ews_id(ctx, target_folder_id).await? else {
                return Ok(());
            };
            move_item(client, &item, &target).await
        }
        "delete_permanently" | "remove_transferred" => {
            let Some(message_id) = action.message_id else {
                return Ok(());
            };
            let Some((id, change_key)) = item_id(ctx, message_id, None).await? else {
                return crate::sync::finish_permanent_delete(ctx, Some(message_id)).await;
            };
            let mut item = ItemRef { id, change_key };
            ensure_change_key(ctx, client, config, &mut item).await?;
            delete_item(client, &item).await?;
            crate::sync::finish_permanent_delete(ctx, Some(message_id)).await
        }
        "empty_trash" => {
            let folder = config.id;
            let trash = ctx
                .db
                .read(move |conn| repo::folders::by_role(conn, folder, roles::TRASH))
                .await?;
            let Some(trash) = trash else {
                return Ok(());
            };
            let snapshot_ids = crate::sync::snapshot_trash_ids(ctx, config.id).await?;
            let Some(ews_id) = folder_ews_id(ctx, trash.id).await? else {
                return Ok(());
            };
            client
                .call(EmptyFolder {
                    delete_type: DeleteType::HardDelete,
                    delete_sub_folders: false,
                    folder_ids: vec![BaseFolderId::FolderId {
                        id: ews_id,
                        change_key: None,
                    }],
                })
                .await?;
            crate::sync::finish_empty_trash(ctx, config.id, snapshot_ids).await
        }
        "mark_folder_read" => {
            let folder_id = action.payload["folderId"].as_i64();
            let Some(folder_id) = folder_id else {
                return Ok(());
            };
            let Some(ews_id) = folder_ews_id(ctx, folder_id).await? else {
                return Ok(());
            };
            client
                .call(MarkAllItemsAsRead {
                    read_flag: true,
                    suppress_read_receipts: true,
                    folder_ids: vec![BaseFolderId::FolderId {
                        id: ews_id,
                        change_key: None,
                    }],
                })
                .await?;
            Ok(())
        }
        // Local-only kinds recorded for undo history, and kinds Exchange has
        // no place for yet: nothing waits on the server forever.
        _ => Ok(()),
    }
}

/// The EWS item id of a local message, with its change key, preferring the
/// copy in `folder_id`.
async fn item_id(
    ctx: &SyncCtx,
    message_id: i64,
    folder_id: Option<i64>,
) -> Result<Option<(String, Option<String>)>> {
    ctx.db
        .read(move |conn| repo::ews::item_id(conn, message_id, folder_id))
        .await
}

/// Fills in an item's change key from the server when the sync did not keep
/// it (items synced before change keys were stored).
async fn ensure_change_key(
    ctx: &SyncCtx,
    client: &EwsClient,
    config: &AccountConfig,
    item: &mut ItemRef,
) -> Result<()> {
    if item.change_key.is_some() {
        return Ok(());
    }
    let response = client
        .call_raw(ews::get_item::GetItem {
            item_shape: ews::ItemShape {
                base_shape: ews::BaseShape::IdOnly,
                include_mime_content: Some(false),
                additional_properties: None,
            },
            item_ids: vec![BaseItemId::ItemId {
                id: item.id.clone(),
                change_key: None,
            }],
        })
        .await?;
    for message in response.into_response_messages() {
        let ews::ResponseClass::Success(message) = message else {
            continue;
        };
        for fetched in message.items.inner {
            if let Some(id) = fetched.inner_message().and_then(|message| message.item_id.as_ref())
                && let Some(change_key) = id.change_key.clone()
            {
                let account_id = config.id;
                let item_id = item.id.clone();
                let saved = change_key.clone();
                ctx.db
                    .write(move |conn| {
                        repo::ews::set_change_key(conn, account_id, &item_id, &saved)
                    })
                    .await?;
                item.change_key = Some(change_key);
                return Ok(());
            }
        }
    }
    Ok(())
}

/// The EWS folder id of a local folder.
async fn folder_ews_id(ctx: &SyncCtx, folder_id: i64) -> Result<Option<String>> {
    ctx.db
        .read(move |conn| {
            let folder = repo::folders::get(conn, folder_id)?;
            match folder {
                Some(folder) => repo::ews::folder_id(conn, folder.account_id, folder_id),
                None => Ok(None),
            }
        })
        .await
}

async fn set_read(client: &EwsClient, item: &ItemRef, read: bool) -> Result<()> {
    update_item(
        client,
        item,
        PathToElement::FieldURI {
            field_URI: "message:IsRead".to_string(),
        },
        Message {
            is_read: Some(read),
            ..Message::default()
        },
    )
    .await
}

async fn set_flag(client: &EwsClient, item: &ItemRef, status: FlagStatus) -> Result<()> {
    update_item(
        client,
        item,
        PathToElement::FieldURI {
            field_URI: "item:Flag".to_string(),
        },
        Message {
            flag: Some(Flag {
                flag_status: Some(status),
                start_date: None,
                due_date: None,
                complete_date: None,
            }),
            ..Message::default()
        },
    )
    .await
}

async fn update_item(
    client: &EwsClient,
    item: &ItemRef,
    field_uri: PathToElement,
    message: Message,
) -> Result<()> {
    client
        .call(UpdateItem {
            message_disposition: MessageDisposition::SaveOnly,
            conflict_resolution: Some(ConflictResolution::AutoResolve),
            item_changes: vec![ItemChange {
                item_change: ItemChangeInner {
                    item_id: BaseItemId::ItemId {
                        id: item.id.clone(),
                        change_key: item.change_key.clone(),
                    },
                    updates: Updates {
                        inner: vec![ItemChangeDescription::SetItemField { field_uri, message }],
                    },
                },
            }],
        })
        .await?;
    Ok(())
}

async fn move_item(client: &EwsClient, item: &ItemRef, target_folder: &str) -> Result<()> {
    client
        .call(MoveItem {
            inner: CopyMoveItemData {
                to_folder_id: BaseFolderId::FolderId {
                    id: target_folder.to_owned(),
                    change_key: None,
                },
                item_ids: vec![BaseItemId::ItemId {
                    id: item.id.clone(),
                    change_key: item.change_key.clone(),
                }],
                return_new_item_ids: Some(false),
            },
        })
        .await?;
    Ok(())
}

async fn delete_item(client: &EwsClient, item: &ItemRef) -> Result<()> {
    client
        .call(DeleteItem {
            delete_type: DeleteType::HardDelete,
            send_meeting_cancellations: None,
            affected_task_occurrences: None,
            suppress_read_receipts: None,
            item_ids: vec![BaseItemId::ItemId {
                id: item.id.clone(),
                change_key: item.change_key.clone(),
            }],
        })
        .await?;
    Ok(())
}
