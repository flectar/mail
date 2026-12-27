//! Signing in through the organization's sign-in page, against a fake
//! Exchange server and a fake AD FS.

use super::oauth::{CLIENT_ID, find_issuer};
use super::test_adfs::FakeAdfs;
use super::test_mailbox::{Item as Mail, Mailbox, ago};
use super::test_server::{Answer, CERT, FakeExchange, Reply, Setup, Taken};
use super::{Client, Endpoint, Tokens};
use crate::Core;
use crate::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
use crate::config::Paths;
use crate::error::{CoreError, Result};
use crate::models::{
    AddExchangeOAuthArgs, AuthKind, ConnectionSecurity, MailConnectionSettings, MailProtocol,
    Provider,
};
use crate::net::proxy::Owner;
use crate::oauth::redirect::{LoopbackRedirectBroker, OAuthRedirectBroker};
use std::sync::{Arc, Mutex};

/// A GetFolder answer for a mailbox the sign-in may not open.
const NOT_YOURS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
  <s:Body>
    <m:GetFolderResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">
      <m:ResponseMessages>
        <m:GetFolderResponseMessage ResponseClass="Error">
          <m:MessageText>Access is denied. Check credentials and try again.</m:MessageText>
          <m:ResponseCode>ErrorAccessDenied</m:ResponseCode>
          <m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>
          <m:Folders/>
        </m:GetFolderResponseMessage>
      </m:ResponseMessages>
    </m:GetFolderResponse>
  </s:Body>
</s:Envelope>"#;

fn endpoint(server: &FakeExchange) -> Endpoint {
    Endpoint {
        url: server.url(),
        trusted_certificate_pem: CERT.into(),
        owner: Owner::App,
    }
}

/// Hands out `tokens` in turn, and keeps what the client said it was
/// turned down.
struct Handed {
    tokens: Mutex<Vec<&'static str>>,
    rejected: Mutex<Vec<Option<String>>>,
}

impl Handed {
    fn new(tokens: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            tokens: Mutex::new(tokens.iter().rev().copied().collect()),
            rejected: Mutex::default(),
        })
    }
}

#[async_trait::async_trait]
impl Tokens for Handed {
    async fn access_token(&self, rejected: Option<&str>) -> Result<String> {
        self.rejected
            .lock()
            .unwrap()
            .push(rejected.map(str::to_owned));
        Ok(self.tokens.lock().unwrap().pop().unwrap().to_owned())
    }
}

/// An Exchange server whose users sign in at `adfs`, taking `taken`.
async fn exchange(adfs: &FakeAdfs, taken: &Taken, answer: Answer) -> FakeExchange {
    FakeExchange::start(Setup {
        offers: vec!["Negotiate", "NTLM", adfs.challenge()],
        answer,
        bearer: Some(Arc::clone(taken)),
        ..Setup::ntlm()
    })
    .await
}

#[tokio::test]
async fn a_token_the_server_turns_down_is_renewed_once() {
    let taken: Taken = Arc::new(Mutex::new(vec!["fresh.token".into()]));
    let adfs = FakeAdfs::start(Arc::clone(&taken)).await;
    let server = exchange(
        &adfs,
        &taken,
        Arc::new(|_| Reply::new(200, super::test_server::INBOX)),
    )
    .await;

    let handed = Handed::new(&["stale.token", "fresh.token"]);
    let client = Client::with_tokens(&endpoint(&server), handed.clone()).unwrap();
    client.check_sign_in().await.unwrap();
    assert_eq!(
        *handed.rejected.lock().unwrap(),
        [None, Some("stale.token".to_owned())]
    );
    let bearers: Vec<_> = server.seen().into_iter().map(|seen| seen.bearer).collect();
    assert_eq!(
        bearers,
        [
            Some("stale.token".to_owned()),
            Some("fresh.token".to_owned())
        ]
    );
    // Neither asked how to sign in, nor tried NTLM.
    assert!(server.steps().iter().all(|(_, scheme)| scheme == "Bearer"));

    // A server that turns down the renewed token too gets no third.
    let handed = Handed::new(&["stale.token", "also.stale"]);
    let client = Client::with_tokens(&endpoint(&server), handed.clone()).unwrap();
    let error = client.check_sign_in().await.unwrap_err();
    assert!(
        matches!(&error, CoreError::Auth(message) if message.contains("turned down the sign-in")),
        "{error:?}"
    );
    assert_eq!(handed.rejected.lock().unwrap().len(), 2);
    assert_eq!(server.seen().len(), 4);

    // A token that can't go in a header never goes out.
    let handed = Handed::new(&["a token\r\nX-Evil: 1"]);
    let client = Client::with_tokens(&endpoint(&server), handed).unwrap();
    let error = client.check_sign_in().await.unwrap_err();
    assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
    assert_eq!(server.seen().len(), 4);
}

#[tokio::test]
async fn the_sign_in_page_is_the_one_the_server_names() {
    let taken: Taken = Arc::default();
    let adfs = FakeAdfs::start(Arc::clone(&taken)).await;
    let server = exchange(
        &adfs,
        &taken,
        Arc::new(|_| Reply::new(200, super::test_server::INBOX)),
    )
    .await;
    let client = Client::with_tokens(&endpoint(&server), Handed::new(&[])).unwrap();
    let issuer = find_issuer(&client, Owner::App).await.unwrap();
    assert_eq!(issuer.authorization_endpoint.as_str(), adfs.authorize_url());
    assert_eq!(
        issuer.token_endpoint.as_str(),
        format!("http://127.0.0.1:{}/adfs/oauth2/token/", adfs.port)
    );
    assert_eq!(
        issuer.resource,
        format!("https://localhost:{}/", server.port)
    );
    // It asked with an empty Bearer header.
    assert_eq!(server.steps(), [(1, "Bearer".to_owned())]);

    // A server that offers no OAuth sign-in says so.
    let password_only = FakeExchange::start(Setup::ntlm()).await;
    let client = Client::with_tokens(&endpoint(&password_only), Handed::new(&[])).unwrap();
    let error = find_issuer(&client, Owner::App).await.unwrap_err();
    assert!(
        error.to_string().contains("organization's sign-in page"),
        "{error}"
    );

    // As does one whose users sign in at a page that isn't AD FS.
    let elsewhere = FakeExchange::start(Setup {
        offers: vec![
            "NTLM",
            r#"Bearer client_id="00000002-0000-0ff1-ce00-000000000000", authorization_uri="https://login.windows.net/common/oauth2/authorize""#,
        ],
        ..Setup::ntlm()
    })
    .await;
    let client = Client::with_tokens(&endpoint(&elsewhere), Handed::new(&[])).unwrap();
    let error = find_issuer(&client, Owner::App).await.unwrap_err();
    assert!(error.to_string().contains("login.windows.net"), "{error}");
}

#[tokio::test]
async fn the_browser_comes_back_at_the_next_port_when_one_is_taken() {
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let busy = taken.local_addr().unwrap().port();
    let broker = LoopbackRedirectBroker::default();
    let session = broker.begin_loopback(&[busy, 0], "state").await.unwrap();
    assert!(session.redirect_uri().starts_with("http://127.0.0.1:"));
    assert_ne!(session.redirect_uri(), format!("http://127.0.0.1:{busy}/"));
    drop(session);

    let error = broker.begin_loopback(&[busy], "state").await.err().unwrap();
    assert!(error.to_string().contains(&busy.to_string()), "{error}");
}

fn args(email: &str, server: &FakeExchange) -> AddExchangeOAuthArgs {
    AddExchangeOAuthArgs {
        email: email.into(),
        display_name: None,
        ews_url: server.url(),
        connection: MailConnectionSettings {
            trusted_certificate_pem: CERT.into(),
            ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
        },
    }
}

/// `mailbox`'s answers, for a sign-in that may open only Ana's mailbox.
fn anas(mailbox: &Mailbox) -> Answer {
    let answer = mailbox.answer();
    Arc::new(move |body: &str| {
        if body.contains("<t:Mailbox>")
            && !body.contains("<t:EmailAddress>ana@example.com</t:EmailAddress>")
        {
            return Reply::new(200, NOT_YOURS);
        }
        answer(body)
    })
}

/// The subjects of an account's mail.
async fn subjects(core: &Core, account_id: i64) -> Vec<String> {
    core.db
        .read(move |conn| {
            let mut statement = conn
                .prepare("SELECT subject FROM messages WHERE account_id = ?1 ORDER BY subject")?;
            Ok(statement
                .query_map([account_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .await
        .unwrap()
}

async fn sync_state(core: &Core, account_id: i64) -> String {
    core.db
        .read(move |conn| crate::db::repo::accounts::get(conn, account_id))
        .await
        .unwrap()
        .unwrap()
        .sync_state
}

/// The account's sync state once no pass runs, as its push signal may start
/// one at any time, such as the pass after each new subscription.
async fn settled_state(core: &Core, account_id: i64) -> String {
    let settled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            // A check doesn't show at once.
            let checks = core.pace.checks_run();
            let state = sync_state(core, account_id).await;
            if !checks && state != "syncing" {
                return state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    settled.await.expect("the sync settles")
}

/// The OAuth credentials stored for an account.
async fn bundle(credentials: &Arc<DevelopmentFileCredentialStore>, id: i64) -> serde_json::Value {
    let stored = credentials::load_async(credentials.clone(), id, Slot::OAuthBundle)
        .await
        .unwrap();
    serde_json::from_str(&stored).unwrap()
}

/// The form field `name` of a token request.
fn field<'a>(request: &'a [(String, String)], name: &str) -> &'a str {
    request
        .iter()
        .find(|(field, _)| field == name)
        .map_or("", |(_, value)| value)
}

#[tokio::test]
async fn an_account_signs_in_through_the_organizations_sign_in_page() {
    let taken: Taken = Arc::default();
    let adfs = FakeAdfs::start(Arc::clone(&taken)).await;
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(2)));
    let server = exchange(&adfs, &taken, anas(&mailbox)).await;
    let resource = format!("https://localhost:{}/", server.port);
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(
        Paths::for_tests(directory.path()),
        credentials.clone(),
    )
    .await
    .unwrap();
    core.start_accounts_now().await;

    // A sign-in that can't open the mailbox at the address adds nothing.
    let error = core
        .add_exchange_account_oauth_at(args("bo@example.com", &server), &[0], adfs.browser())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, CoreError::Auth(message) if message.contains("bo@example.com")),
        "{error:?}"
    );
    assert!(core.list_account_configs().await.unwrap().is_empty());

    // Nor does one that wouldn't stay signed in.
    adfs.withhold_refresh_tokens(true);
    let error = core
        .add_exchange_account_oauth_at(args("ana@example.com", &server), &[0], adfs.browser())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("stay signed in"), "{error}");
    assert!(core.list_account_configs().await.unwrap().is_empty());
    adfs.withhold_refresh_tokens(false);

    let account = core
        .add_exchange_account_oauth_at(args("ana@example.com", &server), &[0], adfs.browser())
        .await
        .unwrap();
    let configs = core.list_account_configs().await.unwrap();
    let [config] = configs.as_slice() else {
        panic!("{configs:?}");
    };
    assert_eq!(config.id, account.id);
    assert_eq!(
        (config.auth_kind, config.provider, config.mail_protocol),
        (AuthKind::Oauth2, Provider::Generic, MailProtocol::Exchange)
    );
    assert_eq!(config.ews_url, server.url());
    // The browser asked for tokens for the server, and the account keeps
    // where to renew them.
    let opened = adfs.opened();
    let page = url::Url::parse(opened.last().unwrap()).unwrap();
    let resource_asked = page
        .query_pairs()
        .find(|(name, _)| name == "resource")
        .map(|(_, value)| value.into_owned());
    assert_eq!(resource_asked.as_deref(), Some(resource.as_str()));
    let stored = bundle(&credentials, account.id).await;
    assert_eq!(stored["client_id"], CLIENT_ID);
    assert_eq!(stored["issuer"]["resource"], resource.as_str());
    assert_eq!(
        stored["issuer"]["token_url"],
        format!("http://127.0.0.1:{}/adfs/oauth2/token/", adfs.port).as_str()
    );

    // Its mail syncs, signed in with the token alone.
    core.sync_accounts(Some(&[account.id])).await.unwrap();
    assert_eq!(subjects(&core, account.id).await, ["Quarterly plan"]);
    assert!(
        server.steps().iter().all(|(_, scheme)| scheme == "Bearer"),
        "{:?}",
        server.steps()
    );

    // An access token the server stops taking is renewed with the refresh
    // token, for the same server.
    adfs.expire_access_tokens();
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Team lunch", &ago(1)));
    core.sync_accounts(Some(&[account.id])).await.unwrap();
    assert_eq!(
        subjects(&core, account.id).await,
        ["Quarterly plan", "Team lunch"]
    );
    let requests = adfs.requests();
    let renewal = requests.last().unwrap();
    assert_eq!(field(renewal, "grant_type"), "refresh_token");
    assert_eq!(field(renewal, "client_id"), CLIENT_ID);
    assert_eq!(field(renewal, "resource"), resource);

    // A new refresh token replaces the one kept. The one from the refused
    // sign-in as bo still works at AD FS.
    adfs.rotate();
    adfs.expire_access_tokens();
    core.sync_accounts(Some(&[account.id])).await.unwrap();
    let kept = bundle(&credentials, account.id).await;
    let working = adfs.refresh_tokens();
    let works = |token: &serde_json::Value| working.iter().any(|it| it == token.as_str().unwrap());
    assert!(works(&kept["refresh_token"]), "{working:?}");
    assert!(!works(&stored["refresh_token"]), "{working:?}");

    // Once no refresh token works, the account waits for a sign-in.
    adfs.revoke();
    adfs.expire_access_tokens();
    assert!(core.sync_accounts(Some(&[account.id])).await.is_err());
    assert_eq!(settled_state(&core, account.id).await, "needs_reauth");

    // Signing in again picks up where it was.
    let account = core
        .reauth_exchange(account, &[0], adfs.browser())
        .await
        .unwrap();
    mailbox.add_item(Mail::message("m-3", "f-inbox", "Board minutes", &ago(0)));
    core.sync_accounts(Some(&[account.id])).await.unwrap();
    assert_eq!(
        subjects(&core, account.id).await,
        ["Board minutes", "Quarterly plan", "Team lunch"]
    );
    assert_eq!(settled_state(&core, account.id).await, "idle");

    // Adding it again signs it in again, as one account.
    core.add_exchange_account_oauth_at(args("ana@example.com", &server), &[0], adfs.browser())
        .await
        .unwrap();
    assert_eq!(core.list_account_configs().await.unwrap().len(), 1);
}
