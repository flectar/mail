//! Reminders before events (#591).
//!
//! An occurrence reminds by the alarms its event carries: its VALARMs
//! (RFC 5545 §3.6.6), or the one reminder Microsoft Graph gives. The events
//! kept here, the ones made here and the invitations answered from mail,
//! remind by the default reminders when they carry none, as other
//! calendars give theirs to the events they make or accept; events from a
//! calendar server carry the reminders the user set there. An invitation
//! reminds only once accepted or answered Maybe (see [`crate::reminds`]).
//!
//! Each occurrence has one reminder, told of again as each of its alarms
//! goes off, and the calendar store keeps what became of it: shown,
//! snoozed, dismissed, taken back. One whose alarm went off while the app
//! wasn't running shows late while the occurrence isn't over, as in other
//! calendars, and an occurrence that moves reminds again. The app shows them
//! through the system's notifications (see [`Core::dispatch_reminders`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;

use chrono::TimeZone;

use crate::Core;
use crate::calendar::alarms::{self, Alarm, EventAlarms};
use crate::db::repo::{
    self,
    event_reminders::{ReminderState, Source},
};
use crate::error::Result;
use crate::events::CoreEvent;
use crate::models::{CalendarEvent, Settings, now_ms};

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
/// The most default reminders an event gets.
pub const MAX_DEFAULT_REMINDERS: usize = 5;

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
    /// what became of each, in order, and keep that. While reminders are
    /// turned off they are given up unseen, so turning them on doesn't bring
    /// back old ones. Returns when to look again: when the next alarm goes
    /// off, a snoozed reminder wakes, or a reminder on screen comes down as
    /// its occurrence ends.
    pub async fn dispatch_reminders<F, Fut>(&self, publish: F) -> Result<Option<i64>>
    where
        F: FnOnce(Vec<EventReminder>) -> Fut,
        Fut: Future<Output = Vec<ReminderOutcome>>,
    {
        self.dispatch_reminders_at(now_ms(), publish).await
    }

    async fn dispatch_reminders_at<F, Fut>(&self, now: i64, publish: F) -> Result<Option<i64>>
    where
        F: FnOnce(Vec<EventReminder>) -> Fut,
        Fut: Future<Output = Vec<ReminderOutcome>>,
    {
        // No calendar store, no events: opening one would make it.
        if !self.has_calendar_store() {
            return Ok(None);
        }
        let settings = self.get_settings().await?;
        let plan = self.plan_reminders(&settings, now).await?;
        let mut next_at = plan.next_at;
        if !plan.due.is_empty() {
            let count = plan.due.len();
            let outcomes = if settings.event_reminders {
                publish(plan.due.iter().map(|due| due.reminder.clone()).collect()).await
            } else {
                vec![ReminderOutcome::Unavailable("reminders are off".into()); count]
            };
            let mut outcomes = outcomes.into_iter();
            let mut states = Vec::with_capacity(count);
            for due in plan.due {
                let outcome = outcomes.next().unwrap_or_else(|| {
                    ReminderOutcome::Retry("the notification service gave no answer".into())
                });
                if matches!(outcome, ReminderOutcome::Retry(_)) {
                    soonest(&mut next_at, now + RETRY_MS);
                }
                states.push(settled(due, outcome, now));
            }
            self.calendar_db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    for state in &states {
                        repo::event_reminders::record(&tx, state)?;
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
        let current = if settings.event_reminders {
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
        let minutes = self
            .get_settings()
            .await?
            .reminder_snooze_minutes
            .clamp(1, 24 * 60);
        let now = now_ms();
        let until = now + minutes * MINUTE_MS;
        self.calendar_db
            .write(move |conn| {
                repo::event_reminders::snooze(conn, event_id, occurrence, now, until)
            })
            .await?;
        self.bus.emit(CoreEvent::RemindersChanged);
        Ok(())
    }

    /// Take a reminder down for good. It shows again only for an alarm of
    /// its occurrence still to go off.
    pub async fn dismiss_reminder(&self, event_id: i64, occurrence: i64) -> Result<()> {
        let now = now_ms();
        self.calendar_db
            .write(move |conn| repo::event_reminders::dismiss(conn, event_id, occurrence, now))
            .await?;
        self.bus.emit(CoreEvent::RemindersChanged);
        Ok(())
    }

    /// Dismiss a reminder to join its meeting: the link that joins it, as
    /// the event has it now.
    pub async fn join_from_reminder(
        &self,
        event_id: i64,
        occurrence: i64,
    ) -> Result<Option<String>> {
        let now = now_ms();
        let join_url = self
            .calendar_db
            .write(move |conn| {
                repo::event_reminders::dismiss(conn, event_id, occurrence, now)?;
                repo::event_reminders::join_url(conn, event_id)
            })
            .await?;
        self.bus.emit(CoreEvent::RemindersChanged);
        Ok(join_url)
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
        let (sources, states) = self
            .calendar_db
            .read(move |conn| {
                Ok((
                    repo::event_reminders::sources(conn, &ids)?,
                    repo::event_reminders::all(conn)?,
                ))
            })
            .await?;
        Ok(plan(
            &events,
            &sources,
            &states,
            &default_alarms(settings),
            now,
        ))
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
}

/// The reminders of `events`, given where their alarms come from, what
/// became of each occurrence's reminder so far, and the default reminders.
fn plan(
    events: &[CalendarEvent],
    sources: &HashMap<i64, Source>,
    states: &HashMap<(i64, i64), ReminderState>,
    defaults: &[Alarm],
    now: i64,
) -> Plan {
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
        let alarms = alarms_of(event, sources.get(&event.id), &mut parsed).unwrap_or_else(|| {
            if kept_here(event) && !event.all_day {
                defaults.to_vec()
            } else {
                Vec::new()
            }
        });
        let mut latest: Option<(i64, Alarm)> = None;
        for alarm in alarms {
            let first = alarm.first(start, end);
            if alarm.acknowledged_after(first) {
                continue;
            }
            if first > now {
                soonest(&mut plan.next_at, first);
            } else if latest.is_none_or(|(at, _)| first > at) {
                latest = Some((first, alarm));
            }
        }
        let Some((due_at, alarm)) = latest else {
            continue;
        };
        plan.current.insert(key, due_at);
        let previous = states.get(&key);
        let due = match previous {
            Some(state) if state.due_at == due_at => match state.next_at {
                Some(next) if next <= now => true,
                Some(next) => {
                    soonest(&mut plan.next_at, next);
                    false
                }
                None => false,
            },
            _ => true,
        };
        if due {
            let again_at = alarm.again_after(due_at, now);
            if let Some(again) = again_at {
                soonest(&mut plan.next_at, again);
            }
            soonest(&mut plan.next_at, end);
            plan.due.push(Due {
                reminder: EventReminder {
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
                },
                due_at,
                again_at,
                previous: previous.cloned(),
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
fn kept_here(event: &CalendarEvent) -> bool {
    event.is_local || event.message_id.is_some()
}

/// The alarms an event carries, or `None` when it carries none. An event in
/// an Outlook calendar always says whether it reminds.
fn alarms_of(
    event: &CalendarEvent,
    source: Option<&Source>,
    parsed: &mut HashMap<i64, EventAlarms>,
) -> Option<Vec<Alarm>> {
    let source = source?;
    if source.microsoft {
        return Some(
            source
                .reminder_minutes
                .map(Alarm::before_start)
                .into_iter()
                .collect(),
        );
    }
    let raw = source.raw.as_deref().filter(|raw| !raw.trim().is_empty())?;
    parsed
        .entry(event.id)
        .or_insert_with(|| alarms::parse(raw))
        .of(event.recurrence_id)
}

/// The default reminders as alarms: at most [`MAX_DEFAULT_REMINDERS`], and
/// none further ahead than reminders are looked for.
fn default_alarms(settings: &Settings) -> Vec<Alarm> {
    let mut minutes: Vec<i64> = settings
        .default_reminders
        .iter()
        .copied()
        .filter(|minutes| (0..=HORIZON_MS / MINUTE_MS).contains(minutes))
        .collect();
    minutes.sort_unstable();
    minutes.dedup();
    minutes.truncate(MAX_DEFAULT_REMINDERS);
    minutes.into_iter().map(Alarm::before_start).collect()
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
