//! Sending mail through Exchange Web Services.

use super::client::{EwsClient, ews_url};
use crate::accounts::credentials::{self, Slot};
use crate::error::Result;
use crate::models::AccountConfig;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ews::create_item::CreateItem;
use ews::{Message, MessageDisposition, MimeContent, RealItem};

/// Submits one RFC 5322 message to the account's Exchange server, which sends
/// it and files a copy in Sent Items.
pub(crate) async fn send(config: &AccountConfig, password: &str, raw: &[u8]) -> Result<()> {
    let client = EwsClient::connect(
        &ews_url(&config.incoming_host),
        &config.username,
        password,
    )
    .await?;
    let message = Message {
        mime_content: Some(MimeContent {
            character_set: None,
            content: BASE64_STANDARD.encode(raw),
        }),
        ..Message::default()
    };
    client
        .call(CreateItem {
            message_disposition: Some(MessageDisposition::SendAndSaveCopy),
            saved_item_folder_id: None,
            items: vec![RealItem::Message(message)],
        })
        .await?;
    Ok(())
}

/// Loads the account's saved password for a submission.
pub(crate) async fn password(
    credentials: crate::accounts::credentials::CredentialStoreHandle,
    account_id: i64,
) -> Result<String> {
    credentials::load_async(credentials, account_id, Slot::Password).await
}
