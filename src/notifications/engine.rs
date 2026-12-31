//! The mail store for what Android asks of the app without its window: a
//! check for new mail, a reminder's alarm, or a button on a notification
//! after the app's process had ended. While the window runs, its store
//! serves them all. Otherwise one opens for the errand and closes once
//! nothing holds it. Only one store is ever open, as two would sync the same
//! accounts.

use super::{
    Act, NotificationHost, Response, Window, Words, parse_payload, reminders, words::Speech,
};
use crate::date_format::{DateFormats, HourCycle};
use flectar_mail_core::{
    Core, EventReminder, accounts::credentials::CredentialStoreHandle, config::Paths,
    models::MailGrouping, oauth::redirect::OAuthRedirectBrokerHandle,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::Duration,
};

/// What opens the mail store without the window.
pub struct EngineServices {
    pub paths: Paths,
    pub credentials: CredentialStoreHandle,
    pub oauth_redirects: OAuthRedirectBrokerHandle,
    pub host: Arc<dyn NotificationHost>,
}

enum State {
    /// No store is open.
    Closed,
    /// The window runs, with the store it opened.
    Window,
    /// A store opened for errands, held this many times.
    Open {
        runtime: tokio::runtime::Runtime,
        held: usize,
        generation: u64,
    },
}

static STATE: Mutex<State> = Mutex::new(State::Closed);
/// Tells the stores opened for errands apart, so a late release or timer
/// of one never touches the next.
static GENERATION: Mutex<u64> = Mutex::new(0);
/// The checks in progress, by the job that runs each.
static CHECKS: Mutex<BTreeMap<i32, super::BackgroundCheck>> = Mutex::new(BTreeMap::new());

/// How long a store opened for errands stays open after the last one ends,
/// for errands that come in bursts, such as several buttons in a row.
const LINGER: Duration = Duration::from_secs(5);
/// How long the window waits for such a store to close.
const HAND_OVER: Duration = Duration::from_secs(3);
/// How long a button's receiver waits for its action to be saved, within
/// the time Android gives a receiver.
const SAVE_LIMIT: Duration = Duration::from_secs(8);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the store an errand uses open while it lives. The window's store
/// needs no holding.
pub(crate) struct Hold(Option<u64>);

impl Drop for Hold {
    fn drop(&mut self) {
        let Some(generation) = self.0 else {
            return;
        };
        let mut state = state();
        if let State::Open {
            held,
            generation: current,
            ..
        } = &mut *state
            && *current == generation
        {
            *held -= 1;
            if *held == 0 {
                drop(state);
                // Not on a runtime thread: closing waits for the runtime.
                std::thread::spawn(move || {
                    std::thread::sleep(LINGER);
                    close_unheld(generation);
                });
            }
        }
    }
}

/// Hold whichever store is open.
pub(crate) fn hold() -> Hold {
    match &mut *state() {
        State::Open {
            held, generation, ..
        } => {
            *held += 1;
            Hold(Some(*generation))
        }
        State::Closed | State::Window => Hold(None),
    }
}

/// Open a store for errands unless one is open, and hold it.
fn open(services: impl FnOnce() -> Result<EngineServices, String>) -> Result<Hold, String> {
    let mut state = state();
    match &mut *state {
        State::Window => return Ok(Hold(None)),
        State::Open {
            held, generation, ..
        } => {
            *held += 1;
            return Ok(Hold(Some(*generation)));
        }
        State::Closed => {}
    }
    let EngineServices {
        paths,
        credentials,
        oauth_redirects,
        host,
    } = services()?;
    // A check in the background may run in a process the window never ran in.
    crate::platform::install_system_proxy();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let handle = runtime.handle().clone();
    runtime.spawn(async move {
        let core =
            match Core::start_mail_ui_with_platform(paths, credentials, oauth_redirects).await {
                Ok(core) => core,
                Err(error) => {
                    tracing::warn!(%error, "notifications: could not open the mail store");
                    super::drop_waiting_errands();
                    return;
                }
            };
        let settings = core.get_settings().await.ok();
        let preference = settings
            .as_ref()
            .map_or("", |settings| settings.language.as_str());
        let selected = language(preference);
        let (counts, dates) = crate::number_format::notification_digits(selected, preference);
        let speech = Arc::new(Speech::new(selected).with_digits(counts));
        // Names the channels, in a process the window never ran in.
        host.set_words(&speech.fixed());
        // So does the title of the copy a sync may keep of an event (#2046).
        flectar_mail_core::caldav::push::name_conflict_copies(speech.conflict_copy());
        let hour_cycle = HourCycle::for_preference(
            settings
                .map(|settings| settings.time_format)
                .unwrap_or_default(),
        );
        let headless = Headless {
            formats: Arc::new(
                DateFormats::from_vocabulary(speech.as_ref(), hour_cycle).with_digits(dates),
            ),
            speech,
        };
        let core = Arc::new(core);
        // Shows the reminders due and keeps the alarm set for the next.
        if host.shows_reminders() {
            reminders::spawn(
                &handle,
                Arc::clone(&core),
                Arc::clone(&host),
                headless.clone(),
            );
        }
        // Runs the errands that waited for the store.
        super::dispatch_through(&handle, core, Some(host), headless);
    });
    let generation = {
        let mut generation = GENERATION.lock().unwrap_or_else(PoisonError::into_inner);
        *generation += 1;
        *generation
    };
    *state = State::Open {
        runtime,
        held: 1,
        generation,
    };
    Ok(Hold(Some(generation)))
}

/// The UI's language, as the window chooses it from the user's
/// `preference`.
fn language(preference: &str) -> &'static str {
    crate::ui_language::resolve(
        preference,
        &crate::ui_language::UI_LANGUAGES,
        crate::platform::system_languages,
    )
    .1
}

/// Close the store opened for errands once nothing holds it.
fn close_unheld(generation: u64) {
    let mut state = state();
    let unheld = matches!(
        &*state,
        State::Open { held: 0, generation: current, .. } if *current == generation
    );
    if !unheld {
        return;
    }
    let State::Open { runtime, .. } = std::mem::replace(&mut *state, State::Closed) else {
        return;
    };
    super::core_closed();
    drop(state);
    runtime.shutdown_timeout(HAND_OVER);
}

/// The window is about to open its own store: a store opened for errands
/// closes first, and the checks in it stop to run again later. Errands from
/// now on use the window's store.
pub fn window_starting() {
    let previous = std::mem::replace(&mut *state(), State::Window);
    if let State::Open { runtime, .. } = previous {
        for check in CHECKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            check.cancel();
        }
        super::core_closed();
        runtime.shutdown_timeout(HAND_OVER);
    }
}

/// The window closed its store.
pub fn window_ended() {
    let mut state = state();
    if matches!(*state, State::Window) {
        *state = State::Closed;
    }
}

/// Check every account for new mail and tell of it, and sync the calendars
/// for their reminders, as a job Android runs does: with the window's store,
/// or one opened for the check. Returns once done, with whether every
/// account's mail answered: `false` when no store could open or the job was
/// stopped.
pub fn check_for_mail(services: impl FnOnce() -> Result<EngineServices, String>, job: i32) -> bool {
    let hold = match open(services) {
        Ok(hold) => hold,
        Err(error) => {
            tracing::warn!(%error, "notifications: no mail store to check");
            return false;
        }
    };
    let (sender, done) = mpsc::channel();
    let check = super::check_in_background(move |every| {
        let _ = sender.send(every);
    });
    CHECKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(job, check);
    // A store that closes under the check drops its sender.
    let every = done.recv().unwrap_or(false);
    CHECKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&job);
    drop(hold);
    every
}

/// Android wants the job's time back.
pub fn stop_check(job: i32) {
    if let Some(check) = CHECKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&job)
    {
        check.cancel();
    }
}

/// Carry out a button on a notification, as its receiver asks: returns once
/// the action is saved, or after [`SAVE_LIMIT`]. The store stays open while
/// the action goes to the server.
pub fn respond_in_background(
    services: impl FnOnce() -> Result<EngineServices, String>,
    request: &str,
) {
    let Some((route, act)) = parse_payload(request) else {
        return;
    };
    let hold = match open(services) {
        Ok(hold) => hold,
        Err(error) => {
            tracing::warn!(%error, "notifications: no mail store for the button");
            return;
        }
    };
    let (sender, saved) = mpsc::channel();
    super::respond_then(
        Response {
            route,
            act,
            activation_token: None,
        },
        move || {
            let _ = sender.send(());
        },
    );
    let _ = saved.recv_timeout(SAVE_LIMIT);
    drop(hold);
}

/// Show the reminders due and set the system's alarm for the next, as
/// Android asks when that alarm goes off, and after what cancels or moves
/// it, such as a restart of the device or a change of its clock: with the
/// window's store, or one opened for it. Returns once done, or after
/// [`SAVE_LIMIT`].
pub fn remind(services: impl FnOnce() -> Result<EngineServices, String>) {
    let hold = match open(services) {
        Ok(hold) => hold,
        Err(error) => {
            tracing::warn!(%error, "reminders: no mail store to remind from");
            return;
        }
    };
    reminders::alarm_lost();
    let (sender, looked) = mpsc::channel();
    super::with_core(move |runtime, _| {
        runtime.spawn(async move {
            let _ = tokio::time::timeout(reminders::LOOK_LIMIT, reminders::look_now()).await;
            let _ = sender.send(());
        });
    });
    // A store that closes under the look drops its sender.
    let _ = looked.recv_timeout(SAVE_LIMIT);
    drop(hold);
}

/// Join the meeting of the reminder whose Join button the user pressed, for
/// the activity that button starts: only an activity may open the meeting.
/// The reminder is dismissed, and the meeting link its event has now comes
/// back, if it still has one the app opens. Returns after [`SAVE_LIMIT`] at
/// the latest.
pub fn join_meeting(
    services: impl FnOnce() -> Result<EngineServices, String>,
    request: &str,
) -> Option<String> {
    let (route, Act::Join) = parse_payload(request)? else {
        return None;
    };
    let event = route.event?;
    let hold = match open(services) {
        Ok(hold) => hold,
        Err(error) => {
            tracing::warn!(%error, "reminders: no mail store to join from");
            return None;
        }
    };
    let (sender, joined) = mpsc::channel();
    super::with_core(move |runtime, core| {
        let core = Arc::clone(core);
        runtime.spawn(async move {
            let _ = sender.send(reminders::join(&core, event).await);
        });
    });
    let link = joined.recv_timeout(SAVE_LIMIT).ok().flatten();
    drop(hold);
    link.as_deref()
        .and_then(crate::mail_render_projection::external_link)
        .map(str::to_owned)
}

/// What the dispatchers ask of the window, without one: nothing is on
/// screen, and the words come from the catalogs.
#[derive(Clone)]
struct Headless {
    speech: Arc<Speech>,
    /// The dates reminders give, in the UI's language and on the user's
    /// clock.
    formats: Arc<DateFormats>,
}

impl Window for Headless {
    async fn on_screen(&self, _accounts: BTreeSet<i64>) -> Option<BTreeSet<i64>> {
        Some(BTreeSet::new())
    }

    async fn words(&self, summaries: Vec<(u32, Vec<String>)>) -> Option<Words> {
        let summaries = summaries
            .into_iter()
            .map(|(count, senders)| {
                (
                    self.speech
                        .new_messages(i32::try_from(count).unwrap_or(i32::MAX)),
                    self.speech.in_its_direction(|| {
                        super::summary_body(&senders, |named, more| {
                            self.speech.more_senders(&named, more)
                        })
                    }),
                )
            })
            .collect();
        Some(Words {
            fixed: self.speech.fixed(),
            summaries,
        })
    }

    async fn badge_description(&self, count: u32, grouping: MailGrouping) -> Option<String> {
        let count = i32::try_from(count).unwrap_or(i32::MAX);
        Some(match grouping {
            MailGrouping::Conversations => self.speech.unread_conversations(count),
            MailGrouping::Messages => self.speech.unread_count(count),
        })
    }
}

impl reminders::Window for Headless {
    async fn words(&self, reminders: Vec<(EventReminder, i64)>) -> Option<reminders::Words> {
        let words = self.speech.reminder_words();
        let days = reminders::Days {
            today: &words.today,
            tomorrow: &words.tomorrow,
            all_day: &words.all_day,
        };
        Some(reminders::Words {
            fixed: self.speech.fixed(),
            texts: reminders::texts(&reminders, &self.formats, &days, &words.untitled_event),
        })
    }
}
