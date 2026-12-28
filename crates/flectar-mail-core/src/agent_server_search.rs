//! The search of the mail servers for AI agents (flectar/mail#1702). A server
//! searches all the mail of an account, and an agent may read only some of
//! its folders. So this leaves out what the agent may not read. An answer can
//! then have fewer messages than asked for, or none, and still go on. It never
//! says why.

use crate::Core;
use crate::db::repo::{self, folders::Folder};
use crate::error::Result;
use crate::models::{MessageSummary, ServerSearchCursor, ServerSearchPage, roles};
use crate::search::{Expr, Filter};
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;

/// The most messages of one account in one answer.
pub const MAX_PER_ACCOUNT: usize = 25;
/// How many messages to ask a server for at a time. One more than an answer
/// has, so that the answer knows if there are more.
const SERVER_PAGE: usize = MAX_PER_ACCOUNT + 1;
/// How many times one call asks a server for more, when the agent may not
/// read what the server found.
const SERVER_PAGES: usize = 5;
/// How long one call waits for the servers. An agent waits 60 seconds for an
/// answer.
const TIME_LIMIT: Duration = Duration::from_secs(45);

/// How far the search of one account came.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountProgress {
    /// Where the search of the server goes on. `None` at the start.
    cursor: Option<ServerSearchCursor>,
    /// The server has no more.
    ended: bool,
    /// What the server found and no answer had yet, newest first.
    waiting: Vec<i64>,
    /// All that the server found for the agent until now, so that no answer
    /// has a message that an earlier one had. A message keeps its id here when
    /// it goes to another folder.
    seen: HashSet<i64>,
    /// The folders that the agent could not read when the search started.
    hidden: Vec<i64>,
}

impl AccountProgress {
    /// This search, for an agent that may not read the folders `hidden`. When
    /// that changed, it starts again without what the answers had: what waits
    /// was not compared with the folders that are hidden now.
    fn with_hidden(mut self, hidden: Vec<i64>) -> Self {
        if self.hidden == hidden {
            return self;
        }
        for id in &self.waiting {
            self.seen.remove(id);
        }
        Self {
            seen: self.seen,
            hidden,
            ..Self::default()
        }
    }
}

/// Why the server of an account was not searched, or not to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSearchProblem {
    /// The account has no server that can be searched.
    NotSearchable,
    /// The user must sign in again.
    SignIn,
    /// The server asked the app to wait.
    ServerWait,
    /// The account is not connected.
    Offline,
    /// The server did not answer in time.
    NoAnswer,
    Failed,
}

/// One answer of a search of the servers.
#[derive(Debug, Default)]
pub struct AgentServerPage {
    /// Newest first.
    pub messages: Vec<MessageSummary>,
    /// Where the next page goes on, when there can be more.
    pub next: Option<Vec<(i64, AccountProgress)>>,
    pub problems: Vec<(i64, ServerSearchProblem)>,
}

/// What one page of a server had for the agent.
enum Asked {
    Found {
        messages: Vec<MessageSummary>,
        next: Option<ServerSearchCursor>,
    },
    Problem(ServerSearchProblem),
}

/// What one call got from one account.
struct Gathered {
    messages: Vec<MessageSummary>,
    progress: AccountProgress,
    problem: Option<ServerSearchProblem>,
}

impl Gathered {
    /// Whether the next page can have more of this account. A search that
    /// failed before it found anything can only start again.
    fn has_more(&self) -> bool {
        !self.progress.waiting.is_empty()
            || !self.progress.ended && (self.problem.is_none() || self.progress.cursor.is_some())
    }

    /// Whether the next page asks this account again.
    fn goes_on(&self) -> bool {
        !self.progress.waiting.is_empty() || !self.progress.ended
    }
}

impl Core {
    /// Searches the servers of `accounts` for `query`, for an agent that may
    /// read the folders `readable`: up to `limit` messages each. The messages
    /// that the servers find are kept here, as for a search of the user, and
    /// the answer has only those that the agent may read.
    pub async fn agent_search_servers(
        &self,
        query: &str,
        accounts: Vec<(i64, AccountProgress)>,
        readable: Vec<i64>,
        limit: usize,
    ) -> Result<AgentServerPage> {
        let limit = limit.clamp(1, MAX_PER_ACCOUNT);
        let deadline = Instant::now() + TIME_LIMIT;
        let states = self.db.read(|conn| repo::accounts::list(conn)).await?;
        let searches = accounts.into_iter().map(|(account_id, progress)| {
            let readable = &readable;
            let sync_state = states
                .iter()
                .find(|account| account.id == account_id)
                .map(|account| account.sync_state.as_str());
            async move {
                let gathered = self
                    .agent_search_account(
                        query, account_id, sync_state, progress, readable, limit, deadline,
                    )
                    .await?;
                Ok::<_, crate::error::CoreError>((account_id, gathered))
            }
        });
        let gathered = futures::future::try_join_all(searches).await?;

        let mut page = AgentServerPage::default();
        let more = gathered.iter().any(|(_, account)| account.has_more());
        let mut next = Vec::new();
        for (account_id, account) in gathered {
            if let Some(problem) = account.problem {
                page.problems.push((account_id, problem));
            }
            if account.goes_on() {
                next.push((account_id, account.progress));
            }
            page.messages.extend(account.messages);
        }
        page.next = more.then_some(next);
        page.messages
            .sort_by_key(|message| std::cmp::Reverse((message.date, message.id)));
        Ok(page)
    }

    #[allow(clippy::too_many_arguments)]
    async fn agent_search_account(
        &self,
        query: &str,
        account_id: i64,
        sync_state: Option<&str>,
        progress: AccountProgress,
        readable: &[i64],
        limit: usize,
        deadline: Instant,
    ) -> Result<Gathered> {
        // The folders can change between two pages, so this reads them again.
        let folders = &self
            .db
            .read(move |conn| repo::folders::list(conn, Some(account_id)))
            .await?;
        let hidden = folders
            .iter()
            .map(|folder| folder.id)
            .filter(|id| !readable.contains(id))
            .collect();
        let progress = progress.with_hidden(hidden);
        let waiting = self
            .agent_found_messages(query, progress.waiting.clone(), readable)
            .await?;
        // The server would refuse, and more calls can make it worse.
        let refused = match sync_state {
            Some("needs_reauth") => Some(ServerSearchProblem::SignIn),
            Some("throttled") => Some(ServerSearchProblem::ServerWait),
            _ => None,
        };
        gather(progress, waiting, limit, deadline, |cursor| async move {
            match refused {
                Some(problem) => Ok(Asked::Problem(problem)),
                None => {
                    self.agent_ask_server(query, account_id, cursor, folders, readable)
                        .await
                }
            }
        })
        .await
    }

    /// One page of the server of the account, with only the messages that the
    /// agent may read.
    async fn agent_ask_server(
        &self,
        query: &str,
        account_id: i64,
        mut cursor: ServerSearchCursor,
        folders: &[Folder],
        readable: &[i64],
    ) -> Result<Asked> {
        let hidden = folders
            .iter()
            .filter(|folder| !readable.contains(&folder.id))
            .collect::<Vec<_>>();
        // A new account has no folders until its first check lists them.
        if !folders.is_empty() && hidden.len() == folders.len() {
            return Ok(Asked::Found {
                messages: Vec::new(),
                next: None,
            });
        }
        let hidden_roles = hidden
            .iter()
            .filter_map(|folder| folder.role.as_deref())
            .collect::<Vec<_>>();
        let Some(tree) = agent_tree(query, &hidden_roles) else {
            return Ok(Asked::Found {
                messages: Vec::new(),
                next: None,
            });
        };
        // The IMAP search looks there only for copies of what it finds, and
        // Microsoft Graph's leaves out what is there.
        cursor.left_out = hidden.iter().map(|folder| folder.id).collect();

        let page: ServerSearchPage = self
            .search_server_for(
                tree,
                vec![account_id],
                vec![(account_id, cursor)],
                SERVER_PAGE,
            )
            .await?;
        if page.unsearchable.contains(&account_id) {
            return Ok(Asked::Problem(ServerSearchProblem::NotSearchable));
        }
        if !page.failed.is_empty() {
            return Ok(Asked::Problem(
                self.server_search_problem(account_id).await?,
            ));
        }
        let found = page.messages.iter().map(|message| message.id).collect();
        Ok(Asked::Found {
            messages: self.agent_found_messages(query, found, readable).await?,
            next: page.cursors.into_iter().next().map(|(_, cursor)| cursor),
        })
    }

    /// Why the search of the account failed. The words of the error can come
    /// from the server, so they are not for agents.
    async fn server_search_problem(&self, account_id: i64) -> Result<ServerSearchProblem> {
        if !self.handles.read().await.contains_key(&account_id) {
            return Ok(ServerSearchProblem::Offline);
        }
        let account = self
            .db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?;
        Ok(
            match account.as_ref().map(|account| account.sync_state.as_str()) {
                Some("needs_reauth") => ServerSearchProblem::SignIn,
                Some("throttled") => ServerSearchProblem::ServerWait,
                Some("offline") => ServerSearchProblem::Offline,
                _ => ServerSearchProblem::Failed,
            },
        )
    }

    /// The messages among `message_ids`, which a server found for `query`,
    /// that an agent may read when it may read the folders `readable`, newest
    /// first. The rules are those of [`Self::search_messages_in_folders`].
    async fn agent_found_messages(
        &self,
        query: &str,
        message_ids: Vec<i64>,
        readable: &[i64],
    ) -> Result<Vec<MessageSummary>> {
        let mut parsed = crate::search::parse(query);
        parsed.found = message_ids;
        parsed.folder_ids = Some(readable.to_vec());
        parsed.agent_readable = Some(readable.to_vec());
        self.db
            .read(move |conn| repo::search::found_page(conn, &parsed))
            .await
    }
}

/// What to ask a server for `query`, when the agent may not read the folders
/// with `hidden_roles`. As in `search_messages_in_folders`, a query that names
/// no folder looks in each folder that the agent may read, also in Trash and
/// Spam. `None` when the query has nothing to search for.
fn agent_tree(query: &str, hidden_roles: &[&str]) -> Option<Expr> {
    let tree = crate::search::parse(query).tree?;
    let mut parts = Vec::new();
    if !tree.names_folder() {
        parts.push(Expr::Filter(Filter::Anywhere));
    }
    // Not the archive, which is no folder on Gmail. What a server still finds
    // in a hidden folder is left out later.
    for role in [
        roles::INBOX,
        roles::SENT,
        roles::DRAFTS,
        roles::TRASH,
        roles::SPAM,
    ] {
        if hidden_roles.contains(&role) {
            parts.push(Expr::Not(Box::new(Expr::Filter(Filter::In(role)))));
        }
    }
    match tree {
        Expr::And(all) => parts.extend(all),
        other => parts.push(other),
    }
    Some(Expr::And(parts))
}

/// Up to `limit` messages: those that wait, then those that `ask` gets from
/// the server. It asks until it knows that there are more than `limit`, or
/// that the server has no more, so that the answer does not become shorter
/// because of mail that the agent may not read. No message comes twice, also
/// when the agent moved or read the results of the last answer.
async fn gather<Answer>(
    mut progress: AccountProgress,
    mut found: Vec<MessageSummary>,
    limit: usize,
    deadline: Instant,
    ask: impl Fn(ServerSearchCursor) -> Answer,
) -> Result<Gathered>
where
    Answer: Future<Output = Result<Asked>>,
{
    let mut problem = None;
    for asked_before in 0..SERVER_PAGES {
        if progress.ended || found.len() > limit {
            break;
        }
        let mut cursor = progress.cursor.clone().unwrap_or_default();
        // JMAP goes on past a number of results. Since the last answer, those
        // the agent got can have left the results, which moves the others up.
        if asked_before == 0 && cursor.page_token.is_none() {
            cursor.position = cursor.position.saturating_sub(progress.seen.len() as u64);
        }
        let Ok(asked) = tokio::time::timeout_at(deadline, ask(cursor)).await else {
            problem = Some(ServerSearchProblem::NoAnswer);
            break;
        };
        match asked? {
            Asked::Found { messages, next } => {
                let new = messages
                    .into_iter()
                    .filter(|message| progress.seen.insert(message.id));
                found.extend(new);
                progress.ended = next.is_none();
                progress.cursor = next;
            }
            Asked::Problem(reason) => {
                progress.ended = reason == ServerSearchProblem::NotSearchable;
                problem = Some(reason);
                break;
            }
        }
    }
    // A later page of a server can have mail that is newer than some of an
    // earlier one, such as an old match that was here already.
    found.sort_by_key(|message| std::cmp::Reverse((message.date, message.id)));
    let later = found.split_off(found.len().min(limit));
    progress.waiting = later.iter().map(|message| message.id).collect();
    Ok(Gathered {
        messages: found,
        progress,
        problem,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    async fn core(directory: &std::path::Path) -> Core {
        Core::start_mail_ui(crate::config::Paths::for_tests(directory))
            .await
            .unwrap()
    }

    /// Stores a message for each folder of account 1, newest first.
    async fn messages_in(core: &Core, folders: Vec<i64>) -> Vec<MessageSummary> {
        core.db
            .write(move |conn| {
                let mut ids = Vec::new();
                for (index, folder) in folders.iter().enumerate() {
                    let (_, id) = testutil::seed_message(conn, "ana@example.com", "Plans", false);
                    conn.execute(
                        "UPDATE messages SET folder_id = ?2, date = ?3 WHERE id = ?1",
                        rusqlite::params![id, folder, 100_000 - index as i64],
                    )?;
                    ids.push(id);
                }
                repo::search::found_messages(conn, &ids)
            })
            .await
            .unwrap()
    }

    fn ids(messages: &[MessageSummary]) -> Vec<i64> {
        messages.iter().map(|message| message.id).collect()
    }

    fn at(position: u64) -> ServerSearchCursor {
        ServerSearchCursor {
            position,
            ..ServerSearchCursor::default()
        }
    }

    /// Gathers from a server that gives `pages` one after the other, and says
    /// where each page was asked for.
    async fn gathered(
        progress: AccountProgress,
        waiting: &[MessageSummary],
        limit: usize,
        pages: Vec<Asked>,
    ) -> (Gathered, Vec<u64>) {
        let pages = RefCell::new(VecDeque::from(pages));
        let asked = RefCell::new(Vec::new());
        let gathered = gather(
            progress,
            waiting.to_vec(),
            limit,
            Instant::now() + TIME_LIMIT,
            |cursor| {
                asked.borrow_mut().push(cursor.position);
                let page = pages.borrow_mut().pop_front().expect("one page too many");
                async move { Ok(page) }
            },
        )
        .await
        .unwrap();
        (gathered, asked.into_inner())
    }

    fn page(messages: &[MessageSummary], next: Option<u64>) -> Asked {
        Asked::Found {
            messages: messages.to_vec(),
            next: next.map(at),
        }
    }

    #[tokio::test]
    async fn a_page_without_readable_mail_does_not_show() {
        let directory = tempfile::tempdir().unwrap();
        let core = core(directory.path()).await;
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let mail = messages_in(&core, vec![1; 5]).await;

        // All of the first page is hidden, and most of the second.
        let (first, asked) = gathered(
            AccountProgress::default(),
            &[],
            2,
            vec![
                page(&[], Some(26)),
                page(&mail[..1], Some(52)),
                page(&mail[1..4], Some(78)),
            ],
        )
        .await;
        assert_eq!(asked, [0, 26, 52]);
        assert_eq!(ids(&first.messages), ids(&mail[..2]));
        assert_eq!(first.problem, None);
        assert!(first.has_more());
        assert_eq!(first.progress.waiting, ids(&mail[2..4]));

        // The next answer starts with what waits, and goes on after it. The
        // four that the server found can have left its results.
        let (second, asked) = gathered(
            first.progress,
            &mail[2..4],
            2,
            vec![page(&[], Some(104)), page(&[], None)],
        )
        .await;
        assert_eq!(asked, [74, 104]);
        assert_eq!(ids(&second.messages), ids(&mail[2..4]));
        // The rest was hidden, so nothing tells of a next page.
        assert!(!second.has_more() && !second.goes_on());

        // A search with only hidden mail is as one that finds nothing.
        for pages in [
            vec![page(&[], None)],
            vec![page(&[], Some(26)), page(&[], None)],
        ] {
            let (nothing, _) = gathered(AccountProgress::default(), &[], 2, pages).await;
            assert!(nothing.messages.is_empty() && !nothing.has_more());
            assert_eq!(nothing.problem, None);
        }
    }

    #[tokio::test]
    async fn the_newest_mail_comes_first_whichever_page_of_the_server_had_it() {
        let directory = tempfile::tempdir().unwrap();
        let core = core(directory.path()).await;
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let mail = messages_in(&core, vec![1; 4]).await;
        // The first page passed an old match that was here already.
        let pages = vec![page(&mail[3..], Some(1)), page(&mail[..3], None)];
        let (gathered, _) = gathered(AccountProgress::default(), &[], 2, pages).await;
        assert_eq!(ids(&gathered.messages), ids(&mail[..2]));
        assert_eq!(gathered.progress.waiting, ids(&mail[2..]));
    }

    /// Results can leave a search between two answers, as when the agent reads
    /// them, and come back, as when it moves them. New mail can come too.
    #[tokio::test]
    async fn each_result_comes_once_when_the_results_change() {
        let directory = tempfile::tempdir().unwrap();
        let core = core(directory.path()).await;
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let mail = messages_in(&core, vec![1; 7]).await;
        let mut progress = AccountProgress::default();
        // What the server matches when each answer is asked for, and what the
        // answer has. The server gives three at a time, and counts them.
        for (matches, answer) in [
            (vec![1, 2, 3, 4, 5, 6], vec![1, 2]),
            (vec![0, 3, 4, 5, 6], vec![0, 3]),
            (vec![1, 4, 5, 6], vec![4, 5]),
            (vec![1, 2, 6], vec![6]),
        ] {
            let matches = matches.into_iter().map(|index: usize| mail[index].clone());
            let matches = matches.collect::<Vec<_>>();
            let waiting = mail.iter().filter(|m| progress.waiting.contains(&m.id));
            let waiting = waiting.cloned().collect();
            let deadline = Instant::now() + TIME_LIMIT;
            let gathered = gather(progress, waiting, 2, deadline, |cursor| {
                let rest = matches.iter().skip(cursor.position as usize);
                let found = rest.take(3).cloned().collect::<Vec<_>>();
                let next = (found.len() == 3).then_some(cursor.position + 3);
                async move { Ok(page(&found, next)) }
            })
            .await
            .unwrap();
            let expected = answer.into_iter().map(|index: usize| mail[index].id);
            assert_eq!(ids(&gathered.messages), expected.collect::<Vec<_>>());
            progress = gathered.progress;
        }
        assert!(progress.ended && progress.waiting.is_empty());
    }

    #[tokio::test]
    async fn one_call_asks_a_server_a_limited_number_of_times() {
        let pages = (1..=SERVER_PAGES as u64)
            .map(|index| page(&[], Some(index)))
            .collect();
        let (gathered, asked) = gathered(AccountProgress::default(), &[], 5, pages).await;
        assert_eq!(asked.len(), SERVER_PAGES);
        assert!(gathered.has_more());
        assert_eq!(gathered.progress.cursor, Some(at(SERVER_PAGES as u64)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_does_not_answer_ends_the_call() {
        let started = Instant::now();
        let gathered = gather(
            AccountProgress::default(),
            Vec::new(),
            5,
            started + TIME_LIMIT,
            |_| std::future::pending(),
        )
        .await
        .unwrap();
        assert_eq!(started.elapsed(), TIME_LIMIT);
        assert_eq!(gathered.problem, Some(ServerSearchProblem::NoAnswer));
        // The search did not start, so there is no page to go on from.
        assert!(!gathered.has_more());
        assert!(gathered.goes_on());
    }

    #[tokio::test]
    async fn a_search_that_fails_later_goes_on_from_where_it_was() {
        let progress = AccountProgress {
            cursor: Some(at(26)),
            ..AccountProgress::default()
        };
        let failed = vec![Asked::Problem(ServerSearchProblem::Failed)];
        let (gathered, _) = gathered(progress.clone(), &[], 5, failed).await;
        assert_eq!(gathered.problem, Some(ServerSearchProblem::Failed));
        assert!(gathered.has_more());
        assert_eq!(gathered.progress, progress);
    }

    #[test]
    fn hidden_folders_stay_out_of_what_a_server_is_asked() {
        let gmail = |query: &str, hidden: &[&str]| {
            crate::search::server::gmail(&agent_tree(query, hidden).unwrap())
        };
        assert_eq!(
            gmail("invoice from:ana", &[roles::TRASH, roles::SPAM]),
            "in:anywhere -in:trash -in:spam invoice from:ana"
        );
        // As in search_messages, Trash that agents can read is searched too.
        assert_eq!(
            gmail("invoice", &[roles::SPAM]),
            "in:anywhere -in:spam invoice"
        );
        // A query keeps to the folder it names.
        assert_eq!(
            gmail("in:sent plan", &[roles::TRASH]),
            "-in:trash in:sent plan"
        );
        assert_eq!(
            gmail("in:trash plan", &[roles::TRASH]),
            "-in:trash in:trash plan"
        );
        // The words of the query can't join the parts before them.
        assert_eq!(
            gmail("OR plan OR report", &[roles::SPAM]),
            "in:anywhere -in:spam (plan OR report)"
        );
        // Gmail has no archive folder to leave out.
        assert_eq!(gmail("plan", &[roles::ARCHIVE]), "in:anywhere plan");
        assert_eq!(agent_tree("  ", &[roles::TRASH]), None);
    }

    /// What a server found follows the rules of a search on this device.
    #[tokio::test]
    async fn agents_get_only_the_found_mail_that_they_can_read() {
        let directory = tempfile::tempdir().unwrap();
        let core = core(directory.path()).await;
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                conn.execute_batch(
                    "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail';
                     INSERT INTO folders (id, account_id, path, role) VALUES
                        (2, 1, 'Private', NULL), (3, 1, 'All Mail', 'all'),
                        (4, 1, 'Trash', 'trash'), (5, 1, 'Drafts', 'drafts');",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let mail = messages_in(&core, vec![1, 1, 4, 5, 2]).await;
        let [inbox, labeled, trash, draft, private] = ids(&mail)[..] else {
            panic!("five messages");
        };
        core.db
            .write(move |conn| {
                for id in [inbox, labeled, trash, draft, private] {
                    conn.execute(
                        "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 3)",
                        [id],
                    )?;
                }
                conn.execute(
                    "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 2)",
                    [labeled],
                )?;
                conn.execute("UPDATE messages SET is_read = 1 WHERE id = ?1", [draft])?;
                Ok(())
            })
            .await
            .unwrap();
        let found = async |query: &str, readable: &[i64]| {
            let all = vec![private, draft, trash, labeled, inbox];
            ids(&core
                .agent_found_messages(query, all, readable)
                .await
                .unwrap())
        };
        // No word of the query is in the copies here: the server matched it.
        assert_eq!(found("invoice", &[1, 3, 5]).await, [inbox, draft]);
        assert_eq!(found("invoice", &[1, 3, 4, 5]).await, [inbox, trash, draft]);
        assert_eq!(
            found("invoice", &[1, 2, 3, 4, 5]).await,
            [inbox, labeled, trash, draft, private]
        );
        assert_eq!(found("is:unread invoice", &[1, 3, 5]).await, [inbox]);
        assert!(found("in:trash invoice", &[1, 3, 5]).await.is_empty());
        assert!(found("invoice", &[]).await.is_empty());
        // Other mail that matches is no result of the server.
        let none = core
            .agent_found_messages("Plans", Vec::new(), &[1, 3])
            .await;
        assert!(none.unwrap().is_empty());
    }

    #[tokio::test]
    async fn accounts_that_were_not_searched_tell_why() {
        let directory = tempfile::tempdir().unwrap();
        let core = core(directory.path()).await;
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                for (id, protocol, state) in [
                    (2, "pop3", "idle"),
                    (3, "imap", "needs_reauth"),
                    (4, "imap", "throttled"),
                ] {
                    conn.execute(
                        "INSERT INTO accounts (id, email, provider, auth_kind, username,
                            incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                            mail_protocol, settings_json, sync_state)
                         SELECT ?1, ?1 || '@example.com', provider, auth_kind, username,
                            incoming_host, incoming_port, smtp_host, smtp_port, created_at, ?2,
                            settings_json, ?3 FROM accounts WHERE id = 1",
                        rusqlite::params![id, protocol, state],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let accounts = (1..=4).map(|id| (id, AccountProgress::default())).collect();
        let page = core
            .agent_search_servers("invoice", accounts, vec![1], 5)
            .await
            .unwrap();
        assert!(page.messages.is_empty());
        assert_eq!(page.next, None);
        assert_eq!(
            page.problems,
            [
                (1, ServerSearchProblem::Offline),
                (2, ServerSearchProblem::NotSearchable),
                (3, ServerSearchProblem::SignIn),
                (4, ServerSearchProblem::ServerWait),
            ]
        );
        // With no folder that the agent can read, there is nothing to ask for.
        let unread = vec![(1, AccountProgress::default())];
        let page = core
            .agent_search_servers("invoice", unread, Vec::new(), 5)
            .await
            .unwrap();
        assert!(page.problems.is_empty() && page.next.is_none());
        // The mail list of the user keeps only the searches of the user.
        assert!(core.server_found.lock().unwrap().is_empty());
    }
}
