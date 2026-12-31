use super::*;
use std::sync::Mutex;
use tokio::io::DuplexStream;

/// What the stand-in browser does once the app watches its tab.
#[derive(Clone)]
enum Step {
    /// The page sends a request with this token.
    Request(&'static str, String),
    /// The page can't be opened.
    Fails(&'static str),
    /// The user closes the window.
    Closes,
    Waits,
}

#[derive(Default)]
struct Stand {
    /// The steps of each browser that is opened, in turn.
    runs: Mutex<Vec<Vec<Step>>>,
    /// Whether each was hidden.
    opened: Mutex<Vec<bool>>,
    /// The tokens that open the mailbox.
    good: Vec<String>,
    seen: Arc<Mutex<Vec<String>>>,
}

async fn read(pipe: &mut DuplexStream) -> Option<Value> {
    let mut bytes = Vec::new();
    loop {
        match pipe.read_u8().await.ok()? {
            0 => return serde_json::from_slice(&bytes).ok(),
            byte => bytes.push(byte),
        }
    }
}

async fn write(pipe: &mut DuplexStream, message: Value) {
    let mut bytes = message.to_string().into_bytes();
    bytes.push(0);
    // In pieces, as a pipe may give them.
    for piece in bytes.chunks(37) {
        if pipe.write_all(piece).await.is_err() {
            return;
        }
        tokio::task::yield_now().await;
    }
}

async fn browser(mut pipe: DuplexStream, steps: Vec<Step>, seen: Arc<Mutex<Vec<String>>>) {
    let first = read(&mut pipe).await.unwrap();
    assert_eq!(first["method"], "Target.setAutoAttach");
    let tab = json!({ "method": "Target.attachedToTarget", "params": { "sessionId": "tab", "targetInfo": { "type": "page" } } });
    write(&mut pipe, tab).await;
    let mut watched = false;
    let navigation = loop {
        let Some(message) = read(&mut pipe).await else {
            return;
        };
        assert_eq!(message["sessionId"], "tab");
        watched |= message["method"] == "Network.enable";
        if message["method"] == "Page.navigate" {
            break message;
        }
    };
    assert!(watched, "the page opened before its requests were watched");
    let url = navigation["params"]["url"].as_str().unwrap().to_owned();
    seen.lock().unwrap().push(url);
    for step in steps {
        match step {
            Step::Request(url, token) => {
                let headers = json!({ "Authorization": format!("Bearer {token}"), "x-anchormailbox": "PUID:1@t" });
                write(&mut pipe, json!({ "method": "Network.requestWillBeSent", "sessionId": "tab", "params": { "request": { "url": url, "headers": headers } } })).await;
            }
            Step::Fails(text) => {
                write(
                    &mut pipe,
                    json!({ "id": navigation["id"], "result": { "errorText": text } }),
                )
                .await;
            }
            Step::Closes => return,
            Step::Waits => std::future::pending().await,
        }
    }
    while let Some(message) = read(&mut pipe).await {
        if message["method"] == "Browser.close" {
            seen.lock().unwrap().push("closed".into());
            return;
        }
    }
}

#[async_trait::async_trait]
impl Host for Stand {
    fn open(&self, _profile: &Path, hidden: bool) -> Result<Running> {
        self.opened.lock().unwrap().push(hidden);
        let steps = self.runs.lock().unwrap().remove(0);
        let (ours, theirs) = tokio::io::duplex(64);
        tokio::spawn(browser(theirs, steps, self.seen.clone()));
        Ok(Running {
            pipe: Box::new(ours),
            _child: None,
        })
    }

    async fn opens(&self, _owner: Owner, session: &Session) -> Result<bool> {
        Ok(self.good.iter().any(|token| token == session.token()))
    }
}

/// A browser that opens as often as `signed_in` has entries, signed in as the
/// user of `token` for each that is true, and otherwise closed again.
pub(crate) fn opening(token: &str, signed_in: &[bool]) -> Arc<dyn Host> {
    let runs = signed_in.iter().map(|signed_in| match signed_in {
        true => vec![Step::Request(MAILBOX, token.to_owned())],
        false => vec![Step::Closes],
    });
    Arc::new(Stand {
        runs: Mutex::new(runs.collect()),
        good: vec![token.to_owned()],
        ..Stand::default()
    })
}

pub(crate) fn token(user: &str, minutes: i64, mark: &str) -> String {
    let exp = crate::models::now_ms() / 1000 + minutes * 60;
    let claims =
        json!({ "tid": "t", "oid": user, "upn": "ana@example.com", "exp": exp, "mark": mark });
    format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

const MAILBOX: &str = "https://outlook.office.com/owa/startupdata.ashx?app=Mail";

fn setup(
    runs: Vec<Vec<Step>>,
    good: &[&String],
    identity: Option<Identity>,
) -> (Browser, Arc<Stand>) {
    let stand = Arc::new(Stand {
        runs: Mutex::new(runs),
        good: good.iter().map(|token| (*token).clone()).collect(),
        ..Stand::default()
    });
    let browser = Browser::new(
        stand.clone(),
        Owner::App,
        PathBuf::from("profile"),
        Some("ana@example.com"),
        identity,
    );
    (browser.unwrap(), stand)
}

#[tokio::test]
async fn takes_the_token_that_opens_the_mailbox() {
    let good = token("ana", 60, "good");
    let steps = vec![
        Step::Fails("net::ERR_ABORTED"),
        Step::Request(
            "https://outlook.office.com/owa/published/service.svc",
            token("ana", 60, "published"),
        ),
        Step::Request(
            "https://example.com/owa/service.svc",
            token("ana", 60, "elsewhere"),
        ),
        Step::Request("https://outlook.office.com/api/x", token("ana", 60, "api")),
        Step::Request(MAILBOX, token("ana", 2, "nearly over")),
        Step::Request(MAILBOX, token("ana", 60, "other service")),
        Step::Request(MAILBOX, good.clone()),
    ];
    let (browser, stand) = setup(vec![steps], &[&good], None);
    let signed_in = browser.sign_in().await.unwrap();
    assert_eq!(signed_in.name.as_deref(), Some("ana@example.com"));
    assert_eq!(signed_in.identity.user, "ana");
    let session = browser.session(None).await.unwrap();
    assert_eq!(session.token(), good);
    assert_eq!(*stand.opened.lock().unwrap(), [false]);
    let seen = stand.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        [
            "https://outlook.office.com/mail/?realm=example.com&login_hint=ana%40example.com",
            "closed"
        ]
    );
}

#[tokio::test]
async fn renews_a_refused_token_without_a_window() {
    let (old, new) = (token("ana", 60, "old"), token("ana", 60, "new"));
    let runs = vec![
        vec![Step::Request(MAILBOX, old.clone())],
        // The page still has the refused one at first.
        vec![
            Step::Request(MAILBOX, old.clone()),
            Step::Request(MAILBOX, new.clone()),
        ],
    ];
    let (browser, stand) = setup(runs, &[&old, &new], None);
    assert_eq!(browser.session(None).await.unwrap().token(), old);
    assert_eq!(browser.session(None).await.unwrap().token(), old);
    assert_eq!(browser.session(Some(&old)).await.unwrap().token(), new);
    assert_eq!(*stand.opened.lock().unwrap(), [true, true]);
}

#[tokio::test(start_paused = true)]
async fn asks_the_user_and_opens_no_window_by_itself() {
    let good = token("ana", 60, "good");
    let runs = vec![
        vec![Step::Waits],
        vec![Step::Request(MAILBOX, good.clone())],
    ];
    let (browser, stand) = setup(runs, &[&good], None);
    for _ in 0..3 {
        assert!(matches!(
            browser.session(None).await,
            Err(CoreError::NeedsReauth)
        ));
    }
    // Only the first of the three opened a browser, and without a window.
    assert_eq!(*stand.opened.lock().unwrap(), [true]);
    browser.sign_in().await.unwrap();
    assert_eq!(browser.session(None).await.unwrap().token(), good);
    assert_eq!(*stand.opened.lock().unwrap(), [true, false]);
}

#[tokio::test]
async fn a_closed_window_is_no_sign_in() {
    let (browser, _) = setup(vec![vec![Step::Closes]], &[], None);
    assert!(matches!(
        browser.sign_in().await,
        Err(CoreError::NeedsReauth)
    ));
}

#[tokio::test]
async fn another_users_sign_in_is_refused() {
    let other = token("eva", 60, "other");
    let ana = Identity {
        tenant: "t".into(),
        user: "ana".into(),
    };
    let (browser, _) = setup(
        vec![vec![Step::Request(MAILBOX, other.clone())]],
        &[&other],
        Some(ana),
    );
    assert!(matches!(browser.sign_in().await, Err(CoreError::Auth(_))));
    let state = browser.state.lock().await;
    assert!(state.session.is_none());
    assert_eq!(state.identity.as_ref().unwrap().user, "ana");
}

#[tokio::test]
async fn without_a_network_nobody_has_to_sign_in() {
    let good = token("ana", 60, "good");
    let runs = vec![
        vec![Step::Fails("net::ERR_INTERNET_DISCONNECTED")],
        vec![Step::Request(MAILBOX, good.clone())],
    ];
    let (browser, _) = setup(runs, &[&good], None);
    assert!(matches!(
        browser.session(None).await,
        Err(CoreError::Offline)
    ));
    assert_eq!(browser.session(None).await.unwrap().token(), good);
}

/// Opens the browser of this computer with the profile in
/// `FLECTAR_OWA_PROFILE`: with a window to sign in when `FLECTAR_OWA_WINDOW`
/// is set, and then without one.
#[tokio::test]
#[ignore = "signs in to a real mailbox"]
async fn live_sign_in() {
    let profile = PathBuf::from(std::env::var_os("FLECTAR_OWA_PROFILE").expect("a profile"));
    let make =
        || Browser::new(Arc::new(Installed), Owner::App, profile.clone(), None, None).unwrap();
    if std::env::var_os("FLECTAR_OWA_WINDOW").is_some() {
        make().sign_in().await.expect("a sign-in in the window");
        println!("window: signed in");
    }
    let started = Instant::now();
    let browser = Arc::new(make());
    browser
        .session(None)
        .await
        .expect("a sign-in without a window");
    println!("hidden: signed in after {} s", started.elapsed().as_secs());
    let tree = Client::new(Owner::App, browser).folders().await.unwrap();
    println!("folders {}", tree.folders.len());
}

#[test]
fn an_identity_reads_back_from_the_user_name() {
    let ana = Identity {
        tenant: "t".into(),
        user: "ana".into(),
    };
    assert_eq!(Identity::parse(&ana.to_string()), Some(ana));
    for name in ["", "ana", "/ana", "t/", "ana@example.com"] {
        assert_eq!(Identity::parse(name), None, "{name}");
    }
}
