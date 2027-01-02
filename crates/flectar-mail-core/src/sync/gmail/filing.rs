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

/// The most bytes of label names in one search, as Gmail takes no request of
/// any length.
const LABEL_NAMES_ASKED: usize = 1500;

/// How many ids to ask for on a page, the most that Gmail gives.
const IDS_ASKED: usize = 500;

/// The labels on Gmail of the folders that a search leaves out. A message with
/// one of them stays out, whatever other label it has.
pub(super) struct HiddenLabels {
    /// Their ids on Gmail.
    ids: HashSet<String>,
    /// Archive is left out too, which has no label.
    archive: bool,
    /// What to add to a search so that Gmail leaves them out. Gmail searches
    /// for labels by name, and this can't name every label, nor write every
    /// name as Gmail does. [`Self::passed`] finds what gets through, and
    /// [`Self::hide`] has the last word.
    pub(super) query: String,
}

impl HiddenLabels {
    pub(super) fn load(
        conn: &rusqlite::Connection,
        account_id: i64,
        left_out: &[i64],
    ) -> Result<Self> {
        let archive = repo::folders::by_role(conn, account_id, roles::ARCHIVE)?
            .is_some_and(|folder| left_out.contains(&folder.id));
        let labels = conn
            .prepare_cached(
                "SELECT provider_id, name, folder_id FROM gmail_labels
                 WHERE account_id = ?1 AND folder_id IS NOT NULL ORDER BY provider_id",
            )?
            .query_map(params![account_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<(String, String, i64)>>>()?;
        let (hidden, others): (Vec<_>, Vec<_>) = labels
            .into_iter()
            .partition(|(_, _, folder_id)| left_out.contains(folder_id));

        let mut query = String::new();
        for role in hidden.iter().filter_map(|(id, ..)| system_role(id)) {
            query.push_str(&format!(" -in:{role}"));
        }
        // Two names can be the same to a search, and then it would leave out
        // the mail of both.
        let others = others
            .iter()
            .map(|(_, name, _)| searched_name(name))
            .collect::<HashSet<_>>();
        let mut names = String::new();
        for (id, name, _) in &hidden {
            let name = searched_name(name);
            if system_role(id).is_some()
                || others.contains(&name)
                || !name.contains(char::is_alphanumeric)
            {
                continue;
            }
            let part = format!(" -label:{name}");
            if names.len() + part.len() <= LABEL_NAMES_ASKED {
                names.push_str(&part);
            }
        }
        query.push_str(&names);
        if archive {
            query.push_str(" (in:inbox OR in:sent OR in:drafts OR in:trash OR in:spam)");
        }
        Ok(Self {
            ids: hidden.into_iter().map(|(id, ..)| id).collect(),
            archive,
            query,
        })
    }

    /// The mail with one of the labels that Gmail finds for `query` all the
    /// same, by the labels' ids: up to [`SERVER_SEARCH_PAGES`] pages for each.
    pub(super) async fn passed(
        &self,
        api: &GmailApi,
        base: &str,
        query: &str,
    ) -> Result<HashSet<String>> {
        let searches = self.ids.iter().cloned().map(|label| async move {
            let mut found = Vec::new();
            let mut token = None;
            for _ in 0..SERVER_SEARCH_PAGES {
                let (ids, next) = api
                    .search_page(base, query, IDS_ASKED, Some(&label), token.as_deref())
                    .await?;
                found.extend(ids);
                token = next;
                if token.is_none() {
                    break;
                }
            }
            Ok::<_, CoreError>(found)
        });
        // As many requests at once as Gmail makes of a batch.
        let mut searches = stream::iter(searches).buffer_unordered(BATCH_SIZE);
        let mut passed = HashSet::new();
        while let Some(found) = searches.next().await {
            passed.extend(found?);
        }
        Ok(passed)
    }

    /// Whether mail with `labels` is left out.
    pub(super) fn hide(&self, labels: &BTreeSet<String>) -> bool {
        self.archive && is_archived(labels) || labels.iter().any(|label| self.ids.contains(label))
    }
}

/// A label's name as Gmail's search has it: small letters, and a hyphen for a
/// space, a slash and other signs.
fn searched_name(name: &str) -> String {
    let sign = |c: char| {
        c.is_whitespace() || c.is_ascii() && !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.')
    };
    name.to_lowercase().replace(sign, "-")
}
