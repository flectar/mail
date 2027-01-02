//! The same messages through Gmail's API and over IMAP, compared column by
//! column. They are made up, and their parts are out of the ordinary. The
//! file holds what both servers answer for each.

use super::all_mail::AllMail;
use super::idle::tests::{Server, with_token};
use super::prefetch::{self, Walk};
use super::search_tests::stand_in_answering;
use super::*;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, types::Value as Sql};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
struct Odd {
    name: String,
    /// What the API answers for the whole message.
    full: Value,
    /// The fields of its header, as the API's metadata has them.
    headers: Value,
    /// The files that the API names by an id, by that.
    files: HashMap<String, String>,
    raw: String,
    structure: String,
    sections: HashMap<String, Section>,
    labels: String,
    seen: bool,
    arrived: String,
}

/// A section of the message as it is on the way.
#[derive(Deserialize)]
#[serde(untagged)]
enum Section {
    /// Where the message has it, and how long it is.
    At(usize, usize),
    As(String),
}

impl Odd {
    fn id(&self) -> &str {
        self.full["id"].as_str().unwrap()
    }

    fn raw(&self) -> Vec<u8> {
        STANDARD.decode(&self.raw).unwrap()
    }

    fn metadata(&self, names: &[String]) -> Value {
        let asked = |field: &&Value| {
            let name = field["name"].as_str().unwrap();
            names.iter().any(|asked| asked.eq_ignore_ascii_case(name))
        };
        let headers: Vec<&Value> = self.headers.as_array().unwrap().iter().collect();
        let headers: Vec<&Value> = headers.into_iter().filter(asked).collect();
        let mut metadata = self.full.clone();
        let kind = self.full["payload"]["mimeType"].clone();
        metadata["payload"] = json!({"partId": "", "mimeType": kind, "headers": headers});
        metadata
    }

    /// What IMAP has as `BODY[name]`.
    fn section(&self, name: &str) -> Vec<u8> {
        let raw = self.raw();
        let end = raw.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 2;
        if let Some(names) = name.strip_prefix("HEADER.FIELDS (") {
            let names: Vec<&str> = names.trim_end_matches(')').split(' ').collect();
            let mut wanted = false;
            let mut fields = Vec::new();
            for line in raw[..end].split_inclusive(|byte| *byte == b'\n') {
                if !line.starts_with(b" ") && !line.starts_with(b"\t") {
                    let field = line.split(|byte| *byte == b':').next().unwrap();
                    wanted = names
                        .iter()
                        .any(|name| name.as_bytes().eq_ignore_ascii_case(field));
                }
                if wanted {
                    fields.extend_from_slice(line);
                }
            }
            fields.extend_from_slice(b"\r\n");
            return fields;
        }
        match name {
            "" => raw,
            "TEXT" => raw[end + 2..].to_vec(),
            name => match &self.sections[name] {
                Section::At(at, length) => raw[*at..at + length].to_vec(),
                Section::As(text) => text.clone().into_bytes(),
            },
        }
    }

    /// The answer to a FETCH of `query`.
    fn fetched(&self, uid: usize, query: &str) -> Vec<u8> {
        let id = |name: &str| u64::from_str_radix(self.full[name].as_str().unwrap(), 16).unwrap();
        let mut answer = format!("* {uid} FETCH (UID {uid}");
        for (item, value) in [
            ("X-GM-MSGID", id("id").to_string()),
            ("X-GM-THRID", id("threadId").to_string()),
            ("X-GM-LABELS", format!("({})", self.labels)),
            ("FLAGS", if self.seen { "(\\Seen)" } else { "()" }.into()),
            ("INTERNALDATE", format!("\"{}\"", self.arrived)),
            ("RFC822.SIZE", self.raw().len().to_string()),
            ("BODYSTRUCTURE", self.structure.clone()),
        ] {
            if query.contains(item) {
                answer += &format!(" {item} {value}");
            }
        }
        let mut answer = answer.into_bytes();
        for item in query.split("BODY.PEEK[").skip(1) {
            let name = item.split(']').next().unwrap();
            let section = self.section(name);
            answer.extend(format!(" BODY[{name}] {{{}}}\r\n", section.len()).bytes());
            answer.extend(section);
        }
        answer.extend_from_slice(b")\r\n");
        answer
    }
}

fn imap_answer(mail: &[Odd], command: &str) -> Option<Vec<u8>> {
    if command.starts_with("LIST") {
        let folder = "* LIST (\\All \\HasNoChildren) \"/\" \"[Gmail]/All Mail\"\r\n";
        return Some(folder.into());
    }
    let (set, query) = command.strip_prefix("UID FETCH ")?.split_once(' ')?;
    let asked = |uid: usize| {
        set.split(',').any(|range| {
            let (first, last) = range.split_once(':').unwrap_or((range, range));
            (first.parse().unwrap()..=last.parse().unwrap_or(usize::MAX)).contains(&uid)
        })
    };
    let messages = (1..).zip(mail).filter(|(uid, _)| asked(*uid));
    Some(
        messages
            .flat_map(|(uid, one)| one.fetched(uid, query))
            .collect(),
    )
}

fn api_answer(mail: &[Odd], target: &str) -> Option<Value> {
    let path = target.split_once("/messages/")?.1;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let (id, file) = path.split_once("/attachments/").unwrap_or((path, ""));
    let one = mail.iter().find(|one| one.id() == id)?;
    if !file.is_empty() {
        return Some(json!({"data": one.files.get(file)?}));
    }
    assert_eq!(query, "format=raw");
    Some(json!({"id": id, "raw": URL_SAFE_NO_PAD.encode(one.raw())}))
}

/// An account with its labels, in a store of its own.
async fn account() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, mut config) = with_token().await;
    config.settings.mail_history = MailHistory::All;
    let labels = ["INBOX", "SENT", "SPAM", "TRASH", "DRAFT"].map(|name| GmailLabel {
        id: name.into(),
        name: name.into(),
        kind: "system".into(),
        background_color: None,
        text_color: None,
        list_visibility: LabelListVisibility::Show,
    });
    store_labels(&ctx, config.id, labels.into()).await.unwrap();
    // Texts wait until all headers are in.
    let account_id = config.id;
    let headers_in = ctx.db.write(move |conn| {
        conn.execute(
            "INSERT INTO gmail_sync_state (account_id, generation, backfill_done, updated_at)
             VALUES (?1, 1, 1, 0)",
            [account_id],
        )?;
        Ok(())
    });
    headers_in.await.unwrap();
    (dir, ctx, config)
}

async fn store_headers(ctx: &SyncCtx, config: &AccountConfig, resources: &[Value]) {
    store_resources(
        ctx,
        config,
        resources,
        None,
        Extent::Part,
        false,
        None,
        Arrivals::None,
    )
    .await
    .unwrap();
}

/// The texts of `mail` as the API brings them.
async fn store_texts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    api: &GmailApi,
    base: &str,
    mail: impl Iterator<Item = &Odd>,
) {
    for one in mail {
        let body = hydrate_at(ctx, config, api, base, &one.full, false).await;
        let body = body.unwrap_or_else(|error| panic!("{}: {error}", one.name));
        store_hydrated_bodies(ctx, config, vec![(one.id().to_owned(), body)])
            .await
            .unwrap();
    }
}

async fn all_fields(ctx: &SyncCtx, config: &AccountConfig, id: &str) -> Fields {
    let (account_id, id) = (config.id, id.to_owned());
    let read = ctx.db.read(move |conn| fields(conn, account_id, &id));
    read.await.unwrap()
}

/// A value of the store, in an order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Nothing,
    Number(i64),
    Words(String),
    Bytes(Vec<u8>),
}

impl From<Sql> for Held {
    fn from(value: Sql) -> Self {
        match value {
            Sql::Null => Self::Nothing,
            Sql::Integer(number) => Self::Number(number),
            Sql::Real(number) => Self::Words(number.to_string()),
            Sql::Text(words) => Self::Words(words),
            Sql::Blob(bytes) => Self::Bytes(bytes),
        }
    }
}

/// What the store has of a message, by the table and the column.
type Fields = BTreeMap<String, Vec<Held>>;

/// Columns that say nothing of the message: ids and times of this device.
const OWN: [&str; 17] = [
    "id",
    "account_id",
    "thread_id",
    "folder_id",
    "folder_since",
    "label_id",
    "message_id",
    "body_id",
    "raw_path",
    "file_path",
    "created_at",
    "updated_at",
    "fetched_at",
    "gmail_sync_generation",
    "embedding_state",
    "relink_pending",
    "parent_id",
];

/// All that a store has of the message `id`, by the table and the column.
fn fields(conn: &mut Connection, account_id: i64, id: &str) -> Result<Fields> {
    let mut found = Fields::new();
    let local: Option<i64> = conn
        .query_row(
            "SELECT id FROM messages WHERE account_id = ?1 AND gm_msgid = ?2",
            rusqlite::params![account_id, id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(local) = local else {
        return Ok(found);
    };
    for table in ["messages", "message_bodies", "attachments"] {
        let key = if table == "messages" {
            "id"
        } else {
            "message_id"
        };
        let mut rows = conn.prepare(&format!("SELECT * FROM {table} WHERE {key} = ?1"))?;
        let names: Vec<String> = rows.column_names().map(str::to_owned).collect();
        let mut rows = rows.query([local])?;
        while let Some(row) = rows.next()? {
            for (at, name) in names.iter().enumerate() {
                // The Message-ID is one of the message's own fields.
                if OWN.contains(&name.as_str()) && !(table == "messages" && name == "message_id") {
                    continue;
                }
                let field = found.entry(format!("{table}.{name}")).or_default();
                field.push(row.get::<_, Sql>(at)?.into());
            }
        }
    }
    for (what, sql) in [
        (
            // Without the app's own, which go by the rest of the mail as well.
            "labels",
            "SELECT l.name FROM message_labels ml JOIN labels l ON l.id = ml.label_id
             WHERE ml.message_id = ?1 AND l.is_auto = 0",
        ),
        (
            "folders",
            "SELECT f.path FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
             WHERE mf.message_id = ?1",
        ),
    ] {
        let mut names = conn.prepare(sql)?;
        let names = names.query_map([local], |row| Ok(Held::Words(row.get(0)?)))?;
        found.insert(what.into(), names.collect::<rusqlite::Result<_>>()?);
    }
    Ok(found)
}

const ARRIVED: &str = "messages.internal_date";

/// The values of a column, in an order that doesn't depend on the rows'.
fn sorted(fields: &Fields, name: &str) -> Vec<Held> {
    let mut values = fields.get(name).cloned().unwrap_or_default();
    if name == ARRIVED {
        // IMAP tells the time of arrival in whole seconds.
        for value in &mut values {
            if let Held::Number(time) = value {
                *time = time.div_euclid(1000);
            }
        }
    }
    values.sort_unstable();
    values
}

/// The columns in which the message over IMAP, `here`, isn't as the API has
/// it.
fn different(here: &Fields, there: &Fields) -> Vec<String> {
    let by_part = |value: &Held| matches!(value, Held::Words(name) if name.contains(crate::mime::as_gmail::PART_NAME));
    here.keys()
        .chain(there.keys().filter(|name| !here.contains_key(*name)))
        .filter(|name| {
            let here = sorted(here, name);
            // A file is named by its part here, and loads by that name.
            let mut named = here
                .iter()
                .filter(|value| **value != Held::Nothing)
                .peekable();
            let by_part = named.peek().is_some() && named.all(by_part);
            !by_part && here != sorted(there, name)
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn odd_messages_are_the_same_over_imap_as_through_the_api() {
    let mail: Vec<Odd> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/gmail-odd-messages.json"
    ))
    .unwrap();
    let mail = Arc::new(mail);
    let (origin, _) = stand_in_answering({
        let mail = mail.clone();
        move |(_, target, _)| match api_answer(&mail, target) {
            Some(answer) => (200, "application/json".into(), answer.to_string()),
            None => (404, "application/json".into(), "{}".into()),
        }
    })
    .await;
    let base = format!("{origin}/gmail/v1/users/me");

    let (_there, there, config) = account().await;
    let api = GmailApi::new(there.clone(), config.clone()).unwrap();
    let names = api.metadata_headers();
    let headers: Vec<Value> = mail.iter().map(|one| one.metadata(&names)).collect();
    store_headers(&there, &config, &headers).await;
    store_texts(&there, &config, &api, &base, mail.iter()).await;

    let (_here, here, config) = account().await;
    let server = Server::start(false).await;
    server.answer_with({
        let mail = mail.clone();
        move |command| imap_answer(&mail, command)
    });
    let mut all = AllMail::open_at(&here, &config, server.endpoint())
        .await
        .unwrap();
    let ids: Vec<String> = mail.iter().map(|one| one.id().to_owned()).collect();
    let mut headers = all.metadata(&ids, &names, &HashMap::new()).await.unwrap();
    let headers: Vec<Value> = ids.iter().filter_map(|id| headers.remove(id)).collect();
    assert_eq!(headers.len(), mail.len());
    store_headers(&here, &config, &headers).await;
    let account_id = config.id;
    let queue = here
        .db
        .read(move |conn| prefetch::queue(conn, account_id, None, 1000))
        .await
        .unwrap();
    assert_eq!(queue.len(), mail.len());
    let left = all
        .texts(&here, &config, queue, &mut Walk::default())
        .await
        .unwrap();
    all.close().await;
    let left: Vec<&Odd> = left
        .iter()
        .map(|left| mail.iter().find(|one| one.id() == left.gm_msgid).unwrap())
        .collect();
    let names: Vec<&str> = left.iter().map(|one| one.name.as_str()).collect();
    assert_eq!(names, ["broken base64"]);
    let api = GmailApi::new(here.clone(), config.clone()).unwrap();
    store_texts(&here, &config, &api, &base, left.into_iter()).await;

    // Text that names no encoding or a wrong one loses letters on the way
    // through the API, which makes UTF-8 of it. IMAP has the sender's own.
    let better = [
        ("latin1 without a name", "Grüße aus Köln und München"),
        ("wrong name of the encoding", "Größe"),
    ];
    for one in mail.iter() {
        let over_imap = all_fields(&here, &config, one.id()).await;
        let over_api = all_fields(&there, &config, one.id()).await;
        let mut names = different(&over_imap, &over_api);
        // IMAP tells the size of a file on the way only, and the rest is
        // worked out.
        if let Some(at) = names.iter().position(|name| name == "attachments.size") {
            names.remove(at);
            let (one_way, other) = (sizes(&over_imap), sizes(&over_api));
            assert_eq!(one_way.len(), other.len(), "{}", one.name);
            for (size, right) in one_way.iter().zip(&other) {
                assert!(size.abs_diff(*right) <= 2, "{}: {size} {right}", one.name);
            }
        }
        if let Some((_, text)) = better.iter().find(|(name, _)| *name == one.name) {
            let [Held::Words(here)] = &over_imap["message_bodies.text_body"][..] else {
                panic!("{}: no text", one.name);
            };
            assert_eq!(here.trim(), *text);
            names.retain(|name| name != "messages.snippet" && !name.starts_with("message_bodies."));
        }
        assert!(names.is_empty(), "{}: {names:?}", one.name);
    }
}

fn sizes(fields: &Fields) -> Vec<i64> {
    let sizes = fields["attachments.size"].iter().map(|size| match size {
        Held::Number(size) => *size,
        other => panic!("not a size: {other:?}"),
    });
    sizes.collect()
}
