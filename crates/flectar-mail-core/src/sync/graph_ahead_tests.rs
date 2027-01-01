//! Texts that come ahead of time from Graph, several at a time, against a
//! stand-in that answers each when the test says so.
use super::*;

const RETRY: &str = "Retry-After: 37\r\n";

impl Server {
    /// An Inbox of `count` messages whose headers are here, and whose texts
    /// wait for the test. These tests take turns, as the memory for texts that
    /// come ahead is shared and doesn't last for two of them.
    async fn with_texts(count: usize) -> (Self, Fixture<MockGraph>) {
        static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let turn = TURN.lock().await;
        let (mut server, mut f) = Self::start(count).await;
        server._turn = Some(turn);
        f.until_the_end().await;
        server.with(|state| {
            state.hold_texts = true;
            state.requests.clear();
        });
        (server, f)
    }

    /// Waits until these texts are asked for, and makes sure no other is.
    async fn holds(&self, ids: &[&str]) {
        let held = || {
            self.with(|state| {
                let held = state.held.iter().map(|(id, _)| id.clone());
                let mut held = held.collect::<Vec<_>>();
                held.sort_unstable();
                held
            })
        };
        let enough = async {
            while held().len() < ids.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(10), enough).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(held(), ids);
    }

    async fn answer(&self, id: &str, status: u16, head: &str, body: &str) {
        let mut stream = self.with(|state| {
            let at = state.held.iter().position(|(held, _)| held == id);
            state.held.remove(at.unwrap()).1
        });
        let length = body.len();
        let head = format!(
            "HTTP/1.1 {status} Mock\r\n{head}Content-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        // The app doesn't read all of one that is too large.
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(body.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    async fn send(&self, ids: &[&str]) {
        for id in ids {
            let text = format!("Subject: {id}\r\n\r\nText of {id}");
            self.answer(id, 200, "", &text).await;
        }
    }

    fn asked(&self) -> usize {
        self.with(|state| state.requests.len())
    }
}

impl Fixture<MockGraph> {
    /// The messages of the Inbox whose texts are here.
    async fn texts(&self, count: usize) -> Vec<usize> {
        let mut here = Vec::new();
        for n in 0..count {
            if self.body(&format!("old-{n}")).await.0 == "cached" {
                here.push(n);
            }
        }
        here
    }

    async fn ahead(&self, ahead: &mut Ahead, wake: impl Future<Output = ()>) -> (bool, Result<()>) {
        let client = &self.session.client;
        let (woken, done) = download_ahead(&self.ctx, &self.config, client, ahead, wake).await;
        (woken.is_some(), done)
    }
}

#[tokio::test]
async fn three_texts_come_at_a_time_until_something_else_waits() {
    let (server, f) = Server::with_texts(6).await;
    let (wake, woken) = oneshot::channel::<()>();
    let mut ahead = Ahead::default();
    let test = async {
        server.holds(&["old-0", "old-1", "old-2"]).await;
        server.send(&["old-1"]).await;
        server.holds(&["old-0", "old-2", "old-3"]).await;
        wake.send(()).unwrap();
        server.send(&["old-2"]).await;
        server.holds(&["old-0", "old-3"]).await;
        server.send(&["old-0", "old-3"]).await;
    };
    let wake = async { woken.await.unwrap() };
    let ((woken, done), ()) = tokio::join!(f.ahead(&mut ahead, wake), test);
    done.unwrap();
    assert!(woken);
    assert_eq!(f.texts(6).await, [0, 1, 2, 3]);
    assert_eq!(server.asked(), 4);
}

#[tokio::test]
async fn a_limit_for_one_text_keeps_the_others_and_asks_for_no_more() {
    let (server, f) = Server::with_texts(6).await;
    let mut ahead = Ahead::default();
    let test = async {
        server.holds(&["old-0", "old-1", "old-2"]).await;
        server.answer("old-1", 429, RETRY, "{}").await;
        server.holds(&["old-0", "old-2"]).await;
        server.send(&["old-0", "old-2"]).await;
    };
    let ((woken, done), ()) = tokio::join!(f.ahead(&mut ahead, std::future::pending()), test);
    assert!(!woken);
    let wait = Some(Duration::from_secs(37));
    assert!(
        matches!(done, Err(CoreError::RateLimited { retry_after, .. }) if retry_after == wait),
        "{done:?}"
    );
    assert_eq!(f.texts(6).await, [0, 2]);
    assert_eq!(server.asked(), 3);
}

/// Neither for texts nor for anything else, also when somebody asks.
#[tokio::test]
async fn after_a_limit_for_a_text_the_account_waits() {
    let (server, f) = Server::with_texts(6).await;
    let worker = Worker::start(&f).await;
    server.holds(&["old-0", "old-1", "old-2"]).await;
    server.answer("old-1", 429, RETRY, "{}").await;
    server.send(&["old-0", "old-2"]).await;
    while f.texts(6).await != [0, 2] {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let asked = server.asked();
    let check = SyncCmd::SyncNow { complete: None };
    worker.commands.try_send(check).unwrap();
    server.holds(&[]).await;
    assert_eq!(server.asked(), asked);
}

#[tokio::test]
async fn a_failed_and_a_large_text_hold_up_no_other() {
    let (server, f) = Server::with_texts(5).await;
    let mut ahead = Ahead::default();
    let large = format!(
        "Subject: Large\r\n\r\n{}",
        "A long line of text.\r\n".repeat(Ahead::SHARE as usize / 22 + 1)
    );
    let test = async {
        server.holds(&["old-0", "old-1", "old-2"]).await;
        server.answer("old-0", 200, "", &large).await;
        server.holds(&["old-1", "old-2"]).await;
        server.answer("old-1", 404, "", "{}").await;
        server.send(&["old-2"]).await;
        // It comes again with none beside it.
        server.holds(&["old-0"]).await;
        server.answer("old-0", 200, "", &large).await;
        server.holds(&["old-3", "old-4"]).await;
        server.send(&["old-3", "old-4"]).await;
    };
    let ((woken, done), ()) = tokio::join!(f.ahead(&mut ahead, std::future::pending()), test);
    done.unwrap();
    assert!(!woken);
    assert_eq!(f.texts(5).await, [0, 2, 3, 4]);
    assert_eq!(server.asked(), 6);
}

#[tokio::test]
async fn a_connection_that_breaks_ends_the_downloads() {
    let (server, f) = Server::with_texts(6).await;
    let mut ahead = Ahead::default();
    let test = async {
        server.holds(&["old-0", "old-1", "old-2"]).await;
        server.send(&["old-2"]).await;
        server.holds(&["old-0", "old-1", "old-3"]).await;
        server.with(|state| state.held.clear());
    };
    let ((woken, done), ()) = tokio::join!(f.ahead(&mut ahead, std::future::pending()), test);
    assert!(!woken);
    assert!(matches!(done, Err(CoreError::Network(_))), "{done:?}");
    assert_eq!(f.texts(6).await, [2]);
    assert_eq!(server.asked(), 4);
}

#[tokio::test]
async fn a_message_opens_while_three_texts_are_under_way() {
    let (server, f) = Server::with_texts(5).await;
    let client = crate::sync::exchange::Mailbox::open(&f.ctx, &f.config)
        .await
        .unwrap();
    let opened = f.message_id("old-4").await.unwrap();
    let mut ahead = Ahead::default();
    let test = async {
        server.holds(&["old-0", "old-1", "old-2"]).await;
        let open = fetch_body(&f.ctx, &f.config, &client, opened, BodyFetch::Open);
        let answer = async {
            server.holds(&["old-0", "old-1", "old-2", "old-4"]).await;
            server.send(&["old-4"]).await;
        };
        tokio::join!(open, answer).0.unwrap();
        assert_eq!(f.texts(5).await, [4]);
        server.send(&["old-0", "old-1", "old-2"]).await;
        server.holds(&["old-3"]).await;
        server.send(&["old-3"]).await;
    };
    let ((_, done), ()) = tokio::join!(f.ahead(&mut ahead, std::future::pending()), test);
    done.unwrap();
    assert_eq!(f.texts(5).await, [0, 1, 2, 3, 4]);
    assert_eq!(server.asked(), 5);
}

#[tokio::test]
async fn on_a_slow_line_texts_come_one_by_one() {
    let (server, mut f) = Server::with_texts(3).await;
    let crate::sync::exchange::Mailbox::Graph(mail) = &mut f.session.client else {
        panic!("the account isn't on Graph");
    };
    mail.set_wait(Duration::from_secs(1));
    let mut ahead = Ahead::default();
    let test = async {
        server.holds(&["old-0", "old-1", "old-2"]).await;
        // None of them comes in time.
        while server.asked() == 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for left in (1..=3).rev() {
            // The last one asked for is the only one that still waits.
            let id = server.with(|state| {
                state.held.drain(..state.held.len() - 1);
                state.held[0].0.clone()
            });
            server.holds(&[id.as_str()]).await;
            server.send(&[id.as_str()]).await;
            while left > 1 && server.with(|state| state.held.is_empty()) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };
    let ((_, done), ()) = tokio::join!(f.ahead(&mut ahead, std::future::pending()), test);
    done.unwrap();
    assert_eq!(f.texts(3).await, [0, 1, 2]);
    assert_eq!(server.asked(), 6);
}

/// Many texts count as a download in bulk until they give way or fail, and a
/// few don't.
#[tokio::test]
async fn many_texts_are_a_download_in_bulk_while_they_come() {
    for (count, fails) in [(6, false), (25, false), (25, true)] {
        let (server, f) = Server::with_texts(count).await;
        let (wake, woken) = oneshot::channel::<()>();
        let mut ahead = Ahead::default();
        let test = async {
            server.holds(&["old-0", "old-1", "old-2"]).await;
            assert_eq!(f.ctx.db.bulk_downloads(), usize::from(count > 6));
            if fails {
                server.answer("old-1", 429, RETRY, "{}").await;
                server.holds(&["old-0", "old-2"]).await;
                server.send(&["old-0", "old-2"]).await;
            } else {
                wake.send(()).unwrap();
                server.send(&["old-0", "old-1", "old-2"]).await;
            }
        };
        let wake = async {
            if woken.await.is_err() {
                std::future::pending().await
            }
        };
        let ((_, done), ()) = tokio::join!(f.ahead(&mut ahead, wake), test);
        assert_eq!(done.is_err(), fails);
        assert_eq!(f.ctx.db.bulk_downloads(), 0);
    }
}

#[tokio::test]
async fn texts_that_wait_for_the_server_give_way_too() {
    let (server, f) = Server::with_texts(3).await;
    let mut ahead = Ahead::default();
    for _ in 0..crate::sync::exchange::ahead::Asked::MOST {
        ahead.asked.count();
    }
    let wake = tokio::time::sleep(Duration::from_millis(100));
    let (woken, done) = f.ahead(&mut ahead, wake).await;
    done.unwrap();
    assert!(woken);
    assert_eq!(server.asked(), 0);
}
