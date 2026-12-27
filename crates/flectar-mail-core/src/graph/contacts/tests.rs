//! Exercise the real Graph transport, SQLite migrations and contact editor.
use super::*;
use crate::{
    Core,
    accounts::credentials::DevelopmentFileCredentialStore,
    carddav::vcard,
    config::Paths,
    db::{
        repo::{carddav, contact_entries, contacts},
        testutil,
    },
    graph::test_server::{MockGraph, Request, Response, grant},
    models::{ContactRecord, ContactSync, MailProtocol},
};
use serde_json::json;
use std::sync::Arc;

const FOLDERS: &str =
    "https://graph.microsoft.com/v1.0/me/contactFolders/delta?$deltatoken=folders";
const DEFAULT: &str = "https://graph.microsoft.com/v1.0/me/contacts/delta?$deltatoken=default";
const OTHER: &str =
    "https://graph.microsoft.com/v1.0/me/contactFolders/F/contacts/delta?$deltatoken=other";

fn delta(cursor: &str, items: Vec<Value>) -> Response {
    Response::json(json!({"value":items,"@odata.deltaLink":cursor}))
}

fn status(status: u16) -> Response {
    Response {
        status,
        body: json!({"error":{"message":"private-contact-data"}}),
    }
}

fn person(id: &str, key: &str, name: &str) -> Value {
    json!({"id":id,"changeKey":key,"displayName":name,
        "parentFolderId":"root","middleName":null,"title":null,"generation":null,
        "mobilePhone":null,"jobTitle":null,"businessHomePage":null,"businessAddress":null,"otherAddress":null,
        "givenName":"Ada","surname":"Lovelace","businessPhones":["123"],"homePhones":[],
        "emailAddresses":[{"name":"Ada at work","address":"ada@example.org"}],
        "categories":["Friends"], "personalNotes":"hello","companyName":"Analytical Engines",
        "homeAddress":{"street":"10 First Street","city":"London","countryOrRegion":"UK"},
        "birthday":"1815-12-10T00:00:00Z"})
}

struct Fixture {
    core: Core,
    refresh: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            dir.path().join("credentials.json"),
        ));
        let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir.path()), credentials)
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET provider='microsoft',auth_kind='oauth2',
                 mail_protocol='graph',username=email",
                    [],
                )?;
                store::connect(conn, 1, "me@test.dev".into())?;
                Ok(())
            })
            .await
            .unwrap();
        let refresh = vcard::new_uid();
        core.tokens
            .store_initial(
                1,
                "mail-token".into(),
                Some(3600),
                Some(refresh.clone()),
                "oauth-client".into(),
                None,
            )
            .await
            .unwrap();
        grant(&refresh, "", None);
        grant(&refresh, MS_CONTACTS_SCOPE, None);
        Self {
            core,
            refresh,
            _dir: dir,
        }
    }

    async fn graph(&self, replies: Vec<Response>) -> MockGraph {
        self.core.tokens.forget_graph_contacts(1).await;
        let graph = MockGraph::start(replies).await;
        grant(&self.refresh, MS_CONTACTS_SCOPE, Some(&graph.token));
        graph
    }

    async fn run(&self, replies: Vec<Response>) -> (Result<()>, Vec<Request>) {
        let mut graph = self.graph(replies).await;
        let result = sync(&self.core.db, &self.core.bus, &self.core.tokens, 1).await;
        let requests = graph.finish().await;
        (result, requests)
    }

    async fn cycle(&self, items: Vec<Value>, more: Vec<Response>) -> Vec<Request> {
        let mut replies = vec![delta(FOLDERS, vec![]), delta(DEFAULT, items)];
        replies.extend(more);
        let (result, requests) = self.run(replies).await;
        result.unwrap();
        requests
    }

    async fn all(&self) -> Vec<ContactRecord> {
        self.core
            .db
            .read(|conn| contacts::list_records(conn, "", 100))
            .await
            .unwrap()
    }

    async fn one(&self) -> ContactRecord {
        let mut rows = self.all().await;
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    }

    async fn edit(&self, name: &str) {
        let mut record = self.one().await;
        record.name = name.into();
        self.core
            .db
            .write(move |c| contact_entries::save(c, &record))
            .await
            .unwrap();
    }

    async fn add(&self) {
        self.core
            .db
            .write(|conn| {
                let record = mapping::card(&person("local", "v1", "Ada"), "local")?;
                let entry = contact_entries::save(conn, record.record())?;
                assert!(carddav::attach_new_contact(conn, 1, entry)?);
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[test]
fn permissions_and_database_are_scoped_to_the_owner() {
    let c = testutil::conn();
    testutil::seed_account(&c);
    assert!(store::owner(&c, 1).is_err());
    c.execute(
        "UPDATE accounts SET provider='microsoft',auth_kind='oauth2'",
        [],
    )
    .unwrap();
    let mut account = crate::db::repo::accounts::get_config(&c, 1)
        .unwrap()
        .unwrap();
    assert_eq!(account.mail_protocol, MailProtocol::Imap);
    assert!(account.can_sync_outlook_contacts());
    account.settings.connection.oauth_login_email = Some("owner@test.dev".into());
    assert!(!account.can_sync_outlook_contacts());
    let email = store::owner(&c, 1).unwrap();
    store::connect(&c, 1, email.clone()).unwrap();
    let old = store::state(&c, 1).unwrap();
    carddav::disconnect(&c, 1).unwrap();
    store::connect(&c, 1, email).unwrap();
    assert!(old.session.check(&c).is_err());
    let mut dav = carddav::get_config(&c, 1).unwrap().unwrap();
    dav.kind = crate::models::CardDavKind::Generic;
    assert!(carddav::save_discovery(&c, &dav, &[], &[], false).is_err());
    carddav::disconnect(&c, 1).unwrap();
    carddav::upsert_config(&c, &dav).unwrap();
    assert!(store::owner(&c, 1).is_err());
}

#[test]
fn updates_keep_structured_data_and_local_extensions() {
    let mut value = person("id", "v1", "Ada");
    value["mobilePhone"] = json!("555");
    value["personalNotes"] = json!("line 1\nX-ATTACK:line 2");
    let card = mapping::card(&value, "uid").unwrap();
    let mut edit = card.record().clone();
    assert_eq!(edit.details.phones.len(), 2);
    assert!(edit.postal_address.contains("London"));
    assert_eq!(edit.birthday, "1815-12-10");
    assert_eq!(edit.notes, "line 1\nX-ATTACK:line 2");
    assert_eq!(mapping::patch(&edit, &value, 0).unwrap(), json!({}));
    edit.job_title = "Mathematician".into();
    assert_eq!(
        mapping::patch(&edit, &value, 0).unwrap(),
        json!({"displayName":"Ada","jobTitle":"Mathematician"})
    );
    edit.details.emails.push(crate::models::ContactValue {
        value: "second@example.org".into(),
        ..Default::default()
    });
    let patch = mapping::patch(&edit, &value, 0).unwrap();
    assert_eq!(patch["emailAddresses"][0], value["emailAddresses"][0]);
    assert!(patch.get("homeAddress").is_none());
    let local = card
        .document()
        .replace("END:VCARD", "X-CUSTOM:keep\r\nEND:VCARD");
    let server = mapping::card(&person("id", "v2", "Ada"), "uid").unwrap();
    let merged = mapping::overlay(&local, &server).unwrap();
    assert!(merged.document().contains("X-CUSTOM:keep"));
    assert_eq!(merged.record().notes, "hello");
    assert_eq!(merged.record().details.phones.len(), 1);
    edit.birthday = "not a date".into();
    assert!(mapping::patch(&edit, &value, 0).is_err());
}

#[test]
fn a_name_edit_sends_the_parts_it_changed() {
    let value = person("id", "v1", "Ada Lovelace");
    let card = mapping::card(&value, "uid").unwrap();
    let before = card.record().details.name_parts.clone().unwrap();
    assert_eq!(
        (&before.given[..], &before.surname[..]),
        ("Ada", "Lovelace")
    );
    let mut edit = card.record().clone();
    edit.name = "Ada King, Jr.".into();
    let parts = edit.details.name_parts.as_mut().unwrap();
    parts.surname = "King".into();
    parts.suffix = "Jr.".into();
    let changes = before.changes(parts);
    assert_eq!(
        mapping::patch(&edit, &value, changes).unwrap(),
        json!({"displayName":"Ada King, Jr.","surname":"King","generation":"Jr."})
    );
    // Parts that differ without an edit here are older than Outlook's.
    edit.name = "Ada Lovelace".into();
    assert_eq!(mapping::patch(&edit, &value, 0).unwrap(), json!({}));
    // A new contact has all of its parts.
    let created = mapping::patch(&edit, &Value::Null, 0).unwrap();
    assert_eq!(created["givenName"], "Ada");
    assert_eq!(created["surname"], "King");
    assert_eq!(created["generation"], "Jr.");
    assert!(created.get("middleName").is_none());
}

/// Earlier versions sent Outlook an imported contact's display name alone.
#[test]
fn name_parts_that_only_this_device_has_stay_and_are_sent() {
    let mut value = person("id", "v2", "Ada Lovelace");
    value["givenName"] = Value::Null;
    value["surname"] = Value::Null;
    let local = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:uid\r\nFN:Ada Lovelace\r\nN:Lovelace;Ada;;;\r\nEND:VCARD\r\n";
    let answer = mapping::card(&value, "uid").unwrap();
    let merged = mapping::overlay(local, &answer).unwrap();
    assert!(
        merged.document().contains("N:Lovelace;Ada;;;\r\n"),
        "{}",
        merged.document()
    );
    let mut edit = merged.record().clone();
    edit.notes = "Met in Turin".into();
    assert_eq!(
        mapping::patch(&edit, &value, 0).unwrap(),
        json!({"displayName":"Ada Lovelace","personalNotes":"Met in Turin",
            "givenName":"Ada","surname":"Lovelace"})
    );
    // The whole name in the given name's place says nothing Outlook lacks.
    edit.details.name_parts = Some(crate::models::ContactName {
        given: "Ada Lovelace".into(),
        ..Default::default()
    });
    assert_eq!(
        mapping::patch(&edit, &value, 0).unwrap(),
        json!({"displayName":"Ada Lovelace","personalNotes":"Met in Turin"})
    );

    // Renamed in Outlook, the contact has the name it has there.
    value["displayName"] = json!("Ada King");
    let renamed = mapping::card(&value, "uid").unwrap();
    let merged = mapping::overlay(local, &renamed).unwrap();
    assert!(
        merged.document().contains("FN:Ada King\r\nN:;;;;\r\n"),
        "{}",
        merged.document()
    );
}

#[test]
fn a_name_without_parts_is_created_as_a_display_name_alone() {
    let mut record = mapping::card(&person("id", "v1", "Acme Widgets GmbH"), "uid")
        .unwrap()
        .record()
        .clone();
    record.details.name_parts = Some(Default::default());
    let record = vcard::parse(&vcard::serialize(&record, "new")).unwrap();
    let created = mapping::patch(&record, &Value::Null, 0).unwrap();
    assert_eq!(created["displayName"], "Acme Widgets GmbH");
    for part in ["title", "givenName", "middleName", "surname", "generation"] {
        assert!(created.get(part).is_none(), "{part}");
    }
}

#[test]
fn a_refresh_keeps_surnames_that_outlook_has_in_one_field() {
    let mut value = person("id", "v2", "Ana García López");
    value["givenName"] = json!("Eva");
    value["surname"] = json!("García López");
    let remote = mapping::card(&value, "uid").unwrap();
    let local = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:uid\r\nFN:Ana García López\r\nN:García,López;Ana;;;;López;\r\nEND:VCARD\r\n";
    let merged = mapping::overlay(local, &remote).unwrap();
    assert!(
        merged
            .document()
            .contains("N:García,López;Eva;;;;López;\r\n"),
        "{}",
        merged.document()
    );
    value["surname"] = json!("Ruiz");
    let remote = mapping::card(&value, "uid").unwrap();
    let merged = mapping::overlay(local, &remote).unwrap();
    assert!(
        merged.document().contains("N:Ruiz;Eva;;;;;\r\n"),
        "{}",
        merged.document()
    );
}

#[test]
fn cursor_validation_binds_origin_collection_and_case_sensitive_folder() {
    let c = Collection::Contacts(Some("F"));
    assert!(c.cursor(OTHER).is_ok());
    assert!(c.cursor("https://graph.microsoft.com/v1.0/users('owner')/contactFolders('F')/contacts/delta?$deltatoken=x").is_ok());
    for bad in [
        DEFAULT,
        FOLDERS,
        "https://attacker.example/v1.0/me/contactFolders/F/contacts/delta",
        "https://graph.microsoft.com/v1.0/me/contactFolders/f/contacts/delta",
        "https://graph.microsoft.com/v1.0/me/messages/delta",
    ] {
        assert!(c.cursor(bad).is_err());
    }
}

#[tokio::test]
async fn follows_pages_atomically_and_moves_immutable_contacts_across_folders() {
    let f = Fixture::new().await;
    let next = "https://graph.microsoft.com/v1.0/me/contacts/delta?$skiptoken=A%2BB";
    let p = person("id", "v1", "Ada");
    let first = || Response::json(json!({"value":[p],"@odata.nextLink":next}));
    let (result, _) = f
        .run(vec![delta(FOLDERS, vec![]), first(), status(503)])
        .await;
    assert!(
        !result
            .unwrap_err()
            .to_string()
            .contains("private-contact-data")
    );
    assert!(f.all().await.is_empty());
    assert!(
        f.core
            .db
            .read(|c| Ok(store::state(c, 1)?.folder_delta))
            .await
            .unwrap()
            .is_none()
    );
    let (result, requests) = f
        .run(vec![
            delta(FOLDERS, vec![json!({"id":"F","displayName":"Family"})]),
            first(),
            delta(DEFAULT, vec![]),
            delta(OTHER, vec![]),
        ])
        .await;
    result.unwrap();
    assert!(requests[2].path.ends_with("$skiptoken=A%2BB"));
    assert!(
        requests
            .iter()
            .all(|r| r.headers.contains("IdType=\"ImmutableId\""))
    );
    let original = f.one().await;
    assert_eq!(original.email, "ada@example.org");
    let (result, requests) = f
        .run(vec![
            delta(FOLDERS, vec![]),
            delta(
                DEFAULT,
                vec![json!({"id":"id","@removed":{"reason":"deleted"}})],
            ),
            delta(OTHER, vec![p]),
        ])
        .await;
    result.unwrap();
    assert!(requests[1].path.ends_with("$deltatoken=default"));
    let moved = f.one().await;
    assert_eq!(moved.id, original.id);
    assert!(moved.details.source.unwrap().contains("Family"));
    let (result, _) = f
        .run(vec![
            delta(FOLDERS, vec![json!({"id":"F","@removed":{}})]),
            delta(DEFAULT, vec![]),
        ])
        .await;
    result.unwrap();
    assert_eq!(f.one().await.details.sync, ContactSync::Unavailable);
}

#[tokio::test]
async fn sparse_deltas_expiry_and_server_deletes_preserve_pending_edits() {
    let f = Fixture::new().await;
    let item = person("A/B", "v1", "Ada");
    let requests = f
        .cycle(
            vec![json!({"id":"A/B","changeKey":"v1"})],
            vec![Response::json(item)],
        )
        .await;
    assert!(requests[2].path.contains("contacts/A%2FB?"));
    f.edit("Local Ada").await;
    let (result, requests) = f
        .run(vec![
            delta(FOLDERS, vec![]),
            status(410),
            delta(DEFAULT, vec![]),
        ])
        .await;
    result.unwrap();
    assert!(!requests[2].path.contains("deltatoken"));
    let record = f.one().await;
    assert_eq!(record.name, "Local Ada");
    assert_eq!(record.details.sync, ContactSync::Conflict);
    f.core
        .db
        .write(move |c| carddav::resolve_conflict(c, record.id, record.details.revision, false))
        .await
        .unwrap();
    assert!(f.all().await.is_empty());
}

#[tokio::test]
async fn edits_and_deletes_use_conditional_writes_and_never_blindly_overwrite() {
    let f = Fixture::new().await;
    let original = person("A", "v1", "Ada");
    f.cycle(vec![original.clone()], vec![]).await;
    f.edit("Local Ada").await;
    let changed = person("A", "v2", "Server Ada");
    let requests = f
        .cycle(
            vec![],
            vec![
                Response::json(original),
                status(412),
                Response::json(changed.clone()),
            ],
        )
        .await;
    assert_eq!(requests[3].method, "PATCH");
    assert_eq!(requests[3].body, json!({"displayName":"Local Ada"}));
    assert!(
        requests[3]
            .headers
            .to_lowercase()
            .contains("if-match: w/\"v1\"")
    );
    let local = f.one().await;
    assert_eq!(local.details.sync, ContactSync::Conflict);
    f.core
        .db
        .write(move |c| carddav::resolve_conflict(c, local.id, local.details.revision, true))
        .await
        .unwrap();
    let saved = person("A", "v3", "Local Ada");
    let requests = f
        .cycle(
            vec![],
            vec![Response::json(changed), Response::json(saved.clone())],
        )
        .await;
    assert!(
        requests[3]
            .headers
            .to_lowercase()
            .contains("if-match: w/\"v2\"")
    );
    let synced = f.one().await;
    assert_eq!(synced.details.sync, ContactSync::Synced);
    f.core
        .db
        .write(move |c| contact_entries::delete(c, synced.id, synced.details.revision))
        .await
        .unwrap();
    let requests = f
        .cycle(vec![], vec![Response::json(saved), status(204)])
        .await;
    assert_eq!(requests[3].method, "DELETE");
    assert!(
        requests[3]
            .headers
            .to_lowercase()
            .contains("if-match: w/\"v3\"")
    );
    assert!(f.all().await.is_empty());
}

#[tokio::test]
async fn missing_post_response_recovers_by_marker_without_replaying_or_losing_edits() {
    let f = Fixture::new().await;
    f.add().await;
    let (result, requests) = f
        .run(vec![
            delta(FOLDERS, vec![]),
            delta(DEFAULT, vec![]),
            status(0),
        ])
        .await;
    assert!(result.is_err());
    assert_eq!(requests[2].method, "POST");
    let marker = requests[2].body["singleValueExtendedProperties"][0]["value"]
        .as_str()
        .unwrap();
    assert!(marker.starts_with("urn:uuid:"));
    f.edit("Later").await;
    let p = person("new", "v1", "Ada");
    let (result, requests) = f
        .run(vec![
            Response::json(json!({"value":[p]})),
            delta(FOLDERS, vec![]),
            delta(DEFAULT, vec![p.clone()]),
            Response::json(p),
            Response::json(person("new", "v2", "Later")),
        ])
        .await;
    result.unwrap();
    assert!(requests[0].path.contains(&marker.replace(':', "%3A")));
    assert!(!requests.iter().any(|r| r.method == "POST"));
    assert_eq!(requests[4].method, "PATCH");
    assert_eq!(f.one().await.name, "Later");
}

#[tokio::test]
async fn scope_denial_and_throttling_do_not_consume_pending_work() {
    let f = Fixture::new().await;
    f.add().await;
    assert!(matches!(
        sync(&f.core.db, &f.core.bus, &f.core.tokens, 1).await,
        Err(CoreError::NeedsReauth)
    ));
    let (result, _) = f
        .run(vec![
            delta(FOLDERS, vec![]),
            delta(DEFAULT, vec![]),
            status(429),
        ])
        .await;
    assert!(
        matches!(result,Err(CoreError::RateLimited{retry_after:Some(d),..}) if d.as_secs()==37)
    );
    assert_eq!(f.one().await.details.sync, ContactSync::Pending);
    let response = Response {
        status: 201,
        body: person("new", "v1", "Ada"),
    };
    let sent = f.cycle(vec![], vec![response]).await;
    assert_eq!(sent[2].method, "POST");
    assert_eq!(f.one().await.details.sync, ContactSync::Synced);
    f.core.disconnect_carddav(1).await.unwrap();
    assert_eq!(f.one().await.details.sync, ContactSync::Local);
    f.core
        .db
        .write(|c| store::connect(c, 1, "me@test.dev".into()))
        .await
        .unwrap();
    f.cycle(vec![person("new", "v1", "Ada")], vec![]).await;
    assert_eq!(f.one().await.details.sync, ContactSync::Synced);
}

#[tokio::test]
async fn connecting_probes_before_saving_and_starts_the_worker_on_success() {
    let f = Fixture::new().await;
    f.core.disconnect_carddav(1).await.unwrap();
    let mut denied = f.graph(vec![status(403)]).await;
    let result = f
        .core
        .connect_outlook_contacts(1, |_| panic!("already consented"))
        .await;
    assert!(matches!(result, Err(CoreError::NeedsReauth)));
    assert!(f.core.list_carddav_connections().await.unwrap().is_empty());
    assert!(
        denied.finish().await[0]
            .path
            .starts_with("/v1.0/me/contacts?")
    );

    let mut graph = f
        .graph(vec![
            Response::json(json!({"value":[]})),
            delta(FOLDERS, vec![]),
            delta(DEFAULT, vec![person("A", "v1", "Ada")]),
        ])
        .await;
    let books = f
        .core
        .connect_outlook_contacts(1, |_| panic!("already consented"))
        .await
        .unwrap();
    assert!(books[0].is_default);
    let requests = graph.finish().await;
    assert!(
        requests
            .iter()
            .all(|r| r.headers.contains(&format!("Bearer {}", graph.token)))
    );
    assert_eq!(
        f.core.tokens.graph_mail_token(1).await.unwrap(),
        "mail-token"
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while f.all().await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    f.core.set_account_carddav_enabled(1, false).await.unwrap();
    assert!(!f.core.list_carddav_connections().await.unwrap()[0].enabled);
    assert_eq!(f.one().await.name, "Ada");
}

#[tokio::test]
async fn a_bad_final_cursor_never_commits_and_a_repeated_next_link_stops() {
    let f = Fixture::new().await;
    let (result, _) = f
        .run(vec![
            delta(FOLDERS, vec![]),
            delta(OTHER, vec![person("A", "v1", "Ada")]),
        ])
        .await;
    assert!(result.is_err());
    let page = || Response::json(json!({"value":[],"@odata.nextLink":DEFAULT}));
    let (result, _) = f.run(vec![delta(FOLDERS, vec![]), page(), page()]).await;
    assert!(result.is_err());
    assert!(f.all().await.is_empty());
}

#[tokio::test]
async fn a_rejected_create_can_be_corrected_but_an_unconfirmed_one_is_never_replayed() {
    let f = Fixture::new().await;
    f.add().await;
    f.cycle(vec![], vec![status(400)]).await;
    let rejected = f.one().await;
    assert!(matches!(rejected.details.sync, ContactSync::Failed(_)));
    assert!(!rejected.details.read_only);
    f.edit("Corrected").await;
    let (result, requests) = f
        .run(vec![
            delta(FOLDERS, vec![]),
            delta(DEFAULT, vec![]),
            status(502),
        ])
        .await;
    assert!(result.is_err());
    assert_eq!(requests[2].body["displayName"], "Corrected");
    let (result, requests) = f
        .run(vec![
            Response::json(json!({"value":[]})),
            delta(FOLDERS, vec![]),
            delta(DEFAULT, vec![]),
        ])
        .await;
    result.unwrap();
    assert!(requests.iter().all(|r| r.method == "GET"));
    assert!(matches!(f.one().await.details.sync, ContactSync::Failed(_)));
}
