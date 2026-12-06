//! Reminders before events, through the same notification service as new
//! mail.
//!
//! Core decides which reminders are due and keeps what became of each (see
//! [`flectar_mail_core::Core::dispatch_reminders`]). This words them in the
//! UI's language and shows them with buttons to join the meeting, snooze and
//! dismiss, as calendars do. A reminder comes down once it is dismissed or
//! snoozed, once its event is over, and once it no longer reminds: its event
//! deleted, moved, cancelled, declined or hidden, or reminders turned off.
//!
//! On the desktop the dispatcher runs while the app does, with or without
//! its window. On Android it runs in whichever mail store is open, the
//! window's or one opened without it, and keeps the system's alarm set for
//! the next reminder: the alarm starts the app for it, and the reminder
//! shows even while the app isn't running (see `engine::remind`). The
//! checks in the background sync the calendars ([`sync_calendars`]), so
//! what changed on other devices reminds as it now is.

use std::{
    future::Future,
    sync::{
        LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use chrono::{NaiveDate, TimeZone, Timelike};
use flectar_mail_core::{Core, EventReminder, ReminderOutcome, ShownReminder, models::now_ms};
use tokio::sync::{Notify, watch};

use super::{
    Act, Alert, AlertId, Availability, EventRoute, Failure, FixedWords, NotificationHost, Request,
    Route, request,
};
use crate::date_format::{DateFormats, DateStyle};

/// The longest the dispatcher waits before reading the clock again: its
/// timer stops while the computer sleeps, so a reminder due meanwhile shows
/// within this of waking.
const CLOCK_CHECK: Duration = Duration::from_secs(30);
/// Changes come in bursts, such as a sync's; the dispatcher looks once they
/// settle.
const SETTLE: Duration = Duration::from_secs(2);
/// How long the dispatcher waits to try again after core failed.
const RETRY_AFTER_MS: i64 = 60_000;

/// How long [`look_now`]'s callers wait for the look, within the time
/// Android gives a receiver.
#[cfg_attr(not(background_engine), allow(dead_code))]
pub(super) const LOOK_LIMIT: Duration = Duration::from_secs(5);
/// How long a check in the background waits for the calendars, as long as
/// for an account's mail.
#[cfg_attr(not(background_engine), allow(dead_code))]
const SYNC_LIMIT: Duration = Duration::from_secs(45);

/// Wakes the dispatcher for [`look_again`] and [`look_now`].
static LOOK_AGAIN: Notify = Notify::const_new();
/// How many looks were asked for, and up to which one the dispatcher's
/// passes have served: a pass serves those asked before it started.
static LOOKS_ASKED: AtomicU64 = AtomicU64::new(0);
static LOOKS_SERVED: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));
/// The system's alarm may be gone or wrong: the next pass sets it again,
/// even for the time it was set for.
static ALARM_LOST: AtomicBool = AtomicBool::new(false);

/// Look at the reminders again now, as after accounts were removed, which
/// tells no event of its own.
pub(super) fn look_again() {
    LOOK_AGAIN.notify_one();
}

/// The system's alarm went off, or what cancels or moves it happened: have
/// the next look set it again. A look that finds the same time leaves the
/// alarm alone otherwise, and that one may be spent, or not yet exact.
#[cfg(any(test, background_engine))]
pub(super) fn alarm_lost() {
    ALARM_LOST.store(true, Ordering::Release);
}

/// Have the dispatcher show the reminders due, take back the stale ones and
/// set the system's alarm for the next, and wait until it has: the system
/// may end the app soon after.
#[cfg_attr(not(background_engine), allow(dead_code))]
pub(super) async fn look_now() {
    let ticket = LOOKS_ASKED.fetch_add(1, Ordering::AcqRel) + 1;
    LOOK_AGAIN.notify_one();
    let _ = LOOKS_SERVED
        .subscribe()
        .wait_for(|&served| served >= ticket)
        .await;
}

/// Sync the calendars, then show the reminders due and set the system's
/// alarm for the next, for a check in the background: the store closes soon
/// after. The answers to reminders go to the calendars' servers in the sync.
#[cfg_attr(not(background_engine), allow(dead_code))]
pub(super) async fn sync_calendars(core: &Core) {
    if tokio::time::timeout(SYNC_LIMIT, core.sync_calendars_now())
        .await
        .is_err()
    {
        tracing::info!("reminders: the calendars were still syncing as the check ended");
    }
    let _ = tokio::time::timeout(LOOK_LIMIT, look_now()).await;
}

/// Show reminders through `host` as they come due, and take them back once
/// they no longer apply, asking `window` for their words. The host hears
/// when the next one is due ([`NotificationHost::wake_for_reminders`]).
pub(super) fn spawn(
    runtime: &tokio::runtime::Handle,
    core: std::sync::Arc<Core>,
    host: std::sync::Arc<dyn NotificationHost>,
    window: impl Window + Send + Sync + 'static,
) {
    let mut events = core.bus.subscribe();
    runtime.spawn(async move {
        let mut told = None;
        loop {
            let asked = LOOKS_ASKED.load(Ordering::Acquire);
            // After `asked`: a look asked for once the alarm was lost
            // finds it lost.
            let lost = ALARM_LOST.swap(false, Ordering::AcqRel);
            withdraw_stale(&core, host.as_ref()).await;
            let next_at = dispatch(&core, host.as_ref(), &window).await;
            if lost || told != Some(next_at) {
                host.wake_for_reminders(next_at);
                told = Some(next_at);
            }
            LOOKS_SERVED.send_if_modified(|served| {
                let newer = asked > *served;
                if newer {
                    *served = asked;
                }
                newer
            });
            tokio::select! {
                changed = next_change(&mut events) => {
                    if !changed {
                        return;
                    }
                    tokio::time::sleep(SETTLE).await;
                    drain(&mut events);
                }
                () = LOOK_AGAIN.notified() => {}
                () = until(next_at) => {}
            }
        }
    });
}

/// Wait for a change that may bring, move or take away reminders: calendar
/// data, an answer to a reminder, or the reminder settings. A receiver that
/// lagged may have missed one. `false` once core has closed.
async fn next_change(
    events: &mut tokio::sync::broadcast::Receiver<flectar_mail_core::events::CoreEvent>,
) -> bool {
    use flectar_mail_core::events::CoreEvent;
    use tokio::sync::broadcast::error::RecvError;
    loop {
        match events.recv().await {
            Ok(CoreEvent::CalendarUpdated { .. } | CoreEvent::RemindersChanged)
            | Err(RecvError::Lagged(_)) => return true,
            Ok(_) => {}
            Err(RecvError::Closed) => return false,
        }
    }
}

/// Drop the changes reported while settling: one look covers them all.
fn drain(events: &mut tokio::sync::broadcast::Receiver<flectar_mail_core::events::CoreEvent>) {
    use tokio::sync::broadcast::error::TryRecvError;
    while let Ok(_) | Err(TryRecvError::Lagged(_)) = events.try_recv() {}
}

/// Wait until `at`, in milliseconds, reading the clock at least every
/// [`CLOCK_CHECK`]; forever for `None`.
async fn until(at: Option<i64>) {
    let Some(at) = at else {
        return std::future::pending().await;
    };
    loop {
        let left = u64::try_from(at - now_ms()).unwrap_or(0);
        if left == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(left).min(CLOCK_CHECK)).await;
    }
}

/// Show the reminders due now. Returns when to look again, in milliseconds.
async fn dispatch(core: &Core, host: &dyn NotificationHost, window: &impl Window) -> Option<i64> {
    let sound = core
        .get_settings()
        .await
        .is_ok_and(|settings| settings.reminder_sound != "none");
    match core
        .dispatch_reminders(|due| present(host, window, due, sound))
        .await
    {
        Ok(next_at) => next_at,
        Err(error) => {
            tracing::warn!(%error, "reminders: dispatch failed");
            Some(now_ms() + RETRY_AFTER_MS)
        }
    }
}

/// Word the reminders due and show them; only the first may play the sound.
async fn present(
    host: &dyn NotificationHost,
    window: &impl Window,
    due: Vec<EventReminder>,
    sound: bool,
) -> Vec<ReminderOutcome> {
    let count = due.len();
    if host.availability().await == Availability::NotAsked {
        // Ask in context, as for new mail, and keep the reminders until the
        // user answered: the system refuses them meanwhile.
        drop(host.request_permission());
        return vec![
            ReminderOutcome::Retry("waiting for the user to allow notifications".into());
            count
        ];
    }
    let Some(words) = window.words(due.clone()).await else {
        return vec![ReminderOutcome::Retry("the window is not ready".into()); count];
    };
    let alerts = due
        .iter()
        .zip(words.texts)
        .enumerate()
        .map(|(index, (reminder, (title, body)))| {
            alert(reminder, title, body, &words.fixed, sound && index == 0)
        })
        .collect::<Vec<_>>();
    let results = if alerts.is_empty() {
        Vec::new()
    } else {
        host.show(alerts).await
    };
    (0..count)
        .map(|index| match results.get(index) {
            Some(Ok(())) => ReminderOutcome::Shown,
            Some(Err(Failure::Retry(error))) => ReminderOutcome::Retry(error.clone()),
            Some(Err(Failure::Unavailable(reason))) => ReminderOutcome::Unavailable(reason.clone()),
            None => ReminderOutcome::Retry("the notification service gave no answer".into()),
        })
        .collect()
}

/// The notification of `reminder`: Join where its event has a meeting link,
/// then Snooze and Dismiss.
fn alert(
    reminder: &EventReminder,
    title: String,
    body: String,
    words: &FixedWords,
    sound: bool,
) -> Alert {
    let mut actions = Vec::with_capacity(3);
    if reminder.join_url.is_some() {
        actions.push((Act::Join, words.join.clone()));
    }
    actions.push((Act::Snooze, words.snooze.clone()));
    actions.push((Act::Dismiss, words.dismiss.clone()));
    Alert {
        id: AlertId::Reminder {
            account_id: reminder.account_id,
            event_id: reminder.event_id,
            occurrence: reminder.occurrence,
        },
        count: 1,
        title,
        body,
        preview: reminder
            .location
            .as_deref()
            .map(|location| location.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|location| !location.is_empty()),
        account: None,
        received_at: now_ms(),
        sound,
        expires_at: Some(reminder.ends_at),
        open: Route {
            account_id: reminder.account_id,
            thread_id: None,
            message_id: None,
            event: Some(EventRoute {
                event_id: reminder.event_id,
                occurrence: reminder.occurrence,
                starts_at: reminder.starts_at,
            }),
        },
        actions,
    }
}

/// Take back the reminders that no longer apply.
async fn withdraw_stale(core: &Core, host: &dyn NotificationHost) {
    match core.stale_reminders().await {
        Ok(stale) => take_back(core, host, stale).await,
        Err(error) => tracing::warn!(%error, "reminders: could not list what to take back"),
    }
}

/// Take back every reminder shown, as the app exits where nothing would
/// start it for a button.
#[cfg(desktop)]
pub(super) async fn withdraw_all(core: &Core, host: &dyn NotificationHost) {
    match core.shown_reminders().await {
        Ok(shown) => take_back(core, host, shown).await,
        Err(error) => tracing::warn!(%error, "reminders: could not list what to take back"),
    }
}

async fn take_back(core: &Core, host: &dyn NotificationHost, reminders: Vec<ShownReminder>) {
    if reminders.is_empty() {
        return;
    }
    let ids = reminders
        .iter()
        .map(|reminder| AlertId::Reminder {
            account_id: reminder.account_id,
            event_id: reminder.event_id,
            occurrence: reminder.occurrence,
        })
        .collect();
    host.withdraw(ids).await;
    if let Err(error) = core.reminders_withdrawn(&reminders).await {
        tracing::warn!(%error, "reminders: could not record what was taken back");
    }
}

/// Carry out a reminder's button. Join dismisses it and opens the meeting
/// link the event has now, as the window opens links.
pub(super) async fn answer(core: &Core, act: Act, event: EventRoute) {
    let EventRoute {
        event_id,
        occurrence,
        ..
    } = event;
    let answered = match act {
        Act::Join => {
            if let Some(url) = join(core, event).await {
                request(Request::OpenLink(url));
            }
            Ok(())
        }
        Act::Snooze => core.snooze_reminder(event_id, occurrence).await,
        Act::Dismiss => core.dismiss_reminder(event_id, occurrence).await,
        Act::Open | Act::MarkRead | Act::Archive | Act::Delete => Ok(()),
    };
    if let Err(error) = answered {
        tracing::warn!(%error, "reminders: could not answer a reminder");
    }
}

/// Join the meeting of a reminder's event: the reminder is dismissed, and
/// the meeting link the event has now comes back, if it still has one.
pub(super) async fn join(core: &Core, event: EventRoute) -> Option<String> {
    match core
        .join_from_reminder(event.event_id, event.occurrence)
        .await
    {
        Ok(Some(url)) => Some(url),
        Ok(None) => {
            tracing::info!("reminders: the event has no meeting link any more");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "reminders: could not answer a reminder");
            None
        }
    }
}

/// What the reminders need from the window.
pub(crate) trait Window {
    /// The title and body of each reminder in the UI's language, with the
    /// words of its buttons. `None` while there is no window to ask.
    fn words(&self, reminders: Vec<EventReminder>) -> impl Future<Output = Option<Words>> + Send;
}

/// The translated words of a batch of reminders.
pub(crate) struct Words {
    pub(crate) fixed: FixedWords,
    /// The title and body of each reminder, in the order asked for.
    pub(crate) texts: Vec<(String, String)>,
}

/// The words [`when`] needs besides the date formats.
pub(crate) struct Days<'a> {
    pub(crate) today: &'a str,
    pub(crate) tomorrow: &'a str,
    pub(crate) all_day: &'a str,
}

/// The title and body of each reminder, in order: its event's title, or
/// `untitled` for an event without one, and when it takes place where the
/// user is ([`when`]).
pub(crate) fn texts(
    reminders: &[EventReminder],
    formats: &DateFormats,
    days: &Days,
    untitled: &str,
) -> Vec<(String, String)> {
    let today = chrono::Local::now().date_naive();
    reminders
        .iter()
        .map(|reminder| {
            let title = match reminder.summary.trim() {
                "" => untitled.to_owned(),
                summary => summary.to_owned(),
            };
            let when = when(&chrono::Local, formats, days, reminder, today);
            (title, when)
        })
        .collect()
}

/// When the occurrence takes place, as the calendar puts it, in `zone`: its
/// day, named Today or Tomorrow when it is, and its times or All day.
pub(crate) fn when<Tz: TimeZone>(
    zone: &Tz,
    formats: &DateFormats,
    days: &Days,
    reminder: &EventReminder,
    today: NaiveDate,
) -> String {
    let local = |at: i64| {
        zone.timestamp_millis_opt(at)
            .earliest()
            .map(|moment| moment.naive_local())
    };
    let Some(start) = local(reminder.starts_at) else {
        return String::new();
    };
    let end = Some(reminder.ends_at)
        .filter(|&end| end > reminder.starts_at)
        .and_then(local);
    let day = |date: NaiveDate| {
        if date == today {
            days.today.to_owned()
        } else if today.succ_opt() == Some(date) {
            days.tomorrow.to_owned()
        } else {
            formats.date(DateStyle::WeekdayDayMonth, date)
        }
    };
    if reminder.all_day {
        // An all-day occurrence ends at the start of the day after its last.
        let last = end.map_or(start.date(), |end| {
            (end - chrono::Duration::nanoseconds(1)).date()
        });
        if last > start.date() {
            return format!(
                "{} · {}",
                days.all_day,
                formats.date_range(start.date(), last)
            );
        }
        return format!("{} · {}", day(start.date()), days.all_day);
    }
    let time = |moment: chrono::NaiveDateTime| formats.time(moment.hour(), moment.minute());
    match end {
        Some(end) if end.date() == start.date() => format!(
            "{} · {}",
            day(start.date()),
            formats.range(&time(start), &time(end))
        ),
        Some(end) => formats.range(
            &formats.day_at_time(&day(start.date()), &time(start)),
            &formats.day_at_time(&day(end.date()), &time(end)),
        ),
        None => format!("{} · {}", day(start.date()), time(start)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::date_format::HourCycle;
    use std::sync::{Arc, Mutex};

    /// A notification service that records what it shows and takes back,
    /// and when it was asked to wake the app.
    struct FakeHost {
        availability: Availability,
        answer: Result<(), Failure>,
        shown: Mutex<Vec<Alert>>,
        withdrawn: Mutex<Vec<AlertId>>,
        asked: std::sync::atomic::AtomicBool,
        wakes: Mutex<Vec<Option<i64>>>,
    }

    impl FakeHost {
        fn new(answer: Result<(), Failure>) -> Self {
            Self {
                availability: Availability::Allowed,
                answer,
                shown: Mutex::new(Vec::new()),
                withdrawn: Mutex::new(Vec::new()),
                asked: std::sync::atomic::AtomicBool::new(false),
                wakes: Mutex::new(Vec::new()),
            }
        }

        fn shown(&self) -> Vec<Alert> {
            self.shown.lock().unwrap().clone()
        }

        fn wakes(&self) -> Vec<Option<i64>> {
            self.wakes.lock().unwrap().clone()
        }
    }

    impl NotificationHost for FakeHost {
        fn show(&self, alerts: Vec<Alert>) -> super::super::HostFuture<Vec<Result<(), Failure>>> {
            let answers = vec![self.answer.clone(); alerts.len()];
            self.shown.lock().unwrap().extend(alerts);
            Box::pin(std::future::ready(answers))
        }

        fn withdraw(&self, ids: Vec<AlertId>) -> super::super::HostFuture<()> {
            self.withdrawn.lock().unwrap().extend(ids);
            Box::pin(std::future::ready(()))
        }

        fn availability(&self) -> super::super::HostFuture<Availability> {
            Box::pin(std::future::ready(self.availability))
        }

        fn request_permission(&self) -> super::super::HostFuture<Availability> {
            self.asked.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(std::future::pending())
        }

        fn wake_for_reminders(&self, at: Option<i64>) {
            self.wakes.lock().unwrap().push(at);
        }
    }

    /// A window that words a reminder by its title alone, or no window.
    struct FakeWindow(bool);

    impl Window for FakeWindow {
        async fn words(&self, reminders: Vec<EventReminder>) -> Option<Words> {
            self.0.then(|| Words {
                fixed: FixedWords {
                    join: "Join".into(),
                    snooze: "Snooze".into(),
                    dismiss: "Dismiss".into(),
                    ..FixedWords::default()
                },
                texts: reminders
                    .iter()
                    .map(|reminder| (reminder.summary.clone(), "Today".to_owned()))
                    .collect(),
            })
        }
    }

    fn reminder(event_id: i64, join_url: Option<&str>) -> EventReminder {
        EventReminder {
            account_id: 2,
            event_id,
            occurrence: 0,
            summary: format!("Event {event_id}"),
            location: Some(" Room 4\n Building A ".into()),
            join_url: join_url.map(str::to_owned),
            starts_at: 1_000_000,
            ends_at: 4_600_000,
            all_day: false,
        }
    }

    #[tokio::test]
    async fn reminders_show_with_their_buttons_and_one_sound() {
        let host = FakeHost::new(Ok(()));
        let outcomes = present(
            &host,
            &FakeWindow(true),
            vec![
                reminder(1, Some("https://meet.example/j/1")),
                reminder(2, None),
            ],
            true,
        )
        .await;
        assert_eq!(outcomes, vec![ReminderOutcome::Shown; 2]);
        let shown = host.shown();
        assert_eq!(
            shown[0].id,
            AlertId::Reminder {
                account_id: 2,
                event_id: 1,
                occurrence: 0
            }
        );
        assert_eq!(shown[0].title, "Event 1");
        assert_eq!(shown[0].body, "Today");
        assert_eq!(shown[0].preview.as_deref(), Some("Room 4 Building A"));
        assert_eq!(shown[0].expires_at, Some(4_600_000));
        assert_eq!(
            shown[0].open.event,
            Some(EventRoute {
                event_id: 1,
                occurrence: 0,
                starts_at: 1_000_000
            })
        );
        let buttons = |alert: &Alert| {
            alert
                .actions
                .iter()
                .map(|(act, _)| *act)
                .collect::<Vec<_>>()
        };
        assert_eq!(buttons(&shown[0]), [Act::Join, Act::Snooze, Act::Dismiss]);
        // No meeting to join.
        assert_eq!(buttons(&shown[1]), [Act::Snooze, Act::Dismiss]);
        assert_eq!(
            shown.iter().map(|alert| alert.sound).collect::<Vec<_>>(),
            [true, false]
        );

        let quiet = FakeHost::new(Ok(()));
        present(&quiet, &FakeWindow(true), vec![reminder(1, None)], false).await;
        assert!(!quiet.shown()[0].sound);
    }

    #[tokio::test]
    async fn what_the_system_refuses_is_tried_again_or_given_up() {
        let off = FakeHost::new(Err(Failure::Unavailable("turned off".into())));
        let outcomes = present(&off, &FakeWindow(true), vec![reminder(1, None)], true).await;
        assert_eq!(
            outcomes,
            [ReminderOutcome::Unavailable("turned off".into())]
        );

        let busy = FakeHost::new(Err(Failure::Retry("no answer".into())));
        let outcomes = present(&busy, &FakeWindow(true), vec![reminder(1, None)], true).await;
        assert_eq!(outcomes, [ReminderOutcome::Retry("no answer".into())]);

        // Nothing goes out without words, or while the user is asked.
        let host = FakeHost::new(Ok(()));
        let outcomes = present(&host, &FakeWindow(false), vec![reminder(1, None)], true).await;
        assert!(matches!(outcomes[..], [ReminderOutcome::Retry(_)]));
        let asking = FakeHost {
            availability: Availability::NotAsked,
            ..FakeHost::new(Ok(()))
        };
        let outcomes = present(&asking, &FakeWindow(true), vec![reminder(1, None)], true).await;
        assert!(matches!(outcomes[..], [ReminderOutcome::Retry(_)]));
        assert!(asking.asked.load(std::sync::atomic::Ordering::SeqCst));
        assert!(host.shown().is_empty() && asking.shown().is_empty());
    }

    #[test]
    fn reminders_say_when_as_the_calendar_does() {
        let formats = DateFormats::english(HourCycle::TwentyFour);
        let days = Days {
            today: "Today",
            tomorrow: "Tomorrow",
            all_day: "All day",
        };
        let at = |day: u32, hour: u32, minute: u32| {
            chrono::Utc
                .with_ymd_and_hms(2026, 10, day, hour, minute, 0)
                .unwrap()
                .timestamp_millis()
        };
        let today = NaiveDate::from_ymd_opt(2026, 10, 22).unwrap();
        let say = |starts_at, ends_at, all_day| {
            let reminder = EventReminder {
                starts_at,
                ends_at,
                all_day,
                ..reminder(1, None)
            };
            when(&chrono::Utc, &formats, &days, &reminder, today)
        };
        assert_eq!(
            say(at(22, 10, 0), at(22, 11, 30), false),
            "Today · 10:00 – 11:30"
        );
        assert_eq!(
            say(at(23, 9, 5), at(23, 9, 35), false),
            "Tomorrow · 09:05 – 09:35"
        );
        assert_eq!(
            say(at(26, 14, 0), at(26, 15, 0), false),
            "Monday, October 26 · 14:00 – 15:00"
        );
        assert_eq!(say(at(22, 10, 0), at(22, 10, 0), false), "Today · 10:00");
        assert_eq!(
            say(at(22, 22, 0), at(23, 2, 0), false),
            "Today at 22:00 – Tomorrow at 02:00"
        );
        assert_eq!(say(at(23, 0, 0), at(24, 0, 0), true), "Tomorrow · All day");
        assert_eq!(
            say(at(22, 0, 0), at(25, 0, 0), true),
            "All day · October 22 – 24, 2026"
        );
    }

    #[test]
    fn an_event_without_a_title_has_one_in_its_reminder() {
        let formats = DateFormats::english(HourCycle::TwentyFour);
        let days = Days {
            today: "Today",
            tomorrow: "Tomorrow",
            all_day: "All day",
        };
        let untitled = EventReminder {
            summary: " \n".into(),
            ..reminder(1, None)
        };
        let texts = texts(
            &[reminder(2, None), untitled],
            &formats,
            &days,
            "(untitled event)",
        );
        assert_eq!(
            texts
                .iter()
                .map(|(title, _)| title.as_str())
                .collect::<Vec<_>>(),
            ["Event 2", "(untitled event)"]
        );
        assert!(texts.iter().all(|(_, when)| !when.is_empty()));
    }

    /// The whole round on a real store: a meeting made here reminds a
    /// quarter of an hour ahead, and comes down once dismissed. The host
    /// hears when to wake the app, and a look asked for waits for the pass
    /// that serves it, as Android's alarm does.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_meeting_reminds_and_comes_down_once_dismissed() {
        let profile = tempfile::tempdir().unwrap();
        let core = Arc::new(
            Core::start(flectar_mail_core::config::Paths::for_tests(profile.path()))
                .await
                .unwrap(),
        );
        let minute = 60_000;
        let starts_at = now_ms() + 10 * minute;
        let event = core
            .create_event(flectar_mail_core::models::CreateEventArgs {
                account_id: 0,
                calendar_id: None,
                summary: "Standup".into(),
                description: None,
                location: Some("Room 4".into()),
                join_url: Some("https://meet.example/j/1".into()),
                starts_at,
                ends_at: starts_at + 30 * minute,
                all_day: false,
                attendees: Vec::new(),
            })
            .await
            .unwrap();
        let host = Arc::new(FakeHost::new(Ok(())));
        let shared: Arc<dyn NotificationHost> = host.clone();
        spawn(
            &tokio::runtime::Handle::current(),
            Arc::clone(&core),
            shared,
            FakeWindow(true),
        );
        let id = AlertId::Reminder {
            account_id: 0,
            event_id: event.id,
            occurrence: 0,
        };
        let looked = tokio::time::timeout(Duration::from_secs(20), look_now()).await;
        assert!(looked.is_ok(), "the dispatcher looked");
        let shown = host.shown();
        assert_eq!(shown.len(), 1, "the reminder showed");
        assert_eq!(shown[0].id, id);
        assert_eq!(shown[0].title, "Standup");
        // Until it comes down as the meeting ends.
        assert_eq!(host.wakes(), [Some(starts_at + 30 * minute)]);
        // An alarm that went off, or that a restart cancelled, is set again.
        alarm_lost();
        let looked = tokio::time::timeout(Duration::from_secs(20), look_now()).await;
        assert!(looked.is_ok(), "the dispatcher looked for the lost alarm");
        assert_eq!(host.wakes(), [Some(starts_at + 30 * minute); 2]);
        // A check in the background looks once the calendars synced, here
        // none, and leaves the alarm as it is.
        let checked = tokio::time::timeout(Duration::from_secs(20), sync_calendars(&core)).await;
        assert!(checked.is_ok(), "the check's look ended");
        assert_eq!(host.wakes(), [Some(starts_at + 30 * minute); 2]);

        answer(
            &core,
            Act::Dismiss,
            shown[0].open.event.expect("a reminder leads to its event"),
        )
        .await;
        let waited = tokio::time::timeout(Duration::from_secs(20), async {
            while !host.withdrawn.lock().unwrap().contains(&id) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "the dismissed reminder came down");
        assert_eq!(host.shown().len(), 1, "and stays down");
        let looked = tokio::time::timeout(Duration::from_secs(20), look_now()).await;
        assert!(looked.is_ok(), "the dispatcher looked again");
        // Nothing is due any more: only the look a few hours on, which each
        // pass moves along.
        let wakes = host.wakes();
        assert!(wakes.len() >= 3, "{wakes:?}");
        assert!(
            wakes[2..]
                .iter()
                .all(|wake| wake.is_some_and(|at| at > starts_at + 30 * minute)),
            "{wakes:?}"
        );
    }
}
