use super::*;
use crate::db::repo;
use crate::mime::ParsedHeaders;
use crate::sync::ingest::{Delivery, Importer};
use std::collections::HashMap;
use std::sync::Mutex;

const CERTIFICATE: &[u8] = include_bytes!("../../tests/fixtures/bimi/digicert.pem");
/// 2026-12-24, when the fixtures hold.
const THEN: u64 = 1_798_070_400;
const REJECT: &str = "v=DMARC1; p=reject";

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

/// A network that says what it is told to, and notes what it was asked.
#[derive(Default)]
struct Answers {
    /// Names not in here don't exist.
    texts: HashMap<String, Vec<String>>,
    /// Lookups fail for these.
    unread: Vec<String>,
    certificates: HashMap<String, Vec<u8>>,
    lists_fail: bool,
    asked: Mutex<Vec<String>>,
}

impl Answers {
    fn publishing(records: &[(&str, &str)]) -> Self {
        let texts = records
            .iter()
            .map(|(name, text)| ((*name).to_owned(), vec![(*text).to_owned()]))
            .collect();
        Self {
            texts,
            ..Self::default()
        }
    }

    /// A company with a certificate, as it was published.
    fn certified() -> Self {
        let address = "https://logo.digicert.com/a.pem";
        let record = format!("v=BIMI1; l=https://logo.digicert.com/a.svg; a={address}");
        let mut answers = Self::publishing(&[
            ("_dmarc.digicert.com", REJECT),
            ("default._bimi.digicert.com", &record),
        ]);
        let certificate = CERTIFICATE.to_vec();
        answers.certificates.insert(address.into(), certificate);
        answers
    }

    fn note(&self, asked: &str) {
        self.asked.lock().unwrap().push(asked.to_owned());
    }

    /// What was asked since the last time.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

impl Source for Answers {
    fn now(&self) -> UnixTime {
        UnixTime::since_unix_epoch(Duration::from_secs(THEN))
    }

    async fn texts(&self, name: String) -> Option<Vec<String>> {
        self.note(&name);
        if self.unread.contains(&name) {
            return None;
        }
        Some(self.texts.get(&name).cloned().unwrap_or_default())
    }

    async fn certificate(&self, url: &Url) -> Result<Option<Vec<u8>>> {
        self.note(url.as_str());
        let found = self.certificates.get(url.as_str()).cloned();
        found
            .map(Some)
            .ok_or_else(|| CoreError::Network("the server answered 503".into()))
    }

    async fn list(&self, addresses: &[String]) -> Result<Vec<u8>> {
        self.note(&addresses[0]);
        if self.lists_fail {
            return Err(CoreError::Network("no answer".into()));
        }
        Ok(list(addresses))
    }
}

/// The published list that `addresses` hold: its issuer's, or its root's.
fn list(addresses: &[String]) -> Vec<u8> {
    let chain = Chain::from_pem(CERTIFICATE).unwrap();
    let now = UnixTime::since_unix_epoch(Duration::from_secs(THEN));
    let needed = chain.revocation_lists(&["digicert.com"], now).unwrap();
    if needed[0] == addresses {
        include_bytes!("../../tests/fixtures/bimi/digicert-issuer.crl").to_vec()
    } else {
        include_bytes!("../../tests/fixtures/bimi/digicert-root.crl").to_vec()
    }
}

/// Makes a file as old as `age`.
fn set_age(path: &Path, age: Duration) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
}

/// A logo says the mail is the company's, so mail has to have passed DMARC
/// for the company's domain. Microsoft's own check alone doesn't say that.
#[test]
fn only_mail_that_passed_dmarc_gets_a_logo() {
    use SenderVerification::*;
    let domain = |verification| logo_domain("news@Mail.shop.co.uk", true, verification);
    for verification in [Domain, Bimi, Brand] {
        assert_eq!(domain(verification).as_deref(), Some("mail.shop.co.uk"));
    }
    for verification in [None, Microsoft] {
        assert_eq!(domain(verification), Option::None);
    }
}

/// The headers of a brand's mail that passed, by the field of `server`.
fn headers(server: &str, from: &str) -> ParsedHeaders {
    let raw = format!(
        "Authentication-Results: {server}; dkim=pass header.d=brand.example; \
         dmarc=pass header.from=brand.example\r\n{from}To: me@test.dev\r\nSubject: News\r\n\
         Message-ID: <1@brand.example>\r\nDate: Thu, 24 Dec 2026 10:00:00 +0000\r\n\r\nHi"
    );
    crate::mime::parse_message(raw.as_bytes()).unwrap().headers
}

/// The list's row of a message the inbox of account 1 receives, in a
/// conversation with those before it, and what is stored of its sender.
struct Delivered {
    logo_domain: Option<String>,
    sender_verification: SenderVerification,
}

fn delivered(conn: &rusqlite::Connection, uid: i64, headers: &ParsedHeaders) -> Delivered {
    let delivery = Delivery {
        folder_id: 1,
        folder_role: Some("inbox"),
        uid: Some(uid),
        received_ms: None,
        seen: false,
        flagged: false,
        draft: false,
        has_attachments: false,
        size: None,
        receipt_handled: true,
    };
    let mut importer = Importer::new(conn, 1).unwrap();
    let stored = importer.insert(conn, headers, &delivery).unwrap();
    let row = repo::threads::get_summary(conn, stored.thread_id).unwrap();
    let detail = repo::messages::detail(conn, stored.message_id).unwrap();
    Delivered {
        logo_domain: row.unwrap().logo_domain,
        sender_verification: detail.sender_verification,
    }
}

/// A logo shows in the kinds of account whose senders count as verified, and
/// in no other.
#[test]
fn a_logo_shows_only_where_the_account_s_server_verifies_senders() {
    use crate::db::repo::messages::note_copied_authentication_results;

    const GMAIL: &str = "mx.google.com";
    const MICROSOFT: &str = "mx.microsoft.com 1";
    let accounts = [
        // The account's provider, protocol and server, and the field's server.
        ("gmail", "gmail", "imap.gmail.com", GMAIL, true),
        ("gmail", "gmail", "imap.gmail.com", "mx.example", false),
        ("generic", "imap", "imap.gmail.com", GMAIL, true),
        ("generic", "pop3", "pop.gmail.com", GMAIL, true),
        ("microsoft", "graph", "", MICROSOFT, true),
        ("microsoft", "graph", "", GMAIL, false),
        ("microsoft", "imap", "imap.outlook.com", MICROSOFT, true),
        ("generic", "imap", "imap.outlook.com", MICROSOFT, true),
        ("generic", "exchange", "mx.example", MICROSOFT, false),
        ("generic", "imap", "mx.example", "mx.example", false),
        ("generic", "imap", "mx.example", GMAIL, false),
        ("generic", "pop3", "mx.example", GMAIL, false),
        ("generic", "jmap", "mx.example", GMAIL, false),
    ];
    for (provider, protocol, incoming, server, shows) in accounts {
        let kind = format!("{provider}, {protocol}, {incoming}, {server}");
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute(
            "UPDATE accounts SET provider = ?1, mail_protocol = ?2, incoming_host = ?3,
                 auth_kind = iif(?2 = 'graph', 'oauth2', 'password'),
                 ews_url = iif(?2 = 'exchange', 'https://mx.example/ews', '')",
            [provider, protocol, incoming],
        )
        .unwrap();
        let headers = headers(server, "From: Brand <news@brand.example>\r\n");
        let logo = shows.then(|| "brand.example".to_owned());
        assert_eq!(delivered(&conn, 1, &headers).logo_domain, logo, "{kind}");
        let stamp = headers.authentication_stamp.as_ref();
        note_copied_authentication_results(&conn, 1, stamp).unwrap();
        let copied = delivered(&conn, 2, &headers).logo_domain;
        assert_eq!(copied, None, "{kind}, copied");
    }
}

/// The draft for BIMI leaves out mail with more than one From field, or with
/// one that names more than one address (section 7.1).
#[test]
fn mail_from_several_addresses_gets_no_logo() {
    let logo = |from: &str| {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute("UPDATE accounts SET incoming_host = 'imap.gmail.com'", [])
            .unwrap();
        let row = delivered(&conn, 1, &headers("mx.google.com", from));
        (row.logo_domain, row.sender_verification)
    };
    let brand = || Some("brand.example".to_owned());
    let one = "From: \"Brand, Inc.\" <news@brand.example>\r\n";
    assert_eq!(logo(one), (brand(), SenderVerification::Domain));
    for several in [
        "From: Brand <news@brand.example>, Maya <maya@example.net>\r\n",
        "From: news@brand.example, offers@brand.example\r\n",
        "From: Team: news@brand.example, maya@example.net;\r\n",
        "From: news@brand.example\r\nFrom: news@brand.example\r\n",
        "From: maya@example.net\r\nFrom: news@brand.example\r\n",
    ] {
        let without = (None, SenderVerification::Domain);
        assert_eq!(logo(several), without, "{several}");
    }
}

#[test]
fn a_person_s_address_at_a_mail_service_gets_no_logo() {
    let domain = |address| logo_domain(address, true, SenderVerification::Domain);
    assert_eq!(domain("someone@gmail.com"), None);
    assert_eq!(domain("someone@mail.gmail.com"), None);
    assert_eq!(domain("someone@co.uk"), None);
    assert_eq!(domain("someone@localhost"), None);
    assert_eq!(domain("someone@[192.0.2.1]"), None);
    assert_eq!(domain("no address"), None);
    // One account at a host for many is a domain of its own.
    assert_eq!(domain("a@one.github.io").as_deref(), Some("one.github.io"));
    assert_eq!(Sender::new("one.github.io").organization, "one.github.io");
    assert_eq!(Sender::new("mail.shop.co.uk").organization, "shop.co.uk");
}

#[test]
fn a_logo_needs_a_policy_that_turns_forged_mail_away() {
    let policy = |records: &[&str]| policy(&texts(records));
    for record in [
        "v=DMARC1; p=reject; rua=mailto:a@brand.example",
        "v=DMARC1;p=Quarantine;sp=reject;pct=100",
        "v=DMARC1; p=reject; pct=50",
    ] {
        assert_eq!(
            policy(&["another=text", record]),
            Some(Policy::TurnsAwayForgeries)
        );
    }
    for record in [
        "v=DMARC1; p=none",
        "v=DMARC1; p=reject; sp=none",
        "v=DMARC1; p=quarantine; pct=50",
        "v=DMARC1; p=reject; sp=quarantine; pct=50",
        "v=DMARC1; p=reject; t=y",
        "v=DMARC1; rua=mailto:a@brand.example",
    ] {
        assert_eq!(policy(&[record]), Some(Policy::Other), "{record}");
    }
    assert_eq!(policy(&[REJECT, REJECT]), Some(Policy::Other));
    assert_eq!(policy(&["p=reject; v=DMARC1"]), None);
    assert_eq!(policy(&[]), None);
}

/// A record with only a logo is the domain's own claim.
#[test]
fn a_logo_without_a_certificate_is_not_looked_for() {
    let evidence = |records: &[&str]| evidence(&texts(records)).map(String::from);
    let certified = "v=BIMI1; l=https://logo.brand.com/a.svg; a=https://logo.brand.com/a.pem;";
    assert_eq!(
        evidence(&["another=text", certified]).as_deref(),
        Some("https://logo.brand.com/a.pem")
    );
    for records in [
        &["v=BIMI1; l=https://logo.brand.com/a.svg"][..],
        &["v=BIMI1; l=https://logo.brand.com/a.svg; a="],
        &["v=BIMI1; l=; a=;"],
        // The logo's own address has to be there too.
        &["v=BIMI1; a=https://logo.brand.com/a.pem"],
        &["v=BIMI1; l=; a=https://logo.brand.com/a.pem"],
        &["v=BIMI1; l=http://logo.brand.com/a.svg; a=https://logo.brand.com/a.pem"],
        &["v=BIMI1; l=https://logo.brand.com/a.svg; a=http://logo.brand.com/a.pem"],
        &["v=BIMI1; l=https://logo.brand.com/a.svg; a=https://192.168.1.1/a.pem"],
        &["l=https://logo.brand.com/a.svg; a=https://logo.brand.com/a.pem; v=BIMI1"],
        &["v=BIMI2; l=https://logo.brand.com/a.svg; a=https://logo.brand.com/a.pem"],
        &[certified, certified],
        &[],
    ] {
        assert_eq!(evidence(records), None, "{records:?}");
    }
}

/// A subdomain has records of its own. The registered domain's logo record
/// counts only where the subdomain has none, and its policy always.
#[tokio::test]
async fn a_subdomain_s_own_records_come_first() {
    let record =
        |host: &str| format!("v=BIMI1; l=https://{host}.com/a.svg; a=https://{host}.com/a.pem");
    let (own, parent) = (record("own"), record("parent"));
    let at = |host: &str| {
        let url = Url::parse(&format!("https://{host}.com/a.pem")).unwrap();
        Published::Certificate(url)
    };
    let policy = ("_dmarc.shop.co.uk", REJECT);
    let parents = ("default._bimi.shop.co.uk", parent.as_str());
    let found = async |records: &[(&str, &str)]| {
        let answers = Answers::publishing(records);
        published(&Sender::new("mail.shop.co.uk"), &answers)
            .await
            .unwrap()
    };
    assert_eq!(found(&[policy, parents]).await, at("parent"));
    let owns = ("default._bimi.mail.shop.co.uk", own.as_str());
    assert_eq!(found(&[policy, parents, owns]).await, at("own"));
    // It has a record, which says that it wants no logo.
    let declined = ("default._bimi.mail.shop.co.uk", "v=BIMI1; l=; a=;");
    assert_eq!(
        found(&[policy, parents, declined]).await,
        Published::Nothing
    );
    // Another text at the name is no record.
    let other = ("default._bimi.mail.shop.co.uk", "hello");
    assert_eq!(found(&[policy, parents, other]).await, at("parent"));

    // Either domain's policy can rule a logo out.
    for refusing in ["v=DMARC1; p=none", "v=DMARC1; p=reject; sp=none"] {
        let own_policy = ("_dmarc.mail.shop.co.uk", refusing);
        let records = [policy, parents, owns, own_policy];
        assert_eq!(found(&records).await, Published::Nothing);
        let records = [
            ("_dmarc.shop.co.uk", refusing),
            ("_dmarc.mail.shop.co.uk", REJECT),
            parents,
            owns,
        ];
        assert_eq!(found(&records).await, Published::Nothing);
    }
    assert_eq!(found(&[parents, owns]).await, Published::NoPolicy);
    // Both have to turn forged mail away.
    let own_policy = ("_dmarc.mail.shop.co.uk", REJECT);
    let records = [own_policy, parents, owns];
    assert_eq!(found(&records).await, Published::NoPolicy);
    assert_eq!(found(&[policy, own_policy, owns]).await, at("own"));
}

/// Each is asked for once, in the order the draft has.
#[tokio::test]
async fn a_registered_domain_s_records_are_read_once() {
    let folder = tempfile::tempdir().unwrap();
    let answers = Answers::publishing(&[("_dmarc.shop.co.uk", REJECT)]);
    let look_up = async |domain| look_up(folder.path(), domain, &answers).await.unwrap();
    assert_eq!(look_up("shop.co.uk").await, None);
    assert_eq!(
        answers.asked(),
        ["_dmarc.shop.co.uk", "default._bimi.shop.co.uk"]
    );
    assert_eq!(look_up("mail.shop.co.uk").await, None);
    assert_eq!(
        answers.asked(),
        [
            "_dmarc.mail.shop.co.uk",
            "_dmarc.shop.co.uk",
            "default._bimi.mail.shop.co.uk",
            "default._bimi.shop.co.uk"
        ]
    );
}

/// A domain without a logo is asked about once a week, not each time its
/// mail is opened.
#[tokio::test]
async fn that_a_domain_has_no_logo_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let answers = Answers::publishing(&[("_dmarc.brand.example", REJECT)]);
    let look_up = async || {
        let found = look_up(folder.path(), "brand.example", &answers).await;
        assert_eq!(found.unwrap(), None);
        answers.asked().len()
    };
    assert_eq!(look_up().await, 2);
    assert_eq!(look_up().await, 0);
    let nothing = Files::new(folder.path(), "brand.example").nothing;
    set_age(&nothing, KNOWN_FOR + DAY);
    assert_eq!(look_up().await, 2);
}

/// A resolver without a network doesn't say that a company has no logo.
#[tokio::test]
async fn a_lookup_that_failed_is_not_taken_for_no_logo() {
    for name in ["_dmarc.digicert.com", "default._bimi.digicert.com"] {
        let folder = tempfile::tempdir().unwrap();
        let mut answers = Answers::certified();
        answers.unread.push(name.into());
        let failed = look_up(folder.path(), "digicert.com", &answers).await;
        assert!(failed.is_err(), "{name}");
        answers.unread.clear();
        let found = look_up(folder.path(), "digicert.com", &answers).await;
        assert!(found.unwrap().is_some(), "{name}");
    }
}

/// The company runs the server, and would see each time that someone with its
/// mail is online.
#[tokio::test]
async fn a_server_that_fails_is_asked_once_a_day() {
    let folder = tempfile::tempdir().unwrap();
    let mut answers = Answers::certified();
    let certificates = std::mem::take(&mut answers.certificates);
    let failed = Files::new(folder.path(), "digicert.com").failed;
    let found = look_up(folder.path(), "digicert.com", &answers).await;
    assert_eq!(found.unwrap(), None);
    assert_eq!(answers.asked().len(), 3);
    let found = look_up(folder.path(), "digicert.com", &answers).await;
    assert_eq!(found.unwrap(), None);
    assert_eq!(answers.asked(), [""; 0]);

    set_age(&failed, FAILED_FOR + Duration::from_secs(60));
    answers.certificates = certificates;
    let found = look_up(folder.path(), "digicert.com", &answers).await;
    assert!(found.unwrap().is_some());

    // A domain whose policy is gone is left alone as long.
    let answers = Answers::default();
    for asked in [1, 0] {
        let found = look_up(folder.path(), "brand.example", &answers).await;
        assert_eq!(found.unwrap(), None);
        assert_eq!(answers.asked().len(), asked);
    }
}

/// The list of mail shows a logo that a message opened earlier brought. It
/// never asks for one.
#[tokio::test]
async fn a_logo_is_known_once_a_message_was_opened() {
    let folder = tempfile::tempdir().unwrap();
    let (answers, cache) = (Answers::certified(), folder.path());
    let known = async || kept_logo(cache, "digicert.com", answers.now()).await;
    assert_eq!(known().await, None);
    assert!(!Files::new(cache, "digicert.com").nothing.exists());

    let found = look_up(cache, "digicert.com", &answers).await.unwrap();
    let found = found.unwrap();
    assert!(found.svg.contains("<svg"));
    let day_later = UNIX_EPOCH + Duration::from_secs(THEN) + CHECKED_FOR;
    assert_eq!(found.valid_until, day_later);
    assert_eq!(answers.asked().len(), 5);
    assert_eq!(known().await, Some(found.clone()));
    let again = look_up(cache, "digicert.com", &answers).await.unwrap();
    assert_eq!(again, Some(found));
    assert_eq!(answers.asked(), [""; 0]);

    // The company's records are read again after a week.
    let certificate = Files::new(cache, "digicert.com").certificate;
    set_age(&certificate, KNOWN_FOR + DAY);
    assert_eq!(known().await, None);
    let mut answers = answers;
    let refusing = texts(&["v=DMARC1; p=none"]);
    answers.texts.insert("_dmarc.digicert.com".into(), refusing);
    let found = look_up(cache, "digicert.com", &answers).await;
    assert_eq!(found.unwrap(), None);
}

/// A certificate for the registered domain counts for its subdomains, but not
/// for another domain whose records name it.
#[tokio::test]
async fn a_subdomain_shows_its_company_s_logo() {
    let folder = tempfile::tempdir().unwrap();
    let answers = Answers::certified();
    let found = look_up(folder.path(), "news.digicert.com", &answers).await;
    assert!(found.unwrap().is_some());

    let mut answers = Answers::certified();
    let record = answers.texts["default._bimi.digicert.com"].clone();
    let policy = texts(&[REJECT]);
    answers.texts.insert("_dmarc.brand.example".into(), policy);
    let name = "default._bimi.brand.example";
    answers.texts.insert(name.into(), record);
    let found = look_up(folder.path(), "brand.example", &answers).await;
    assert_eq!(found.unwrap(), None);
}

/// Forged mail can name any domain of the company, not only the one its logo
/// was found for.
#[tokio::test]
async fn a_company_is_known_by_any_of_its_domains() {
    let folder = tempfile::tempdir().unwrap();
    let (answers, cache) = (Answers::certified(), folder.path());
    let hosts = ["digicert.com", "news.digicert.com", "billing.digicert.com"];
    for host in hosts {
        assert!(!is_known_company(cache, host).await, "{host}");
    }
    let found = look_up(cache, "news.digicert.com", &answers).await;
    assert!(found.unwrap().is_some());
    for host in hosts {
        assert!(is_known_company(cache, host).await, "{host}");
    }
    assert!(!is_known_company(cache, "notdigicert.com").await);

    // It no longer is once its certificate is refused.
    let certificate = Files::new(cache, "news.digicert.com").certificate;
    std::fs::write(certificate, "no certificate").unwrap();
    let nothing = look_up(cache, "news.digicert.com", &Answers::default()).await;
    assert_eq!(nothing.unwrap(), None);
    for host in hosts {
        assert!(!is_known_company(cache, host).await, "{host}");
    }
}

/// Lists come over plain HTTP. One that was changed on the way is asked for
/// again, and never kept.
#[tokio::test]
async fn a_forged_list_of_revoked_certificates_is_asked_for_again() {
    let folder = tempfile::tempdir().unwrap();
    let (answers, cache) = (Answers::certified(), folder.path());
    let found = look_up(cache, "digicert.com", &answers).await.unwrap();
    let list = std::fs::read_dir(cache)
        .unwrap()
        .map(|file| file.unwrap().path())
        .find(|path| path.extension().is_some_and(|kind| kind == "crl"))
        .unwrap();
    let mut forged = std::fs::read(&list).unwrap();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    std::fs::write(&list, &forged).unwrap();
    answers.asked();

    assert_eq!(kept_logo(cache, "digicert.com", answers.now()).await, None);
    let again = look_up(cache, "digicert.com", &answers).await.unwrap();
    assert_eq!(again, found);
    let asked = answers.asked();
    assert!(asked.len() == 2 && asked.iter().all(|url| url.ends_with(".crl")));
    assert_ne!(std::fs::read(&list).unwrap(), forged);
}

/// Without newer lists, a logo shows on for a while, as long as the last ones
/// hold.
#[tokio::test]
async fn lists_that_cannot_be_renewed_do_for_an_hour() {
    let folder = tempfile::tempdir().unwrap();
    let (mut answers, cache) = (Answers::certified(), folder.path());
    look_up(cache, "digicert.com", &answers).await.unwrap();
    let age_lists = |age| {
        for file in std::fs::read_dir(cache).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_some_and(|kind| kind == "crl") {
                set_age(&path, age);
            }
        }
    };
    age_lists(2 * DAY);
    answers.lists_fail = true;
    let late = look_up(cache, "digicert.com", &answers).await.unwrap();
    let hour_later = UNIX_EPOCH + Duration::from_secs(THEN) + LATE_FOR;
    assert_eq!(late.unwrap().valid_until, hour_later);

    age_lists(KNOWN_FOR + DAY);
    let failed = look_up(cache, "digicert.com", &answers).await;
    assert!(failed.is_err());
    assert_eq!(kept_logo(cache, "digicert.com", answers.now()).await, None);
}

#[tokio::test]
async fn everything_kept_goes_when_logos_are_turned_off() {
    let folder = tempfile::tempdir().unwrap();
    let cache = folder.path().join("sender-logos");
    forget(&cache).await.unwrap();
    let answers = Answers::certified();
    look_up(&cache, "digicert.com", &answers).await.unwrap();
    assert!(std::fs::read_dir(&cache).unwrap().count() > 0);
    forget(&cache).await.unwrap();
    assert!(!cache.exists());
}

#[tokio::test]
async fn the_folder_keeps_only_so_much() {
    let folder = tempfile::tempdir().unwrap();
    let file = |name: String, bytes: u64, age: Duration| {
        let path = folder.path().join(name);
        std::fs::File::create(&path)
            .unwrap()
            .set_len(bytes)
            .unwrap();
        set_age(&path, age);
        path
    };
    let minute = Duration::from_secs(60);
    let spent = file("spent.none".into(), 0, KNOWN_FOR + minute);
    let recent = file("recent.none".into(), 0, KNOWN_FOR - minute);
    tidy(folder.path()).await;
    assert!(!spent.exists() && recent.exists());

    // The oldest go first, by size as by number.
    let old = file("old.crl".into(), MAX_KEPT_BYTES / 2, 3 * minute);
    let new = file("new.crl".into(), MAX_KEPT_BYTES / 2 + 1, 2 * minute);
    tidy(folder.path()).await;
    assert!(!old.exists() && new.exists());
    for index in 0..MAX_FILES {
        file(format!("{index}.none"), 0, minute);
    }
    tidy(folder.path()).await;
    let left = std::fs::read_dir(folder.path()).unwrap().count();
    assert_eq!(left, MAX_FILES);
    assert!(!new.exists() && !recent.exists());
}

/// Gmail accounts keep the headers of hardly any message, so mail stored
/// before it was known who else sent it asks Gmail.
#[tokio::test]
async fn gmail_says_who_sent_mail_stored_before_logos() {
    use crate::auto_replies::tests::{gmail_core, server};
    use crate::events::CoreEvent;
    use serde_json::json;

    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let ids = core
        .db
        .write(|conn| {
            ["one", "several", "fields", "nobody"]
                .into_iter()
                .map(|name| {
                    let (thread, id) =
                        crate::db::testutil::seed_message(conn, "hello@brand.example", name, false);
                    conn.execute(
                        "UPDATE messages SET sender_verification = 'domain', gm_msgid = ?2,
                             body_state = 'cached' WHERE id = ?1",
                        rusqlite::params![id, name],
                    )?;
                    Ok((name, thread, id))
                })
                .collect::<Result<Vec<_>>>()
        })
        .await
        .unwrap();
    let opened = async |id: i64| {
        core.db
            .read(move |conn| repo::messages::detail(conn, id))
            .await
            .unwrap()
    };
    let (origin, requests) = server(|(method, target, _)| {
        assert_eq!(method, "GET");
        let (id, headers) = target
            .strip_prefix("/messages/")
            .and_then(|target| target.split_once('?'))
            .unwrap();
        assert_eq!(
            headers,
            "format=metadata&metadataHeaders=Authentication-Results&metadataHeaders=From"
        );
        let from: &[&str] = match id {
            "one" => &["Brand <hello@brand.example>"],
            "several" => &["hello@brand.example, maya@example.net"],
            "nobody" => &[],
            // The last field counts as the sender's.
            _ => &["maya@example.net", "hello@brand.example"],
        };
        let mut headers = vec![json!({
            "name": "Authentication-Results",
            "value": "mx.google.com; dkim=pass header.i=@brand.example; \
                      dmarc=pass header.from=brand.example",
        })];
        headers.extend(
            from.iter()
                .map(|from| json!({"name": "From", "value": from})),
        );
        let message = json!({"id": id, "threadId": "thread", "payload": {"headers": headers}});
        (200, message)
    })
    .await;

    // Off, nobody is asked.
    let (_, thread, id) = ids[0];
    core.ask_gmail_who_sent(&origin, id, thread).await.unwrap();
    assert!(requests.lock().unwrap().is_empty());
    core.db
        .write(|conn| {
            let mut settings = repo::settings::get(conn)?;
            settings.sender_logos = true;
            repo::settings::set(conn, &settings)
        })
        .await
        .unwrap();

    // Without a connection it stays unknown, to be asked again.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nowhere = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let mut events = core.bus.subscribe();
    assert!(core.ask_gmail_who_sent(&nowhere, id, thread).await.is_err());
    let message = opened(id).await;
    assert_eq!(message.one_sender, None);
    assert_eq!(message.sender_verification, SenderVerification::Domain);
    assert!(crate::lacks_only_one_sender(&message));
    assert!(events.try_recv().is_err());

    // An answer that names no sender tells nothing, and is asked for again.
    let (_, unnamed_thread, unnamed) = ids[3];
    for _ in 0..2 {
        let asked = core.ask_gmail_who_sent(&origin, unnamed, unnamed_thread);
        assert!(asked.await.is_err());
        let message = opened(unnamed).await;
        assert_eq!(message.one_sender, None);
        assert_eq!(message.sender_verification, SenderVerification::Domain);
        assert!(events.try_recv().is_err());
    }
    assert_eq!(requests.lock().unwrap().len(), 2);

    for &(name, thread, id) in &ids[..3] {
        core.ask_gmail_who_sent(&origin, id, thread).await.unwrap();
        let message = opened(id).await;
        let sender = (message.one_sender, message.sender_verification);
        let known = (Some(name == "one"), SenderVerification::Domain);
        assert_eq!(sender, known, "{name}");
        // Once it is known, opening the message asks no more.
        assert!(!crate::lacks_only_one_sender(&message));
        let row = core
            .db
            .read(move |conn| repo::threads::get_summary(conn, thread))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.logo_domain.is_some(), name == "one", "{name}");
        assert!(matches!(
            events.try_recv(),
            Ok(CoreEvent::MailUpdated { thread_ids }) if thread_ids == [thread]
        ));
        // A question that comes after the answer isn't sent.
        core.ask_gmail_who_sent(&origin, id, thread).await.unwrap();
        assert!(events.try_recv().is_err());
    }
    assert_eq!(requests.lock().unwrap().len(), 5);
}

/// Mail stored with its headers is checked when it opens. The list has read
/// its row by then, so it has to hear that a logo may show now, unless logos
/// are off.
#[tokio::test]
async fn the_list_hears_that_an_opened_message_may_show_a_logo() {
    use crate::events::CoreEvent;

    let directory = tempfile::tempdir().unwrap();
    let core = crate::auto_replies::tests::gmail_core(&directory).await;
    let one = "Brand <hello@brand.example>";
    for (name, from, on, shows) in [
        ("off", one, false, true),
        ("one", one, true, true),
        (
            "several",
            "hello@brand.example, maya@example.net",
            true,
            false,
        ),
    ] {
        let raw = format!(
            "Authentication-Results: mx.google.com; dkim=pass header.d=brand.example; \
             dmarc=pass header.from=brand.example\r\nFrom: {from}\r\nSubject: News\r\n\r\nHi"
        );
        let path = directory.path().join(format!("{name}.eml"));
        std::fs::write(&path, raw).unwrap();
        let path = path.to_str().unwrap().to_owned();
        let (thread, id) = core
            .db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                settings.sender_logos = on;
                repo::settings::set(conn, &settings)?;
                let (thread, id) =
                    crate::db::testutil::seed_message(conn, "hello@brand.example", name, false);
                conn.execute(
                    "UPDATE messages SET raw_path = ?2, body_state = 'cached' WHERE id = ?1",
                    rusqlite::params![id, path],
                )?;
                Ok((thread, id))
            })
            .await
            .unwrap();
        let mut events = core.bus.subscribe();
        let message = core.get_stored_body(id).await.unwrap().unwrap();
        assert_eq!(message.sender_verification, SenderVerification::Domain);
        assert_eq!(message.one_sender, Some(shows), "{name}");
        let heard = matches!(
            events.try_recv(),
            Ok(CoreEvent::MailUpdated { thread_ids }) if thread_ids == [thread]
        );
        assert_eq!(heard, on && shows, "{name}");
        let row = core
            .db
            .read(move |conn| repo::threads::get_summary(conn, thread))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.logo_domain.is_some(), shows, "{name}");

        // Once it is known, opening the message changes nothing.
        core.get_stored_body(id).await.unwrap().unwrap();
        assert!(events.try_recv().is_err(), "{name}");
    }
}
