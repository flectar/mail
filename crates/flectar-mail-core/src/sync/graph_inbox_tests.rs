//! The Inbox on its own between two checks of every folder (#1928).
use super::*;

const INBOX_PAGE: &str = "/v1.0/me/mailFolders/inbox/messages/delta";

/// A worker that checks every five minutes, past its first checks. The clock
/// stands still but for the steps of [`goes_on`].
async fn checking(server: &Server, f: &mut Fixture<MockGraph>) -> Worker {
    f.until_the_end().await;
    f.until_the_end().await;
    f.announced();
    tokio::time::pause();
    let worker = at_this_moment(Worker::checking(f, CheckInterval::Minutes(5))).await;
    let mut events = f.ctx.bus.subscribe();
    at_this_moment(a_pass(&mut events, true)).await;
    at_this_moment(rests(server)).await;
    worker
}

/// Until the worker has asked for nothing for a while.
async fn rests(server: &Server) {
    let mut asked = server.requests();
    let mut quiet = std::time::Instant::now();
    while quiet.elapsed() < Duration::from_millis(40) {
        tokio::task::yield_now().await;
        if server.requests() != asked {
            asked = server.requests();
            quiet = std::time::Instant::now();
        }
    }
}

/// Lets this time pass, a few seconds at once.
async fn goes_on(server: &Server, time: Duration) {
    let ends = tokio::time::Instant::now() + time;
    while tokio::time::Instant::now() < ends {
        let left = ends - tokio::time::Instant::now();
        tokio::time::advance(left.min(Duration::from_secs(4))).await;
        at_this_moment(rests(server)).await;
    }
}

fn asked_since(server: &Server, before: usize) -> Vec<String> {
    server.with(|state| {
        let paths = state.requests[before..].iter();
        paths
            .map(|path| path.split('?').next().unwrap().to_owned())
            .collect()
    })
}

#[tokio::test]
async fn new_mail_shows_within_about_half_a_minute() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let before = server.requests();
    server.arrive("new");
    server.read("old-0");
    goes_on(&server, Duration::from_secs(36)).await;
    let messages = at_this_moment(f.messages()).await;
    assert!(messages.contains(&kept("Inbox", "new", false, false)));
    assert!(messages.contains(&kept("Inbox", "old-0", true, false)));
    let new = at_this_moment(f.threads(&["new"])).await;
    assert_eq!(f.announced_now(), new);
    // Only the Inbox was asked about, and then the text of the new message.
    let asked = asked_since(&server, before);
    assert_eq!(asked[0], INBOX_PAGE);
    assert!(
        asked[1..].iter().all(|path| {
            path == INBOX_PAGE || path == "/v1.0/me/mailFolders/inbox" || path.ends_with("/$value")
        }),
        "{asked:?}"
    );
    // The check of every folder goes on from there.
    goes_on(&server, Duration::from_secs(300)).await;
    let asked = asked_since(&server, before);
    assert!(asked.iter().any(|path| path.contains("/archive/")));
    assert_eq!(at_this_moment(f.messages()).await.len(), 4);
    assert!(f.announced().is_empty(), "announced once");
}

/// With nothing new each look is one request, and wakes nothing in the app.
#[tokio::test]
async fn a_look_at_an_inbox_without_news_is_one_request() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let mut events = f.ctx.bus.subscribe();
    let writes = f.ctx.db.writes();
    let before = server.requests();
    goes_on(&server, Duration::from_secs(4 * 60)).await;
    let asked = asked_since(&server, before);
    assert!((6..=8).contains(&asked.len()), "{asked:?}");
    assert!(asked.iter().all(|path| path == INBOX_PAGE), "{asked:?}");
    assert!(events.try_recv().is_err());
    assert!(!writes.has_changed().unwrap());
    // What comes after that is still seen.
    server.arrive("new");
    goes_on(&server, Duration::from_secs(36)).await;
    assert!(at_this_moment(f.has("new")).await);
}

/// The question alone tells, with the place that the pass before kept. A pass
/// brings what came.
#[tokio::test]
async fn an_inbox_without_news_takes_no_pass() {
    let (server, mut f) = Server::start(3).await;
    assert!(!inbox_is_quiet(&mut f.session).await.unwrap());
    f.until_the_end().await;
    f.pass().await;
    let before = server.requests();
    let stored = states(&f).await;
    for _ in 0..3 {
        assert!(inbox_is_quiet(&mut f.session).await.unwrap());
    }
    assert_eq!(asked_since(&server, before), [INBOX_PAGE; 3]);
    assert_eq!(states(&f).await, stored);
    server.arrive("new");
    for _ in 0..2 {
        assert!(!inbox_is_quiet(&mut f.session).await.unwrap());
    }
    f.pass().await;
    assert!(f.has("new").await);
    assert!(inbox_is_quiet(&mut f.session).await.unwrap());
}

/// A server that keeps only its last answer's link is still asked with that
/// one, so the Inbox isn't listed again.
#[tokio::test]
async fn each_look_goes_on_from_the_last_answer() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let before = server.requests();
    for _ in 0..12 {
        server.with(|state| state.expired = state.rounds.len() - 2);
        goes_on(&server, Duration::from_secs(8)).await;
    }
    let asked = server.with(|state| state.requests[before..].to_vec());
    let links = asked.iter().collect::<HashSet<_>>();
    assert!(asked.len() >= 2, "{asked:?}");
    assert_eq!(links.len(), asked.len(), "a new link each time: {asked:?}");
    server.arrive("new");
    goes_on(&server, Duration::from_secs(36)).await;
    let new = at_this_moment(f.threads(&["new"])).await;
    assert_eq!(f.announced_now(), new);
    goes_on(&server, Duration::from_secs(300)).await;
    assert!(f.announced().is_empty(), "announced once");
}

/// More new mail than a look reads goes on at once.
#[tokio::test]
async fn new_mail_of_several_pages_comes_once() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let new = (0..4 * PAGE + 2)
        .map(|n| format!("new-{n}"))
        .collect::<Vec<_>>();
    for id in &new {
        server.arrive(id);
    }
    goes_on(&server, Duration::from_secs(36)).await;
    let new = new.iter().map(String::as_str).collect::<Vec<_>>();
    let new = at_this_moment(f.threads(&new)).await;
    assert_eq!(f.announced_now(), new);
    goes_on(&server, Duration::from_secs(300)).await;
    assert_eq!(at_this_moment(f.messages()).await.len(), 4 * PAGE + 5);
    assert!(f.announced().is_empty(), "announced once");
}

/// Another device made a folder and moved a message there, which the Inbox's
/// changes name first, a moment before the list of folders has it. It stays the
/// same message here.
#[tokio::test]
async fn a_message_moved_to_a_folder_not_known_yet_stays() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let id = at_this_moment(f.message_id("old-1")).await;
    assert!(id.is_some());
    let before = server.requests();
    server.take("old-1", Some("projects"));
    while server.requests() == before {
        goes_on(&server, Duration::from_secs(1)).await;
    }
    // A check that didn't wait for the list would be over by now.
    goes_on(&server, Duration::from_secs(2)).await;
    server.with(|state| state.made.push("projects"));
    goes_on(&server, Duration::from_secs(8)).await;
    let messages = at_this_moment(f.messages()).await;
    assert!(
        messages.contains(&kept("projects", "old-1", false, false)),
        "{messages:?}"
    );
    assert_eq!(at_this_moment(f.message_id("old-1")).await, id);
}

/// A message moved where nobody sees it goes here too, with one check of every
/// folder. The looks after it are single requests again.
#[tokio::test]
async fn a_message_moved_to_a_hidden_folder_goes() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    server.with(|state| {
        state.made.push("unseen");
        state.hidden.push("unseen");
    });
    server.take("old-1", Some("unseen"));
    goes_on(&server, Duration::from_secs(44)).await;
    assert!(!at_this_moment(f.has("old-1")).await);
    let before = server.requests();
    goes_on(&server, Duration::from_secs(120)).await;
    let asked = asked_since(&server, before);
    assert!((3..=5).contains(&asked.len()), "{asked:?}");
    assert!(asked.iter().all(|path| path == INBOX_PAGE), "{asked:?}");
}

#[tokio::test]
async fn an_expired_state_of_the_inbox_lists_it_again() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let id = at_this_moment(f.message_id("old-1")).await;
    server.with(|state| state.expired = state.rounds.len());
    server.arrive("new");
    server.take("old-2", None);
    goes_on(&server, Duration::from_secs(60)).await;
    assert_eq!(at_this_moment(f.message_id("old-1")).await, id);
    assert!(at_this_moment(f.has("new")).await);
    assert!(!at_this_moment(f.has("old-2")).await);
}

#[tokio::test]
async fn an_account_that_checks_only_when_asked_leaves_the_inbox_alone() {
    let (server, mut f) = Server::start(3).await;
    f.until_the_end().await;
    tokio::time::pause();
    let _worker = at_this_moment(Worker::start(&f)).await;
    let mut events = f.ctx.bus.subscribe();
    at_this_moment(a_pass(&mut events, true)).await;
    at_this_moment(rests(&server)).await;
    let before = server.requests();
    goes_on(&server, Duration::from_secs(120)).await;
    assert_eq!(asked_since(&server, before), [""; 0]);
}

/// A server that asks for a wait without saying how long gets 45 seconds at
/// least.
#[tokio::test]
async fn the_inbox_rests_while_the_server_asks_to_wait() {
    let (server, mut f) = Server::start(3).await;
    let _worker = checking(&server, &mut f).await;
    let before = server.requests();
    server.with(|state| state.busy = true);
    while server.requests() == before {
        goes_on(&server, Duration::from_secs(4)).await;
    }
    server.with(|state| state.busy = false);
    server.arrive("new");
    goes_on(&server, Duration::from_secs(40)).await;
    assert_eq!(asked_since(&server, before).len(), 1);
    goes_on(&server, Duration::from_secs(60)).await;
    assert!(at_this_moment(f.has("new")).await);
}
