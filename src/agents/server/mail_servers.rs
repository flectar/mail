//! The search of the mail servers that agents can ask for, next to the search
//! of the mail on this device (flectar/mail#1702). The core leaves out what
//! agents cannot read.

use super::{
    Answer, Arguments, Failure, NOT_SHARED, RateLimiter, Scope, SyncReport, message_list,
    random_mark,
};
use flectar_mail_core::{
    Core,
    agent_server_search::{AccountProgress, MAX_PER_ACCOUNT, ServerSearchProblem},
};
use serde_json::json;
use std::{collections::VecDeque, sync::Mutex, time::Instant};

/// Searches of the mail servers that all agents together can make in a
/// minute.
pub(super) const SEARCHES_PER_MINUTE: usize = 10;
/// How many pages of searches can still go on. The oldest goes first.
const MAX_KEPT: usize = 64;

/// Where searches of the servers go on. A cursor only names an entry here:
/// how far a search came on a server can tell of mail that agents cannot
/// read. They go when the app quits.
#[derive(Default)]
pub(super) struct ServerSearches {
    kept: VecDeque<(String, ServerSearch)>,
}

#[derive(Clone, Debug, PartialEq)]
struct ServerSearch {
    query: String,
    /// The account that the agent asked for, if it named one.
    account_id: Option<i64>,
    accounts: Vec<(i64, AccountProgress)>,
}

impl ServerSearches {
    /// Keeps `search`, and returns the cursor that names it.
    fn keep(&mut self, search: ServerSearch) -> String {
        let cursor = random_mark();
        self.kept.push_back((cursor.clone(), search));
        if self.kept.len() > MAX_KEPT {
            self.kept.pop_front();
        }
        cursor
    }

    /// The search that `cursor` names. It stays, so that an agent can ask for
    /// the same page again.
    fn find(
        &self,
        cursor: &str,
        query: &str,
        account_id: Option<i64>,
    ) -> Result<ServerSearch, Failure> {
        let (_, search) = self
            .kept
            .iter()
            .find(|(kept, _)| kept == cursor)
            .ok_or_else(|| {
                Failure::Failed(
                    "That cursor isn't one this tool gave, or it's too old. Search again without \
                     a cursor."
                        .into(),
                )
            })?;
        if search.query != query || search.account_id != account_id {
            return Err(Failure::Failed(
                "That cursor is from another search. Pass the query and account_id of that \
                 search, or leave out cursor."
                    .into(),
            ));
        }
        Ok(search.clone())
    }
}

pub(super) async fn search_mail_server(
    core: &Core,
    limiter: &Mutex<RateLimiter>,
    scope: &Scope,
    arguments: Arguments<'_>,
) -> Result<Answer, Failure> {
    let query = arguments.query()?;
    let account_id = arguments.integer("account_id")?;
    if account_id.is_some_and(|account_id| scope.account(account_id).is_none()) {
        return Err(Failure::Refused(NOT_SHARED.to_owned()));
    }
    let limit = arguments
        .integer("limit")?
        .map_or(10, |limit| usize::try_from(limit).unwrap_or(1))
        .clamp(1, MAX_PER_ACCOUNT);
    let cursor = arguments.string("cursor")?;
    let accounts = {
        let mut limiter = limiter
            .lock()
            .map_err(|_| Failure::Failed("Flectar Mail couldn't do that.".into()))?;
        let accounts = match cursor {
            // The user can have hidden an account since the last page.
            Some(cursor) => {
                let mut accounts = limiter
                    .server_searches
                    .find(cursor, query, account_id)?
                    .accounts;
                accounts.retain(|(account_id, _)| scope.account(*account_id).is_some());
                accounts
            }
            None => scope
                .accounts
                .iter()
                .filter(|account| account_id.is_none_or(|account_id| account.id == account_id))
                .map(|account| (account.id, AccountProgress::default()))
                .collect(),
        };
        if !limiter.allow_server_search(Instant::now()) {
            return Err(Failure::Failed(format!(
                "Agents can search the mail servers {SEARCHES_PER_MINUTE} times a minute. Wait a \
                 minute, then try again."
            )));
        }
        accounts
    };

    let readable = scope.readable();
    let sync = SyncReport::read(core, scope, account_id, None, &readable).await?;
    let page = core
        .agent_search_servers(query, accounts, readable, limit)
        .await?;
    let next_cursor = match page.next {
        Some(accounts) => limiter.lock().ok().map(|mut limiter| {
            limiter.server_searches.keep(ServerSearch {
                query: query.to_owned(),
                account_id,
                accounts,
            })
        }),
        None => None,
    };

    // The server has the older mail too, so nothing is said of that.
    let mut answer = message_list(&page.messages, None, &sync, false, account_id, None);
    if let Some(cursor) = &next_cursor {
        answer.text.push_str(&format!(
            "\n\nThere can be more. Pass cursor {cursor} with the same query for the next ones."
        ));
    }
    if !page.problems.is_empty() {
        answer.text.push('\n');
    }
    let mut problems = Vec::new();
    for (account_id, problem) in page.problems {
        let (reason, words) = describe(problem);
        answer.text.push_str(&format!(
            "\nThe server of account {account_id} was not fully searched. {words}"
        ));
        problems.push(json!({ "account_id": account_id, "reason": reason }));
    }
    answer.structured["next_cursor"] = json!(next_cursor);
    answer.structured["not_fully_searched"] = json!(problems);
    Ok(answer)
}

/// A problem as data and in words.
fn describe(problem: ServerSearchProblem) -> (&'static str, &'static str) {
    match problem {
        ServerSearchProblem::NotSearchable => (
            "not_searchable",
            "Flectar Mail can't search this type of account on a server.",
        ),
        ServerSearchProblem::SignIn => (
            "sign_in_needed",
            "The user must sign in again in Flectar Mail.",
        ),
        ServerSearchProblem::ServerWait => {
            ("server_wait", "The mail server asked Flectar Mail to wait.")
        }
        ServerSearchProblem::Offline => ("offline", "The account is not connected."),
        ServerSearchProblem::NoAnswer => ("no_answer", "The server did not answer in time."),
        ServerSearchProblem::Failed => ("failed", "The search failed."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(query: &str) -> ServerSearch {
        ServerSearch {
            query: query.into(),
            account_id: None,
            accounts: vec![(1, AccountProgress::default())],
        }
    }

    #[test]
    fn a_cursor_names_only_its_own_search() {
        let mut searches = ServerSearches::default();
        let plans = searches.keep(search("plans"));
        let found = searches.find(&plans, "plans", None).ok();
        assert_eq!(found, Some(search("plans")));
        assert!(searches.find(&plans, "plans", None).is_ok(), "asked again");
        for (cursor, query, account_id) in [
            (plans.as_str(), "report", None),
            (&plans, "plans", Some(1)),
            (&plans[1..], "plans", None),
            ("", "plans", None),
            ("1.2.0", "plans", None),
        ] {
            assert!(
                searches.find(cursor, query, account_id).is_err(),
                "{cursor}"
            );
        }
        // Old searches go, so they can't fill the memory.
        for _ in 0..MAX_KEPT {
            searches.keep(search("report"));
        }
        assert_eq!(searches.kept.len(), MAX_KEPT);
        assert!(searches.find(&plans, "plans", None).is_err());
    }
}
