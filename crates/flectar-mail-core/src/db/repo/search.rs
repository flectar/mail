use crate::error::Result;
use crate::models::{
    MessageCursor, MessagePage, MessageSearchCursor, MessageSearchPage, MessageSummary,
    SearchCursor, SearchPage, ThreadSummary, roles,
};
use crate::search::{Expr, Filter, ParsedQuery};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

/// What the search index holds of each message: its subject, who it is from
/// and to, and its text, or its snippet while it has no text, with the text
/// of the messages inside its files. `search_text` cuts up what has no spaces
/// between words ([`crate::search::unspaced`]).
macro_rules! search_texts {
    () => {
        "SELECT m.id,
                search_text(m.subject),
                search_text(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')),
                search_text(m.to_json || ' ' || m.cc_json),
                search_text(CASE
                  WHEN b.text_body IS NULL
                    OR TRIM(b.text_body, char(9) || char(10) || char(11) || char(12) || char(13) || char(32)) = ''
                  THEN COALESCE(m.snippet, '')
                  ELSE b.text_body
                END
                -- The messages inside its Outlook message files (#257).
                || COALESCE((SELECT char(10) || group_concat(am.text, char(10))
                             FROM attachments a
                             JOIN attachment_messages am ON am.attachment_id = a.id
                             WHERE a.message_id = m.id AND a.unpacked = 1), ''))
         FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id"
    };
}

/// Indexes the messages numbered above `?1`, up to `?2`. A store that is
/// rebuilt makes its index anew with this ([`crate::db::repair`]).
pub(crate) const INDEX_MESSAGES_UP_TO: &str = concat!(
    "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body) ",
    search_texts!(),
    " WHERE m.id > ?1 AND m.id <= ?2"
);

/// What the file library's search holds of each attachment, as its triggers
/// have it.
macro_rules! file_rows {
    () => {
        "INSERT INTO attachment_files_fts(rowid, filename, media_type, sender, subject)
         SELECT a.id, search_text(a.filename), a.mime_type,
                search_text(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')),
                search_text(m.subject)
         FROM attachments a JOIN messages m ON m.id = a.message_id"
    };
}

/// Every row of it, for a store that is rebuilt.
pub(crate) const FILE_ROWS: &str = file_rows!();

/// Whether message `id`, a file of it or the text of one has text that
/// `search_text` cuts up, and how much text that is.
pub(crate) fn indexed_another_way(conn: &Connection, id: i64) -> Result<(bool, i64)> {
    // Whatever of it is cut up, it is indexed again whole.
    Ok(conn
        .prepare_cached(
            "WITH parts(text) AS (
               SELECT COALESCE(subject,'') || ' ' || COALESCE(from_name,'') || ' '
                      || COALESCE(from_addr,'') || ' ' || to_json || ' ' || cc_json || ' ' || COALESCE(snippet,'')
               FROM messages WHERE id = ?1
               UNION ALL
               SELECT text_body FROM message_bodies WHERE message_id = ?1
               UNION ALL
               SELECT am.text FROM attachments a
               JOIN attachment_messages am ON am.attachment_id = a.id WHERE a.message_id = ?1
               UNION ALL
               SELECT filename FROM attachments WHERE message_id = ?1
               UNION ALL
               SELECT content FROM attachment_text_fts
               WHERE rowid IN (SELECT id FROM attachments WHERE message_id = ?1))
             SELECT COALESCE(MAX(search_text(text) IS NOT text), 0),
                    COALESCE(SUM(LENGTH(text)), 0)
             FROM parts",
        )?
        .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))?)
}

/// Index (or re-index) the names of message `message_id`'s files, and what
/// the index has of their text. That stays as it is when it was cut up.
pub(crate) fn index_files(conn: &Connection, message_id: i64) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM attachment_files_fts
         WHERE rowid IN (SELECT id FROM attachments WHERE message_id = ?1)",
    )?
    .execute([message_id])?;
    conn.prepare_cached(concat!(file_rows!(), " WHERE a.message_id = ?1"))?
        .execute([message_id])?;
    conn.prepare_cached(
        "UPDATE attachment_text_fts SET content = search_text(content)
         WHERE rowid IN (SELECT id FROM attachments WHERE message_id = ?1)
           AND search_text(content) IS NOT content",
    )?
    .execute([message_id])?;
    Ok(())
}

/// Index (or re-index) a message into the contentless FTS table.
pub fn index_message(conn: &Connection, message_id: i64) -> Result<()> {
    index_messages(conn, vec![message_id])
}

/// Index (or re-index) the messages a transaction stored, once it has stored
/// them all.
pub(crate) fn index_messages(conn: &Connection, mut message_ids: Vec<i64>) -> Result<()> {
    // FTS5 collects what it is given and writes it out as one piece of the
    // index, which it merges with others later. But it writes out what it has
    // when a message has a lower number than the one before, and at every
    // savepoint (`fts5SavepointMethod`). Any statement that can write several
    // rows opens one, INSERT ... SELECT too. So the row is read first, and
    // nothing else is written between two messages.
    message_ids.sort_unstable();
    message_ids.dedup();
    // Migration 013 enables contentless-delete mode, so this removes all old
    // terms without needing to reproduce the values that were indexed before
    // the message changed.
    let mut remove = conn.prepare_cached("DELETE FROM messages_fts WHERE rowid = ?1")?;
    let mut read = conn.prepare_cached(concat!(search_texts!(), " WHERE m.id = ?1"))?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for message_id in message_ids {
        remove.execute([message_id])?;
        let texts = read
            .query_row([message_id], |row| {
                let text = |column| row.get::<_, rusqlite::types::Value>(column);
                Ok([text(1)?, text(2)?, text(3)?, text(4)?])
            })
            .optional()?;
        if let Some([subject, from, to, body]) = texts {
            insert.execute(params![message_id, subject, from, to, body])?;
        }
    }
    Ok(())
}

/// Exclusions count as matchers for the default Trash/Spam restriction,
/// even when there are no positive terms. An account scope alone doesn't.
fn has_matcher(q: &ParsedQuery) -> bool {
    !q.fts.is_empty()
        || !q.fts_not.is_empty()
        || q.filters.iter().any(|filter| *filter != Filter::Anywhere)
        || q.expression.is_some()
}

/// Append the caller's account scope over the `m` alias. It narrows a search
/// but is not a matcher by itself, so callers add it after deciding whether
/// the query matches anything.
fn append_account_clauses(
    q: &ParsedQuery,
    where_clauses: &mut Vec<String>,
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) {
    if let Some(account_id) = q.account_id {
        bind.push(Box::new(account_id));
        where_clauses.push(format!("m.account_id = ?{}", bind.len()));
    }
    if let Some(account_ids) = &q.account_ids {
        where_clauses.push(account_set_clause("m.account_id", account_ids, bind));
    }
    if let Some(folder_ids) = &q.folder_ids {
        where_clauses.push(folder_set_clause(folder_ids, bind));
    }
    if let Some(readable) = &q.agent_readable {
        where_clauses.push(agent_readable_clause(readable, bind));
    }
}

/// Binds `ids` and returns their placeholders, separated by commas.
fn bound_ids(ids: &[i64], bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>) -> String {
    ids.iter()
        .map(|id| {
            bind.push(Box::new(*id));
            format!("?{}", bind.len())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether message `m` is in any of `folder_ids` as mail lists show it: its
/// folder, or for Gmail or JMAP any of its other folders/labels but DRAFT,
/// which a draft in Trash keeps. An empty set matches nothing.
pub(crate) fn folder_set_clause(
    folder_ids: &[i64],
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> String {
    if folder_ids.is_empty() {
        return "0".to_owned();
    }
    let placeholders = bound_ids(folder_ids, bind);
    format!(
        "(m.folder_id IN ({placeholders})
          OR (EXISTS (SELECT 1 FROM accounts ma
                      WHERE ma.id = m.account_id
                        AND (ma.provider = 'gmail' OR ma.mail_protocol = 'jmap'))
              AND EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                          WHERE mf.message_id = m.id AND mf.folder_id IN ({placeholders})
                            AND f.role IS NOT '{}')))",
        roles::DRAFTS
    )
}

/// Whether an AI agent that may read the folders `readable` may read message
/// `m`: the message is in a folder that decides it, and in none outside
/// `readable`, as `messages::agent_folder_ids` lists them. So a folder or
/// label hidden from agents, as Spam and Trash are until the user shows them,
/// wins over any other folder the message is in. An empty set matches
/// nothing.
pub(crate) fn agent_readable_clause(
    readable: &[i64],
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> String {
    if readable.is_empty() {
        return "0".to_owned();
    }
    let placeholders = bound_ids(readable, bind);
    let decides = super::messages::DECIDES_FOR_AGENTS;
    let own = format!("SELECT 1 FROM folders f WHERE f.id = m.folder_id AND {decides}");
    let other = format!(
        "SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
         WHERE mf.message_id = m.id AND {decides}"
    );
    format!(
        "(EXISTS ({own}) OR EXISTS ({other}))
         AND NOT EXISTS ({own} AND f.id NOT IN ({placeholders}))
         AND NOT EXISTS ({other} AND f.id NOT IN ({placeholders}))"
    )
}

/// `column IN (…)` for a set of accounts; an empty set matches nothing.
pub(crate) fn account_set_clause(
    column: &str,
    account_ids: &[i64],
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> String {
    if account_ids.is_empty() {
        return "0".to_owned();
    }
    let placeholders = bound_ids(account_ids, bind);
    format!("{column} IN ({placeholders})")
}

/// `text` with an accent that is a character of its own, as macOS writes the
/// names of files, put on its letter.
pub(in crate::db) fn composed(text: String) -> String {
    if text.is_ascii() {
        text
    } else {
        text.nfc().collect()
    }
}

/// A LIKE pattern, for use with `ESCAPE '\'`, that finds `text` anywhere,
/// with any `%` or `_` in it standing for itself.
fn containing(text: &str) -> String {
    let escaped = composed(text.to_owned())
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// Match the bound substring in one address field. Only the column
/// expression goes into the SQL. The search term stays in the binding.
fn address_contains(field: &str, n: usize) -> String {
    format!("search_lower({field}) LIKE ?{n} ESCAPE '\\'")
}

/// One operator's predicate over the `m` alias, binding its value. Placeholders
/// are `?n` keyed off the running `bind` length, so this composes with any
/// binds already pushed by the caller. `in:anywhere` keeps every message.
/// `read_too` as in [`ParsedQuery`].
fn filter_clause(
    filter: &Filter,
    read_too: bool,
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> String {
    match filter {
        Filter::From(from) => {
            bind.push(Box::new(containing(&from.to_lowercase())));
            let address = address_contains("COALESCE(m.from_addr,'')", bind.len());
            let name = address_contains("COALESCE(m.from_name,'')", bind.len());
            format!("({address} OR {name})")
        }
        Filter::To(to) => {
            bind.push(Box::new(containing(&to.to_lowercase())));
            address_contains("m.to_json", bind.len())
        }
        Filter::In(roles::ARCHIVE) => {
            format!("m.folder_id IN {}", super::folders::ARCHIVED)
        }
        Filter::In(role @ (roles::TRASH | roles::SPAM)) => in_away_folders(&[role]),
        Filter::In(role) => {
            bind.push(Box::new(*role));
            format!(
                "EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = ?{})",
                bind.len()
            )
        }
        Filter::Anywhere => "1".to_owned(),
        Filter::Unread if read_too => "1".to_owned(),
        Filter::Unread => "m.is_read = 0".to_owned(),
        Filter::Starred => "m.is_starred = 1".to_owned(),
        Filter::HasAttachment => "m.has_attachments = 1".to_owned(),
        Filter::Before(at) => {
            bind.push(Box::new(*at));
            format!("m.date < ?{}", bind.len())
        }
        Filter::After(at) => {
            bind.push(Box::new(*at));
            format!("m.date >= ?{}", bind.len())
        }
        // A message whose size isn't known matches neither.
        Filter::Larger(size) => {
            bind.push(Box::new(*size));
            format!("m.size >= ?{}", bind.len())
        }
        Filter::Smaller(size) => {
            bind.push(Box::new(*size));
            format!("m.size < ?{}", bind.len())
        }
        Filter::MessageId(id) => {
            bind.push(Box::new(id.clone()));
            format!("m.message_id = ?{}", bind.len())
        }
        Filter::Filename(name) => {
            bind.push(Box::new(containing(name)));
            format!(
                "CASE WHEN {staged}
                 THEN EXISTS (SELECT 1 FROM draft_attachments d WHERE d.draft_id = m.id
                              AND search_lower(d.filename) LIKE ?{name} ESCAPE '\\')
                 ELSE EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id
                              AND search_lower(a.filename) LIKE ?{name} ESCAPE '\\')
                 END",
                staged = super::shows_staged_files!("m"),
                name = bind.len()
            )
        }
    }
}

/// A boolean query's predicate over the `m` alias: words through the full-text
/// index, operators as in [`filter_clause`].
fn expression_clause(
    expression: &Expr,
    read_too: bool,
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> String {
    let join =
        |parts: &[Expr], connector: &str, bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>| {
            let parts = parts
                .iter()
                .map(|part| expression_clause(part, read_too, bind))
                .collect::<Vec<_>>();
            format!("({})", parts.join(connector))
        };
    match expression {
        Expr::Text(text) => {
            bind.push(Box::new(text.fts.clone()));
            format!(
                "m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?{})",
                bind.len()
            )
        }
        Expr::Filter(filter) => filter_clause(filter, read_too, bind),
        Expr::Not(inner) => format!("NOT {}", expression_clause(inner, read_too, bind)),
        Expr::And(parts) => join(parts, " AND ", bind),
        Expr::Or(parts) => join(parts, " OR ", bind),
    }
}

/// Append the query's operators, or its boolean expression, as predicates over
/// the `m` alias.
fn append_operator_clauses(
    q: &ParsedQuery,
    where_clauses: &mut Vec<String>,
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) {
    for filter in &q.filters {
        if *filter != Filter::Anywhere {
            let clause = filter_clause(filter, q.read_too, bind);
            where_clauses.push(clause);
        }
    }
    if let Some(expression) = &q.expression {
        let clause = expression_clause(expression, q.read_too, bind);
        where_clauses.push(clause);
    }
    if !q.names_folder() && has_matcher(q) && q.folder_ids.is_none() {
        // A folder scope names its folders, Trash and Spam only when meant.
        // No explicit `in:` scope: keep Trash and Spam out of results, the same
        // way the inbox and folder views do. Without this, a `from:`/keyword
        // search matches messages in every folder, so triaging a result (trash,
        // spam) leaves it matching the query and it reappears on the next
        // refetch. `in:trash` / `in:spam` / `in:anywhere` opt back in.
        // Gated on there being a real matcher so an empty query still returns
        // nothing (rather than every non-trash thread) via the caller's guard.
        where_clauses.push(outside_trash_and_spam());
    }
    // `exclude:`/`-term`: drop messages whose FTS content matches any excluded
    // term. Applied here (not in the FTS MATCH string) so it works uniformly
    // whether the message reached us via the lexical bm25 branch or the vector
    // branch, and even when there are no positive FTS terms to hang a `NOT` off.
    if !q.fts_not.is_empty() {
        bind.push(Box::new(q.fts_not.clone()));
        where_clauses.push(format!(
            "m.id NOT IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?{})",
            bind.len()
        ));
    }
}

/// Where a message has to match a chronological search: `matching`, the
/// query's own clauses, or for a message a server search found, the parts
/// this device can check without its body. Trash and Spam stay out unless
/// named. `None` when the query matches nothing.
fn match_clause(
    q: &ParsedQuery,
    matching: Vec<String>,
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> Option<String> {
    let matching = (!matching.is_empty()).then(|| format!("({})", matching.join(" AND ")));
    if q.found.is_empty() {
        return matching;
    }
    let ids = q
        .found
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // Ids come from our own database, so they're inlined rather than bound.
    let mut found = vec![format!("m.id IN ({ids})")];
    for filter in &q.filters {
        // What the server matched in text, attachments and file names needs
        // the body, but flags, folders, dates, sizes and Message-IDs are kept
        // here.
        if matches!(
            filter,
            Filter::Unread
                | Filter::Starred
                | Filter::In(_)
                | Filter::Before(_)
                | Filter::After(_)
                | Filter::Larger(_)
                | Filter::Smaller(_)
                | Filter::MessageId(_)
        ) {
            let clause = filter_clause(filter, q.read_too, bind);
            // Microsoft Graph tells no size, so the server's word counts
            // until the message is downloaded. Until then, a size here is
            // only the least it can be (see `fetch_body` in
            // `sync/exchange.rs`).
            found.push(match filter {
                Filter::Larger(_) | Filter::Smaller(_) => format!(
                    "(m.size IS NULL OR (m.ews_id IS NOT NULL AND m.body_state <> 'cached')
                      OR {clause})"
                ),
                _ => clause,
            });
        }
    }
    if !q.names_folder() && q.folder_ids.is_none() {
        found.push(outside_trash_and_spam());
    }
    let found = format!("({})", found.join(" AND "));
    Some(match matching {
        Some(matching) => format!("({matching} OR {found})"),
        None => found,
    })
}

fn outside_trash_and_spam() -> String {
    format!("NOT {}", in_away_folders(&[roles::TRASH, roles::SPAM]))
}

/// Whether message `m` is in Trash or Spam, as `away` names them, or in a
/// folder inside. Mail in no folder isn't, rather than NULL.
fn in_away_folders(away: &[&str]) -> String {
    format!(
        "COALESCE(m.folder_id IN ({}), 0)",
        super::folders::ids_with_role_sql(away)
    )
}

/// Lexical branch: thread ids ranked by bm25 + recency, capped at `cap`.
fn structured_thread_ids(conn: &Connection, q: &ParsedQuery, cap: i64) -> Result<Vec<i64>> {
    if cap <= 0 {
        return Ok(Vec::new());
    }

    let mut where_clauses: Vec<String> = Vec::new();
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    // bm25() may only be evaluated in a query directly over the FTS table, so
    // rank inside a subquery and join the results to messages. The ranked CTE must be MATERIALIZED:
    // if the planner flattens it into the outer join, bm25() loses its
    // full-text context and the query fails.
    let (cte, fts_join) = if q.fts.is_empty() {
        ("", "")
    } else {
        bind.push(Box::new(q.fts.clone()));
        (
            "WITH f AS MATERIALIZED (
                    SELECT rowid AS mid, bm25(messages_fts, 4.0, 2.0, 2.0, 1.0) AS fts_rank
                    FROM messages_fts WHERE messages_fts MATCH ?1
                    ORDER BY fts_rank LIMIT 2000)",
            "JOIN f ON f.mid = m.id",
        )
    };

    append_operator_clauses(q, &mut where_clauses, &mut bind);

    if where_clauses.is_empty() && q.fts.is_empty() {
        return Ok(Vec::new());
    }
    append_account_clauses(q, &mut where_clauses, &mut bind);

    let rank_expr = if q.fts.is_empty() {
        "0.0"
    } else {
        "f.fts_rank"
    };
    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!("AND {}", where_clauses.join(" AND "))
    };
    let sql = format!(
        "{cte}
             SELECT m.thread_id, MIN({rank_expr}) AS rank, MAX(m.date) AS d
             FROM messages m {fts_join}
             WHERE m.thread_id IS NOT NULL {where_sql}
             GROUP BY m.thread_id
             ORDER BY rank ASC, d DESC
             LIMIT {cap}"
    );

    // prepare_cached: the SQL text repeats across keystrokes (only binds
    // change), so skip re-planning on every call.
    let mut stmt = conn.prepare_cached(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    let mut rows = stmt.query(params_ref.as_slice())?;
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        if seen.insert(id) {
            ids.push(id);
            if ids.len() >= cap as usize {
                break;
            }
        }
    }
    Ok(ids)
}

/// Lexical branch at message granularity: message ids ranked by bm25 + recency
/// (or recency alone when operators-only), best first, capped. Mirrors
/// `structured_thread_ids` but returns individual messages so RAG/agentic
/// callers can retrieve and cite specific emails.
fn structured_message_ids(conn: &Connection, q: &ParsedQuery, cap: i64) -> Result<Vec<i64>> {
    let mut where_clauses: Vec<String> = Vec::new();
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    let (cte, fts_join) = if q.fts.is_empty() {
        ("", "")
    } else {
        bind.push(Box::new(q.fts.clone()));
        (
            "WITH f AS MATERIALIZED (
                SELECT rowid AS mid, bm25(messages_fts, 4.0, 2.0, 2.0, 1.0) AS fts_rank
                FROM messages_fts WHERE messages_fts MATCH ?1
                ORDER BY fts_rank LIMIT 2000)",
            "JOIN f ON f.mid = m.id",
        )
    };

    append_operator_clauses(q, &mut where_clauses, &mut bind);

    if where_clauses.is_empty() && q.fts.is_empty() {
        return Ok(Vec::new());
    }
    append_account_clauses(q, &mut where_clauses, &mut bind);

    let rank_expr = if q.fts.is_empty() {
        "0.0"
    } else {
        "f.fts_rank"
    };
    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!("AND {}", where_clauses.join(" AND "))
    };

    let sql = format!(
        "{cte}
         SELECT m.id
         FROM messages m {fts_join}
         WHERE m.thread_id IS NOT NULL {where_sql}
         ORDER BY {rank_expr} ASC, m.date DESC
         LIMIT {cap}"
    );

    let mut stmt = conn.prepare_cached(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    let ids = stmt
        .query_map(params_ref.as_slice(), |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

/// The subset of `ids` (input order preserved) whose messages satisfy the
/// query's operator filters. Used to constrain semantic vector hits by
/// from:/to:/is:/etc. before fusing.
fn allowed_message_ids(conn: &Connection, q: &ParsedQuery, ids: &[i64]) -> Result<Vec<i64>> {
    let allowed = allowed_message_threads(conn, q, ids)?;
    Ok(ids
        .iter()
        .copied()
        .filter(|id| allowed.contains_key(id))
        .collect())
}

/// Message-level hybrid retrieval for RAG / agentic tools: fuse operator-aware
/// lexical (bm25) ids with the operator-filtered semantic hits via RRF, best
/// first, capped at `limit`. `vec_hits` are (message_id, score) from the vector
/// index; pass an empty slice for lexical-only.
pub fn message_hits(
    conn: &Connection,
    q: &ParsedQuery,
    vec_hits: &[(i64, f32)],
    limit: i64,
) -> Result<Vec<i64>> {
    let lexical = structured_message_ids(conn, q, candidate_cap(limit) as i64)?;

    let sem_ids: Vec<i64> = vec_hits.iter().map(|(id, _)| *id).collect();
    let allowed: std::collections::HashSet<i64> = allowed_message_ids(conn, q, &sem_ids)?
        .into_iter()
        .collect();
    let semantic: Vec<i64> = sem_ids
        .into_iter()
        .filter(|id| allowed.contains(id))
        .collect();

    let lists: Vec<Vec<i64>> = [lexical, semantic]
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect();
    let fused = rrf(&lists);
    Ok(fused
        .into_iter()
        .take(limit.max(1) as usize)
        .map(|(id, _)| id)
        .collect())
}

/// How many candidate thread ids each branch feeds into fusion for a given
/// result `limit`.
pub fn candidate_cap(limit: i64) -> usize {
    (limit.max(1) as usize * 4).clamp(50, 400)
}

/// Lexical candidates for `hybrid`'s fusion: bm25-ranked thread ids, retrying
/// relaxed (OR) when the all-terms query finds nothing. Split out so callers
/// can run it concurrently with query embedding.
pub fn lexical_thread_ids(conn: &Connection, q: &ParsedQuery, cap: usize) -> Result<Vec<i64>> {
    let ids = structured_thread_ids(conn, q, cap as i64)?;
    if !ids.is_empty() || q.fts.is_empty() || q.fts_or == q.fts {
        return Ok(ids);
    }
    let mut relaxed = q.clone();
    relaxed.fts = q.fts_or.clone();
    structured_thread_ids(conn, &relaxed, cap as i64)
}

/// For a set of candidate message ids, return message_id -> thread_id for those
/// that satisfy the query's operator filters. Ids are trusted (from our own
/// vector index), so they are inlined rather than bound.
fn allowed_message_threads(
    conn: &Connection,
    q: &ParsedQuery,
    ids: &[i64],
) -> Result<HashMap<i64, i64>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut where_clauses: Vec<String> = Vec::new();
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    append_operator_clauses(q, &mut where_clauses, &mut bind);
    append_account_clauses(q, &mut where_clauses, &mut bind);

    let id_list = ids
        .iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!("AND {}", where_clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT m.id, m.thread_id FROM messages m
         WHERE m.thread_id IS NOT NULL AND m.id IN ({id_list}) {where_sql}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|b| b.as_ref()).collect();
    let mut map = HashMap::new();
    let rows = stmt.query_map(params_ref.as_slice(), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (mid, tid) = row?;
        map.insert(mid, tid);
    }
    Ok(map)
}

/// Semantic branch: fold message-level vector hits (already score-sorted) into
/// an operator-filtered, best-first, de-duplicated thread-id list.
fn vector_thread_ids(
    conn: &Connection,
    q: &ParsedQuery,
    vec_hits: &[(i64, f32)],
    cap: usize,
) -> Result<Vec<i64>> {
    if vec_hits.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = vec_hits.iter().map(|(id, _)| *id).collect();
    let allowed = allowed_message_threads(conn, q, &ids)?;

    let mut seen = std::collections::HashSet::new();
    let mut threads = Vec::new();
    for (mid, _score) in vec_hits {
        if let Some(&tid) = allowed.get(mid)
            && seen.insert(tid)
        {
            threads.push(tid);
            if threads.len() >= cap {
                break;
            }
        }
    }
    Ok(threads)
}

/// Reciprocal Rank Fusion. Scale-free, so it merges bm25 and cosine rankings
/// without normalizing their incomparable score ranges.
fn rrf(lists: &[Vec<i64>]) -> Vec<(i64, f32)> {
    const K: f32 = 60.0;
    let mut score: HashMap<i64, f32> = HashMap::new();
    for list in lists {
        for (rank, id) in list.iter().enumerate() {
            *score.entry(*id).or_insert(0.0) += 1.0 / (K + rank as f32 + 1.0);
        }
    }
    let mut fused: Vec<(i64, f32)> = score.into_iter().collect();
    fused.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    fused
}

/// How strongly a sender matches the query's free-text terms, in [0, 1].
/// A term that starts a name word or the address local-part counts fully
/// ("be" → "Bé Dọn Dẹp", "be@group.vn"); a mere substring counts weakly
/// ("be" somewhere inside "noreply@bendover.com"). Averaged over all terms so
/// partial-query matches don't outrank full-query ones.
fn sender_match(terms: &[String], name: &str, addr: &str) -> f32 {
    if terms.is_empty() {
        return 0.0;
    }
    let name_f = crate::search::fold(name);
    let addr_f = crate::search::fold(addr);
    let local = addr_f.split('@').next().unwrap_or("");
    let mut total = 0.0f32;
    for t in terms {
        let t = t.as_str();
        total += if name_f.split_whitespace().any(|w| w.starts_with(t))
            || local.split(['.', '-', '_']).any(|w| w.starts_with(t))
        {
            1.0
        } else if name_f.contains(t) || addr_f.contains(t) {
            0.4
        } else {
            0.0
        };
    }
    total / terms.len() as f32
}

/// Add per-thread sender-match, sender-affinity and recency bonuses to fused
/// RRF scores, so mail *from* someone matching the query, from people the user
/// actually corresponds with, and fresher threads outrank equally-matching
/// noise. Bonus weights live on the RRF scale - a single-list top rank scores
/// 1/61 ≈ 0.016 - with sender-match the strongest: a full name/address match
/// (query "be" → sender "Bé Dọn Dẹp") beats a top-ranked body-only hit.
fn apply_personal_boosts(
    conn: &Connection,
    q: &ParsedQuery,
    scored: &mut [(i64, f32)],
    now_ms: i64,
) -> Result<()> {
    if scored.is_empty() {
        return Ok(());
    }
    let id_list = scored
        .iter()
        .map(|(id, _)| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT m.thread_id, m.date,
                COALESCE(m.from_name, ''), COALESCE(m.from_addr, ''),
                COALESCE(c.send_count * 3 + c.recv_count, 0)
         FROM messages m
         LEFT JOIN contacts c ON c.email = LOWER(COALESCE(m.from_addr, ''))
         WHERE m.thread_id IN ({id_list})"
    );
    let mut stmt = conn.prepare(&sql)?;
    // Per thread: max date, max affinity, best sender match over its messages.
    let mut info: HashMap<i64, (i64, i64, f32)> = HashMap::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    for row in rows {
        let (tid, date_ms, from_name, from_addr, affinity) = row?;
        let m = sender_match(&q.terms, &from_name, &from_addr);
        let e = info.entry(tid).or_insert((i64::MIN, 0, 0.0));
        e.0 = e.0.max(date_ms);
        e.1 = e.1.max(affinity);
        e.2 = e.2.max(m);
    }
    for (tid, score) in scored.iter_mut() {
        let Some(&(date_ms, affinity, sender)) = info.get(tid) else {
            continue;
        };
        let affinity = affinity as f32;
        let age_days = ((now_ms - date_ms).max(0) as f32) / 86_400_000.0;
        *score += 0.020 * sender
            + 0.008 * (affinity / (affinity + 25.0))
            + 0.004 / (1.0 + age_days / 30.0);
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    Ok(())
}

/// Lexical-only search (FTS5 bm25 + operator filters), grouped into threads.
/// Retained for callers that don't have a vector index.
pub fn search(conn: &Connection, q: &ParsedQuery, limit: i64) -> Result<Vec<ThreadSummary>> {
    let thread_ids = structured_thread_ids(conn, q, limit)?;
    hydrate(conn, &thread_ids)
}

/// Timeline search for mail-list UIs. Matching semantics stay identical to
/// lexical search, but the newest matching thread is always presented first.
pub fn chronological(conn: &Connection, q: &ParsedQuery, limit: i64) -> Result<Vec<ThreadSummary>> {
    Ok(chronological_page(conn, q, None, limit)?.threads)
}

/// One bounded page of chronological matches. Scan newest-first from the
/// beginning so only each thread's newest matching message is considered.
/// This also excludes older matches from threads shown on previous pages.
pub fn chronological_page(
    conn: &Connection,
    q: &ParsedQuery,
    cursor: Option<SearchCursor>,
    limit: i64,
) -> Result<SearchPage> {
    if limit <= 0 {
        return Ok(SearchPage {
            threads: Vec::new(),
            next_cursor: None,
        });
    }
    let mut query = q.clone();
    if cursor.is_some_and(|cursor| cursor.relaxed) {
        query.fts = query.fts_or.clone();
    }
    let mut page =
        chronological_page_for_query(conn, &query, cursor, limit, is_common(conn, &query)?)?;
    if page.threads.is_empty() && cursor.is_none() && !q.fts.is_empty() && q.fts_or != q.fts {
        query.fts = query.fts_or.clone();
        page = chronological_page_for_query(conn, &query, None, limit, is_common(conn, &query)?)?;
        if let Some(next_cursor) = &mut page.next_cursor {
            next_cursor.relaxed = true;
        }
    }
    Ok(page)
}

/// SQL with the values for its parameters.
type Statement = (String, Vec<Box<dyn rusqlite::types::ToSql>>);

/// A page of up to this many matches is found fastest by looking up each of
/// them and sorting them all.
const FEW_MATCHES: i64 = 1000;

/// Whether so many messages match the words of `q` that a page is found
/// fastest by going through the mail by date until it is full.
fn is_common(conn: &Connection, q: &ParsedQuery) -> Result<bool> {
    if q.fts.is_empty() || !q.found.is_empty() {
        return Ok(false);
    }
    // To count the matches of one or two letters takes as long as the search.
    if crate::search::starts_with_few_letters(&q.fts) {
        return Ok(true);
    }
    let count = conn
        .prepare_cached(
            "SELECT COUNT(*) FROM
             (SELECT 1 FROM messages_fts WHERE messages_fts MATCH ?1 LIMIT ?2)",
        )?
        .query_row(params![q.fts, FEW_MATCHES + 1], |row| row.get::<_, i64>(0))?;
    Ok(count > FEW_MATCHES)
}

/// The query's own clauses for a chronological search, and what follows
/// `messages m` for them: the join its full-text match needs, or `by_date` the
/// index to go through the mail with. The full-text match is a condition then
/// instead of a join, as it is with mail a server search found, which needn't
/// match here.
fn chronological_matching(
    q: &ParsedQuery,
    by_date: bool,
    bind: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
) -> (&'static str, Vec<String>) {
    let mut matching = Vec::new();
    let from = if q.fts.is_empty() {
        ""
    } else {
        bind.push(Box::new(q.fts.clone()));
        if q.found.is_empty() && !by_date {
            matching.push(format!("messages_fts MATCH ?{}", bind.len()));
            "JOIN messages_fts ON messages_fts.rowid = m.id"
        } else {
            matching.push(format!(
                "m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?{})",
                bind.len()
            ));
            match (by_date, q.account_id) {
                (false, _) => "",
                (true, None) => "INDEXED BY idx_messages_recent",
                (true, Some(_)) => "INDEXED BY idx_messages_account_recent",
            }
        }
    };
    append_operator_clauses(q, &mut matching, bind);
    (from, matching)
}

/// The statement for the conversations of all messages `q` matches, newest
/// first. `None` when the query matches nothing.
fn chronological_threads_sql(q: &ParsedQuery, by_date: bool) -> Option<Statement> {
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let (from, matching) = chronological_matching(q, by_date, &mut bind);
    let matches = match_clause(q, matching, &mut bind)?;
    let mut where_clauses = vec!["m.thread_id IS NOT NULL".to_owned(), matches];
    append_account_clauses(q, &mut where_clauses, &mut bind);
    let sql = format!(
        "SELECT m.thread_id, m.date FROM messages m {from}
         WHERE {} ORDER BY m.date DESC, m.thread_id DESC",
        where_clauses.join(" AND "),
    );
    Some((sql, bind))
}

/// Only the first `limit + 1` distinct threads beyond the cursor are needed.
/// A thread's first occurrence is its newest matching message, so scanning
/// from the top makes the cursor safe even when older messages also match.
fn chronological_page_for_query(
    conn: &Connection,
    q: &ParsedQuery,
    cursor: Option<SearchCursor>,
    limit: i64,
    by_date: bool,
) -> Result<SearchPage> {
    let Some((sql, bind)) = chronological_threads_sql(q, by_date) else {
        return Ok(SearchPage {
            threads: Vec::new(),
            next_cursor: None,
        });
    };
    let mut stmt = conn.prepare_cached(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> =
        bind.iter().map(|value| value.as_ref()).collect();
    let mut rows = stmt.query(params_ref.as_slice())?;
    let page_size = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut matches = Vec::with_capacity(page_size.min(200) + 1);
    let mut seen = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let thread_id = row.get::<_, i64>(0)?;
        if !seen.insert(thread_id) {
            continue;
        }
        let match_at = row.get::<_, i64>(1)?;
        if cursor.is_some_and(|cursor| {
            match_at > cursor.last_match_at
                || (match_at == cursor.last_match_at && thread_id >= cursor.thread_id)
        }) {
            continue;
        }
        matches.push((thread_id, match_at));
        if matches.len() > page_size {
            break;
        }
    }
    let has_more = matches.len() > page_size;
    matches.truncate(page_size);
    let next_cursor = if has_more {
        matches
            .last()
            .map(|(thread_id, last_match_at)| SearchCursor {
                last_match_at: *last_match_at,
                thread_id: *thread_id,
                relaxed: cursor.is_some_and(|cursor| cursor.relaxed),
            })
    } else {
        None
    };
    let thread_ids = matches.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
    Ok(SearchPage {
        threads: hydrate(conn, &thread_ids)?,
        next_cursor,
    })
}

/// One page of chronological matches as single messages, for mail lists that
/// do not group conversations. Matching is the same as `chronological_page`,
/// including falling back to any-term matching when every term matched none.
pub fn chronological_message_page(
    conn: &Connection,
    q: &ParsedQuery,
    cursor: Option<MessageSearchCursor>,
    limit: i64,
) -> Result<MessageSearchPage> {
    if limit <= 0 {
        return Ok(MessageSearchPage {
            messages: Vec::new(),
            next_cursor: None,
        });
    }
    let relaxed = cursor.is_some_and(|cursor| cursor.relaxed);
    let mut query = q.clone();
    if relaxed {
        query.fts = query.fts_or.clone();
    }
    let position = cursor.map(|cursor| cursor.position);
    let by_date = is_common(conn, &query)?;
    let mut page =
        chronological_message_page_for_query(conn, &query, position, limit, relaxed, by_date)?;
    if page.messages.is_empty() && cursor.is_none() && !q.fts.is_empty() && q.fts_or != q.fts {
        query.fts = query.fts_or.clone();
        let by_date = is_common(conn, &query)?;
        page = chronological_message_page_for_query(conn, &query, None, limit, true, by_date)?;
    }
    Ok(page)
}

/// Messages page with a keyset cursor in SQL: unlike conversations, no match
/// can hide behind an earlier one, so nothing has to be scanned twice.
fn chronological_message_page_for_query(
    conn: &Connection,
    q: &ParsedQuery,
    cursor: Option<MessageCursor>,
    limit: i64,
    relaxed: bool,
    by_date: bool,
) -> Result<MessageSearchPage> {
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let (from, matching) = chronological_matching(q, by_date, &mut bind);
    let Some(matches) = match_clause(q, matching, &mut bind) else {
        return Ok(MessageSearchPage {
            messages: Vec::new(),
            next_cursor: None,
        });
    };
    let mut where_clauses = vec!["m.thread_id IS NOT NULL".to_owned(), matches];
    append_account_clauses(q, &mut where_clauses, &mut bind);
    let page = message_page(conn, from, where_clauses, bind, cursor, limit)?;
    Ok(MessageSearchPage {
        messages: page.messages,
        next_cursor: page
            .next_cursor
            .map(|position| MessageSearchCursor { position, relaxed }),
    })
}

/// The conversation `thread_id` as [`chronological_page`] lists it, however
/// far down, or None when no message of it matches `q`. `relaxed` is what
/// the list's cursors say: its rows match any of the query's words.
pub fn chronological_thread(
    conn: &Connection,
    q: &ParsedQuery,
    thread_id: i64,
    relaxed: bool,
) -> Result<Option<ThreadSummary>> {
    if !chronological_lists(conn, q, "m.thread_id", thread_id, relaxed)? {
        return Ok(None);
    }
    Ok(hydrate(conn, &[thread_id])?.pop())
}

/// The message `message_id` as [`chronological_message_page`] lists it, or
/// None when it does not match `q`. `relaxed` as the list's cursors say.
pub fn chronological_message(
    conn: &Connection,
    q: &ParsedQuery,
    message_id: i64,
    relaxed: bool,
) -> Result<Option<MessageSummary>> {
    if !chronological_lists(conn, q, "m.id", message_id, relaxed)? {
        return Ok(None);
    }
    Ok(super::threads::get_message_summaries(conn, &[message_id])?.pop())
}

/// Whether a chronological search of `q` lists the row whose `column` is
/// `id`: a conversation by any of its messages, or a message itself.
fn chronological_lists(
    conn: &Connection,
    q: &ParsedQuery,
    column: &str,
    id: i64,
    relaxed: bool,
) -> Result<bool> {
    let mut query = q.clone();
    if relaxed {
        query.fts = query.fts_or.clone();
    }
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let (fts_join, matching) = chronological_matching(&query, false, &mut bind);
    let Some(matches) = match_clause(&query, matching, &mut bind) else {
        return Ok(false);
    };
    bind.push(Box::new(id));
    let mut where_clauses = vec![
        "m.thread_id IS NOT NULL".to_owned(),
        format!("{column} = ?{}", bind.len()),
        matches,
    ];
    append_account_clauses(&query, &mut where_clauses, &mut bind);
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages m {fts_join} WHERE {})",
        where_clauses.join(" AND ")
    );
    let params_ref: Vec<&dyn rusqlite::types::ToSql> =
        bind.iter().map(|value| value.as_ref()).collect();
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params_ref.as_slice(), |row| row.get(0))?)
}

/// One page of the messages in `q`'s scope that meet its operators, newest
/// first, as an AI agent lists a folder. Unlike a search, a query with
/// nothing to match lists every message in scope.
pub fn scoped_message_page(
    conn: &Connection,
    q: &ParsedQuery,
    cursor: Option<MessageCursor>,
    limit: i64,
) -> Result<MessagePage> {
    if limit <= 0 {
        return Ok(MessagePage {
            messages: Vec::new(),
            next_cursor: None,
        });
    }
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let (fts_join, matching) = chronological_matching(q, false, &mut bind);
    let mut where_clauses = vec!["m.thread_id IS NOT NULL".to_owned()];
    where_clauses.extend(matching);
    append_account_clauses(q, &mut where_clauses, &mut bind);
    message_page(conn, fts_join, where_clauses, bind, cursor, limit)
}

/// One page of the messages that meet `where_clauses`, newest first, from
/// past `cursor`, and where the next page starts. `from` follows `messages m`.
fn message_page(
    conn: &Connection,
    from: &str,
    mut where_clauses: Vec<String>,
    mut bind: Vec<Box<dyn rusqlite::types::ToSql>>,
    cursor: Option<MessageCursor>,
    limit: i64,
) -> Result<MessagePage> {
    if let Some(cursor) = cursor {
        bind.push(Box::new(cursor.date));
        let date_parameter = bind.len();
        bind.push(Box::new(cursor.message_id));
        where_clauses.push(format!(
            "(m.date, m.id) < (?{date_parameter}, ?{})",
            bind.len()
        ));
    }
    let sql = format!(
        "SELECT m.id, m.date FROM messages m {from}
         WHERE {} ORDER BY m.date DESC, m.id DESC LIMIT {}",
        where_clauses.join(" AND "),
        limit + 1,
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let params_ref: Vec<&dyn rusqlite::types::ToSql> =
        bind.iter().map(|value| value.as_ref()).collect();
    let mut matches = stmt
        .query_map(params_ref.as_slice(), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let page_size = usize::try_from(limit).unwrap_or(usize::MAX);
    let next_cursor = if matches.len() > page_size {
        matches.truncate(page_size);
        matches.last().map(|(message_id, date)| MessageCursor {
            date: *date,
            message_id: *message_id,
        })
    } else {
        None
    };
    let message_ids = matches.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
    Ok(MessagePage {
        messages: super::threads::get_message_summaries(conn, &message_ids)?,
        next_cursor,
    })
}

/// Hybrid search: fuse the lexical (bm25) and semantic (vector KNN) branches
/// with RRF, preserving operator filters, and hydrate to thread summaries.
/// `vec_hits` are (message_id, score) from the in-memory index, score-sorted;
/// pass an empty slice to fall back to lexical-only ranking.
pub fn hybrid(
    conn: &Connection,
    q: &ParsedQuery,
    vec_hits: &[(i64, f32)],
    limit: i64,
) -> Result<Vec<ThreadSummary>> {
    let lexical = lexical_thread_ids(conn, q, candidate_cap(limit))?;
    fuse(conn, q, lexical, vec_hits, limit)
}

/// Second half of `hybrid`: filter the semantic hits, fuse both candidate
/// lists with RRF + personal boosts, and hydrate the top threads. Takes
/// pre-computed lexical ids so the caller can overlap their query with the
/// (CPU-bound) query embedding.
pub fn fuse(
    conn: &Connection,
    q: &ParsedQuery,
    lexical: Vec<i64>,
    vec_hits: &[(i64, f32)],
    limit: i64,
) -> Result<Vec<ThreadSummary>> {
    let semantic = vector_thread_ids(conn, q, vec_hits, candidate_cap(limit))?;

    let lists: Vec<Vec<i64>> = [lexical, semantic]
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect();
    let mut fused = rrf(&lists);
    apply_personal_boosts(conn, q, &mut fused, chrono::Utc::now().timestamp_millis())?;

    let top: Vec<i64> = fused
        .into_iter()
        .take(limit.max(1) as usize)
        .map(|(id, _)| id)
        .collect();
    hydrate(conn, &top)
}

/// The conversations of messages a server search found, newest first by the
/// newest found message in each.
pub fn found_threads(conn: &Connection, message_ids: &[i64]) -> Result<Vec<ThreadSummary>> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    // Ids come from our own database, so they're inlined rather than bound.
    let id_list = message_ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = conn.prepare(&format!(
        "SELECT thread_id FROM messages
         WHERE id IN ({id_list}) AND thread_id IS NOT NULL
         GROUP BY thread_id
         ORDER BY MAX(date) DESC, thread_id DESC"
    ))?;
    let thread_ids = stmt
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    hydrate(conn, &thread_ids)
}

/// The messages a server search found, newest first, for lists that show
/// each message on its own.
pub fn found_messages(conn: &Connection, message_ids: &[i64]) -> Result<Vec<MessageSummary>> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    let id_list = message_ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM messages
         WHERE id IN ({id_list}) AND thread_id IS NOT NULL
         ORDER BY date DESC, id DESC"
    ))?;
    let ordered = stmt
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    super::threads::get_message_summaries(conn, &ordered)
}

/// How many conversations, or with `conversations` false how many messages,
/// have unread mail that `q` matches: a saved search's badge. As in the mail
/// list, a query that matches nothing with every word counts with any of them.
pub fn unread_matches(conn: &Connection, q: &ParsedQuery, conversations: bool) -> Result<i64> {
    let mut query = q.clone();
    if !q.fts.is_empty() && q.fts_or != q.fts && count_matches(conn, q, None)? == 0 {
        query.fts = query.fts_or.clone();
    }
    let counted = if conversations {
        "COUNT(DISTINCT m.thread_id)"
    } else {
        "COUNT(*)"
    };
    count_matches(conn, &query, Some(counted))
}

/// `counted` of the unread messages `q` matches, or without it whether `q`
/// matches any message at all, as 1 or 0.
fn count_matches(conn: &Connection, q: &ParsedQuery, counted: Option<&str>) -> Result<i64> {
    let mut bind: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let (fts_join, matching) = chronological_matching(q, false, &mut bind);
    let Some(matches) = match_clause(q, matching, &mut bind) else {
        return Ok(0);
    };
    let mut where_clauses = vec!["m.thread_id IS NOT NULL".to_owned(), matches];
    if counted.is_some() {
        where_clauses.push("m.is_read = 0".to_owned());
    }
    append_account_clauses(q, &mut where_clauses, &mut bind);
    let found = format!(
        "FROM messages m {fts_join} WHERE {}",
        where_clauses.join(" AND ")
    );
    let sql = match counted {
        Some(counted) => format!("SELECT {counted} {found}"),
        None => format!("SELECT EXISTS(SELECT 1 {found})"),
    };
    let params_ref: Vec<&dyn rusqlite::types::ToSql> =
        bind.iter().map(|value| value.as_ref()).collect();
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params_ref.as_slice(), |row| row.get(0))?)
}

fn hydrate(conn: &Connection, thread_ids: &[i64]) -> Result<Vec<ThreadSummary>> {
    // One IN query; get_summaries preserves the fused ranking order.
    super::threads::get_summaries(conn, thread_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{repo::messages, testutil};

    /// hydrate() runs one IN query; it must return summaries in the fused
    /// ranking order it was given, skipping ids that no longer exist.
    #[test]
    fn hydrate_preserves_ranking_order() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (t1, _) = testutil::seed_message(&c, "a@test.dev", "Alpha", false);
        let (t2, _) = testutil::seed_message(&c, "b@test.dev", "Beta", false);
        let (t3, _) = testutil::seed_message(&c, "c@test.dev", "Gamma", false);

        let order = [t2, t3, t1];
        let out = hydrate(&c, &order).unwrap();
        assert_eq!(out.iter().map(|t| t.id).collect::<Vec<_>>(), order);

        // Reversed input, reversed output; missing ids are skipped.
        let out = hydrate(&c, &[t1, 9999, t3, t2]).unwrap();
        assert_eq!(out.iter().map(|t| t.id).collect::<Vec<_>>(), [t1, t3, t2]);
    }

    /// Each piece costs merges later.
    #[test]
    fn messages_indexed_together_make_one_piece_of_the_index() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let mut ids: Vec<i64> = (0..30)
            .map(|n| testutil::seed_message(&c, "a@test.dev", &format!("Topic{n}"), false).1)
            .collect();
        // The newest mail is stored first.
        ids.reverse();
        let pieces = || -> i64 {
            c.query_row(
                "SELECT COUNT(DISTINCT origin) FROM messages_fts_docsize",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        // Twice, as with the headers and then with the texts.
        for word in ["header", "letter"] {
            let tx = c.unchecked_transaction().unwrap();
            for &id in &ids {
                tx.execute(
                    "UPDATE messages SET snippet = ?2 WHERE id = ?1",
                    params![id, word],
                )
                .unwrap();
            }
            // One of them twice, and one that isn't in the store.
            let stored = ids.iter().copied().chain([ids[3], i64::MAX]).collect();
            index_messages(&tx, stored).unwrap();
            tx.commit().unwrap();
            assert_eq!(pieces(), 1, "{word}");
        }
        let found = |words: &str| -> i64 {
            c.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [words],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(found("letter"), 30);
        assert_eq!(found("header"), 0);
        assert_eq!(found("topic7 letter"), 1);
    }

    #[test]
    fn trash_and_spam_are_hidden_unless_scoped() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        // A Trash folder to move the message into.
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (5,1,'Trash','trash')",
            [],
        )
        .unwrap();
        let (thread_id, msg_id) =
            testutil::seed_message(&c, "sender@test.dev", "Hello there", false);
        let parse = crate::search::parse;
        let ids = |q: &str| {
            search(&c, &parse(q), 20)
                .unwrap()
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };

        // In the inbox, a from: search finds it.
        assert_eq!(ids("from:sender"), vec![thread_id]);

        // Move it to Trash: the default search no longer returns it (so trashing
        // a result actually removes it from the list)...
        c.execute(
            "UPDATE messages SET folder_id = 5 WHERE id = ?1",
            params![msg_id],
        )
        .unwrap();
        assert!(ids("from:sender").is_empty());

        // ...but an explicit `in:trash` opts back in.
        assert_eq!(ids("in:trash from:sender"), vec![thread_id]);
    }

    #[test]
    fn exclusions_alone_keep_trash_and_spam_out_unless_scoped() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        testutil::seed_folders_inside_trash(&c);
        let seed = |folder, sender: &str, subject: &str| {
            let (thread, message) = testutil::seed_message(&c, sender, subject, false);
            c.execute(
                "UPDATE messages SET folder_id = ?1 WHERE id = ?2",
                [folder, message],
            )
            .unwrap();
            index_message(&c, message).unwrap();
            thread
        };
        let inbox = seed(1, "alex@team.example", "Lunch");
        let billing = seed(1, "billing@team.example", "Invoice");
        let trash = seed(2, "alex@team.example", "Lunch");
        let spam = seed(5, "alex@team.example", "Lunch");

        let check = |q: ParsedQuery, expected: &[i64]| {
            for result in [search(&c, &q, 20), chronological(&c, &q, 20)] {
                let mut ids = result.unwrap().iter().map(|t| t.id).collect::<Vec<_>>();
                ids.sort_unstable();
                assert_eq!(ids, expected, "{q:?}");
            }
            assert_eq!(unread_matches(&c, &q, true).unwrap(), expected.len() as i64);
        };
        let parse = crate::search::parse;
        check(parse(""), &[]);
        check(parse("-from:billing"), &[inbox]);
        check(parse("-invoice"), &[inbox]);
        check(parse("-from:billing OR -lunch"), &[inbox, billing]);
        check(parse("lunch -from:billing"), &[inbox]);
        check(parse("in:anywhere -from:billing"), &[inbox, trash, spam]);
        check(parse("in:spam -invoice"), &[spam]);

        let mut scoped = parse("-from:billing");
        scoped.folder_ids = Some(vec![2]);
        check(scoped, &[trash]);
    }

    /// Mail in a folder that was moved into Trash as a whole is in Trash for
    /// a search too (#1622).
    #[test]
    fn folders_inside_trash_and_spam_are_searched_as_trash_and_spam() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        testutil::seed_folders_inside_trash(&c);
        let mail = (2..=11)
            .map(|folder: i64| {
                let (thread, message) = testutil::seed_message(&c, "a@test.dev", "Hello", false);
                c.execute(
                    "UPDATE messages SET folder_id = ?1 WHERE id = ?2",
                    [folder, message],
                )
                .unwrap();
                (thread, folder)
            })
            .collect::<std::collections::HashMap<_, _>>();
        let folders = |q: &str| {
            let found = search(&c, &crate::search::parse(q), 20).unwrap();
            let mut folders = found.iter().map(|t| mail[&t.id]).collect::<Vec<_>>();
            folders.sort_unstable();
            folders
        };
        assert_eq!(folders("from:a@test.dev"), [7, 8, 9, 10]);
        assert_eq!(folders("in:trash from:a@test.dev"), [2, 3, 4]);
        assert_eq!(folders("in:spam from:a@test.dev"), [5, 6, 11]);
        assert_eq!(folders("in:archive from:a@test.dev"), [8]);
        assert_eq!(folders("in:anywhere from:a@test.dev").len(), 10);
        // Mail in no folder is in neither.
        c.execute(
            "UPDATE messages SET folder_id = NULL WHERE folder_id = 7",
            [],
        )
        .unwrap();
        assert_eq!(folders("from:a@test.dev"), [7, 8, 9, 10]);
        assert_eq!(
            folders("-in:trash from:a@test.dev"),
            [5, 6, 7, 8, 9, 10, 11]
        );
    }

    #[test]
    fn a_message_id_finds_its_message_in_any_folder_it_names() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (5,1,'Trash','trash')",
            [],
        )
        .unwrap();
        let (thread_id, msg_id) = testutil::seed_message(&c, "ana@test.dev", "Lunch", false);
        testutil::seed_message(&c, "ben@test.dev", "Lunch", false);
        let parse = crate::search::parse;
        let ids = |q: &str| {
            search(&c, &parse(q), 20)
                .unwrap()
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };
        let id = format!("mid-{thread_id}");
        assert_eq!(ids(&format!("rfc822msgid:{id}")), vec![thread_id]);
        assert_eq!(ids(&format!("rfc822msgid:<{id}>")), vec![thread_id]);
        assert!(ids("rfc822msgid:mid-0").is_empty());
        // In Trash, only a search that names it finds it, as other searches.
        c.execute(
            "UPDATE messages SET folder_id = 5 WHERE id = ?1",
            params![msg_id],
        )
        .unwrap();
        assert!(ids(&format!("rfc822msgid:{id}")).is_empty());
        assert_eq!(
            ids(&format!("rfc822msgid:{id} in:anywhere")),
            vec![thread_id]
        );
    }

    #[test]
    fn dates_sizes_file_names_and_boolean_queries_filter_matches() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (old, old_message) = testutil::seed_message(&c, "ana@test.dev", "Budget 2023", false);
        let (new, new_message) = testutil::seed_message(&c, "ben@test.dev", "Budget 2026", false);
        let noon = |year| {
            chrono::NaiveDate::from_ymd_opt(year, 6, 1)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis()
        };
        c.execute(
            "UPDATE messages SET date = ?1, size = 5000 WHERE id = ?2",
            params![noon(2023), old_message],
        )
        .unwrap();
        c.execute(
            "UPDATE messages SET date = ?1, size = 2000000 WHERE id = ?2",
            params![noon(2026), new_message],
        )
        .unwrap();
        c.execute(
            "INSERT INTO attachments (message_id, filename) VALUES (?1, 'Plan_2026.PDF')",
            params![new_message],
        )
        .unwrap();
        for message in [old_message, new_message] {
            index_message(&c, message).unwrap();
        }
        let ids = |query: &str| {
            chronological(&c, &crate::search::parse(query), 20)
                .unwrap()
                .iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };

        assert_eq!(ids("budget after:2024/01/01"), vec![new]);
        assert_eq!(ids("budget before:2024/01/01"), vec![old]);
        assert_eq!(ids("larger:1M"), vec![new]);
        assert_eq!(ids("smaller:10K"), vec![old]);
        assert_eq!(ids("filename:pdf"), vec![new]);
        // An underscore in the name is itself, not any letter.
        assert_eq!(ids("filename:plan_2026"), vec![new]);
        assert!(ids("filename:plan_2023").is_empty());
        // Either sender, newest first.
        assert_eq!(ids("from:ana OR from:ben"), vec![new, old]);
        assert_eq!(ids("budget -from:ben"), vec![old]);
        assert_eq!(ids("(from:ana OR filename:pdf) budget"), vec![new, old]);
        assert!(ids("budget -(from:ana OR larger:1M)").is_empty());
        // Words in a boolean query still go through the full-text index.
        assert_eq!(ids("2023 OR zzzzzz"), vec![old]);
        assert!(ids("2023 zzzzzz OR yyyyyy").is_empty());
    }

    #[test]
    fn address_operators_ignore_unicode_case_but_keep_accents() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, message) = testutil::seed_message(&c, "ИВАН@team.example", "Lunch", false);
        c.execute(
            r#"UPDATE messages SET from_name = 'Łukasz',
               to_json = '[{"name":"Éva","email":"МАРИЯ@team.example"}]' WHERE id = ?1"#,
            [message],
        )
        .unwrap();
        let matches = |query: &str| {
            chronological(&c, &crate::search::parse(query), 20)
                .unwrap()
                .len()
        };

        for query in [
            "from:Łukasz",
            "from:łukasz",
            "to:Éva",
            "to:éva",
            "from:иван@",
            "to:мария@",
        ] {
            assert_eq!(matches(query), 1, "{query}");
        }
        assert_eq!(matches("from:lukasz"), 0);
        assert_eq!(matches("to:eva"), 0);

        // So are the names of files, and an accent apart from its letter.
        c.execute(
            "INSERT INTO attachments (message_id, filename)
             VALUES (?1, 'RE\u{301}SUME\u{301}.pdf')",
            [message],
        )
        .unwrap();
        c.execute("UPDATE messages SET from_name = 'Zoe\u{308}'", [])
            .unwrap();
        for query in [
            "filename:Résumé",
            "filename:re\u{301}sume\u{301}.pdf",
            "from:ZOË",
            "to:e\u{301}va",
        ] {
            assert_eq!(matches(query), 1, "{query}");
        }
        assert_eq!(matches("filename:resume"), 0);
    }

    /// A `%` or `_` in an address operator is itself, not any text or letter.
    #[test]
    fn address_operators_take_wildcards_literally() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (exact, exact_message) = testutil::seed_message(&c, "a_b@test.dev", "Offer", false);
        let (other, other_message) = testutil::seed_message(&c, "axb@test.dev", "Offer", false);
        for (message, to) in [
            (exact_message, "50%off@test.dev"),
            (other_message, "50-percent-off@test.dev"),
        ] {
            c.execute(
                "UPDATE messages SET to_json = ?1 WHERE id = ?2",
                params![format!("[{{\"email\":\"{to}\"}}]"), message],
            )
            .unwrap();
        }
        let ids = |query: &str| {
            chronological(&c, &crate::search::parse(query), 20)
                .unwrap()
                .iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };

        assert_eq!(ids("from:a_b"), vec![exact]);
        assert_eq!(ids("to:50%off"), vec![exact]);
        // What they share still finds both.
        let mut both = ids("from:test.dev");
        both.sort_unstable();
        assert_eq!(both, [exact, other]);

        // The escape character itself is literal too.
        c.execute(
            r#"UPDATE messages SET from_name = 'A\B',
               to_json = '[{"name":"C\\D","email":"c@team.example"}]' WHERE id = ?1"#,
            [exact_message],
        )
        .unwrap();
        assert_eq!(ids(r"from:a\b"), vec![exact]);
        assert_eq!(ids(r"to:\d"), vec![exact]);
    }

    #[test]
    fn in_anywhere_and_boolean_folder_scopes_reach_trash() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (5,1,'Trash','trash')",
            [],
        )
        .unwrap();
        let (thread_id, message_id) =
            testutil::seed_message(&c, "sender@test.dev", "Hello there", false);
        c.execute(
            "UPDATE messages SET folder_id = 5 WHERE id = ?1",
            params![message_id],
        )
        .unwrap();
        let ids = |query: &str| {
            search(&c, &crate::search::parse(query), 20)
                .unwrap()
                .iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };
        assert!(ids("from:sender").is_empty());
        // A boolean query without a folder leaves Trash out too.
        assert!(ids("from:sender OR from:nobody").is_empty());
        assert_eq!(ids("in:anywhere from:sender"), vec![thread_id]);
        assert_eq!(ids("in:trash OR in:spam"), vec![thread_id]);
    }

    #[test]
    fn subject_and_body_operators_scope_the_column() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        // Subject and body carry the two distinct words in opposite columns.
        let (thread_id, message_id) =
            testutil::seed_message(&c, "sender@test.dev", "quarterlyplan meeting", false);
        messages::store_body(
            &c,
            message_id,
            Some("budgetnumbers here"),
            None,
            None,
            false,
            Some("budgetnumbers here"),
        )
        .unwrap();
        index_message(&c, message_id).unwrap();

        let ids = |query: &str| lexical_thread_ids(&c, &crate::search::parse(query), 20).unwrap();
        // Column-scoped match hits when the word is in that column...
        assert_eq!(ids("subject:quarterlyplan"), vec![thread_id]);
        assert_eq!(ids("body:budgetnumbers"), vec![thread_id]);
        // ...and misses when the word lives in the other column.
        assert!(ids("subject:budgetnumbers").is_empty());
        assert!(ids("body:quarterlyplan").is_empty());
    }

    /// Words the index cuts at punctuation or at a mark are found as typed.
    #[test]
    fn words_with_punctuation_and_marks_are_found_as_written() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let ids = |query: &str| {
            chronological(&c, &crate::search::parse(query), 20)
                .unwrap()
                .iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>()
        };
        for (word, typed, other) in [
            ("l'offre", "l'offre", "loffre"),
            ("l\u{2019}offre", "l'offre", "loffre"),
            ("don't", "don\u{2019}t", "dont"),
            ("TCP/IP", "tcp/ip", "tcpip"),
            ("1,000", "1,000", "1000"),
            ("24/12/2026", "24/12/2026", "24122026"),
            // Marks the index cuts at: Hindi's virama, and a joiner in Persian.
            (
                "ह\u{93f}न\u{94d}द\u{940}",
                "ह\u{93f}न\u{94d}द\u{940}",
                "मर\u{93e}ठ\u{940}",
            ),
            (
                "م\u{6cc}\u{200c}خواهم",
                "م\u{6cc}\u{200c}خواهم",
                "م\u{6cc}خواهم",
            ),
            // And one it drops.
            ("cafe\u{301}", "cafe", "cafes"),
        ] {
            let (in_subject, subject) =
                testutil::seed_message(&c, "sender@test.dev", &format!("About {word} now"), false);
            index_message(&c, subject).unwrap();
            let (in_body, body) = testutil::seed_message(&c, "sender@test.dev", "Hello", false);
            let text = format!("Please see {word}, thanks");
            messages::store_body(&c, body, Some(&text), None, None, false, Some(&text)).unwrap();
            index_message(&c, body).unwrap();

            let mut both = ids(typed);
            both.sort_unstable();
            assert_eq!(both, [in_subject, in_body], "{word}");
            assert_eq!(ids(&format!("\"{typed}\"")).len(), 2, "{word}");
            assert_eq!(ids(&format!("\"{typed} now\"")), [in_subject], "{word}");
            assert_eq!(ids(&format!("subject:{typed}")), [in_subject], "{word}");
            assert_eq!(ids(&format!("body:{typed}")), [in_body], "{word}");
            assert_eq!(ids(&format!("thanks {typed}")), [in_body], "{word}");
            assert!(
                !ids(&format!("from:sender -{typed}")).contains(&in_body),
                "{word}"
            );
            assert!(ids(other).is_empty(), "{word}");
            c.execute("DELETE FROM messages", []).unwrap();
            c.execute("DELETE FROM messages_fts", []).unwrap();
        }
    }

    /// Words of scripts without spaces are found wherever they stand, in
    /// every part of a query, and those of others only where one starts.
    #[test]
    fn words_inside_a_sentence_are_found_in_scripts_without_spaces() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let mut kept: Vec<(&str, i64)> = Vec::new();
        for subject in [
            "十二月会议安排",
            "年会。议程",
            "来週の会議の資料データ",
            "การประชุมที่สำนักงาน",
            "주간회의를 합니다",
            "회의 자료",
            "2026年会议",
            "Quarterly Verabredung mit Köln",
            "Bé Dọn Dẹp nhà",
            "مرحبا بالعالم",
            "Sales report",
            "a＂b",
            "说＂会场＂日程",
            "đ文件",
            "D文件",
            "ดื่มน\u{e4d}\u{e49}\u{e32}กัน",
            "ເບິ່ງ\u{edc}ັງສື",
            "ປຶ້ມ\u{eab}\u{ea1}າຍ",
            "မြန\u{103a}\u{1037}မြန\u{103a}\u{1037}",
        ] {
            let (thread, message) = testutil::seed_message(&c, "sender@test.dev", subject, false);
            index_message(&c, message).unwrap();
            kept.push((subject, thread));
        }
        let (in_body, message) = testutil::seed_message(&c, "sender@test.dev", "Hello", false);
        let text = "请看本周的会\r\n议安排";
        messages::store_body(&c, message, Some(text), None, None, false, Some(text)).unwrap();
        index_message(&c, message).unwrap();
        kept.push(("body", in_body));
        let found = |query: &str| {
            let q = crate::search::parse(query);
            let ids = chronological(&c, &q, 20).unwrap();
            let mut ids = ids.iter().map(|thread| thread.id).collect::<Vec<_>>();
            ids.sort_unstable();
            let mut ranked = structured_thread_ids(&c, &q, 20).unwrap();
            ranked.sort_unstable();
            assert_eq!(ids, ranked, "{query}");
            kept.iter()
                .filter(|(_, thread)| ids.contains(thread))
                .map(|(subject, _)| *subject)
                .collect::<Vec<_>>()
        };
        let meetings = ["十二月会议安排", "2026年会议", "body"];
        for (query, expected) in [
            // Chinese, one character too, and not across a full stop.
            ("会议", &meetings[..]),
            ("安排", &["十二月会议安排", "body"]),
            ("排", &["十二月会议安排", "body"]),
            ("subject:会议", &meetings[..2]),
            ("body:会议", &["body"]),
            ("\"会议安排\"", &["十二月会议安排", "body"]),
            ("会议 -安排", &["2026年会议"]),
            ("会议 exclude:2026", &["十二月会议安排", "body"]),
            ("会议 (subject:2026 OR body:本周)", &["2026年会议", "body"]),
            ("2026年会议", &["2026年会议"]),
            ("年会", &["年会。议程", "2026年会议"]),
            // Japanese, in half-width kana too.
            ("会議", &["来週の会議の資料データ"]),
            ("資料データ", &["来週の会議の資料データ"]),
            ("ﾃﾞｰﾀ", &["来週の会議の資料データ"]),
            ("ー", &["来週の会議の資料データ"]),
            ("\"会議の\"", &["来週の会議の資料データ"]),
            ("デタ", &[]),
            // Thai, with its vowels and tones.
            ("ประชุม", &["การประชุมที่สำนักงาน"]),
            ("สำนักงาน", &["การประชุมที่สำนักงาน"]),
            ("ที่", &["การประชุมที่สำนักงาน"]),
            ("ประชิม", &[]),
            // Korean, whose spaces part words.
            ("회의", &["주간회의를 합니다", "회의 자료"]),
            ("의자", &[]),
            ("\"회의 자료\"", &["회의 자료"]),
            // Others as before: where a word starts, accents aside.
            ("verab", &["Quarterly Verabredung mit Köln"]),
            ("koln", &["Quarterly Verabredung mit Köln"]),
            ("redung", &[]),
            ("don dep", &["Bé Dọn Dẹp nhà"]),
            ("ep", &[]),
            ("بالعالم", &["مرحبا بالعالم"]),
            ("عالم", &[]),
            // A full-width quote cuts, in every part of a query.
            ("a＂b", &["a＂b"]),
            ("会场＂日程", &["说＂会场＂日程"]),
            ("\"会场＂日程\"", &["说＂会场＂日程"]),
            ("subject:会场＂日程", &["说＂会场＂日程"]),
            ("subject:\"a＂b\"", &["a＂b"]),
            ("日程 -会场＂日程", &[]),
            ("日程 -会场＂安排", &["说＂会场＂日程"]),
            ("\"会＂a OR report OR b＂议\"", &[]),
            // A d also finds the Vietnamese one, before such text too.
            ("d文件", &["đ文件", "D文件"]),
            ("đ文件", &["đ文件"]),
            ("subject:d文", &["đ文件", "D文件"]),
            ("文件 -d文件", &[]),
            // Thai's am in one character and in two, and Burmese marks in
            // either order.
            ("น\u{e49}\u{e33}", &["ดื่มน\u{e4d}\u{e49}\u{e32}กัน"]),
            ("น\u{e4d}\u{e49}\u{e32}", &["ดื่มน\u{e4d}\u{e49}\u{e32}กัน"]),
            (
                "မြန\u{1037}\u{103a}",
                &["မြန\u{103a}\u{1037}မြန\u{103a}\u{1037}"],
            ),
            // Two Lao letters that are also typed as two each.
            ("\u{edc}ັງ", &["ເບິ່ງ\u{edc}ັງສື"]),
            ("\u{eab}\u{e99}ັງ", &["ເບິ່ງ\u{edc}ັງສື"]),
            ("\u{edd}າຍ", &["ປຶ້ມ\u{eab}\u{ea1}າຍ"]),
            ("\u{eab}\u{ea1}າຍ", &["ປຶ້ມ\u{eab}\u{ea1}າຍ"]),
        ] {
            assert_eq!(found(query), expected, "{query}");
        }
    }

    #[test]
    fn account_id_scopes_results_to_one_account() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        // Account 1: a thread matching "sharedterm".
        let (t1, m1) = testutil::seed_message(&c, "a@one.dev", "sharedterm alpha", false);
        index_message(&c, m1).unwrap();

        // Account 2 with its own inbox folder and a thread also matching "sharedterm".
        c.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (2,'me2@test.dev','generic','password','me2','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2,2,'INBOX','inbox')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (99, 2, 'sharedterm beta', 1, 1000)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_automated, is_draft, is_outgoing)
             VALUES (99, 2, 2, 99, 'mid-99', 'sharedterm beta', 'b@two.dev', 1000, 0, 0, 0, 0)",
            [],
        )
        .unwrap();
        let m2 = c.last_insert_rowid();
        index_message(&c, m2).unwrap();

        let ids = |account_id: Option<i64>| {
            let mut q = crate::search::parse("sharedterm");
            q.account_id = account_id;
            let mut out = lexical_thread_ids(&c, &q, 20).unwrap();
            out.sort();
            out
        };
        // No scope: both accounts' threads match.
        assert_eq!(ids(None), vec![t1, 99]);
        // Scoped: only the selected account's thread.
        assert_eq!(ids(Some(1)), vec![t1]);
        assert_eq!(ids(Some(2)), vec![99]);

        // A profile's account set scopes every search branch the same way.
        let set_ids = |account_ids: Vec<i64>| {
            let mut q = crate::search::parse("sharedterm");
            q.account_ids = Some(account_ids);
            let mut lexical = lexical_thread_ids(&c, &q, 20).unwrap();
            lexical.sort();
            let mut timeline = chronological(&c, &q, 20)
                .unwrap()
                .into_iter()
                .map(|thread| thread.id)
                .collect::<Vec<_>>();
            timeline.sort();
            assert_eq!(lexical, timeline);
            lexical
        };
        assert_eq!(set_ids(vec![2]), vec![99]);
        assert_eq!(set_ids(vec![1, 2]), vec![t1, 99]);
        assert_eq!(set_ids(Vec::new()), Vec::<i64>::new());
    }

    #[test]
    fn a_folder_scope_keeps_matches_to_those_folders() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Junk', 'spam')",
            [],
        )
        .unwrap();
        let (_, inbox) = testutil::seed_message(&c, "a@one.dev", "quarterly plans", false);
        let (_, junk) = testutil::seed_message(&c, "b@two.dev", "quarterly prize", false);
        c.execute("UPDATE messages SET folder_id = 2 WHERE id = ?1", [junk])
            .unwrap();
        index_message(&c, inbox).unwrap();
        index_message(&c, junk).unwrap();

        let found = |folder_ids: Vec<i64>| {
            let query = ParsedQuery {
                folder_ids: Some(folder_ids),
                ..crate::search::parse("quarterly")
            };
            chronological_message_page(&c, &query, None, 20)
                .unwrap()
                .messages
                .into_iter()
                .map(|message| message.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(found(vec![1]), [inbox]);
        assert_eq!(found(vec![2]), [junk]);
        assert!(found(Vec::new()).is_empty());
        // Gmail labels count, as they do in mail lists.
        c.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 2)",
            [inbox],
        )
        .unwrap();
        assert_eq!(found(vec![2]), [junk]);
        c.execute(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail' WHERE id = 1",
            [],
        )
        .unwrap();
        let mut both = found(vec![2]);
        both.sort();
        assert_eq!(both, [inbox, junk]);
        // But not DRAFT, which a draft keeps in Trash.
        c.execute_batch(&format!(
            "INSERT INTO folders (id, account_id, path, role) VALUES (3, 1, 'DRAFT', 'drafts');
             INSERT INTO message_folders (message_id, folder_id) VALUES ({junk}, 3);"
        ))
        .unwrap();
        assert!(found(vec![3]).is_empty());
        // JMAP accounts match any extra folder membership as well, without duplicates.
        c.execute(
            "UPDATE accounts SET provider = 'generic', mail_protocol = 'jmap' WHERE id = 1",
            [],
        )
        .unwrap();
        let mut both = found(vec![2]);
        both.sort();
        assert_eq!(both, [inbox, junk]);
        assert_eq!(found(vec![1, 2]).len(), 2);
    }

    #[test]
    fn an_account_scope_alone_matches_nothing() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, message_id) = testutil::seed_message(&c, "a@one.dev", "anything", false);
        index_message(&c, message_id).unwrap();

        for scope in [
            ParsedQuery {
                account_id: Some(1),
                ..ParsedQuery::default()
            },
            ParsedQuery {
                account_ids: Some(vec![1]),
                ..ParsedQuery::default()
            },
        ] {
            assert!(lexical_thread_ids(&c, &scope, 20).unwrap().is_empty());
            assert!(chronological(&c, &scope, 20).unwrap().is_empty());
        }
    }

    #[test]
    fn reindex_removes_stale_contentless_fts_terms() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_, message_id) = testutil::seed_message(&c, "sender@test.dev", "Subject", false);
        messages::store_body(
            &c,
            message_id,
            Some("obsoleteuniqueterm"),
            None,
            None,
            false,
            Some("obsoleteuniqueterm"),
        )
        .unwrap();
        index_message(&c, message_id).unwrap();
        messages::store_body(
            &c,
            message_id,
            Some("replacementuniqueterm"),
            None,
            None,
            false,
            Some("replacementuniqueterm"),
        )
        .unwrap();
        index_message(&c, message_id).unwrap();

        let matches = |term: &str| {
            c.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                params![term],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(matches("obsoleteuniqueterm"), 0);
        assert_eq!(matches("replacementuniqueterm"), 1);
    }

    #[test]
    fn message_search_lists_every_matching_message_and_pages() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread_id, first) = testutil::seed_message(&c, "a@b.dev", "rosterplan draft", false);
        let (own_thread, reply) = testutil::seed_message(&c, "a@b.dev", "re: rosterplan", false);
        c.execute(
            "UPDATE messages SET thread_id = ?1, date = 2000, uid = 10000 + id WHERE id = ?2",
            params![thread_id, reply],
        )
        .unwrap();
        c.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        let (_, unrelated) = testutil::seed_message(&c, "a@b.dev", "lunch", false);
        for id in [first, reply, unrelated] {
            index_message(&c, id).unwrap();
        }
        let query = crate::search::parse("rosterplan");

        // The conversation matches once; its messages match one by one.
        assert_eq!(
            chronological_page(&c, &query, None, 10)
                .unwrap()
                .threads
                .len(),
            1
        );
        let page = chronological_message_page(&c, &query, None, 1).unwrap();
        assert_eq!(
            page.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            [reply]
        );
        let rest = chronological_message_page(&c, &query, page.next_cursor, 1).unwrap();
        assert_eq!(
            rest.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            [first]
        );
        assert!(rest.next_cursor.is_none());
    }

    /// A mail list's search says whether it lists one conversation or
    /// message, without reading the list down to it.
    #[test]
    fn a_search_tells_whether_it_lists_a_row() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (plan, first) = testutil::seed_message(&c, "a@b.dev", "rosterplan draft", false);
        let (own_thread, reply) = testutil::seed_message(&c, "a@b.dev", "thanks", false);
        c.execute(
            "UPDATE messages SET thread_id = ?1, uid = 10000 + id WHERE id = ?2",
            params![plan, reply],
        )
        .unwrap();
        c.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        let (lunch, unrelated) = testutil::seed_message(&c, "a@b.dev", "lunch", false);
        for id in [first, reply, unrelated] {
            index_message(&c, id).unwrap();
        }
        let thread = |query: &ParsedQuery, id, relaxed| {
            chronological_thread(&c, query, id, relaxed)
                .unwrap()
                .map(|thread| thread.id)
        };
        let message = |query: &ParsedQuery, id, relaxed| {
            chronological_message(&c, query, id, relaxed)
                .unwrap()
                .map(|message| message.id)
        };

        // A conversation is listed by any message of it that matches, and a
        // message by itself.
        let query = crate::search::parse("rosterplan");
        assert_eq!(thread(&query, plan, false), Some(plan));
        assert_eq!(message(&query, first, false), Some(first));
        assert_eq!(message(&query, reply, false), None);
        assert_eq!(thread(&query, lunch, false), None);
        assert_eq!(message(&query, unrelated, false), None);
        assert_eq!(thread(&query, 9999, false), None);
        assert_eq!(message(&query, 9999, false), None);

        // The search of another account does not list it.
        let mut elsewhere = query.clone();
        elsewhere.account_id = Some(2);
        assert_eq!(thread(&elsewhere, plan, false), None);
        elsewhere.account_id = None;
        elsewhere.account_ids = Some(vec![2, 3]);
        assert_eq!(message(&elsewhere, first, false), None);
        elsewhere.account_ids = Some(vec![1, 2]);
        assert_eq!(message(&elsewhere, first, false), Some(first));

        // A list whose rows match any of the words lists what has one.
        let query = crate::search::parse("rosterplan lunch");
        assert_eq!(thread(&query, plan, false), None);
        assert_eq!(thread(&query, plan, true), Some(plan));
        assert_eq!(message(&query, unrelated, false), None);
        assert_eq!(message(&query, unrelated, true), Some(unrelated));
        assert_eq!(message(&query, reply, true), None);

        // One for unread mail also tells what it listed before that was read.
        c.execute("UPDATE messages SET is_read = 1", []).unwrap();
        for text in ["rosterplan is:unread", "(rosterplan OR other) is:unread"] {
            let mut query = crate::search::parse(text);
            assert_eq!(thread(&query, plan, false), None, "{text}");
            query.read_too = true;
            assert_eq!(thread(&query, plan, false), Some(plan), "{text}");
            assert_eq!(message(&query, first, false), Some(first), "{text}");
            assert_eq!(message(&query, unrelated, false), None, "{text}");
        }

        // Once it stops matching, it is no longer listed.
        c.execute(
            "UPDATE messages SET subject = 'notes' WHERE id = ?1",
            [first],
        )
        .unwrap();
        index_message(&c, first).unwrap();
        let query = crate::search::parse("rosterplan");
        assert_eq!(thread(&query, plan, false), None);
        assert_eq!(message(&query, first, false), None);
    }

    /// Mail in two accounts and in the inbox, Trash and Spam, of which many
    /// messages share a date and a conversation. Every word is in some of it.
    fn seed_many(c: &Connection) {
        testutil::seed_account(c);
        c.execute_batch(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                 incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             SELECT 2, 'other@test.dev', provider, auth_kind, username, incoming_host,
                 incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
             FROM accounts;
             INSERT INTO folders (id, account_id, path, role) VALUES
                 (2, 1, 'Trash', 'trash'), (3, 1, 'Spam', 'spam'), (4, 2, 'INBOX', 'inbox');",
        )
        .unwrap();
        for i in 0..240_i64 {
            let subject = match i % 4 {
                0 => "roster plan",
                1 => "roster",
                2 => "plan",
                _ => "lunch",
            };
            let from = if i % 5 == 0 { "ann@b.dev" } else { "ben@b.dev" };
            let (own, id) = testutil::seed_message(c, from, subject, false);
            let folder = match i % 7 {
                5 => 2,
                6 => 3,
                0 => 4,
                _ => 1,
            };
            // Up to three messages in a conversation, and eight with a date.
            let thread = if i % 6 < 3 { own - i % 6 } else { own };
            c.execute(
                "UPDATE messages SET thread_id = ?1, folder_id = ?2, date = ?3, is_read = ?4,
                     account_id = (SELECT account_id FROM folders WHERE id = ?2)
                 WHERE id = ?5",
                params![thread, folder, 1000 + (i * 37 % 240) / 8, i % 3 == 0, id],
            )
            .unwrap();
            index_message(c, id).unwrap();
        }
    }

    /// Queries with every kind of condition, and whether any words match.
    fn queries_of_many() -> Vec<ParsedQuery> {
        let mut queries = Vec::new();
        for text in [
            "roster",
            "r",
            "plan roster",
            "roster from:ann",
            "plan is:unread in:inbox",
            "roster in:trash",
            "plan in:anywhere",
            "roster -plan",
            "nowhere",
        ] {
            let query = crate::search::parse(text);
            assert!(
                !query.fts.is_empty() && query.expression.is_none(),
                "{text}"
            );
            let mut one = query.clone();
            one.account_id = Some(2);
            let mut some = query.clone();
            some.account_ids = Some(vec![1]);
            let mut folder = query.clone();
            folder.folder_ids = Some(vec![1, 4]);
            // As once no message has every word.
            let mut relaxed = query.clone();
            relaxed.fts = relaxed.fts_or.clone();
            queries.extend([query, one, some, folder, relaxed]);
        }
        queries
    }

    /// Going through the mail by date lists what looking up every match does,
    /// on the first page and on all that follow.
    #[test]
    fn mail_by_date_gives_the_same_pages() {
        let c = testutil::conn();
        seed_many(&c);
        let mut listed = 0;
        for query in queries_of_many() {
            for limit in [1, 7, 500] {
                let threads = |by_date| {
                    let (mut pages, mut cursor) = (Vec::new(), None);
                    loop {
                        let page = chronological_page_for_query(&c, &query, cursor, limit, by_date)
                            .unwrap();
                        pages.push(page.threads.iter().map(|t| t.id).collect::<Vec<_>>());
                        cursor = page.next_cursor;
                        if cursor.is_none() {
                            return pages;
                        }
                    }
                };
                let messages = |by_date| {
                    let (mut pages, mut cursor) = (Vec::new(), None);
                    loop {
                        let page = chronological_message_page_for_query(
                            &c, &query, cursor, limit, false, by_date,
                        )
                        .unwrap();
                        pages.push(page.messages.iter().map(|m| m.id).collect::<Vec<_>>());
                        cursor = page.next_cursor.map(|cursor| cursor.position);
                        if cursor.is_none() {
                            return pages;
                        }
                    }
                };
                assert_eq!(threads(true), threads(false), "{query:?}, {limit}");
                let by_date = messages(true);
                assert_eq!(by_date, messages(false), "{query:?}, {limit}");
                listed += by_date.concat().len();
            }
        }
        assert!(listed > 1000, "{listed}");
    }

    /// By date, the mail comes in the order of an index. Only conversations
    /// with the same date are put in order, so a full page ends the search.
    #[test]
    fn mail_by_date_sorts_nothing_but_equal_dates() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        for query in queries_of_many() {
            let (sql, bind) = chronological_threads_sql(&query, true).unwrap();
            let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let bind: Vec<&dyn rusqlite::types::ToSql> = bind.iter().map(|v| v.as_ref()).collect();
            let plan = stmt
                .query_map(bind.as_slice(), |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let sorts: Vec<_> = plan
                .iter()
                .filter(|step| step.ends_with("ORDER BY"))
                .collect();
            assert_eq!(
                sorts,
                ["USE TEMP B-TREE FOR LAST TERM OF ORDER BY"],
                "{plan:?}"
            );
        }
    }

    /// Words that few messages have are looked up one by one.
    #[test]
    fn only_common_words_go_by_date() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        c.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1001)
             INSERT INTO messages_fts (rowid, subject)
             SELECT i, CASE WHEN i > 1 THEN 'roster plan' ELSE 'plan' END FROM n",
        )
        .unwrap();
        let common = |text: &str| is_common(&c, &crate::search::parse(text)).unwrap();
        assert!(!common("roster"), "1,000 messages");
        assert!(common("plan"), "1,001 messages");
        assert!(!common("roster plan"));
        assert!(common("ro"));
        assert!(!common("from:ann"));
        let mut found = crate::search::parse("plan");
        found.found = vec![1];
        assert!(!is_common(&c, &found).unwrap());
    }
}
