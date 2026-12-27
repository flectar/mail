pub mod accounts;
pub mod actions;
pub mod agent_activity;
pub mod agent_drafts;
pub mod ai_usage;
pub mod app_keys;
pub mod auto_replies;
pub mod blocked;
pub mod caldav;
pub mod calendar;
pub mod carddav;
pub mod contact_entries;
pub mod contacts;
pub mod counts;
pub mod draft_gaps;
pub mod draft_versions;
pub mod email_stats;
pub mod embeddings;
pub mod event_reminders;
pub mod ews;
pub mod favorite_folders;
pub mod folders;
pub mod gmail;
pub(crate) mod graph_contacts;
pub(crate) mod graph_sends;
pub mod jmap_calendars;
pub mod jmap_contacts;
pub mod labels;
pub mod list_columns;
pub mod list_orders;
pub mod local;
pub mod messages;
pub mod notifications;
pub mod pop3;
pub mod refused_recipients;
pub mod reply_reminders;
pub mod returned_receipts;
pub mod rights;
pub mod rules;
pub mod search;
pub mod sender_identities;
pub mod sent_drafts;
pub mod server_rules;
pub mod settings;
pub mod sign_ins;
pub mod snippets;
pub mod snoozes;
pub mod sync_failures;
pub mod synced_sends;
pub mod text_readings;
pub mod threads;
pub mod transfers;

use crate::models::{Address, AuthKind, CalendarConnectionKind, MailProtocol, Provider};
use rusqlite::ToSql;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, Type, ValueRef};
use serde::de::DeserializeOwned;

/// SQL that holds for an attachment row `$a` whose part is a file of its
/// own: every part but an inline image with a Content-ID, which an HTML body
/// shows through a `cid:` link. [`crate::mime::is_file_part`] is the same
/// rule in Rust.
macro_rules! is_a_file_part {
    ($a:literal) => {
        concat!(
            "NOT (",
            $a,
            ".is_inline = 1 AND COALESCE(",
            $a,
            ".content_id, '') <> '' AND COALESCE(",
            $a,
            ".mime_type, '') LIKE 'image/%')"
        )
    };
}
pub(crate) use is_a_file_part;

/// SQL that holds for an attachment row `$a` that counts as a file where no
/// body is drawn: a file part ([`is_a_file_part!`]) but an attachment whose
/// files show in its place, as a winmail.dat's do once it's read (#257).
macro_rules! is_a_file {
    ($a:literal) => {
        concat!(
            "(",
            $crate::db::repo::is_a_file_part!($a),
            " AND COALESCE(",
            $a,
            ".unpacked, 0) = 0)"
        )
    };
}
pub(crate) use is_a_file;

/// SQL that holds for a message row `$m` whose files are the ones that the
/// composer staged in `draft_attachments`. They replace the synced files of
/// the draft. A message that is no longer a draft shows its synced files.
macro_rules! shows_staged_files {
    ($m:literal) => {
        concat!(
            "(",
            $m,
            ".is_draft = 1 AND EXISTS (
                SELECT 1 FROM draft_attachments staged WHERE staged.draft_id = ",
            $m,
            ".id))"
        )
    };
}
pub(crate) use shows_staged_files;

/// Account and calendar enums are stored as their stable names. An unknown
/// name is a conversion error, never a fallback to another protocol, sign-in
/// method or calendar service.
macro_rules! stored_name_column {
    ($type:ty) => {
        impl FromSql for $type {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                let name = value.as_str()?;
                <$type>::parse(name).ok_or_else(|| {
                    FromSqlError::Other(format!("unknown {} {name:?}", stringify!($type)).into())
                })
            }
        }

        impl ToSql for $type {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::from(self.as_str()))
            }
        }
    };
}

stored_name_column!(Provider);
stored_name_column!(AuthKind);
stored_name_column!(MailProtocol);
stored_name_column!(CalendarConnectionKind);

pub(crate) fn parse_json_column<T: DeserializeOwned>(
    json: &str,
    column: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
    })
}

pub(crate) fn parse_addrs(json: &str, column: usize) -> rusqlite::Result<Vec<Address>> {
    parse_json_column(json, column)
}
