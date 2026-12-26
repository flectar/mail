//! The tables "Delete all local data" empties by itself, once the accounts
//! have gone with all that hangs on them. Each list is in an order that never
//! leaves a row pointing at one that is gone.

use rusqlite::Connection;

use crate::error::Result;

pub(crate) const MAIL: &[&str] = &[
    "agent_activity",
    "ai_usage_events",
    "app_key_shares",
    "blocked_senders",
    "contact_entries",
    "contact_photos",
    "contacts",
    "device_sync",
    "device_sync_local",
    "device_sync_mirror",
    "device_sync_outbox",
    "html_bodies_to_read_again",
    "labels",
    "link_services",
    "list_columns",
    "mail_rules",
    "messages_to_index_again",
    "oldest_first_lists",
    "open_message_parts",
    "open_messages",
    "route_cache",
    "snippets",
    "synced_send_files_gone",
    "text_readings_kept_from",
];

pub(crate) const CALENDAR: &[&str] = &[
    "pending_actions",
    "calendar_handed_reminders",
    "calendar_reminders",
    "calendar_events",
    "message_calendars",
    "jmap_calendar_offers",
    "calendars_out_of_view",
    "calendars",
    "calendar_connections",
];

pub(crate) const FILES: &[&str] = &["connections"];

pub(crate) fn empty(conn: &Connection, tables: &[&str]) -> Result<()> {
    for table in tables {
        conn.execute(&format!("DELETE FROM {table}"), [])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{files_migrations, testutil};

    fn column(conn: &Connection, query: &str, parameters: &[&str]) -> Vec<String> {
        conn.prepare(query)
            .unwrap()
            .query_map(rusqlite::params_from_iter(parameters), |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The tables that can still have rows once `emptied` have none: those
    /// whose rows don't have to go with a row of another table.
    fn left(conn: &Connection, emptied: &[&str]) -> Vec<String> {
        let tables = column(
            conn,
            "SELECT name FROM pragma_table_list
             WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
             ORDER BY name",
            &[],
        );
        for table in emptied {
            assert!(
                tables.iter().any(|there| there == table),
                "no table `{table}`"
            );
        }
        let mut gone: Vec<String> = emptied.iter().map(ToString::to_string).collect();
        loop {
            let goes_too = tables.iter().find(|table| {
                !gone.contains(table)
                    && column(
                        conn,
                        "SELECT owner.\"table\" FROM pragma_foreign_key_list(?1) AS owner
                         JOIN pragma_table_info(?1) AS field ON field.name = owner.\"from\"
                         WHERE owner.on_delete = 'CASCADE'
                           AND (field.\"notnull\" OR field.pk)",
                        &[table.as_str()],
                    )
                    .iter()
                    .any(|owner| gone.contains(owner))
            });
            match goes_too {
                Some(table) => gone.push(table.clone()),
                None => break,
            }
        }
        tables
            .into_iter()
            .filter(|table| !gone.contains(table))
            .collect()
    }

    #[test]
    fn every_table_is_emptied_or_left_for_a_reason() {
        // The accounts are removed one by one before.
        let mail = [&["accounts"][..], MAIL].concat();
        assert_eq!(
            left(&testutil::conn(), &mail),
            [
                // All goes but the numbers that accounts had, and what the
                // keyring still holds of a removed one.
                "app_settings",
                // The removal of an account ends with its own row, once
                // nothing of the account is left.
                "cross_store_operations",
                // A new message takes no number that one had before.
                "message_id_floor",
                // What is on screen goes as it comes down.
                "notification_outbox",
            ]
        );
        assert_eq!(left(&testutil::calendar_conn(), CALENDAR), [""; 0]);
        let mut files = Connection::open_in_memory().unwrap();
        files_migrations::run(&mut files).unwrap();
        assert_eq!(left(&files, FILES), [""; 0]);
    }
}
