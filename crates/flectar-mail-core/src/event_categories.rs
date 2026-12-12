//! Category suggestions come from the selected calendar, never another
//! account's or calendar's labels. They are hints, not new category records.
use crate::{Core, calendar, error::Result};
use std::collections::HashSet;

impl Core {
    /// Recently used category names for this calendar (`None` is unfiled
    /// device-local events). The scan and result are bounded so opening the
    /// editor does not read an arbitrarily large calendar into memory.
    pub async fn event_category_suggestions(
        &self,
        account_id: i64,
        calendar_id: Option<i64>,
    ) -> Result<Vec<String>> {
        self.calendar_db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT ical_uid, ical_raw FROM calendar_events
                     WHERE account_id = ?1 AND calendar_id IS ?2 AND deleted = 0
                       AND ical_raw IS NOT NULL
                     ORDER BY id DESC LIMIT 500",
                )?;
                let rows = statement
                    .query_map(rusqlite::params![account_id, calendar_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?;
                let mut seen = HashSet::new();
                let mut names = Vec::new();
                for row in rows {
                    let (uid, raw) = row?;
                    for category in calendar::editor::category_names(&raw, &uid) {
                        if !category.is_empty()
                            && category.len() <= 256
                            && !category.chars().any(char::is_control)
                            && seen.insert(category.to_lowercase())
                        {
                            names.push(category);
                            if names.len() == 128 {
                                break;
                            }
                        }
                    }
                    if names.len() == 128 {
                        break;
                    }
                }
                names.sort_by_key(|name| name.to_lowercase());
                Ok(names)
            })
            .await
    }
}
