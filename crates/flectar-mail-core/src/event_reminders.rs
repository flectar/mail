//! Reminders before events (#591).
//!
//! An occurrence reminds by the alarms its event carries: its VALARMs
//! (RFC 5545 §3.6.6), or the one reminder Microsoft Graph gives. The events
//! kept here, the ones made here and the invitations answered from mail,
//! remind by the default reminders until they are on a calendar server,
//! and take them along when they go up, as other calendars give theirs to
//! the events they make or accept (see [`crate::caldav::route`]). Reminders
//! chosen for an event here apply at once, and go to its calendar's server
//! (see [`crate::caldav::task::REMINDERS_KIND`]). An invitation reminds only
//! once accepted or answered Maybe (see [`crate::reminds`]).
//!
//! Each occurrence has one reminder, told of again as each of its alarms
//! goes off, and the calendar store keeps what became of it: shown,
//! snoozed, dismissed, taken back. One whose alarm went off while the app
//! wasn't running shows late while the occurrence isn't over, as in other
//! calendars, and an occurrence that moves reminds again. The app shows them
//! through the system's notifications (see [`Core::dispatch_reminders`]),
//! and hands the ones still to come to a system that shows them at their
//! time by itself, so they come while the app isn't running (see
//! [`Core::reminders_ahead`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;

use chrono::TimeZone;

use crate::Core;
use crate::calendar::alarms::{self, Alarm, EventAlarms, MAX_LEAD_MINUTES};
use crate::db::repo::{
    self,
    event_reminders::{ReminderState, Source},
};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{Calendar, CalendarConnectionKind, CalendarEvent, Settings, now_ms};

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
/// How far ahead reminders are looked for. An alarm set further ahead of
/// its event goes off this far ahead; four weeks is the most Google Calendar
/// offers.
const HORIZON_MS: i64 = 29 * DAY_MS;
/// How much wider events are read than they need to be: all-day events are
/// stored at midnight UTC and run from midnight where the user is.
const SLACK_MS: i64 = DAY_MS;
/// The longest the app waits before looking again, while events come into
/// the horizon.
const LOOK_AGAIN_MS: i64 = 6 * 60 * MINUTE_MS;
/// How long a reminder the system couldn't show waits for another try.
const RETRY_MS: i64 = MINUTE_MS;
/// The most default reminders an event gets, and the most it can be given
/// where its calendar's server keeps no number: Google Calendar keeps five.
pub const MAX_DEFAULT_REMINDERS: usize = 5;
/// How far ahead a reminder must be to be handed to the system: the app,
/// running as it hands them, shows one due sooner itself.
const HAND_AFTER_MS: i64 = 5_000;

/// One reminder for the app to show. The fields are raw values: the app
/// words the time and the buttons itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventReminder {
    pub account_id: i64,
    pub event_id: i64,
    /// The occurrence it is for: the start the series gives it, or 0 for
    /// an event that doesn't repeat.
    pub occurrence: i64,
    /// The event's title, which may be empty.
    pub summary: String,
    pub location: Option<String>,
    /// The link that joins its meeting, when it has one.
    pub join_url: Option<String>,
    /// When the occurrence starts and ends, in milliseconds. An all-day one
    /// runs from midnight to midnight where the user is.
    pub starts_at: i64,
    pub ends_at: i64,
    pub all_day: bool,
}

/// A reminder for the system to show by itself at its time, while the app
/// may not be running (see [`Core::reminders_ahead`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderAhead {
    pub reminder: EventReminder,
    /// When the system shows it, in milliseconds.
    pub at: i64,
}

/// A reminder the system shows, by the ids the app raised it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShownReminder {
    pub account_id: i64,
    pub event_id: i64,
    pub occurrence: i64,
}

impl From<&ReminderState> for ShownReminder {
    fn from(state: &ReminderState) -> Self {
        Self {
            account_id: state.account_id,
            event_id: state.event_id,
            occurrence: state.occurrence,
        }
    }
}

/// The reminders of an event, as its details show them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReminderChoice {
    /// Minutes before the start, the nearest to it first.
    pub minutes: Vec<i64>,
    /// They are the default reminders: the event has none of its own yet.
    pub defaults: bool,
    /// How many alarms it has besides, set in another app, such as at a set
    /// time or before it ends. They stay as they are.
    pub others: usize,
    /// The most reminders it can have: Outlook keeps one, Google five.
    pub most: usize,
    /// Whether they can be changed: not in a calendar the user may only
    /// read.
    pub changeable: bool,
}

/// What became of a reminder the app was asked to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReminderOutcome {
    /// The system shows it.
    Shown,
    /// Not shown now; worth another try soon, such as when the system's
    /// notification service didn't answer.
    Retry(String),
    /// Not shown, and trying again won't help: notifications are turned off
    /// for the app, or the system has no notification service.
    Unavailable(String),
}

impl Core {
    /// Hand the reminders due now to `publish`, which shows them and says
    /// what became of each, in order, and keep that. The ones the system was
    /// handed to show by itself ([`Self::reminders_ahead`]) go to `shown`
    /// first, which says of each, in order, whether the system showed it:
    /// the ones it didn't go to `publish` too, as Windows drops one whose
    /// time passed while the computer was off. While reminders are turned
    /// off they are given up unseen, so turning them on doesn't bring back
    /// old ones. Returns when to look again: when the next alarm goes off, a
    /// snoozed reminder wakes, or a reminder on screen comes down as its
    /// occurrence ends.
    pub async fn dispatch_reminders<S, SFut, F, Fut>(
        &self,
        shown: S,
        publish: F,
    ) -> Result<Option<i64>>
    where
        S: FnOnce(Vec<ReminderAhead>) -> SFut,
        SFut: Future<Output = Vec<bool>>,
        F: FnOnce(Vec<EventReminder>) -> Fut,
        Fut: Future<Output = Vec<ReminderOutcome>>,
    {
        self.dispatch_reminders_at(now_ms(), shown, publish).await
    }

    async fn dispatch_reminders_at<S, SFut, F, Fut>(
        &self,
        now: i64,
        shown: S,
        publish: F,
    ) -> Result<Option<i64>>
    where
        S: FnOnce(Vec<ReminderAhead>) -> SFut,
        SFut: Future<Output = Vec<bool>>,
        F: FnOnce(Vec<EventReminder>) -> Fut,
        Fut: Future<Output = Vec<ReminderOutcome>>,
    {
        // No calendar store, no events: opening one would make it.
        if !self.has_calendar_store() {
            return Ok(None);
        }
        let settings = self.get_settings().await?;
        if !settings.sections.calendar {
            return Ok(None);
        }
        let plan = self.plan_reminders(&settings, now).await?;
        let mut next_at = plan.next_at;
        if !plan.due.is_empty() {
            let count = plan.due.len();
            let (handed, mut due): (Vec<Due>, Vec<Due>) = plan
                .due
                .into_iter()
                .partition(|due| due.handed_at.is_some() && settings.event_reminders);
            // The system showed the ones handed to it as they came due,
            // unless it says it didn't: the app shows those itself.
            let handed = if handed.is_empty() {
                handed
            } else {
                let asked = handed
                    .iter()
                    .map(|due| ReminderAhead {
                        reminder: due.reminder.clone(),
                        at: due.handed_at.unwrap_or(due.due_at),
                    })
                    .collect();
                let mut answers = shown(asked).await.into_iter();
                let mut showed = Vec::with_capacity(handed.len());
                let mut missed = Vec::new();
                for due in handed {
                    // A reminder the answer leaves out counts as shown.
                    if answers.next().unwrap_or(true) {
                        showed.push(due);
                    } else {
                        missed.push(due);
                    }
                }
                if !missed.is_empty() {
                    // One answered from the system's notification while the
                    // system was asked is as the answer left it.
                    let key =
                        |due: &Due| (due.reminder.event_id, due.reminder.occurrence, due.due_at);
                    let still: HashSet<(i64, i64, i64)> = self
                        .plan_reminders(&settings, now)
                        .await?
                        .due
                        .iter()
                        .map(key)
                        .collect();
                    due.extend(
                        missed
                            .into_iter()
                            .filter(|missed| still.contains(&key(missed))),
                    );
                }
                showed
            };
            let outcomes = if due.is_empty() {
                Vec::new()
            } else if settings.event_reminders {
                publish(due.iter().map(|due| due.reminder.clone()).collect()).await
            } else {
                vec![ReminderOutcome::Unavailable("reminders are off".into()); due.len()]
            };
            let mut outcomes = outcomes.into_iter();
            let mut states = Vec::with_capacity(count);
            for due in due {
                let outcome = outcomes.next().unwrap_or_else(|| {
                    ReminderOutcome::Retry("the notification service gave no answer".into())
                });
                if matches!(outcome, ReminderOutcome::Retry(_)) {
                    soonest(&mut next_at, now + RETRY_MS);
                }
                states.push((due.previous.clone(), settled(due, outcome, now)));
            }
            states.extend(handed.into_iter().map(|due| {
                (
                    due.previous.clone(),
                    settled(due, ReminderOutcome::Shown, now),
                )
            }));
            self.calendar_db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    // One answered meanwhile is as the answer left it.
                    for (seen, state) in &states {
                        repo::event_reminders::record_unless_changed(&tx, seen.as_ref(), state)?;
                    }
                    repo::event_reminders::prune(&tx, now)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
        }
        Ok(Some(next_at.map_or(now + LOOK_AGAIN_MS, |at| {
            at.min(now + LOOK_AGAIN_MS)
        })))
    }

    /// The reminders still to come, the soonest `most`, for a system that
    /// shows each by itself at its time, as iOS shows the notifications an
    /// app schedules: each alarm yet to go off, and each snoozed reminder's
    /// return. None while reminders are off. The app hands them to the
    /// system in place of the ones it handed before, and tells which the
    /// system took ([`Self::reminders_handed`]); those count as shown once
    /// they come due, unless the system says it didn't show one (see
    /// [`Self::dispatch_reminders`]), so the app doesn't show them again.
    pub async fn reminders_ahead(&self, most: usize) -> Result<Vec<ReminderAhead>> {
        self.reminders_ahead_at(now_ms(), most).await
    }

    async fn reminders_ahead_at(&self, now: i64, most: usize) -> Result<Vec<ReminderAhead>> {
        if !self.has_calendar_store() {
            return Ok(Vec::new());
        }
        let settings = self.get_settings().await?;
        if !settings.event_reminders_enabled() {
            return Ok(Vec::new());
        }
        let mut ahead = self.plan_reminders(&settings, now).await?.ahead;
        ahead.retain(|ahead| ahead.at > now + HAND_AFTER_MS);
        let order =
            |ahead: &ReminderAhead| (ahead.at, ahead.reminder.event_id, ahead.reminder.occurrence);
        ahead.sort_by_key(order);
        ahead.dedup_by_key(|ahead| order(ahead));
        ahead.truncate(most);
        Ok(ahead)
    }

    /// Record which of the reminders handed to the system it holds to show
    /// at their time ([`Self::reminders_ahead`]): the others it held for
    /// times still to come were taken back.
    pub async fn reminders_handed(&self, held: &[ReminderAhead]) -> Result<()> {
        self.reminders_handed_at(now_ms(), held).await
    }

    async fn reminders_handed_at(&self, now: i64, held: &[ReminderAhead]) -> Result<()> {
        if !self.has_calendar_store() {
            return Ok(());
        }
        let held: Vec<repo::event_reminders::Handed> = held
            .iter()
            .map(|ahead| {
                (
                    ahead.reminder.event_id,
                    ahead.reminder.occurrence,
                    ahead.at,
                    ahead.reminder.ends_at,
                )
            })
            .collect();
        self.calendar_db
            .write(move |conn| repo::event_reminders::hand(conn, &held, now))
            .await
    }

    /// The reminder of `occurrence` of event `event_id`, when the system
    /// showed it by itself as it was handed to and the app hasn't kept that
    /// yet: an answer from the system's notification can come before the app
    /// looks, and then applies to it as shown.
    async fn shown_by_system(
        &self,
        event_id: i64,
        occurrence: i64,
        now: i64,
    ) -> Result<Option<Shown>> {
        if !self.has_calendar_store() {
            return Ok(None);
        }
        let settings = self.get_settings().await?;
        if !settings.event_reminders_enabled() {
            return Ok(None);
        }
        let plan = self.plan_reminders(&settings, now).await?;
        Ok(plan
            .due
            .into_iter()
            .find(|due| {
                due.handed_at.is_some()
                    && due.reminder.event_id == event_id
                    && due.reminder.occurrence == occurrence
            })
            .map(|due| {
                (
                    due.previous.clone(),
                    settled(due, ReminderOutcome::Shown, now),
                )
            }))
    }

    /// The reminders on screen that should come down: dismissed or snoozed,
    /// over, or no longer reminding, because their event was deleted,
    /// cancelled, declined, moved or hidden, or reminders were turned off.
    /// The app takes them back and then calls [`Self::reminders_withdrawn`].
    pub async fn stale_reminders(&self) -> Result<Vec<ShownReminder>> {
        if !self.has_calendar_store() {
            return Ok(Vec::new());
        }
        let now = now_ms();
        let on_screen = self.reminders_on_screen().await?;
        if on_screen.is_empty() {
            return Ok(Vec::new());
        }
        let settings = self.get_settings().await?;
        let current = if settings.event_reminders_enabled() {
            self.plan_reminders(&settings, now).await?.current
        } else {
            HashMap::new()
        };
        Ok(on_screen
            .iter()
            .filter(|state| {
                state.dismissed_at.is_some()
                    || state.ends_at <= now
                    || current.get(&(state.event_id, state.occurrence)) != Some(&state.due_at)
            })
            .map(ShownReminder::from)
            .collect())
    }

    /// Every reminder on screen, to take back as the app leaves where the
    /// system wouldn't start it for a click.
    pub async fn shown_reminders(&self) -> Result<Vec<ShownReminder>> {
        if !self.has_calendar_store() {
            return Ok(Vec::new());
        }
        Ok(self
            .reminders_on_screen()
            .await?
            .iter()
            .map(ShownReminder::from)
            .collect())
    }

    /// Record that the system took these reminders back.
    pub async fn reminders_withdrawn(&self, reminders: &[ShownReminder]) -> Result<()> {
        let keys: Vec<(i64, i64)> = reminders
            .iter()
            .map(|reminder| (reminder.event_id, reminder.occurrence))
            .collect();
        let now = now_ms();
        self.calendar_db
            .write(move |conn| repo::event_reminders::mark_withdrawn(conn, &keys, now))
            .await
    }

    /// Take a reminder down and show it again after the snooze the settings
    /// give.
    pub async fn snooze_reminder(&self, event_id: i64, occurrence: i64) -> Result<()> {
        if !self.cal_tasks.enabled() {
            return Ok(());
        }
        let minutes = self
            .get_settings()
            .await?
            .reminder_snooze_minutes
            .clamp(1, 24 * 60);
        let now = now_ms();
        let until = now + minutes * MINUTE_MS;
        let shown = self.shown_by_system(event_id, occurrence, now).await?;
        let account = self
            .calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                record_shown(&tx, shown.as_ref())?;
                let account =
                    if repo::event_reminders::snooze(&tx, event_id, occurrence, now, until)? {
                        send_acknowledgement(&tx, event_id, occurrence, now, Some(until))?
                    } else {
                        None
                    };
                tx.commit()?;
                Ok(account)
            })
            .await?;
        self.reminder_acknowledged(account).await;
        Ok(())
    }

    /// Take a reminder down for good. It shows again only for an alarm of
    /// its occurrence still to go off.
    pub async fn dismiss_reminder(&self, event_id: i64, occurrence: i64) -> Result<()> {
        if !self.cal_tasks.enabled() {
            return Ok(());
        }
        let now = now_ms();
        let shown = self.shown_by_system(event_id, occurrence, now).await?;
        let account = self
            .calendar_db
            .write(move |conn| dismissed(conn, shown.as_ref(), event_id, occurrence, now))
            .await?;
        self.reminder_acknowledged(account).await;
        Ok(())
    }

    /// The user opened a reminder's event from its notification, which the
    /// system then took away. A reminder the system showed by itself counts
    /// as shown, so the app doesn't show it again.
    pub async fn reminder_opened(&self, event_id: i64, occurrence: i64) -> Result<()> {
        let Some(shown) = self.shown_by_system(event_id, occurrence, now_ms()).await? else {
            return Ok(());
        };
        self.calendar_db
            .write(move |conn| record_shown(conn, Some(&shown)))
            .await
    }

    /// Dismiss a reminder to join its meeting: the link that joins it, as
    /// the event has it now.
    pub async fn join_from_reminder(
        &self,
        event_id: i64,
        occurrence: i64,
    ) -> Result<Option<String>> {
        if !self.cal_tasks.enabled() {
            return Ok(None);
        }
        let now = now_ms();
        let shown = self.shown_by_system(event_id, occurrence, now).await?;
        let (account, join_url) = self
            .calendar_db
            .write(move |conn| {
                let account = dismissed(conn, shown.as_ref(), event_id, occurrence, now)?;
                let join_url = repo::event_reminders::join_url(conn, event_id, occurrence)?;
                Ok((account, join_url))
            })
            .await?;
        self.reminder_acknowledged(account).await;
        Ok(join_url)
    }

    /// After a reminder was dismissed or snoozed: the reminders on screen
    /// follow, and the calendar of `account` tells the server when it has
    /// that to do.
    async fn reminder_acknowledged(&self, account: Option<i64>) {
        if account.is_some() {
            self.nudge_cal(account).await;
        }
        self.bus.emit(CoreEvent::RemindersChanged);
    }

    /// The reminders of an event, or of one occurrence of it (its
    /// RECURRENCE-ID), as its details show them.
    pub async fn event_reminder_choice(
        &self,
        event_id: i64,
        occurrence: Option<i64>,
    ) -> Result<ReminderChoice> {
        let defaults = default_alarms(&self.get_settings().await?);
        let (row, source, calendar, changeable) = self
            .calendar_db
            .read(move |conn| {
                let source = repo::event_reminders::sources(conn, &[event_id])?.remove(&event_id);
                let (row, calendar, changeable) = reminded(conn, event_id)?;
                Ok((row, source, calendar, changeable))
            })
            .await?;
        let row = row
            .filter(|row| !row.deleted)
            .ok_or_else(|| CoreError::NotFound("event".into()))?;
        let mut event = row.event;
        event.recurrence_id = occurrence;
        let (alarms, defaults) = alarms_for(
            &event,
            source.as_ref(),
            &defaults,
            None,
            &mut HashMap::new(),
        );
        let leads: Vec<i64> = alarms.iter().filter_map(Alarm::lead_minutes).collect();
        let others = alarms
            .iter()
            .filter(|alarm| !alarm.snooze && alarm.lead_minutes().is_none())
            .count();
        let minutes = lead_minutes(leads, usize::MAX);
        let kind = calendar.as_ref().map(|calendar| calendar.kind);
        Ok(ReminderChoice {
            most: most_reminders(kind).unwrap_or(MAX_DEFAULT_REMINDERS.max(minutes.len())),
            minutes,
            defaults,
            others,
            changeable,
        })
    }

    /// Choose the reminders of an event, in minutes before it starts. They
    /// apply at once, to every occurrence, and go to its calendar's server
    /// when it is on one, for the user's other devices. What it has then
    /// comes back, as for [`Self::event_reminder_choice`] with `occurrence`.
    pub async fn choose_event_reminders(
        &self,
        event_id: i64,
        occurrence: Option<i64>,
        minutes: Vec<i64>,
    ) -> Result<ReminderChoice> {
        let (row, calendar, changeable) = self
            .calendar_db
            .read(move |conn| reminded(conn, event_id))
            .await?;
        let row = row
            .filter(|row| !row.deleted)
            .ok_or_else(|| CoreError::NotFound("event".into()))?;
        if !changeable {
            return Err(CoreError::Other(
                "the event's calendar can only be read".into(),
            ));
        }
        let kind = calendar.as_ref().map(|calendar| calendar.kind);
        let minutes = lead_minutes(minutes, most_reminders(kind).unwrap_or(usize::MAX));
        let account_id = row.event.account_id;
        // An event its calendar's server has or will have; an invitation
        // only goes up to a CalDAV server (see `crate::caldav::route`).
        // Others reach their server when it brings its own copy, and the
        // choice follows them there (`repo::calendar::upsert_remote`).
        let reaches_server = row.caldav_href.is_some()
            || kind
                .is_some_and(|kind| row.event.is_local || kind == CalendarConnectionKind::Generic);
        self.calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                repo::event_reminders::choose(&tx, event_id, &minutes)?;
                if reaches_server {
                    repo::event_reminders::send_choice(&tx, account_id, event_id)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        if reaches_server {
            self.nudge_cal(Some(account_id)).await;
        }
        self.bus.emit(CoreEvent::RemindersChanged);
        self.event_reminder_choice(event_id, occurrence).await
    }

    fn has_calendar_store(&self) -> bool {
        self.calendar_db.is_open() || self.paths.calendar_db_file().exists()
    }

    async fn reminders_on_screen(&self) -> Result<Vec<ReminderState>> {
        let states = self
            .calendar_db
            .read(|conn| repo::event_reminders::all(conn))
            .await?;
        Ok(states
            .into_values()
            .filter(ReminderState::on_screen)
            .collect())
    }

    /// What the reminders come to at `now`.
    async fn plan_reminders(&self, settings: &Settings, now: i64) -> Result<Plan> {
        let events = self
            .list_events(now - SLACK_MS, now + HORIZON_MS + SLACK_MS)
            .await?;
        let ids: Vec<i64> = events
            .iter()
            .map(|event| event.id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let (sources, states, handed) = self
            .calendar_db
            .read(move |conn| {
                Ok((
                    repo::event_reminders::sources(conn, &ids)?,
                    repo::event_reminders::all(conn)?,
                    repo::event_reminders::handed(conn)?,
                ))
            })
            .await?;
        Ok(plan(&events, &sources, &states, &handed, settings, now))
    }
}

/// What the reminders come to at one moment.
#[derive(Debug, Default)]
struct Plan {
    /// The reminders to show now.
    due: Vec<Due>,
    /// When the alarm went off that each occurrence's reminder tells of,
    /// for the occurrences with one.
    current: HashMap<(i64, i64), i64>,
    /// The next time something falls due.
    next_at: Option<i64>,
    /// The times reminders show at from now on, while their occurrence is
    /// on: each alarm yet to go off, and each snoozed reminder's return.
    ahead: Vec<ReminderAhead>,
}

#[derive(Debug)]
struct Due {
    reminder: EventReminder,
    /// When the alarm it tells of went off.
    due_at: i64,
    /// When that alarm goes off again, if it repeats.
    again_at: Option<i64>,
    /// What became of the occurrence's reminder so far.
    previous: Option<ReminderState>,
    /// When the system was to show it by itself, when it was handed to
    /// show it at the time it came due.
    handed_at: Option<i64>,
}

/// The reminders of `events`, given where their alarms come from, what
/// became of each occurrence's reminder so far, the reminders handed to
/// the system by event, occurrence and time, and the default reminders.
fn plan(
    events: &[CalendarEvent],
    sources: &HashMap<i64, Source>,
    states: &HashMap<(i64, i64), ReminderState>,
    handed: &HashSet<(i64, i64, i64)>,
    settings: &Settings,
    now: i64,
) -> Plan {
    let defaults = default_alarms(settings);
    let mut plan = Plan::default();
    let mut parsed: HashMap<i64, EventAlarms> = HashMap::new();
    let mut seen = HashSet::new();
    for event in events {
        let key = (event.id, event.recurrence_id.unwrap_or(0));
        if !may_remind(event) || !seen.insert(key) {
            continue;
        }
        let Some((start, end)) = span(event) else {
            continue;
        };
        if end <= now {
            continue;
        }
        let (alarms, _) = alarms_for(
            event,
            sources.get(&event.id),
            &defaults,
            Some((start, end)),
            &mut parsed,
        );
        let reminder = || EventReminder {
            account_id: event.account_id,
            event_id: event.id,
            occurrence: key.1,
            summary: event.summary.clone().unwrap_or_default(),
            location: event
                .location
                .clone()
                .filter(|location| !location.trim().is_empty()),
            join_url: event.join_url.clone().filter(|url| !url.is_empty()),
            starts_at: start,
            ends_at: end,
            all_day: event.all_day,
        };
        // A reminder that would show once its occurrence is over doesn't.
        let mut ahead = |at: i64| {
            if at < end {
                plan.ahead.push(ReminderAhead {
                    reminder: reminder(),
                    at,
                });
            }
        };
        let mut latest: Option<(i64, Alarm)> = None;
        for alarm in alarms {
            let first = alarm.first(start, end);
            if alarm.acknowledged_after(first) {
                continue;
            }
            if first > now {
                soonest(&mut plan.next_at, first);
                ahead(first);
            } else if latest.is_none_or(|(at, _)| first > at) {
                latest = Some((first, alarm));
            }
        }
        let Some((due_at, alarm)) = latest else {
            continue;
        };
        let previous = states.get(&key);
        // A snooze that went off by the time the reminder last showed came
        // back as it showed, as when the snooze reached the server only
        // after it ended: the reminder stays as it is.
        let due_at = match previous {
            Some(state) if alarm.snooze && state.shown_at.is_some_and(|shown| shown >= due_at) => {
                state.due_at
            }
            _ => due_at,
        };
        plan.current.insert(key, due_at);
        // When it came due: as its alarm went off, or as it was to show
        // again.
        let next = match previous {
            Some(state) if state.due_at == due_at => state.next_at,
            _ => Some(due_at),
        };
        // A disabled calendar has no scheduled wakes. Skip missed alerts
        // when it returns, but keep later repeats of the same alarm.
        let next = match (next, settings.calendar_resumed_at) {
            (Some(at), Some(resumed)) if at <= resumed => alarm.again_after(due_at, resumed),
            _ => next,
        };
        if let Some(came_due) = next {
            if came_due > now {
                soonest(&mut plan.next_at, came_due);
                ahead(came_due);
                continue;
            }
            let again_at = alarm.again_after(due_at, now);
            if let Some(again) = again_at {
                soonest(&mut plan.next_at, again);
            }
            soonest(&mut plan.next_at, end);
            plan.due.push(Due {
                reminder: reminder(),
                due_at,
                again_at,
                previous: previous.cloned(),
                handed_at: handed
                    .contains(&(event.id, key.1, came_due))
                    .then_some(came_due),
            });
        }
    }
    // A reminder on screen comes down as its occurrence ends.
    for state in states.values() {
        if state.on_screen() && state.ends_at > now {
            soonest(&mut plan.next_at, state.ends_at);
        }
    }
    plan
}

/// Dismiss the reminder of `occurrence` of event `event_id` at `now` (see
/// [`repo::event_reminders::dismiss`]), and tell its calendar's server (see
/// [`send_acknowledgement`]).
/// A reminder the system showed by itself, as it was handed to, before the
/// app kept that: what the app knew of it then, and its state as shown.
type Shown = (Option<ReminderState>, ReminderState);

/// Keep a reminder the system showed by itself as shown, so an answer to it
/// applies to it.
fn record_shown(conn: &rusqlite::Connection, shown: Option<&Shown>) -> Result<()> {
    match shown {
        Some((seen, state)) => {
            repo::event_reminders::record_unless_changed(conn, seen.as_ref(), state)
        }
        None => Ok(()),
    }
}

fn dismissed(
    conn: &mut rusqlite::Connection,
    shown: Option<&Shown>,
    event_id: i64,
    occurrence: i64,
    now: i64,
) -> Result<Option<i64>> {
    let tx = conn.transaction()?;
    record_shown(&tx, shown)?;
    let account = if repo::event_reminders::dismiss(&tx, event_id, occurrence, now)? {
        send_acknowledgement(&tx, event_id, occurrence, now, None)?
    } else {
        None
    };
    tx.commit()?;
    Ok(account)
}

/// Queue a reminder of `occurrence` of event `event_id`, dismissed at `at`
/// or snoozed until `until`, for its calendar's server, which tells the
/// user's other devices (see [`crate::caldav::task::QueuedAcknowledgement`]):
/// when the event is on a server, in a calendar whose reminders the user
/// may change there (see [`reminders_changeable`]), other than a Google
/// one, whose reminders stay on each device, and a shared mailbox's, where
/// everyone in a team would lose the reminder with the user. The account
/// whose calendars then have that to do.
fn send_acknowledgement(
    conn: &rusqlite::Connection,
    event_id: i64,
    occurrence: i64,
    at: i64,
    until: Option<i64>,
) -> Result<Option<i64>> {
    let Some(row) = repo::calendar::sync_row_for(conn, event_id)? else {
        return Ok(None);
    };
    if row.deleted || row.caldav_href.is_none() {
        return Ok(None);
    }
    let calendar = match row.event.calendar_id {
        Some(id) => repo::caldav::get_calendar(conn, id)?,
        None => None,
    };
    let reaches = match &calendar {
        Some(calendar) => match calendar.kind {
            CalendarConnectionKind::Generic | CalendarConnectionKind::Microsoft => {
                !calendar.read_only
            }
            CalendarConnectionKind::Jmap => {
                !calendar.shared_in && reminders_changeable(conn, calendar)?
            }
            // Exchange calendars only read for now.
            CalendarConnectionKind::Google
            | CalendarConnectionKind::Exchange
            | CalendarConnectionKind::Subscription => false,
        },
        None => false,
    };
    if !reaches {
        return Ok(None);
    }
    let account_id = row.event.account_id;
    repo::event_reminders::send_acknowledgement(conn, account_id, event_id, occurrence, at, until)?;
    Ok(Some(account_id))
}

/// The event `event_id`, its calendar, and whether the user may choose its
/// reminders: where its calendar lets them (see [`reminders_changeable`]),
/// but not those of an event someone else keeps private there, which only
/// they may change in any way (see [`CalendarEvent::private`]).
fn reminded(
    conn: &rusqlite::Connection,
    event_id: i64,
) -> Result<(Option<repo::calendar::SyncRow>, Option<Calendar>, bool)> {
    let Some(mut row) = repo::calendar::sync_row_for(conn, event_id)? else {
        return Ok((None, None, true));
    };
    repo::jmap_calendars::mark_private(conn, std::slice::from_mut(&mut row.event))?;
    let calendar = match row.event.calendar_id {
        Some(id) => repo::caldav::get_calendar(conn, id)?,
        None => None,
    };
    let changeable = match &calendar {
        Some(calendar) => !row.event.private && reminders_changeable(conn, calendar)?,
        None => true,
    };
    Ok((Some(row), calendar, changeable))
}

/// Whether the user may change the reminders of the events of `calendar`
/// on its server: in a calendar whose events they may change, and in a
/// JMAP one also where only what is theirs alone is (see
/// [`repo::jmap_calendars::reminders_changeable`]).
fn reminders_changeable(conn: &rusqlite::Connection, calendar: &Calendar) -> Result<bool> {
    if !calendar.read_only {
        return Ok(true);
    }
    if calendar.kind == CalendarConnectionKind::Jmap {
        return repo::jmap_calendars::reminders_changeable(conn, calendar);
    }
    Ok(false)
}

/// What a reminder's state becomes once the app tried to show it.
fn settled(due: Due, outcome: ReminderOutcome, now: i64) -> ReminderState {
    let previous = due.previous.as_ref();
    let same = previous.filter(|state| state.due_at == due.due_at);
    let state = ReminderState {
        event_id: due.reminder.event_id,
        occurrence: due.reminder.occurrence,
        account_id: due.reminder.account_id,
        due_at: due.due_at,
        ends_at: due.reminder.ends_at,
        shown_at: previous.and_then(|state| state.shown_at),
        next_at: None,
        dismissed_at: same.and_then(|state| state.dismissed_at),
        withdrawn_at: previous.and_then(|state| state.withdrawn_at),
    };
    match outcome {
        ReminderOutcome::Shown => ReminderState {
            shown_at: Some(now),
            next_at: due.again_at,
            dismissed_at: None,
            withdrawn_at: None,
            ..state
        },
        ReminderOutcome::Retry(error) => {
            tracing::info!(%error, "reminders: trying again soon");
            ReminderState {
                next_at: Some(now + RETRY_MS),
                ..state
            }
        }
        ReminderOutcome::Unavailable(reason) => {
            tracing::debug!(%reason, "reminders: not shown");
            ReminderState {
                dismissed_at: Some(now),
                ..state
            }
        }
    }
}

fn soonest(next: &mut Option<i64>, at: i64) {
    if next.is_none_or(|next| at < next) {
        *next = Some(at);
    }
}

/// Whether an occurrence reminds at all: not when it was cancelled or
/// declined, and an invitation only once the user accepted it or answered
/// Maybe. One known only from mail counts as an invitation even when the
/// user isn't among its guests, as when it came through a mailing list.
fn may_remind(event: &CalendarEvent) -> bool {
    if event.status.as_deref() == Some("CANCELLED")
        || event.rsvp_status.as_deref() == Some("DECLINED")
    {
        return false;
    }
    let from_mail_only =
        event.message_id.is_some() && event.calendar_id.is_none() && !event.is_local;
    if from_mail_only {
        matches!(event.rsvp_status.as_deref(), Some("ACCEPTED" | "TENTATIVE"))
    } else {
        crate::reminds(event)
    }
}

/// Whether the default reminders are the event's to have: made here, or an
/// invitation answered from mail, whose organizer's alarms were left out.
pub(crate) fn kept_here(event: &CalendarEvent) -> bool {
    event.is_local || event.message_id.is_some()
}

/// The alarms an occurrence reminds by, and whether they are the default
/// reminders: an event kept here has those until it is on a calendar
/// server, which then has them too. `span`, the occurrence's start and
/// end, brings in a snooze kept with the series' alarms (see
/// [`EventAlarms::of`]).
fn alarms_for(
    event: &CalendarEvent,
    source: Option<&Source>,
    defaults: &[Alarm],
    span: Option<(i64, i64)>,
    parsed: &mut HashMap<i64, EventAlarms>,
) -> (Vec<Alarm>, bool) {
    if let Some(alarms) = alarms_of(event, source, span, parsed) {
        return (alarms, false);
    }
    let on_server = source.is_some_and(|source| source.on_server);
    if kept_here(event) && !event.all_day && !on_server {
        (defaults.to_vec(), true)
    } else {
        (Vec::new(), false)
    }
}

/// The alarms an event carries, or `None` when it carries none: the ones
/// chosen for it here, else the ones its calendar's server gives. An event
/// in an Outlook calendar always says whether it reminds.
fn alarms_of(
    event: &CalendarEvent,
    source: Option<&Source>,
    span: Option<(i64, i64)>,
    parsed: &mut HashMap<i64, EventAlarms>,
) -> Option<Vec<Alarm>> {
    let source = source?;
    let raw = source.raw.as_deref().filter(|raw| !raw.trim().is_empty());
    let mut copy = |raw| {
        let mut alarms = parsed
            .entry(event.id)
            .or_insert_with(|| alarms::parse(raw))
            .of(event.recurrence_id, span)?;
        if source.shared {
            alarms.retain(|alarm| !alarm.snooze);
            for alarm in &mut alarms {
                (alarm.acknowledged, alarm.snoozed_until) = (None, None);
            }
        }
        Some(alarms)
    };
    if let Some(chosen) = &source.chosen {
        // The copy's other alarms stay, as its server will have them (see
        // `crate::calendar::edit::with_reminders`).
        let others = raw.and_then(&mut copy).unwrap_or_default();
        return Some(
            chosen
                .iter()
                .copied()
                .map(Alarm::before_start)
                .chain(
                    others
                        .into_iter()
                        .filter(|alarm| alarm.lead_minutes().is_none()),
                )
                .collect(),
        );
    }
    if source.microsoft && source.on_server {
        return Some(
            event
                .recurrence_id
                .and_then(|original| source.instance_minutes.get(&original).copied())
                .unwrap_or(source.reminder_minutes)
                .map(Alarm::before_start)
                .into_iter()
                .collect(),
        );
    }
    raw.and_then(copy)
}

/// The most reminders an event in a calendar of this kind can have, when
/// its server keeps a number.
fn most_reminders(kind: Option<CalendarConnectionKind>) -> Option<usize> {
    match kind? {
        // Exchange keeps one reminder for an event, whichever way it's read.
        CalendarConnectionKind::Microsoft | CalendarConnectionKind::Exchange => Some(1),
        CalendarConnectionKind::Google => Some(MAX_DEFAULT_REMINDERS),
        CalendarConnectionKind::Generic
        | CalendarConnectionKind::Jmap
        | CalendarConnectionKind::Subscription => None,
    }
}

/// Reminders as minutes before the start, as an event keeps them: the
/// nearest to the start first, each once, none further ahead than
/// [`MAX_LEAD_MINUTES`], and at most `most`.
pub(crate) fn lead_minutes(minutes: impl IntoIterator<Item = i64>, most: usize) -> Vec<i64> {
    let mut minutes: Vec<i64> = minutes
        .into_iter()
        .filter(|minutes| (0..=MAX_LEAD_MINUTES).contains(minutes))
        .collect();
    minutes.sort_unstable();
    minutes.dedup();
    minutes.truncate(most);
    minutes
}

/// The default reminders, in minutes before the start.
pub(crate) fn default_minutes(settings: &Settings) -> Vec<i64> {
    lead_minutes(
        settings.default_reminders.iter().copied(),
        MAX_DEFAULT_REMINDERS,
    )
}

/// The default reminders as alarms.
fn default_alarms(settings: &Settings) -> Vec<Alarm> {
    default_minutes(settings)
        .into_iter()
        .map(Alarm::before_start)
        .collect()
}

/// When an occurrence starts and ends. An all-day one runs from midnight to
/// midnight where the user is (RFC 5545 §3.3.4): it is stored at midnight
/// UTC of its dates.
fn span(event: &CalendarEvent) -> Option<(i64, i64)> {
    if event.all_day {
        let start = local_midnight(event.starts_at)?;
        let end = event
            .ends_at
            .filter(|&end| end > event.starts_at)
            .and_then(local_midnight)
            .unwrap_or(start + DAY_MS);
        Some((start, end))
    } else {
        let end = event
            .ends_at
            .filter(|&end| end >= event.starts_at)
            .unwrap_or(event.starts_at);
        Some((event.starts_at, end))
    }
}

/// The start of the day, where the user is, of the date stored as midnight
/// UTC: midnight, or the first hour after it where clocks skip midnight.
fn local_midnight(stored: i64) -> Option<i64> {
    let date = chrono::DateTime::from_timestamp_millis(stored)?.date_naive();
    (0..=1)
        .find_map(|hour| {
            chrono::Local
                .from_local_datetime(&date.and_hms_opt(hour, 0, 0)?)
                .earliest()
        })
        .map(|start| start.timestamp_millis())
}

#[cfg(test)]
#[path = "event_reminders_tests.rs"]
mod tests;
