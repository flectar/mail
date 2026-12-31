//! The push signal of an Exchange account against the fake mailbox, whose
//! changes go out as streaming notifications (#809).

use super::*;
use crate::accounts::credentials::{self, Slot};
use crate::exchange::test_mailbox::{Item as Mail, Mailbox, ago};
use crate::sync::exchange::tests::{Fixture, fixture};
use std::collections::HashSet;

/// Short waits, so a test takes a second or two.
const FAST: Timing = Timing {
    debounce: Duration::from_millis(300),
    minutes: 30,
    stall: Duration::from_secs(30),
    steady: Duration::from_secs(60),
    reconnect: Duration::from_millis(100),
    failed_first: Duration::from_millis(200),
    failed_most: Duration::from_secs(1),
    refused_first: Duration::from_secs(20),
    refused_most: Duration::from_secs(60),
};

/// How long a test waits for what should happen.
const PATIENCE: Duration = crate::sync::outage::A_LONG_TIME;

/// A started signal and what it tells the sync.
struct Signal {
    fixture: Fixture,
    settings: watch::Sender<AccountSettings>,
    signed_in: watch::Sender<bool>,
    in_front: watch::Sender<bool>,
    wakes: mpsc::Receiver<()>,
    pushed: Shared,
    task: tokio::task::JoinHandle<()>,
}

impl Signal {
    /// The signal of an account on `mailbox` with push on, once a pass
    /// reached the server.
    async fn start(mailbox: &Mailbox) -> Self {
        Self::start_with(mailbox, true, FAST).await
    }

    async fn start_with(mailbox: &Mailbox, signed_in: bool, timing: Timing) -> Self {
        let fixture = fixture(mailbox).await;
        let mut config = fixture.config.clone();
        config.settings.push = true;
        let (settings, settings_rx) = watch::channel(config.settings.clone());
        let (signed_in, signed_in_rx) = watch::channel(signed_in);
        let (in_front, in_front_rx) = watch::channel(true);
        let (wake, wakes) = mpsc::channel(8);
        let pushed = Shared::default();
        let actor = Actor {
            wake,
            pushed: Arc::clone(&pushed),
            signed_in: signed_in_rx,
            in_front: in_front_rx,
            catch_up: false,
            returned: fixture.ctx.pace.returned(1),
            back: false,
        };
        let task = tokio::spawn(run_with(
            fixture.ctx.clone(),
            config,
            settings_rx,
            actor,
            timing,
        ));
        Self {
            fixture,
            settings,
            signed_in,
            in_front,
            wakes,
            pushed,
            task,
        }
    }

    /// The next wake-up, and what the sync takes with it.
    async fn woken(&mut self) -> Scope {
        tokio::time::timeout(PATIENCE, self.wakes.recv())
            .await
            .expect("a wake-up")
            .expect("the signal runs");
        take(&self.pushed)
    }

    /// How many times the signal woke the sync in `within`.
    async fn wakes_in(&mut self, within: Duration) -> usize {
        let mut count = 0;
        let until = Instant::now() + within;
        while let Ok(Some(())) = tokio::time::timeout_at(until, self.wakes.recv()).await {
            count += 1;
        }
        count
    }

    fn change(&self, change: impl FnOnce(&mut AccountSettings)) {
        self.settings.send_modify(change);
    }
}

/// Wait until `done` holds.
async fn until(what: &str, done: impl Fn() -> bool) {
    let waited = tokio::time::timeout(PATIENCE, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("never {what}"));
}

/// Wait until the signal waits on a connection for events, the `nth` it
/// opened.
async fn listening(mailbox: &Mailbox, nth: usize) {
    until(&format!("connection {nth}"), || {
        mailbox.requests("GetStreamingEvents").len() >= nth && mailbox.streams() == 1
    })
    .await;
    // The client reads the first message before it waits.
    tokio::time::sleep(Duration::from_millis(100)).await;
    crate::sync::outage::some_turns().await;
}

fn pushed(folders: &[&str], tree: bool) -> Scope {
    Scope::Pushed(Changes {
        folders: folders
            .iter()
            .map(|id| (*id).to_owned())
            .collect::<HashSet<_>>(),
        tree,
    })
}

#[tokio::test]
async fn new_mail_wakes_the_sync_with_its_folder() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    // Only the events from after the subscription come: the sync looks at
    // everything first.
    assert_eq!(signal.woken().await, Scope::Everything);
    assert_eq!(mailbox.operations()[0], "Subscribe");

    mailbox.add_item(Mail::message("i-1", "f-inbox", "Hello", &ago(0)));
    // The item, the new mail and the Inbox's counts: the Inbox, and the
    // tree for the folder's own event.
    assert_eq!(signal.woken().await, pushed(&["f-inbox"], true));
    // The signal never read or changed mail.
    for operation in mailbox.operations() {
        assert!(
            ["Subscribe", "GetStreamingEvents"].contains(&operation.as_str()),
            "{operation}"
        );
    }
    signal.task.abort();
}

#[tokio::test]
async fn a_burst_of_events_wakes_the_sync_once() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    mailbox.add_item(Mail::message("i-1", "f-inbox", "One", &ago(0)));
    mailbox.add_item(Mail::message("i-2", "f-inbox", "Two", &ago(0)));
    mailbox.move_item("i-1", "f-junk", "i-3");
    assert_eq!(signal.wakes_in(Duration::from_secs(1)).await, 1);
    assert_eq!(take(&signal.pushed), pushed(&["f-inbox", "f-junk"], true));
    // Status events wake nothing.
    mailbox.heartbeat();
    assert_eq!(signal.wakes_in(Duration::from_millis(600)).await, 0);
    signal.task.abort();
}

#[tokio::test]
async fn a_connection_the_server_ended_is_made_again_with_the_same_subscription() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    mailbox.close_streams();
    listening(&mailbox, 2).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 1);
    // Its events waited on the server: nothing to catch up on.
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 0);
    signal.task.abort();
}

#[tokio::test]
async fn a_broken_connection_has_the_sync_look_at_everything() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    mailbox.hang_up_streams();
    listening(&mailbox, 2).await;
    // The same subscription, as it lives on the server, but the events sent
    // on the broken connection may be lost.
    assert_eq!(mailbox.requests("Subscribe").len(), 1);
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.task.abort();
}

#[tokio::test]
async fn a_lost_subscription_is_made_again() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    let first = mailbox.subscriptions();
    // A server that restarted knows the subscription no more.
    mailbox.drop_subscriptions();
    until("a new subscription", || {
        mailbox.requests("Subscribe").len() == 2 && mailbox.streams() == 1
    })
    .await;
    assert_ne!(mailbox.subscriptions(), first);
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.task.abort();
}

#[tokio::test]
async fn missed_events_mean_a_new_subscription_and_a_look_at_everything() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    mailbox.miss_events();
    until("a new subscription", || {
        mailbox.requests("Subscribe").len() == 2 && mailbox.streams() == 1
    })
    .await;
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.task.abort();
}

#[tokio::test]
async fn a_server_that_says_nothing_counts_as_gone() {
    let mailbox = Mailbox::new();
    let timing = Timing {
        stall: Duration::from_millis(500),
        ..FAST
    };
    let mut signal = Signal::start_with(&mailbox, true, timing).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    // No status event comes.
    listening(&mailbox, 2).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    // While they come, the connection stays.
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        mailbox.heartbeat();
    }
    assert_eq!(mailbox.requests("GetStreamingEvents").len(), 2);
    signal.task.abort();
}

#[tokio::test]
async fn a_connection_that_lets_nothing_through_is_tried_again_later() {
    let mailbox = Mailbox::new();
    // As behind a proxy that holds the answer back.
    mailbox.hold_back_streams();
    let timing = Timing {
        stall: Duration::from_millis(500),
        steady: Duration::from_millis(300),
        failed_first: Duration::from_secs(1),
        failed_most: Duration::from_secs(4),
        ..FAST
    };
    let signal = Signal::start_with(&mailbox, true, timing).await;
    // Each lasts longer than a steady one, but brings nothing, so the waits
    // between them grow: 1 s, then 2 s, spread.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let tries = mailbox.requests("GetStreamingEvents").len();
    assert!((1..=2).contains(&tries), "{tries}");
    signal.task.abort();
}

#[tokio::test]
async fn turning_push_off_ends_the_subscription() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.change(|settings| settings.push = false);
    until("the end of the subscription", || {
        mailbox.subscriptions().is_empty() && mailbox.streams() == 0
    })
    .await;
    assert_eq!(mailbox.requests("Unsubscribe").len(), 1);
    // Back on, a new one, and a look at everything.
    signal.change(|settings| settings.push = true);
    listening(&mailbox, 2).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 2);
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.task.abort();
}

#[tokio::test]
async fn nothing_while_the_account_needs_a_new_sign_in() {
    let mailbox = Mailbox::new();
    let signal = Signal::start_with(&mailbox, false, FAST).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(mailbox.operations().is_empty());
    signal.signed_in.send_replace(true);
    listening(&mailbox, 1).await;
    // A sign-in that stops working closes the connection. The server would
    // refuse to end the subscription, which it lets go by itself.
    signal.signed_in.send_replace(false);
    until("the connection closed", || mailbox.streams() == 0).await;
    assert!(mailbox.requests("Unsubscribe").is_empty());
    signal.signed_in.send_replace(true);
    listening(&mailbox, 2).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 2);
    signal.task.abort();
}

#[tokio::test]
async fn the_subscription_outlives_a_time_in_the_background() {
    let mailbox = Mailbox::new();
    let mut signal = Signal::start(&mailbox).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.in_front.send_replace(false);
    until("the connection closed", || mailbox.streams() == 0).await;
    // Mail that comes meanwhile waits on the server.
    mailbox.add_item(Mail::message("i-1", "f-inbox", "Meanwhile", &ago(0)));
    assert_eq!(signal.wakes_in(Duration::from_millis(500)).await, 0);
    signal.in_front.send_replace(true);
    listening(&mailbox, 2).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 1);
    assert!(mailbox.requests("Unsubscribe").is_empty());
    assert_eq!(signal.woken().await, pushed(&["f-inbox"], true));
    signal.task.abort();
}

#[tokio::test]
async fn a_subscription_turned_down_is_tried_again_later() {
    let mailbox = Mailbox::new();
    for _ in 0..3 {
        mailbox.refuse("Subscribe", "ErrorExceededSubscriptionCount");
    }
    let mut signal = Signal::start(&mailbox).await;
    // 200 ms, 400 ms, then 800 ms, spread.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let tries = mailbox.requests("Subscribe").len();
    assert!((1..=3).contains(&tries), "{tries}");
    listening(&mailbox, 1).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 4);
    assert_eq!(signal.woken().await, Scope::Everything);
    signal.task.abort();
}

#[tokio::test]
async fn a_server_that_asks_to_wait_is_left_alone() {
    let mailbox = Mailbox::new();
    mailbox.refuse("Subscribe", "ErrorServerBusy");
    let signal = Signal::start(&mailbox).await;
    // The whole account keeps the wait, its sync too.
    let pace = signal.fixture.ctx.pace.account(signal.fixture.config.id);
    until("the server's wait", || pace.paused().is_some()).await;
    // So the signal doesn't try again after its own short wait.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 1);
    signal.task.abort();
}

#[test]
fn scopes_join() {
    let inbox = pushed(&["f-inbox"], false);
    let junk = pushed(&["f-junk"], true);
    assert_eq!(
        inbox.clone().and(junk),
        pushed(&["f-inbox", "f-junk"], true)
    );
    assert_eq!(inbox.clone().and(Scope::Everything), Scope::Everything);
    assert_eq!(Scope::Everything.and(inbox.clone()), Scope::Everything);
    let check = Scope::Check(Changes::default());
    let both = check.clone().and(inbox.clone());
    assert_eq!(both, inbox.clone().and(check.clone()));
    assert!(both.names("f-inbox") && !both.names("f-junk") && both.covers("f-junk"));
    assert!(both.tree() && !check.is_empty());
    assert_eq!(check.and(Scope::Everything), Scope::Everything);
    assert!(inbox.covers("f-inbox") && !inbox.covers("f-junk"));
    assert!(!inbox.tree() && Scope::Everything.tree());
    assert!(pushed(&[], false).is_empty() && !Scope::Everything.is_empty());
}

#[tokio::test]
async fn once_the_network_is_back_the_server_s_next_word_is_waited_for() {
    use crate::sync::outage::{settle, until as at_once};
    let mailbox = Mailbox::new();
    // The connection may stay silent for longer than the test waits.
    let timing = Timing {
        stall: Duration::from_secs(90),
        ..FAST
    };
    let mut signal = Signal::start_with(&mailbox, true, timing).await;
    listening(&mailbox, 1).await;
    assert_eq!(signal.woken().await, Scope::Everything);
    let opened = || mailbox.requests("GetStreamingEvents").len();
    tokio::time::pause();

    // It says something in time, so the connection stays.
    signal.fixture.ctx.pace.note_return(1);
    settle().await;
    tokio::time::advance(Duration::from_secs(45)).await;
    mailbox.heartbeat();
    settle().await;
    tokio::time::advance(Duration::from_secs(10)).await;
    settle().await;
    assert_eq!(opened(), 1);

    // Nothing comes: a new subscription over a new connection.
    signal.fixture.ctx.pace.note_return(1);
    settle().await;
    tokio::time::advance(NEXT_WORD + Duration::from_secs(1)).await;
    settle().await;
    tokio::time::advance(Duration::from_secs(2)).await;
    at_once(|| opened() == 2).await;
    assert_eq!(mailbox.requests("Subscribe").len(), 2);
    signal.task.abort();
}

#[test]
fn waits_after_failures_grow_as_long_as_the_account_s() {
    let mut failures = 0;
    let waits: Vec<_> = (0..6)
        .map(|_| retry_wait(TIMING.failed_first, TIMING.failed_most, &mut failures))
        .map(|wait| wait.as_secs())
        .collect();
    assert_eq!(waits, [30, 60, 120, 240, 300, 300]);
}

#[tokio::test]
async fn a_check_someone_asks_for_ends_the_wait_after_a_failure() {
    use crate::sync::outage::{settle, until as at_once};
    let mailbox = Mailbox::new();
    mailbox.refuse("Subscribe", "ErrorExceededSubscriptionCount");
    let timing = Timing {
        failed_first: Duration::from_secs(240),
        failed_most: pacing::FAILURE_MOST,
        ..FAST
    };
    let signal = Signal::start_with(&mailbox, true, timing).await;
    let tries = || mailbox.requests("Subscribe").len();
    until("a try", || tries() == 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::time::pause();
    settle().await;
    tokio::time::advance(pacing::SOONEST).await;
    settle().await;
    assert_eq!(tries(), 1);
    signal.fixture.ctx.pace.note_asked(1);
    at_once(|| tries() == 2).await;
    signal.task.abort();
}

#[tokio::test]
async fn a_check_asked_for_while_connected_does_not_cut_a_later_wait_short() {
    use crate::sync::outage::settle;
    let mailbox = Mailbox::new();
    let timing = Timing {
        failed_first: Duration::from_secs(240),
        failed_most: pacing::FAILURE_MOST,
        ..FAST
    };
    let signal = Signal::start_with(&mailbox, true, timing).await;
    listening(&mailbox, 1).await;
    signal.fixture.ctx.pace.note_asked(1);
    mailbox.hang_up_streams();
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::time::pause();
    tokio::time::advance(pacing::SOONEST * 2).await;
    settle().await;
    assert_eq!(mailbox.requests("GetStreamingEvents").len(), 1);
    signal.task.abort();
}

#[tokio::test]
async fn a_check_someone_asks_for_does_not_try_a_refused_sign_in_again() {
    use crate::sync::outage::settle;
    let mailbox = Mailbox::new();
    let signal = Signal::start_with(&mailbox, false, FAST).await;
    let ctx = &signal.fixture.ctx;
    credentials::store_async(
        ctx.credentials.clone(),
        1,
        Slot::Password,
        "no longer right".into(),
    )
    .await
    .unwrap();
    let tries = || signal.fixture._server.seen().len();
    let before = tries();
    signal.signed_in.send_replace(true);
    until("a try", || tries() > before).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let refused = tries();
    tokio::time::pause();
    ctx.pace.note_asked(1);
    settle().await;
    tokio::time::advance(pacing::SOONEST * 2).await;
    settle().await;
    assert_eq!(tries(), refused);
    // Nothing got past the sign-in.
    assert!(mailbox.requests("Subscribe").is_empty());
    signal.task.abort();
}
