//! The messages of the mailbox, or of one of its folders, that Graph finds
//! for a search, newest first. A list of messages takes `$search` alone, or
//! `$filter` with `$orderby`. `$search` sorts by the time sent and gives up
//! to 1,000 messages. See
//! https://learn.microsoft.com/graph/search-query-parameter and
//! https://learn.microsoft.com/graph/api/user-list-messages

use super::delta::{MESSAGE_FIELDS, MessageList, id_of, message};
use super::{Mail, invalid, only_this_failed, validated_graph_url};
use crate::error::{CoreError, Result};
use crate::exchange::mail::Item;
use url::Url;

/// What to list, as `search::server` writes it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Query<'a> {
    /// In the Keyword Query Language.
    Search(&'a str),
    /// In OData, starting with the time received.
    Filter(&'a str),
}

pub(crate) struct Found {
    pub items: Vec<Item>,
    /// Where the next page is, as Graph gave it.
    pub next: Option<String>,
}

impl Mail {
    /// Makes sure that a next page, returned or kept, lists messages of the
    /// same mailbox and folder.
    fn found_url(&self, link: &str, folder_id: Option<&str>) -> Result<Url> {
        if folder_id.is_some() {
            return self.page_url(link, folder_id, false);
        }
        let bad = || invalid("mail search URL");
        let url = validated_graph_url(link)?;
        let path = url.path().strip_prefix("/v1.0/").ok_or_else(bad)?;
        let segments = path.split('/').collect::<Vec<_>>();
        let collection = self.in_mailbox(&segments).ok_or_else(bad)?;
        if !matches!(collection, [name] if name.eq_ignore_ascii_case("messages")) {
            return Err(bad());
        }
        Ok(url)
    }

    /// The page at `next`, or the first one, of what `query` finds in the
    /// folder `folder_id` or the whole mailbox, `most` messages at a time.
    pub(crate) async fn search(
        &self,
        folder_id: Option<&str>,
        query: Query<'_>,
        most: usize,
        next: Option<&str>,
    ) -> Result<Found> {
        let url = match next {
            Some(link) => self.found_url(link, folder_id)?,
            None => {
                let mut url = match folder_id {
                    Some(id) => self.endpoint(&["mailFolders", id, "messages"])?,
                    None => self.endpoint(&["messages"])?,
                };
                {
                    let mut pairs = url.query_pairs_mut();
                    pairs
                        .append_pair("$select", MESSAGE_FIELDS)
                        .append_pair("$top", &most.to_string());
                    match query {
                        // The whole query is one quoted string.
                        Query::Search(query) => pairs.append_pair(
                            "$search",
                            &format!("\"{}\"", query.replace('\\', "\\\\").replace('"', "\\\"")),
                        ),
                        Query::Filter(filter) => pairs
                            .append_pair("$filter", filter)
                            .append_pair("$orderby", "receivedDateTime desc"),
                    };
                }
                // A plus is an operator in a query, never a space. One in
                // the text is already escaped.
                let escaped = url.query().map(|query| query.replace('+', "%20"));
                url.set_query(escaped.as_deref());
                url
            }
        };
        let page: MessageList = self.get(url).await?;
        if let Some(link) = &page.next {
            self.found_url(link, folder_id)?;
            if Some(link.as_str()) == next {
                return Err(invalid("repeated search page"));
            }
        }
        let mut items = Vec::with_capacity(page.value.len());
        for row in &page.value {
            let item = match message(row) {
                Ok(item) => item,
                // Read what the list left out of it.
                Err(_) => match self.item(id_of(row)?).await {
                    Ok(item) => item,
                    Err(CoreError::NotFound(_)) => continue,
                    // The others are found without it.
                    Err(error) => match only_this_failed(&error) {
                        Some(problem) => {
                            tracing::warn!(problem, "a message that a search found can't be read");
                            continue;
                        }
                        None => return Err(error),
                    },
                },
            };
            items.push(item);
        }
        Ok(Found {
            items,
            next: page.next,
        })
    }
}
