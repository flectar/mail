//! Reading and writing Exchange items.

use super::client::EwsClient;
use crate::error::{CoreError, Result};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ews::create_item::CreateItem;
use ews::get_item::GetItem;
use ews::{
    BaseFolderId, BaseItemId, BaseShape, Flag, FlagStatus, ItemShape, Message, MessageDisposition,
    MimeContent, RealItem,
};

/// The whole MIME message of one Exchange item, or `None` when the server no
/// longer has it.
pub(crate) async fn mime_content(client: &EwsClient, item_id: &str) -> Result<Option<Vec<u8>>> {
    let response = client
        .call(GetItem {
            item_shape: ItemShape {
                base_shape: BaseShape::Default,
                include_mime_content: Some(true),
                additional_properties: None,
            },
            item_ids: vec![BaseItemId::ItemId {
                id: item_id.to_owned(),
                change_key: None,
            }],
        })
        .await?;
    response
        .items
        .inner
        .into_iter()
        .find_map(RealItem::into_inner_message)
        .and_then(|message| message.mime_content)
        .map(|content| BASE64_STANDARD.decode(content.content))
        .transpose()
        .map_err(|error| CoreError::Ews(format!("invalid MIME content: {error}")))
}

/// Saves `raw` in the Exchange folder `folder_id`, with its read and flagged
/// states. The message keeps the date of its own headers: EWS sets the
/// received time, which MIME cannot override.
pub(crate) async fn save_message(
    client: &EwsClient,
    folder_id: &str,
    raw: &[u8],
    seen: bool,
    flagged: bool,
) -> Result<()> {
    client
        .call(CreateItem {
            message_disposition: Some(MessageDisposition::SaveOnly),
            saved_item_folder_id: Some(BaseFolderId::FolderId {
                id: folder_id.to_owned(),
                change_key: None,
            }),
            items: vec![RealItem::Message(Message {
                mime_content: Some(MimeContent {
                    character_set: None,
                    content: BASE64_STANDARD.encode(raw),
                }),
                is_read: Some(seen),
                flag: flagged.then_some(Flag {
                    flag_status: Some(FlagStatus::Flagged),
                    start_date: None,
                    due_date: None,
                    complete_date: None,
                }),
                ..Message::default()
            })],
        })
        .await?;
    Ok(())
}
