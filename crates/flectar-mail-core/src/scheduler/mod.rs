//! Wakes snoozed threads, brings back conversations nobody replied to in
//! time, and nudges account actors when timed actions
//! (send-later, undo-send windows) come due. Timers are app-local: anything
//! past due fires at the next look or at launch. The stores are looked at
//! when the next of their times comes and after they changed, and otherwise
//! not at all, so that an app at rest lets the processor sleep.

use crate::db::Db;
use crate::db::repo;
use crate::error::Result;
use crate::events::{CoreEvent, EventBus};
use crate::models::now_ms;
use crate::wall_clock;
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, watch};
use tokio::time::Instant;

use crate::caldav::task::CalTasks;
use crate::sync::engine::{AccountHandle, SyncCmd};

/// How long after a change the stores are looked at, and the shortest time
/// between two looks. While mail comes in, they change all the time, and
/// changes a server turned down come due again milliseconds apart.
const AFTER_CHANGE: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5_000 });
/// The shortest time between two checks of the reply reminders, unless one
/// comes due, and how long what couldn't be read or written waits for the
/// next look.
const TRY_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 2_000 } else { 30_000 });
/// A reply reminder whose message never arrived on this device is
/// forgotten this long after its time: long enough that a device that never
/// gets the message, such as one without a POP3 account's Sent copy,
/// doesn't end the reminder for the device that sent it.
const REMINDER_STALE_MS: i64 = 365 * 24 * 60 * 60_000;

/// What a look at the mail store finds.
#[derive(Default)]
struct Found {
    /// The conversations whose snooze is over, and since when.
    woken: Vec<(i64, i64)>,
    /// A shared snooze is over whose conversation never arrived here. Not
    /// looked for beside `woken`, whose shared snoozes are over as well.
    expired: bool,
    /// Reply reminders are to be checked.
    reminders: bool,
    /// The accounts of which a timed action came due.
    due: Vec<i64>,
    /// When the next snooze ends, or the next reminder or action comes due.
    next: Option<i64>,
    /// When the next reply reminder comes due.
    remind_at: Option<i64>,
    /// Something couldn't be read.
    incomplete: bool,
}

/// When to look at the stores again, besides after a change to one.
#[derive(Clone, Copy)]
struct NextLook {
    /// The next of the stores' own times.
    at: Option<i64>,
    /// For what the last look left undone.
    again: Option<Instant>,
    /// Not before this.
    earliest: Instant,
}

impl NextLook {
    async fn comes(self) {
        let at = async {
            match self.at {
                Some(at) => wall_clock::until(at).await,
                None => std::future::pending().await,
            }
        };
        let again = async {
            match self.again {
                Some(again) => tokio::time::sleep_until(again).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = at => {}
            () = again => {}
        }
        tokio::time::sleep_until(self.earliest).await;
    }
}

/// Look for everything at once, as each read of a store wakes its thread and
/// then the caller. What can't be read is left for the next look.
fn look(conn: &Connection, now: i64, nudged_until: i64, check_reminders: bool) -> Found {
    let mut incomplete = false;
    let woken = read(repo::snoozes::woken(conn, now), &mut incomplete);
    let expired = woken.is_empty() && read(repo::snoozes::any_expired(conn, now), &mut incomplete);
    let reminders = check_reminders && read(reminders_due(conn, now), &mut incomplete);
    let due = repo::actions::mail_due_between(conn, nudged_until, now);
    let due = read(due, &mut incomplete);
    let remind_at = repo::reply_reminders::next_after(conn, now);
    let remind_at = read(remind_at, &mut incomplete);
    let next = [
        repo::snoozes::next_wake_after(conn, now),
        repo::actions::next_due_after(conn, now),
    ];
    Found {
        woken,
        expired,
        reminders,
        due,
        next: next
            .into_iter()
            .filter_map(|next| read(next, &mut incomplete))
            .chain(remind_at)
            .min(),
        remind_at,
        incomplete,
    }
}

/// What was read, or nothing, which `incomplete` then says.
fn read<T: Default>(result: Result<T>, incomplete: &mut bool) -> T {
    result.unwrap_or_else(|_| {
        *incomplete = true;
        T::default()
    })
}

/// Whether the time of a reply reminder has passed. Only then are they looked
/// at one by one.
fn reminders_due(conn: &Connection, now: i64) -> Result<bool> {
    let next = repo::reply_reminders::next_remind_at(conn)?;
    Ok(next.is_some_and(|at| at <= now) || repo::reply_reminders::any_due(conn)?)
}

/// Announce only the conversations that actually woke. Return whether
/// anything failed and needs another look.
async fn wake_snoozes(db: &Db, bus: &EventBus, woken: Vec<(i64, i64)>) -> bool {
    let mut undone = false;
    let mut shown = Vec::new();
    for (thread_id, wake_at) in woken {
        let res = db
            .write_telling(move |conn| {
                let woke = repo::snoozes::wake(conn, thread_id, wake_at)?;
                Ok((woke, woke))
            })
            .await;
        match res {
            Ok(true) => {
                bus.emit(CoreEvent::ThreadWoke { thread_id });
                shown.push(thread_id);
            }
            Ok(false) => {}
            Err(_) => undone = true,
        }
    }
    if !shown.is_empty() {
        bus.emit(CoreEvent::MailUpdated { thread_ids: shown });
    }
    undone
}

/// Wait until it is time for a look: as `next_look` comes, or sooner after a
/// change to a store, which can bring times of its own. A phone that brings
/// the app back to the front looks at once, as its timers can have stood
/// still.
async fn wait_for_look(
    mail: &mut watch::Receiver<u64>,
    calendar: &mut watch::Receiver<u64>,
    in_front: &mut watch::Receiver<bool>,
    next_look: NextLook,
) {
    let mut comes = std::pin::pin!(next_look.comes());
    tokio::select! {
        () = &mut comes => return,
        Ok(()) = in_front.changed() => return,
        Ok(()) = mail.changed() => {}
        Ok(()) = calendar.changed() => {}
    }
    tokio::select! {
        () = comes => {}
        () = tokio::time::sleep(AFTER_CHANGE) => {}
        Ok(()) = in_front.changed() => {}
    }
}

pub fn spawn(
    db: Db,
    calendar_db: Db,
    bus: EventBus,
    handles: Arc<RwLock<HashMap<i64, AccountHandle>>>,
    cal_tasks: CalTasks,
    mut in_front: watch::Receiver<bool>,
    has_existing_work: bool,
) -> tokio::task::JoinHandle<()> {
    let mut mail = db.writes();
    let mut calendar = calendar_db.writes();
    crate::tasks::spawn(async move {
        // The window reads its first list before it hears of changes. What
        // ends in between would neither show there nor be announced.
        tokio::time::sleep(AFTER_CHANGE).await;
        in_front.mark_unchanged();
        let mut nudged_until: i64 = 0;
        let mut reminders_at = Instant::now();
        let mut remind_at: Option<i64> = None;
        let mut next_look = NextLook {
            at: None,
            again: Some(reminders_at),
            earliest: reminders_at,
        };
        loop {
            wait_for_look(&mut mail, &mut calendar, &mut in_front, next_look).await;
            // What changes from here on is for another look.
            let writes = *mail.borrow_and_update();
            calendar.mark_unchanged();
            let try_again = Instant::now() + TRY_AGAIN;
            next_look = NextLook {
                at: None,
                again: Some(try_again),
                earliest: Instant::now() + AFTER_CHANGE,
            };
            // An empty welcome has nothing timed to dispatch. Waiting here
            // keeps the just-released SQLite reader cache closed. New mail
            // account actors and an opened calendar store activate the same
            // scheduler without creating another task.
            if !has_existing_work
                && !calendar_db.is_open()
                && handles.read().await.is_empty()
                && cal_tasks.is_empty().await
            {
                continue;
            }
            let now = now_ms();
            // A clock that was set back holds nothing up.
            if now < nudged_until {
                nudged_until = 0;
            }
            let since = nudged_until;
            let check_reminders =
                reminders_at <= Instant::now() || remind_at.is_some_and(|at| at <= now);
            if check_reminders {
                reminders_at = try_again;
            }
            let found = db
                .read(move |conn| Ok(look(conn, now, since, check_reminders)))
                .await
                .unwrap_or(Found {
                    incomplete: true,
                    ..Found::default()
                });
            let mut undone = found.incomplete;
            remind_at = found.remind_at;

            // 1. Wake snoozed threads, on every device: the shared snooze
            // goes too.
            undone |= wake_snoozes(&db, &bus, found.woken).await;
            // Written only when there is something to drop: the writer
            // stays closed while the user is elsewhere in the app.
            if found.expired {
                let dropped = db
                    .write(move |conn| repo::snoozes::drop_expired(conn, now))
                    .await;
                undone |= dropped.is_err();
            }

            // 1b. Reply reminders: a conversation nobody replied to in time
            // comes back to the top of the inbox, and a reply ends its
            // reminder.
            if found.reminders {
                let checked = db
                    .write(move |conn| {
                        let checked = repo::reply_reminders::check(conn, now)?;
                        repo::reply_reminders::drop_stale(conn, now - REMINDER_STALE_MS)?;
                        Ok(checked)
                    })
                    .await;
                match checked {
                    Ok(checked) => {
                        let mut shown = checked.due;
                        shown.extend(checked.replied);
                        if !shown.is_empty() {
                            bus.emit(CoreEvent::MailUpdated { thread_ids: shown });
                        } else if *mail.borrow_and_update() != writes + 1 {
                            // More than this check, which found nothing to
                            // do and would only bring on the next one.
                            mail.mark_changed();
                        }
                    }
                    Err(_) => undone = true,
                }
            }

            // 2. Nudge the actors of the accounts of which a timed pending
            // action has come due since the last nudge, and no others: a
            // nudge has an account try a server that is away again. Asking
            // for anything due since then, not for the oldest due action,
            // keeps one action that cannot run, such as on an offline
            // account, from holding back later ones.
            let mut due = found.due;
            let mut next = found.next;
            if calendar_db.is_open() {
                let timed = calendar_db
                    .read(move |conn| {
                        Ok((
                            repo::actions::due_between(conn, since, now)?,
                            repo::actions::next_due_after(conn, now)?,
                        ))
                    })
                    .await;
                match timed {
                    Ok((calendar_due, calendar_next)) => {
                        due.extend(calendar_due);
                        next = next.into_iter().chain(calendar_next).min();
                    }
                    Err(_) => undone = true,
                }
            }
            if !due.is_empty() {
                nudged_until = now;
                due.sort_unstable();
                due.dedup();
                let handles = handles.read().await;
                for account_id in due {
                    if let Some(handle) = handles.get(&account_id) {
                        handle.send(SyncCmd::RunActions);
                    }
                    cal_tasks.wake(account_id).await;
                }
            }
            // A change this look saw may be a reply that ends a reminder.
            let unchecked = (!check_reminders).then_some(reminders_at);
            let undone = undone.then_some(try_again);
            next_look = NextLook {
                at: next,
                again: unchecked.into_iter().chain(undone).min(),
                earliest: Instant::now() + AFTER_CHANGE,
            };
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::credentials::UnavailableCredentialStore;
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::sync::engine::SyncCtx;
    use futures::FutureExt;
    use tokio::sync::mpsc;

    /// A scheduler over stores of its own, with an account that notes when it
    /// is nudged and the ids of two conversations of it, and another account.
    struct Fixture {
        ctx: SyncCtx,
        nudges: mpsc::Receiver<SyncCmd>,
        others: mpsc::Receiver<SyncCmd>,
        threads: [i64; 2],
        _dir: tempfile::TempDir,
    }

    async fn scheduler() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let ctx = SyncCtx::for_tests(
            Db::open(&dir.path().join("mail.db")).unwrap(),
            Db::deferred_calendar(dir.path().join("calendar.db")),
            Arc::new(Paths::for_tests(dir.path())),
            Arc::new(UnavailableCredentialStore),
        );
        let threads = ctx
            .db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(["one", "two"].map(|subject| {
                    let (thread, _) = testutil::seed_message(conn, "a@b.c", subject, false);
                    thread
                }))
            })
            .await
            .unwrap();
        let (tx, nudges) = mpsc::channel(8);
        let (other_tx, others) = mpsc::channel(8);
        let handles = [(1, tx), (2, other_tx)];
        let handles = handles.map(|(id, tx)| (id, AccountHandle::for_test(id, tx)));
        let handles = HashMap::from(handles);
        spawn(
            ctx.db.clone(),
            ctx.calendar_db.clone(),
            ctx.bus.clone(),
            Arc::new(RwLock::new(handles)),
            ctx.calendars.clone(),
            watch::channel(true).1,
            true,
        );
        Fixture {
            ctx,
            nudges,
            others,
            threads,
            _dir: dir,
        }
    }

    async fn soon<T>(what: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(10), what)
            .await
            .expect("it takes far less than the longest wait")
    }

    #[tokio::test]
    async fn only_current_snoozes_announce_a_wake() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let bus = EventBus::new();
        let mut events = bus.subscribe();
        let (batch, current) = db
            .write(|conn| {
                testutil::seed_account(conn);
                let [changed, cancelled, current] = ["one", "two", "three"].map(|subject| {
                    testutil::seed_message(conn, "a@team.example", subject, false).0
                });
                for thread in [changed, cancelled, current] {
                    repo::snoozes::set(conn, thread, 1, 1_000, None)?;
                }
                let batch = look(conn, 1_500, 0, false).woken;
                repo::snoozes::set(conn, changed, 1, 9_000, None)?;
                repo::snoozes::clear(conn, cancelled)?;
                Ok((batch, current))
            })
            .await
            .unwrap();

        let writes = db.writes();
        let before = *writes.borrow();
        assert!(!wake_snoozes(&db, &bus, batch).await);
        assert_eq!(*writes.borrow(), before + 1);
        assert!(
            matches!(events.try_recv(), Ok(CoreEvent::ThreadWoke { thread_id }) if thread_id == current)
        );
        assert!(
            matches!(events.try_recv(), Ok(CoreEvent::MailUpdated { thread_ids }) if thread_ids == [current])
        );
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn each_time_set_while_it_waits_is_kept() {
        let mut fixture = scheduler().await;
        let mut events = fixture.ctx.bus.subscribe();
        let start = now_ms();
        let (early, late) = (start + 400, start + 900);
        let [one, two] = fixture.threads;
        fixture
            .ctx
            .db
            .write(move |conn| {
                repo::snoozes::set(conn, one, 1, early, None)?;
                repo::snoozes::set(conn, two, 1, late, None)
            })
            .await
            .unwrap();
        for (thread, at) in [(one, early), (two, late)] {
            let woken = soon(async {
                loop {
                    if let CoreEvent::ThreadWoke { thread_id } = events.recv().await.unwrap() {
                        return thread_id;
                    }
                }
            });
            assert_eq!(woken.await, thread);
            assert!(now_ms() >= at);
        }

        // An action and one that waits behind it.
        assert!(fixture.nudges.try_recv().is_err());
        let due = now_ms() + 300;
        fixture
            .ctx
            .db
            .write(move |conn| {
                for at in [due, due + 500] {
                    let payload = serde_json::Value::Null;
                    repo::actions::enqueue(conn, 1, "archive", None, None, &payload, Some(at))?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let mut nudged_at = 0;
        for at in [due, due + 500] {
            // On a busy machine one look can come after both.
            if nudged_at < at {
                let nudge = soon(fixture.nudges.recv()).await;
                assert!(matches!(nudge, Some(SyncCmd::RunActions)));
                nudged_at = now_ms();
            }
            assert!(nudged_at >= at);
        }
    }

    /// The calendar's actions are in a store of their own, and a shared
    /// snooze can be there before its conversation.
    #[tokio::test]
    async fn the_calendar_and_shared_snoozes_have_times_too() {
        let mut fixture = scheduler().await;
        let due = now_ms() + 300;
        fixture
            .ctx
            .calendar_db
            .write(move |conn| {
                let payload = serde_json::Value::Null;
                repo::actions::enqueue(conn, 1, "cal_put", None, None, &payload, Some(due))
            })
            .await
            .unwrap();
        soon(fixture.nudges.recv()).await.unwrap();
        assert!(now_ms() >= due);

        let db = &fixture.ctx.db;
        let over = now_ms() + 300;
        db.write(move |conn| {
            let id = "0".repeat(32);
            conn.execute(
                "INSERT INTO synced_snoozes (sync_id, account_id, anchor, wake_at)
                 VALUES (?1, 1, 'elsewhere', ?2)",
                rusqlite::params![id, over],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let left = async || {
            db.read(|conn| repo::snoozes::any_expired(conn, i64::MAX))
                .await
                .unwrap()
        };
        soon(async {
            while left().await {
                tokio::time::sleep(AFTER_CHANGE).await;
            }
        })
        .await;
        assert!(now_ms() >= over);
    }

    /// A server that turns changes down makes each wait a little longer than
    /// the one before it.
    #[tokio::test]
    async fn actions_due_moments_apart_share_a_nudge() {
        let mut fixture = scheduler().await;
        let due = now_ms() + 300;
        fixture
            .ctx
            .db
            .write(move |conn| {
                for at in due..due + 40 {
                    let payload = serde_json::Value::Null;
                    repo::actions::enqueue(conn, 1, "archive", None, None, &payload, Some(at))?;
                }
                Ok(())
            })
            .await
            .unwrap();
        soon(fixture.nudges.recv()).await.unwrap();
        tokio::time::sleep(AFTER_CHANGE * 4).await;
        let more = std::iter::from_fn(|| fixture.nudges.try_recv().ok()).count();
        assert!(more <= 1, "{more} more nudges");
        // Another account has nothing to do with them.
        assert!(fixture.others.try_recv().is_err());
    }

    #[tokio::test]
    async fn it_looks_when_the_app_comes_to_the_front() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let calendar_db = Db::deferred_calendar(dir.path().join("calendar.db"));
        let (host, mut in_front) = watch::channel(false);
        let (mut mail, mut calendar) = (db.writes(), calendar_db.writes());
        let next_look = NextLook {
            at: Some(now_ms() + 60_000),
            again: None,
            earliest: Instant::now(),
        };
        // Also while it lets more changes come in.
        for changed in [false, true] {
            if changed {
                db.write(|_| Ok(())).await.unwrap();
            }
            let look = wait_for_look(&mut mail, &mut calendar, &mut in_front, next_look);
            let mut look = std::pin::pin!(look);
            assert!(look.as_mut().now_or_never().is_none());
            host.send_modify(|in_front| *in_front = !*in_front);
            assert!(look.now_or_never().is_some());
        }
    }

    /// A calendar store that opens later brings times of its own.
    #[tokio::test]
    async fn a_store_that_opens_is_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calendar.db");
        let db = Db::deferred_calendar(path.clone());
        db.write(|_| Ok(())).await.unwrap();
        drop(db);
        let db = Db::deferred_calendar(path);
        let mut writes = db.writes();
        db.read(|_| Ok(())).await.unwrap();
        assert!(writes.has_changed().unwrap());
        writes.mark_unchanged();
        db.read(|_| Ok(())).await.unwrap();
        assert!(!writes.has_changed().unwrap());
    }

    #[tokio::test]
    async fn what_cannot_be_read_waits_for_another_look() {
        let fixture = scheduler().await;
        let found = fixture.ctx.db.read(|conn| Ok(look(conn, 0, 0, true)));
        assert!(!found.await.unwrap().incomplete);
        let empty = Connection::open_in_memory().unwrap();
        assert!(look(&empty, 0, 0, true).incomplete);
    }

    /// A reminder shows at its time, and then waits for a reply without a
    /// check that brings on the next.
    #[tokio::test]
    async fn a_reply_reminder_comes_at_its_time_and_then_rests() {
        let fixture = scheduler().await;
        // Measure the scheduler, excluding creation and seeding of the store.
        let start = Instant::now();
        let db = &fixture.ctx.db;
        let mut events = fixture.ctx.bus.subscribe();
        let at = now_ms() + 400;
        let [thread, _] = fixture.threads;
        db.write(move |conn| {
            conn.execute(
                "UPDATE messages SET message_id = 'sent@b.c', is_outgoing = 1
                 WHERE thread_id = ?1",
                [thread],
            )?;
            repo::reply_reminders::set(conn, 1, "sent@b.c", at)
        })
        .await
        .unwrap();
        let shown = tokio::time::timeout(TRY_AGAIN * 2, async {
            loop {
                if let CoreEvent::MailUpdated { thread_ids } = events.recv().await.unwrap() {
                    return thread_ids;
                }
            }
        });
        assert_eq!(shown.await.expect("the reminder shows"), [thread]);
        assert!(now_ms() >= at);
        // Not held up by the first look, which checked the reminders too.
        assert!(start.elapsed() < TRY_AGAIN);

        let mut writes = db.writes();
        db.write(|_| Ok(())).await.unwrap();
        tokio::time::sleep(TRY_AGAIN + AFTER_CHANGE * 10).await;
        // That write brought on one check.
        let after = *writes.borrow_and_update();
        tokio::time::sleep(TRY_AGAIN + AFTER_CHANGE * 10).await;
        assert_eq!(*writes.borrow(), after);
    }

    #[tokio::test]
    async fn the_store_rests_while_nothing_changes() {
        let fixture = scheduler().await;
        let db = &fixture.ctx.db;
        // A connection that was released opens again with its next job.
        let reading = async || {
            let open = db.cache_usage().await.unwrap();
            open.iter().any(|connection| connection.role == "reader")
        };
        tokio::time::sleep(AFTER_CHANGE * 10).await;
        db.release_idle_connections().await.unwrap();
        tokio::time::sleep(AFTER_CHANGE * 10).await;
        assert!(!reading().await);

        let later = now_ms() + 60 * 60_000;
        let [thread, _] = fixture.threads;
        db.write(move |conn| repo::snoozes::set(conn, thread, 1, later, None))
            .await
            .unwrap();
        soon(async {
            while !reading().await {
                tokio::time::sleep(AFTER_CHANGE).await;
            }
        })
        .await;
    }
}
