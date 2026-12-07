use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::config::Paths;

async fn core() -> (tempfile::TempDir, Core) {
    let tmp = tempfile::tempdir().unwrap();
    let core = Core::start(Paths::for_tests(tmp.path())).await.unwrap();
    (tmp, core)
}

/// A change saved through `update_settings` is read and written on the
/// database writer, so a save queued behind it waits and sees its result
/// instead of overwriting it with an older copy (#642).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_saved_at_the_same_time_are_both_kept() {
    let (_tmp, core) = core().await;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    // The first change holds the writer until the test lets it go.
    let first = tokio::spawn({
        let core = core.clone();
        async move {
            core.update_settings(move |settings| {
                settings.theme = "carbon".to_owned();
                entered_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the test should let the first change finish");
                Ok(())
            })
            .await
        }
    });
    entered_rx.await.expect("the first change should start");

    // This one queues behind the first. Without the fix it would read the
    // settings before the first change was saved and write the old theme back.
    let second = tokio::spawn({
        let core = core.clone();
        async move {
            core.update_settings(move |settings| {
                settings.show_tabs = true;
                Ok(())
            })
            .await
        }
    });

    // Give the second change time to reach its read, then let the first finish.
    tokio::time::sleep(Duration::from_millis(100)).await;
    release_tx.send(()).unwrap();
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();

    let settings = core.get_settings().await.unwrap();
    assert_eq!(settings.theme, "carbon");
    assert!(settings.show_tabs);
}
