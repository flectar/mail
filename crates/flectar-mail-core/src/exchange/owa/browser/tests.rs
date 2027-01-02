//! Sign-ins over a stand-in for the browser, which speaks its protocol, and
//! one over a real browser on this computer.

use super::installed::Computer;
use super::*;
use crate::graph::test_server;
use crate::models::{
    AccountSettings, AuthKind, ConnectionSecurity, MailConnectionSettings, MailProtocol, Provider,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use serde_json::{Value, json};
use std::collections::VecDeque;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const ORGANIZATION: &str = "00000000-0000-4000-8000-000000000001";
const SERVICE_URL: &str =
    "https://outlook.cloud.microsoft/owa/service.svc?action=GetConversation&app=Mail";
const SIGN_IN_PAGE: &str = "https://login.example.com/organizations/authorize?state=x";

/// The identity number that stands for `user`.
fn number(user: &str) -> String {
    let mut digits: String = user.bytes().map(|b| format!("{b:02x}")).collect();
    digits.truncate(12);
    format!("00000000-0000-4000-9000-{digits:0>12}")
}

/// A token of `user` that ends in `minutes`. `serial` tells two apart.
pub(crate) fn token(user: &str, minutes: i64, serial: &str) -> String {
    let ends = chrono::Utc::now().timestamp() + minutes * 60;
    let claims = json!({
        "oid": number(user), "tid": ORGANIZATION, "exp": ends, "serial": serial,
    });
    format!("e30.{}.c2ln", BASE64.encode(claims.to_string()))
}

/// What the page does once it is opened.
#[derive(Debug, Clone)]
enum Does {
    /// It asks Outlook's service with this token.
    Asks(String),
    /// It rests on the page to sign in at.
    WaitsForUser,
    /// It shows Outlook, and never asks the service.
    ShowsOutlook,
    /// It passes the page to sign in at on its way.
    ComesBack(String),
    /// It asks with the first token, then goes to the page to sign in at for a
    /// while, and asks with the second one.
    SignsInAnew(String, String),
    /// The same in a second tab, while the first goes on with the first token.
    SignsInBeside(String, String),
    Unreachable,
    /// The user closes the window.
    IsClosed,
    /// The browser says nothing, as when a policy closes it.
    Nothing,
    Ends,
}

struct StandIn {
    does: Mutex<VecDeque<Does>>,
    reachable: Mutex<VecDeque<bool>>,
    usable: Mutex<std::result::Result<Vec<FoundBrowser>, BrowserMissing>>,
    /// Whether each start had a window.
    starts: Mutex<Vec<bool>>,
    /// The browsers that run now, and the most that did at a time.
    running: Arc<Mutex<(usize, usize)>>,
    /// Whether the app asked one for something it must not.
    failed: Arc<AtomicBool>,
    /// Whether a browser takes two seconds to close.
    slow_to_close: AtomicBool,
    limits: WaitLimits,
}

fn browser(kind: Kind) -> FoundBrowser {
    FoundBrowser {
        kind,
        program: kind.name().into(),
    }
}

fn stand_in(does: Vec<Does>) -> Arc<StandIn> {
    Arc::new(StandIn {
        does: Mutex::new(does.into()),
        reachable: Mutex::default(),
        usable: Mutex::new(Ok(vec![browser(Kind::Edge)])),
        starts: Mutex::default(),
        running: Arc::default(),
        failed: Arc::default(),
        slow_to_close: AtomicBool::default(),
        limits: WaitLimits::default(),
    })
}

/// Browsers in which the user of `token` is signed in or not, one after the
/// other.
pub(crate) fn opening(token: &str, signed_in: &[bool]) -> Arc<dyn Browsers> {
    let does = signed_in.iter().flat_map(|signed_in| match signed_in {
        true => vec![Does::Asks(token.to_owned())],
        // A second one makes sure.
        false => vec![Does::WaitsForUser; 2],
    });
    let stand_in = stand_in(does.collect());
    let mut stand_in = Arc::into_inner(stand_in).unwrap();
    stand_in.limits.rest = Duration::from_millis(50);
    stand_in.limits.again = Duration::from_millis(50);
    Arc::new(stand_in)
}

#[async_trait::async_trait]
impl Browsers for StandIn {
    fn usable(&self) -> std::result::Result<Vec<FoundBrowser>, BrowserMissing> {
        lock(&self.usable).clone()
    }

    fn start(&self, start: BrowserStart<'_>) -> Result<Started> {
        assert!(start.profile.is_dir());
        lock(&self.starts).push(start.window);
        let does = lock(&self.does).pop_front().expect("no browser starts");
        let (ours, theirs) = tokio::io::duplex(1024);
        let running = self.running.clone();
        {
            let mut running = lock(&running);
            running.0 += 1;
            running.1 = running.1.max(running.0);
        }
        let failed = self.failed.clone();
        let slow = self.slow_to_close.load(Ordering::SeqCst);
        tokio::spawn(async move {
            let behaved = tokio::spawn(behave(theirs, does, slow)).await;
            failed.fetch_or(behaved.is_err(), Ordering::SeqCst);
            lock(&running).0 -= 1;
        });
        Ok(Started {
            stream: Box::new(ours),
            child: None,
        })
    }

    async fn reachable(&self, _: Owner) -> bool {
        lock(&self.reachable).pop_front().unwrap_or(true)
    }

    fn limits(&self) -> WaitLimits {
        self.limits
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        let failed = self.failed.load(Ordering::SeqCst);
        assert!(!failed || std::thread::panicking(), "see the panic above");
    }
}

/// Speaks for a browser until the app closes it, and fails when the app asks
/// to be told of more than Outlook's requests.
async fn behave(mut stream: tokio::io::DuplexStream, does: Does, slow_to_close: bool) {
    async fn tell(stream: &mut tokio::io::DuplexStream, message: Value) {
        let _ = stream.write_all(format!("{message}\0").as_bytes()).await;
    }
    let tab = |url: &str| json!({ "targetId": "tab", "type": "page", "url": url });
    let at = |url: &str| json!({ "method": "Target.targetInfoChanged", "params": { "targetInfo": tab(url) } });
    let asks = |token: &str, id: u32| {
        json!({ "method": "Fetch.requestPaused", "sessionId": "s", "params": {
            "requestId": format!("r{id}"),
            "request": { "url": SERVICE_URL, "headers": {
                "Authorization": format!("Bearer {token}"), "X-AnchorMailbox": "PUID:1@tenant",
            } },
        } })
    };
    let mut bytes = Vec::new();
    let mut reported = false;
    let mut cleared = 0;
    loop {
        let Some(end) = bytes.iter().position(|b| *b == 0) else {
            if stream.read_buf(&mut bytes).await.unwrap_or(0) == 0 {
                return;
            }
            continue;
        };
        let message: Vec<u8> = bytes.drain(..=end).collect();
        let message: Value = serde_json::from_slice(&message[..end]).unwrap();
        let method = message["method"].as_str().unwrap();
        assert!(
            !method.starts_with("Network.") && !method.starts_with("Page.enable"),
            "{method}"
        );
        let answer = |result: Value| json!({ "id": message["id"], "result": result });
        match method {
            _ if matches!(does, Does::Nothing) => {}
            "Target.createTarget" => {
                let created = json!({ "method": "Target.targetCreated", "params": { "targetInfo": tab("about:blank") } });
                tell(&mut stream, created).await;
                let attached = json!({ "method": "Target.attachedToTarget", "params": {
                    "sessionId": "s", "targetInfo": tab("about:blank"), "waitingForDebugger": true,
                } });
                tell(&mut stream, attached).await;
            }
            "Fetch.enable" => {
                only_outlook(&message["params"]);
                reported = true;
            }
            "Runtime.runIfWaitingForDebugger" => assert!(reported, "it waits for the patterns"),
            "Storage.clearDataForOrigin" => {
                tokio::time::sleep(Duration::from_millis(5)).await;
                tell(&mut stream, answer(json!({}))).await;
                cleared += 1;
            }
            "Page.navigate" => {
                assert_eq!(cleared, 3, "it waits for the service workers");
                assert_eq!(message["params"]["url"], "https://outlook.office.com/mail/");
                match &does {
                    Does::Asks(token) => {
                        tell(&mut stream, answer(json!({}))).await;
                        tell(&mut stream, at("https://outlook.cloud.microsoft/mail/")).await;
                        tell(&mut stream, asks(token, 1)).await;
                    }
                    Does::ComesBack(token) => {
                        tell(&mut stream, at(SIGN_IN_PAGE)).await;
                        tokio::time::sleep(Duration::from_secs(25)).await;
                        tell(&mut stream, at("https://outlook.cloud.microsoft/mail/")).await;
                        tokio::time::sleep(Duration::from_secs(100)).await;
                        tell(&mut stream, asks(token, 1)).await;
                    }
                    Does::SignsInAnew(old, new) => {
                        tell(&mut stream, at("https://outlook.cloud.microsoft/mail/")).await;
                        tell(&mut stream, asks(old, 1)).await;
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        tell(&mut stream, at(SIGN_IN_PAGE)).await;
                        tokio::time::sleep(Duration::from_millis(900)).await;
                        tell(&mut stream, at("https://outlook.cloud.microsoft/mail/")).await;
                        tell(&mut stream, asks(old, 2)).await;
                        tell(&mut stream, asks(new, 3)).await;
                    }
                    Does::SignsInBeside(old, new) => {
                        let beside = |what: &str, url: &str| {
                            json!({ "method": what, "params": { "targetInfo": {
                                "targetId": "second", "type": "page", "url": url,
                            } } })
                        };
                        tell(&mut stream, at("https://outlook.cloud.microsoft/mail/")).await;
                        tell(&mut stream, asks(old, 1)).await;
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        tell(&mut stream, beside("Target.targetCreated", SIGN_IN_PAGE)).await;
                        for id in 2..8 {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            tell(&mut stream, asks(old, id)).await;
                        }
                        let back = beside(
                            "Target.targetInfoChanged",
                            "https://outlook.cloud.microsoft/mail/",
                        );
                        tell(&mut stream, back).await;
                        tell(&mut stream, asks(new, 9)).await;
                    }
                    Does::WaitsForUser => tell(&mut stream, at(SIGN_IN_PAGE)).await,
                    Does::ShowsOutlook => {
                        tell(&mut stream, at("https://outlook.office.com/mail/")).await;
                    }
                    Does::Unreachable => {
                        let error = json!({ "errorText": "net::ERR_INTERNET_DISCONNECTED" });
                        tell(&mut stream, answer(error)).await;
                    }
                    Does::IsClosed => {
                        let gone = json!({ "method": "Target.targetDestroyed", "params": { "targetId": "tab" } });
                        tell(&mut stream, gone).await;
                    }
                    Does::Ends => return,
                    Does::Nothing => {}
                }
            }
            // The page goes on asking as long as its requests go on.
            "Fetch.continueRequest" => {
                if let Does::Asks(token) = &does {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    tell(&mut stream, asks(token, 2)).await;
                }
            }
            "Browser.close" => {
                if slow_to_close {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                return;
            }
            _ => tell(&mut stream, answer(json!({}))).await,
        }
    }
}

/// Fails unless `params` of `Fetch.enable` name scripts' requests to
/// Outlook's service alone. Without patterns every request would match.
fn only_outlook(params: &Value) {
    let patterns = params["patterns"].as_array().expect("patterns");
    assert!(!patterns.is_empty());
    assert_ne!(params["handleAuthRequests"], true);
    for pattern in patterns {
        let address = pattern["urlPattern"].as_str().expect("an address");
        let outlook = [
            "https://outlook.cloud.microsoft/owa/",
            "https://outlook.office.com/owa/",
            "https://outlook.office365.com/owa/",
        ];
        assert!(
            outlook.iter().any(|start| address.starts_with(start)),
            "{address}"
        );
        let kind = pattern["resourceType"].as_str().expect("a type");
        assert!(["XHR", "Fetch"].contains(&kind), "{kind}");
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    browsers: Arc<StandIn>,
    sign_ins: SignIns,
}

fn config(id: i64, user: &str) -> AccountConfig {
    AccountConfig {
        id,
        email: format!("{user}@example.com"),
        display_name: None,
        name: None,
        avatar_url: None,
        provider: Provider::Microsoft,
        auth_kind: AuthKind::Oauth2,
        mail_protocol: MailProtocol::Owa,
        username: format!("{}@{ORGANIZATION}", number(user)),
        jmap_url: String::new(),
        jmap_account_id: None,
        ews_url: String::new(),
        incoming_host: String::new(),
        incoming_port: 0,
        smtp_host: String::new(),
        smtp_port: 0,
        settings: AccountSettings::new(MailConnectionSettings::new(
            ConnectionSecurity::Tls,
            ConnectionSecurity::Tls,
        )),
    }
}

/// An account of Ana, whose profile Edge made.
fn fixture(does: Vec<Does>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let browsers = stand_in(does);
    let sign_ins = SignIns::new(browsers.clone(), &Paths::for_tests(dir.path()));
    sign_ins.shared.home("1").make(Kind::Edge).unwrap();
    Fixture {
        dir,
        browsers,
        sign_ins,
    }
}

impl Fixture {
    fn account(&self) -> Arc<Account> {
        self.sign_ins.of(&config(1, "ana")).unwrap()
    }

    fn starts(&self) -> usize {
        lock(&self.browsers.starts).len()
    }
}

fn asks(user: &str, serial: &str) -> Does {
    Does::Asks(token(user, 60, serial))
}

#[tokio::test(start_paused = true)]
async fn one_hidden_browser_brings_the_token_for_everyone_who_waits() {
    let f = fixture(vec![asks("ana", "1"), asks("ana", "2")]);
    let account = f.account();
    let (a, b) = tokio::join!(account.session(None), account.session(None));
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    assert_eq!(first.origin, "https://outlook.cloud.microsoft");
    assert_eq!(first.anchor.as_deref(), Some("PUID:1@tenant"));
    assert_eq!(*lock(&f.browsers.starts), [false]);
    // A token the server turned down makes way for another one.
    let second = account.session(Some(first.token())).await.unwrap();
    assert_ne!(first.token(), second.token());
    assert_eq!(account.session(Some(first.token())).await.unwrap(), second);
    assert_eq!(f.starts(), 2);
    assert_eq!(lock(&f.browsers.running).1, 1);
}

#[tokio::test(start_paused = true)]
async fn a_token_about_to_end_is_not_used() {
    let ending = Does::Asks(token("ana", 1, "old"));
    let f = fixture(vec![ending]);
    let session = f.account().session(None).await;
    assert!(
        matches!(&session, Err(CoreError::Exchange(why)) if why.contains("clock")),
        "{session:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_token_that_does_not_say_whose_it_is_is_not_used() {
    let whole = json!({ "oid": number("ana"), "tid": ORGANIZATION, "exp": 32_503_680_000_i64 });
    for field in ["oid", "tid", "exp"] {
        let mut claims = whole.clone();
        claims.as_object_mut().unwrap().remove(field);
        let token = format!("e30.{}.c2ln", BASE64.encode(claims.to_string()));
        let f = fixture(vec![Does::Asks(token)]);
        let session = f.account().session(None).await;
        assert!(
            matches!(session, Err(CoreError::Exchange(_))),
            "{field}: {session:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_page_that_waits_for_the_user_needs_them() {
    let f = fixture(vec![Does::WaitsForUser, Does::WaitsForUser]);
    let account = f.account();
    let started = Instant::now();
    // It may be on its way still, so a second look decides.
    for _ in 0..2 {
        let session = account.session(None).await;
        assert!(matches!(session, Err(CoreError::Offline)), "{session:?}");
    }
    assert!(started.elapsed() < Duration::from_secs(35));
    assert_eq!(f.starts(), 1);
    tokio::time::sleep(Duration::from_secs(181)).await;
    // From then on nothing starts until they sign in.
    for _ in 0..2 {
        let session = account.session(None).await;
        assert!(
            matches!(session, Err(CoreError::NeedsReauth)),
            "{session:?}"
        );
        tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    }
    assert_eq!(f.starts(), 2);

    // A sign-in that still holds passes that page by itself, however slowly.
    let f = fixture(vec![Does::ComesBack(token("ana", 60, "1"))]);
    f.account().session(None).await.unwrap();

    let f = fixture(vec![Does::WaitsForUser, asks("ana", "1")]);
    let account = f.account();
    assert!(account.session(None).await.is_err());
    tokio::time::sleep(Duration::from_secs(181)).await;
    account.session(None).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_check_the_user_asks_for_looks_again_at_once() {
    let f = fixture(vec![Does::WaitsForUser, Does::WaitsForUser]);
    let account = f.account();
    let first = account.session(None).await;
    assert!(matches!(first, Err(CoreError::Offline)), "{first:?}");
    // One of another account is none of this one.
    f.sign_ins.look_again(Some(&[2]));
    assert!(account.session(None).await.is_err());
    assert_eq!(f.starts(), 1);
    let asked = Instant::now();
    f.sign_ins.look_again(Some(&[1]));
    let second = account.session(None).await;
    assert!(matches!(second, Err(CoreError::NeedsReauth)), "{second:?}");
    assert!(asked.elapsed() < Duration::from_secs(60));
    assert_eq!(f.starts(), 2);

    // After a crash, or a page that didn't get on, nothing starts for it, also
    // when that was the second look.
    for (does, starts) in [
        (vec![Does::Ends], 1),
        (vec![Does::Unreachable], 1),
        (vec![Does::WaitsForUser, Does::Ends], 2),
    ] {
        let f = fixture(does);
        let account = f.account();
        for _ in 0..4 {
            assert!(account.session(None).await.is_err());
            f.sign_ins.look_again(None);
        }
        assert_eq!(f.starts(), starts);
    }
}

#[tokio::test(start_paused = true)]
async fn a_network_that_goes_away_on_the_way_is_no_fault_of_the_page() {
    for does in [Does::WaitsForUser, Does::ShowsOutlook] {
        let f = fixture(vec![does.clone(), does, asks("ana", "1")]);
        let account = f.account();
        for _ in 0..2 {
            lock(&f.browsers.reachable).extend([true, false]);
            let session = account.session(None).await;
            assert!(matches!(session, Err(CoreError::Offline)), "{session:?}");
            tokio::time::sleep(Duration::from_secs(61)).await;
        }
        account.session(None).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn hidden_browsers_run_one_at_a_time() {
    let f = fixture(vec![asks("ana", "1"), asks("ana", "2")]);
    f.sign_ins.shared.home("2").make(Kind::Edge).unwrap();
    let other = f.sign_ins.of(&config(2, "ana")).unwrap();
    let account = f.account();
    let (a, b) = tokio::join!(account.session(None), other.session(None));
    assert_ne!(a.unwrap(), b.unwrap());
    assert_eq!(lock(&f.browsers.running).1, 1);
}

#[tokio::test(start_paused = true)]
async fn a_check_that_waits_for_other_browsers_does_not_stand_still() {
    // Alone, and behind a message opened before it, which nobody watches and
    // which has the account's turn while it waits.
    for behind_a_message in [false, true] {
        let f = fixture(vec![asks("ana", "1")]);
        let others = f.sign_ins.shared.hidden.clone().lock_owned().await;
        let account = f.account();
        let message = async {
            if behind_a_message {
                account.session(None).await.unwrap();
            }
        };
        let check = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            progress::watched(1, account.session(None)).await
        };
        let others = async move {
            tokio::time::sleep(Duration::from_secs(25 * 60)).await;
            drop(others);
        };
        let ((), session, ()) = tokio::join!(message, check, others);
        assert!(session.is_ok(), "{behind_a_message} {session:?}");
        assert_eq!(f.starts(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn no_browser_starts_without_a_network() {
    let f = fixture(vec![asks("ana", "1")]);
    lock(&f.browsers.reachable).extend([false, false, true]);
    let account = f.account();
    for _ in 0..2 {
        assert!(matches!(
            account.session(None).await,
            Err(CoreError::Offline)
        ));
    }
    assert_eq!(f.starts(), 0);
    // It is back, and nothing waits any longer.
    account.session(None).await.unwrap();

    let f = fixture(vec![Does::Unreachable]);
    let session = f.account().session(None).await;
    assert!(matches!(session, Err(CoreError::Offline)));
}

#[tokio::test(start_paused = true)]
async fn a_page_without_a_sign_in_is_opened_ever_less_often() {
    let f = fixture(vec![Does::ShowsOutlook; 12]);
    let account = f.account();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(4 * 60 * 60) {
        let session = account.session(None).await;
        assert!(
            matches!(session, Err(CoreError::Exchange(_))),
            "{session:?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert!((5..=8).contains(&f.starts()), "{}", f.starts());
}

#[tokio::test(start_paused = true)]
async fn every_wait_has_an_end_and_says_which() {
    let said = |error: CoreError| error.to_string();
    let mut all = Vec::new();
    for does in [Does::Nothing, Does::Ends, Does::ShowsOutlook] {
        let f = fixture(vec![does]);
        let started = Instant::now();
        let account = f.account();
        all.push(said(account.session(None).await.unwrap_err()));
        assert!(started.elapsed() < Duration::from_secs(200));
        // While nothing starts, it says the same.
        assert_eq!(
            all.last(),
            Some(&said(account.session(None).await.unwrap_err()))
        );
        assert_eq!(f.starts(), 1);
    }
    let f = fixture(vec![Does::WaitsForUser]);
    let started = Instant::now();
    all.push(said(f.account().sign_in().await.unwrap_err()));
    assert!(started.elapsed() < Duration::from_secs(11 * 60));
    let f = fixture(vec![Does::Nothing]);
    let started = Instant::now();
    assert_eq!(said(f.account().sign_in().await.unwrap_err()), all[0]);
    assert!(started.elapsed() < Duration::from_secs(45));
    let distinct: std::collections::HashSet<_> = all.iter().collect();
    assert_eq!(distinct.len(), all.len(), "{all:?}");
}

/// Answers every request for `token` with `status`.
async fn serve(token: &str, status: u16) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    test_server::route(token, format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer_service(stream, status));
        }
    });
}

async fn answer_service(mut stream: tokio::net::TcpStream, status: u16) {
    let mut request = Vec::new();
    while !request.windows(4).any(|part| part == b"\r\n\r\n") {
        if stream.read_buf(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
    }
    let message = json!({
        "ResponseClass": "Success", "ResponseCode": "NoError",
        "RootFolder": { "Folders": [], "IncludesLastItemInRange": true },
    });
    let body = json!({ "Body": { "ResponseMessages": { "Items": [message] } } }).to_string();
    let answer = format!(
        "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
}

#[tokio::test(start_paused = true)]
async fn leaving_the_form_closes_the_window_and_leaves_nothing() {
    let f = fixture(vec![Does::WaitsForUser]);
    let left = tokio::time::timeout(Duration::from_secs(30), f.sign_ins.add()).await;
    assert!(left.is_err());
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(*lock(&f.browsers.running), (0, 1));
    let home = f.sign_ins.shared.home(NEW);
    assert!(!home.data.exists() && !home.cache.exists());
}

#[tokio::test(start_paused = true)]
async fn a_closing_that_nobody_waits_for_keeps_the_profile_until_its_end() {
    let f = fixture(vec![Does::WaitsForUser, asks("ana", "1")]);
    f.browsers.slow_to_close.store(true, Ordering::SeqCst);
    let account = f.account();
    let window = account.sign_in();
    let cut_off = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        account.stop.notify_waiters();
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The window's browser is closing by now.
        assert_eq!(lock(&f.browsers.running).0, 1);
    };
    tokio::select! {
        signed_in = window => panic!("{signed_in:?}"),
        () = cut_off => {}
    }
    account.session(None).await.unwrap();
    assert_eq!(f.starts(), 2);
    assert_eq!(lock(&f.browsers.running).1, 1);
}

/// The same with short waits, as the requests of the window's sign-in go over
/// a real connection.
fn quick(does: Vec<Does>) -> Fixture {
    let mut f = fixture(vec![]);
    let mut browsers = Arc::into_inner(stand_in(does)).unwrap();
    browsers.limits.refused = Duration::from_millis(300);
    f.browsers = Arc::new(browsers);
    f.sign_ins = SignIns::new(f.browsers.clone(), &Paths::for_tests(f.dir.path()));
    f
}

#[tokio::test]
async fn a_window_signs_the_account_in_again() {
    let new = token("ana", 60, "window");
    serve(&new, 200).await;
    let f = quick(vec![Does::Asks(new.clone())]);
    let account = f.account();
    lock(&account.state).needs_user = true;
    account.sign_in().await.unwrap();
    assert_eq!(account.session(None).await.unwrap().token(), new);
    assert_eq!(*lock(&f.browsers.starts), [true]);
}

#[tokio::test]
async fn a_window_whose_token_is_turned_down_does_not_stay_open() {
    let new = token("ana", 60, "refused");
    serve(&new, 401).await;
    let f = quick(vec![Does::Asks(new)]);
    let refused = f.account().sign_in().await;
    assert!(
        matches!(refused, Err(CoreError::Exchange(_))),
        "{refused:?}"
    );

    let f = quick(vec![Does::IsClosed]);
    let closed = f.account().sign_in().await;
    assert!(matches!(closed, Err(CoreError::NeedsReauth)), "{closed:?}");
}

#[tokio::test]
async fn the_window_stays_while_the_user_signs_in_anew() {
    let (old, new) = (token("ana", 60, "past"), token("ana", 60, "anew"));
    serve(&old, 401).await;
    serve(&new, 200).await;
    // Three times as long as a page may go on with the old token.
    let f = quick(vec![Does::SignsInAnew(old, new.clone())]);
    let account = f.account();
    account.sign_in().await.unwrap();
    assert_eq!(account.session(None).await.unwrap().token(), new);
}

#[tokio::test]
async fn the_window_stays_while_the_user_signs_in_in_a_second_tab() {
    let (old, new) = (
        token("ana", 60, "first tab"),
        token("ana", 60, "second tab"),
    );
    serve(&old, 401).await;
    serve(&new, 200).await;
    let f = quick(vec![Does::SignsInBeside(old, new.clone())]);
    let account = f.account();
    account.sign_in().await.unwrap();
    assert_eq!(account.session(None).await.unwrap().token(), new);
}

#[tokio::test]
async fn another_persons_sign_in_is_turned_down_and_not_kept() {
    let other = token("eva", 60, "other");
    serve(&other, 200).await;
    let f = quick(vec![Does::Asks(other.clone())]);
    let account = f.account();
    let signed_in = account.sign_in().await;
    assert!(
        matches!(signed_in, Err(CoreError::Auth(_))),
        "{signed_in:?}"
    );
    assert!(!f.sign_ins.profile(1).exists());
    assert!(matches!(
        account.session(None).await,
        Err(CoreError::NeedsReauth)
    ));

    let f = quick(vec![Does::Asks(other)]);
    let hidden = f.account().session(None).await;
    assert!(matches!(hidden, Err(CoreError::NeedsReauth)), "{hidden:?}");
}

#[tokio::test(start_paused = true)]
async fn the_account_keeps_the_browser_that_made_its_profile() {
    let chrome = || Ok(vec![browser(Kind::Chrome)]);
    let f = fixture(vec![asks("ana", "1"), Does::IsClosed]);
    *lock(&f.browsers.usable) = Ok(vec![browser(Kind::Chrome), browser(Kind::Edge)]);
    let account = f.account();
    account.session(None).await.unwrap();
    assert_eq!(account.home.browser(), Some(Kind::Edge));

    // Without it the user signs in once more, in a new profile.
    *lock(&f.browsers.usable) = chrome();
    lock(&account.state).held = None;
    let old = f.sign_ins.profile(1).join("Cookies");
    std::fs::write(&old, "").unwrap();
    // It may only be missing for its own update.
    let session = account.session(None).await;
    assert!(matches!(session, Err(CoreError::Offline)), "{session:?}");
    tokio::time::sleep(Duration::from_secs(181)).await;
    let session = account.session(None).await;
    assert!(
        matches!(session, Err(CoreError::NeedsReauth)),
        "{session:?}"
    );
    assert_eq!(f.starts(), 1);
    assert!(account.sign_in().await.is_err());
    assert_eq!(account.home.browser(), Some(Kind::Chrome));
    assert!(!old.exists());
}

#[tokio::test]
async fn an_added_mailbox_takes_its_profile_along_or_leaves_nothing() {
    let new = token("ana", 60, "added");
    serve(&new, 200).await;
    let f = quick(vec![
        Does::Asks(new.clone()),
        Does::Asks(new.clone()),
        Does::IsClosed,
    ]);
    let home = f.sign_ins.shared.home(NEW);
    drop(f.sign_ins.add().await.unwrap());
    assert!(!home.data.exists() && !home.cache.exists());

    let added = f.sign_ins.add().await.unwrap();
    assert_eq!(
        added.signed_in.identity.to_string(),
        config(2, "ana").username
    );
    std::fs::write(home.profile().join("Cookies"), "x").unwrap();
    added.keep(&config(2, "ana")).await.unwrap();
    assert!(!home.data.exists());
    assert!(f.sign_ins.profile(2).join("Cookies").exists());
    let account = f.sign_ins.of(&config(2, "ana")).unwrap();
    assert_eq!(account.session(None).await.unwrap().token(), new);

    let closed = f.sign_ins.add().await.map(|_| ());
    assert!(matches!(closed, Err(CoreError::NeedsReauth)), "{closed:?}");
    assert!(!home.data.exists());
}

#[tokio::test(start_paused = true)]
async fn an_adding_that_was_cut_off_is_deleted_at_the_next_start() {
    let f = fixture(vec![]);
    let paths = Paths::for_tests(f.dir.path());
    let home = f.sign_ins.shared.home(NEW);
    home.make(Kind::Edge).unwrap();
    let _next = SignIns::new(f.browsers.clone(), &paths);
    assert!(!home.data.exists() && !home.cache.exists());
    assert!(f.sign_ins.profile(1).exists());
}

#[tokio::test(start_paused = true)]
async fn removing_an_account_closes_its_window_before_its_profile_goes() {
    let f = fixture(vec![Does::WaitsForUser]);
    let account = f.account();
    let window = tokio::spawn({
        let account = account.clone();
        async move { account.sign_in().await }
    });
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(lock(&f.browsers.running).0, 1);
    f.sign_ins.remove(1).await.unwrap();
    assert_eq!(lock(&f.browsers.running).0, 0);
    assert!(!f.sign_ins.shared.home("1").data.exists());
    assert!(matches!(window.await.unwrap(), Err(CoreError::NeedsReauth)));
    // What still holds the account makes no new profile.
    assert!(account.session(None).await.is_err());
    assert!(account.sign_in().await.is_err());
    assert_eq!(f.starts(), 1);
    assert!(!f.sign_ins.shared.home("1").data.exists());
}

#[tokio::test(start_paused = true)]
async fn a_window_does_not_wait_for_a_hidden_browser() {
    let f = fixture(vec![Does::ShowsOutlook, Does::IsClosed]);
    let account = f.account();
    let hidden = tokio::spawn({
        let account = account.clone();
        async move { account.session(None).await }
    });
    tokio::time::sleep(Duration::from_secs(2)).await;
    let started = Instant::now();
    assert!(account.sign_in().await.is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(hidden.await.unwrap().is_err());
    assert_eq!(*lock(&f.browsers.starts), [false, true]);
    assert_eq!(lock(&f.browsers.running).1, 1);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn only_the_user_reads_a_profile_and_backups_leave_it_out() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = fixture(vec![]);
    let home = f.sign_ins.shared.home("1");
    for folder in [&home.data, &home.profile(), &home.cache] {
        let mode = std::fs::metadata(folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{folder:?}");
    }
    if cfg!(not(target_os = "macos")) {
        let tag = std::fs::read_to_string(home.data.parent().unwrap().join("CACHEDIR.TAG"));
        assert!(
            tag.unwrap()
                .starts_with("Signature: 8a477f597d28d172789f06886806bc55")
        );
    }
}

#[test]
fn a_browser_starts_with_its_own_folders_and_a_window_only_for_the_user() {
    let arguments = |window: bool| {
        let edge = browser(Kind::Edge);
        let start = BrowserStart {
            browser: &edge,
            profile: Path::new("/data/profile"),
            cache: Path::new("/cache"),
            window,
            proxy: vec!["--no-proxy-server".into()],
        };
        let all = super::arguments(&start);
        let text = all
            .into_iter()
            .map(|argument| argument.into_string().unwrap());
        text.collect::<Vec<_>>()
    };
    let hidden = arguments(false);
    for wanted in [
        "--remote-debugging-pipe",
        "--user-data-dir=/data/profile",
        "--disk-cache-dir=/cache",
        "--disk-cache-size=52428800",
        "--no-proxy-server",
        "--headless",
    ] {
        assert!(hidden.iter().any(|argument| argument == wanted), "{wanted}");
    }
    // These would hide what the browser is, or turn off its protection.
    for never in [
        "--user-agent",
        "--no-sandbox",
        "--disable-background-networking",
    ] {
        assert!(
            !hidden.iter().any(|argument| argument.starts_with(never)),
            "{never}"
        );
    }
    assert!(
        !arguments(true)
            .iter()
            .any(|argument| argument == "--headless")
    );
}

/// The browser's switches for a proxy of the account's own, or for none.
fn with_proxy(
    kind: Option<ProxyKind>,
    password: Option<&str>,
    bypass: &str,
) -> Result<Vec<String>> {
    const ACCOUNT: i64 = 9_140;
    let own = kind.map(|kind| {
        let server = proxy::ManualProxy {
            kind,
            host: "proxy.example.com".into(),
            port: 1080,
            user: password.map_or("", |_| "ana").into(),
            bypass: bypass.into(),
        };
        let password = password.map(str::to_owned);
        proxy::AccountOverride::Own(proxy::Manual::new(&server, password))
    });
    proxy::set_account(ACCOUNT, Some(own.unwrap_or(proxy::AccountOverride::Direct)));
    let arguments = proxy_arguments(Owner::Account(ACCOUNT));
    proxy::set_account(ACCOUNT, None);
    arguments
}

#[test]
fn the_browser_takes_the_proxy_of_the_settings() {
    const CALLS: &str = "--webrtc-ip-handling-policy=disable_non_proxied_udp";
    let direct = ["--no-proxy-server"];
    assert_eq!(with_proxy(None, None, "").unwrap(), direct);
    for (kind, server) in [
        (
            ProxyKind::Http,
            "--proxy-server=http://proxy.example.com:1080",
        ),
        (
            ProxyKind::Socks5,
            "--proxy-server=socks5://proxy.example.com:1080",
        ),
        (
            ProxyKind::Socks4a,
            "--proxy-server=socks4://proxy.example.com:1080",
        ),
    ] {
        assert_eq!(with_proxy(Some(kind), None, "").unwrap(), [server, CALLS]);
        // Outlook as an exception says nothing of the pages to sign in at.
        let all = with_proxy(Some(kind), None, "office.com, *.sign-in.example").unwrap();
        let exceptions = "--proxy-bypass-list=office.com;.office.com;.sign-in.example";
        assert_eq!(all, [server, CALLS, exceptions]);
        assert_eq!(with_proxy(Some(kind), None, "*").unwrap(), direct);
    }
    let asks = with_proxy(Some(ProxyKind::Http), Some("password"), "");
    assert!(matches!(asks, Err(CoreError::Exchange(_))), "{asks:?}");
}

#[test]
fn identities_are_the_two_numbers_of_a_token() {
    let text = format!("{}@{ORGANIZATION}", number("ana"));
    let identity = Identity::parse(&text).unwrap();
    assert_eq!(identity.to_string(), text);
    assert_eq!(Identity::parse(&text.to_uppercase()), Some(identity));
    for other in ["", "ana@example.com", ORGANIZATION, &format!("{text}0")] {
        assert_eq!(Identity::parse(other), None, "{other}");
    }
}

/// A made-up computer in a folder.
struct Made(tempfile::TempDir);

impl Made {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn file(&self, path: &str, text: &str) -> &Self {
        let path = self.0.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self
    }

    fn computer(&self) -> Computer {
        Computer {
            root: self.0.path().into(),
            home: Some(self.0.path().join("home/ana")),
            path: Some(self.0.path().join("opt/bin").into()),
            mac: false,
            sandboxed: false,
        }
    }

    fn kinds(&self) -> std::result::Result<Vec<Kind>, BrowserMissing> {
        let browsers = self.computer().browsers()?;
        Ok(browsers.into_iter().map(|browser| browser.kind).collect())
    }
}

#[test]
fn finds_the_browsers_of_a_computer() {
    let made = Made::new();
    assert_eq!(made.kinds(), Err(BrowserMissing::NotInstalled));
    // Ubuntu's package is a script that starts the Snap.
    made.file(
        "usr/bin/chromium-browser",
        "#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n",
    );
    assert_eq!(made.kinds(), Err(BrowserMissing::OnlySnap));
    made.file("opt/bin/google-chrome", "");
    assert_eq!(made.kinds(), Ok(vec![Kind::Chrome]));
    made.file("usr/bin/microsoft-edge", "")
        .file("usr/bin/chromium", "");
    let found = [Kind::Edge, Kind::Chrome, Kind::Chromium];
    assert_eq!(made.kinds(), Ok(found.into()));
    // The system's own folders come before those of the user.
    made.file("usr/bin/google-chrome", "");
    let chrome = made.computer().browsers().unwrap().remove(1).program;
    assert_eq!(chrome, made.0.path().join("usr/bin/google-chrome"));
    let sandboxed = Computer {
        sandboxed: true,
        ..made.computer()
    };
    assert_eq!(sandboxed.browsers(), Err(BrowserMissing::Sandboxed));

    let made = Made::new();
    let program = "home/ana/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
    made.file(program, "");
    let mac = Computer {
        mac: true,
        ..made.computer()
    };
    assert_eq!(mac.browsers().unwrap()[0].kind, Kind::Chrome);
}

#[test]
fn an_organizations_policy_is_followed() {
    let chrome = "etc/opt/chrome/policies/managed/it.json";
    let edge = "etc/opt/edge/policies/managed/it.json";
    let mut wrong = Vec::new();
    for (file, policy, allowed) in [
        (chrome, r#"{ "RemoteDebuggingAllowed": false }"#, false),
        (chrome, r#"{ "HeadlessMode": 2 }"#, false),
        (chrome, r#"{ "UserDataDir": "/srv/chrome" }"#, false),
        // One for a browser that isn't installed counts too.
        (edge, r#"{ "HeadlessModeEnabled": false }"#, false),
        (edge, r#"{ "RemoteDebuggingAllowed": false }"#, false),
        (
            chrome,
            r#"{ "RemoteDebuggingAllowed": true, "HeadlessMode": 1, "ShowHomeButton": false }"#,
            true,
        ),
        (chrome, r#"{ "DeveloperToolsAvailability": 2 }"#, false),
        (chrome, r#"{ "DeveloperToolsAvailability": 0 }"#, true),
        (chrome, r#"{ "DeveloperToolsDisabled": true }"#, false),
        (chrome, r#"{ "DeveloperToolsDisabled": false }"#, true),
        (
            edge,
            r#"{ "DeveloperToolsAvailabilityBlocklist": ["*"] }"#,
            false,
        ),
        (
            chrome,
            r#"{ "DeveloperToolsAvailabilityAllowlist": ["example.com"] }"#,
            false,
        ),
        (
            chrome,
            r#"{ "DeveloperToolsAvailabilityAllowlist": [], "DeveloperToolsAvailabilityBlocklist": [] }"#,
            true,
        ),
        // One that this app can't make anything of.
        (chrome, r#"{ "HeadlessMode": "off" }"#, false),
        // A file that only holds the folder says nothing.
        ("etc/opt/chrome/policies/managed/.keep", "", true),
        // The browser reads these, and this app doesn't.
        (chrome, r#"{ "RemoteDebuggingAllowed": false, }"#, false),
        (chrome, "// By IT\n{}", false),
        (
            "etc/opt/chrome/policies/enrollment/CloudManagementEnrollmentToken",
            "37185d02-e055-11e7-80c1-9a214cf093ae",
            false,
        ),
        // Recommended ones bind nobody.
        (
            "etc/opt/chrome/policies/recommended/it.json",
            r#"{ "RemoteDebuggingAllowed": false }"#,
            true,
        ),
    ] {
        let made = Made::new();
        made.file("usr/bin/google-chrome", "").file(file, policy);
        let expected = match allowed {
            true => Ok(vec![Kind::Chrome]),
            false => Err(BrowserMissing::Policy),
        };
        if made.kinds() != expected {
            wrong.push(format!("{file}: {policy}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_browser_managed_from_the_cloud_is_left_alone_on_a_mac() {
    let made = Made::new();
    made.file(
        "Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "",
    );
    let computer = || Computer {
        mac: true,
        ..made.computer()
    };
    assert!(computer().browsers().is_ok());
    made.file(
        "Library/Google/Chrome/CloudManagementEnrollmentToken",
        "token",
    );
    assert_eq!(computer().browsers(), Err(BrowserMissing::Policy));
    // The token is gone, and what Chrome got for it isn't.
    std::fs::remove_dir_all(made.0.path().join("Library")).unwrap();
    assert!(computer().browsers().is_ok());
    made.file(
        "home/ana/Library/Application Support/Google/Chrome Cloud Enrollment/abc",
        "token",
    );
    assert_eq!(computer().browsers(), Err(BrowserMissing::Policy));
}

#[test]
fn reads_the_policies_of_a_property_list() {
    let list = "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>
        <key>Since</key>\n<date>2026-01-01T00:00:00Z</date>
        <key>HeadlessMode</key>\n<integer>2</integer>
        <key>RemoteDebuggingAllowed</key>\n<true/>
        <key>HeadlessModeEnabled</key>\n<false/>
        <key>UserDataDir</key>\n<string>/srv</string>
        <key>DeveloperToolsAvailabilityBlocklist</key>\n<array/>
        <key>DeveloperToolsAvailabilityAllowlist</key>
        <array>\n<string>example.com</string>\n</array>
        </dict>\n</plist>";
    let expected = json!({
        "HeadlessMode": 2, "RemoteDebuggingAllowed": true, "HeadlessModeEnabled": false,
        "UserDataDir": "/srv", "DeveloperToolsAvailabilityBlocklist": [],
        "DeveloperToolsAvailabilityAllowlist": null,
    });
    assert_eq!(super::installed::policies_in(list), expected);
    // One that can't be read closes the browser.
    let only = |kind: &str| format!("<key>DeveloperToolsAvailabilityAllowlist</key>\n{kind}");
    for (kind, closed) in [
        ("<array>\n<string>x</string></array>", true),
        ("<array/>", false),
    ] {
        let policies = super::installed::policies_in(&only(kind));
        assert_eq!(super::installed::rules_out(&policies), closed, "{kind}");
    }
}

/// The browser in `FLECTAR_TEST_BROWSER` with a page of this test's own.
struct Real {
    program: PathBuf,
    page: String,
}

#[async_trait::async_trait]
impl Browsers for Real {
    fn usable(&self) -> std::result::Result<Vec<FoundBrowser>, BrowserMissing> {
        let program = self.program.clone();
        Ok(vec![FoundBrowser {
            kind: Kind::Chromium,
            program,
        }])
    }

    fn start(&self, start: BrowserStart<'_>) -> Result<Started> {
        Installed.start(start)
    }

    async fn reachable(&self, _: Owner) -> bool {
        true
    }

    fn site(&self) -> Site {
        Site {
            start: format!("{}/mail/", self.page),
            origins: vec![self.page.clone()],
            session: |url, token, anchor| {
                let origin = url::Url::parse(url).unwrap().origin();
                Ok(Session {
                    origin: origin.ascii_serialization(),
                    token,
                    anchor,
                })
            },
        }
    }

    fn limits(&self) -> WaitLimits {
        WaitLimits {
            rest: Duration::from_secs(3),
            hidden: Duration::from_secs(20),
            ..WaitLimits::default()
        }
    }
}

/// Serves a page whose service worker, which stays from one start to the next,
/// asks for mail like the page itself. Every token it hands out is new.
async fn page_with_a_worker() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for serial in 0.. {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(answer_page(stream, serial));
        }
    });
    origin
}

async fn answer_page(mut stream: tokio::net::TcpStream, serial: u32) {
    let mut request = Vec::new();
    while !request.windows(4).any(|part| part == b"\r\n\r\n") {
        if stream.read_buf(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
    }
    let request = String::from_utf8_lossy(&request).into_owned();
    let path = request.split(' ').nth(1).unwrap_or_default();
    let (kind, body) = match path {
        "/mail/" => (
            "text/html",
            "<script>navigator.serviceWorker.register('/mail/worker.js')</script>".to_owned(),
        ),
        "/mail/worker.js" => (
            "text/javascript",
            "addEventListener('install', () => skipWaiting());
             addEventListener('activate', event => event.waitUntil((async () => {
               const token = await (await fetch('/token')).text();
               await fetch('/owa/service.svc?action=GetConversation', {
                 method: 'POST', body: '{}', headers: { Authorization: 'Bearer ' + token },
               });
             })()));"
                .to_owned(),
        ),
        "/token" => ("text/plain", token("ana", 60, &serial.to_string())),
        _ => ("text/plain", String::new()),
    };
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
}

#[tokio::test]
#[ignore = "needs a browser, whose path is in FLECTAR_TEST_BROWSER"]
async fn a_real_browser_brings_the_tokens_of_a_page_and_its_worker() {
    let program = std::env::var_os("FLECTAR_TEST_BROWSER").unwrap().into();
    let page = page_with_a_worker().await;
    let dir = tempfile::tempdir().unwrap();
    let browsers = Arc::new(Real { program, page });
    let sign_ins = SignIns::new(browsers, &Paths::for_tests(dir.path()));
    sign_ins.shared.home("1").make(Kind::Chromium).unwrap();
    let account = sign_ins.of(&config(1, "ana")).unwrap();
    let mut last: Option<Session> = None;
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let rejected = last.as_ref().map(Session::token);
        let session = account.session(rejected).await.unwrap();
        eprintln!("a token after {:?}", started.elapsed());
        assert_ne!(Some(session.token()), rejected);
        last = Some(session);
    }
    sign_ins.remove(1).await.unwrap();
    assert!(!sign_ins.shared.home("1").data.exists());
}
