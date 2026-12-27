//! Where mail goes here for the labels it has on Gmail.

use super::*;

/// What stands here for the labels of an account on Gmail.
pub(super) struct LabelMap {
    account_id: i64,
    /// The folder and the label here of each label, by its id on Gmail.
    labels: HashMap<String, (Option<i64>, Option<i64>)>,
    archive_id: i64,
    all_id: i64,
}

impl LabelMap {
    pub(super) fn load(conn: &rusqlite::Connection, account_id: i64) -> Result<Self> {
        let folder = |role, name| {
            repo::folders::by_role(conn, account_id, role)?
                .map(|folder| folder.id)
                .ok_or_else(|| CoreError::NotFound(format!("Gmail {name} folder")))
        };
        let labels = conn
            .prepare_cached(
                "SELECT provider_id, folder_id, local_label_id FROM gmail_labels
                 WHERE account_id = ?1",
            )?
            .query_map(params![account_id], |row| {
                Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            account_id,
            labels,
            archive_id: folder(roles::ARCHIVE, "archive")?,
            all_id: folder(roles::ALL, "all-mail")?,
        })
    }

    /// The folder where mail with `labels` is at home.
    pub(super) fn home(&self, labels: &BTreeSet<String>) -> i64 {
        ["TRASH", "SPAM", "DRAFT", "INBOX", "SENT"]
            .into_iter()
            .filter(|label| labels.contains(*label))
            .find_map(|label| self.labels.get(label)?.0)
            .unwrap_or(if is_archived(labels) {
                self.archive_id
            } else {
                self.all_id
            })
    }

    /// Puts `message_id` in the folders and under the labels here that stand
    /// for `labels`, and takes it out of the others. Returns whether that
    /// changed anything.
    pub(super) fn file(
        &self,
        conn: &rusqlite::Connection,
        message_id: i64,
        labels: &BTreeSet<String>,
    ) -> Result<bool> {
        let here = labels.iter().filter_map(|label| self.labels.get(label));
        let (folders, labels_here): (Vec<_>, Vec<_>) = here.copied().unzip();
        let archive = is_archived(labels).then_some(self.archive_id);
        let folders = folders.into_iter().flatten().chain(archive);
        let folders = folders.chain([self.all_id]).collect::<Vec<_>>();
        let labels_here = labels_here.into_iter().flatten().collect::<Vec<_>>();
        let moved = repo::gmail::set_message_folders(conn, message_id, &folders)?;
        let labeled =
            repo::gmail::set_message_labels(conn, self.account_id, message_id, &labels_here)?;
        Ok(moved || labeled)
    }
}

/// Archive isn't a label on Gmail: mail is archived that is nowhere else.
fn is_archived(labels: &BTreeSet<String>) -> bool {
    let places = ["INBOX", "SENT", "DRAFT", "TRASH", "SPAM"];
    !places.iter().any(|place| labels.contains(*place))
}
