//! The card above a message that carries a calendar (#228): an invitation,
//! its update or cancellation, or an answer to one. It shows the event as
//! the message has it, set against the user's calendar now, as Outlook,
//! Apple Mail, Gmail and Thunderbird do above theirs.

use crate::calendar::lone_occurrence::{Named, about};
use crate::db::repo;
use crate::db::repo::calendar::lone_occurrences;
use crate::db::repo::calendar::{CalendarVersion, NewEvents};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{
    Address, CalendarEvent, EventAttendee, InvitationCard, InvitationKind, Provider, RsvpEventArgs,
    now_ms,
};
use crate::{Core, caldav, calendar, calendar_in, event_edit};
use std::collections::HashSet;

/// How far ahead the next occurrence of a repeating event is looked for.
const NEXT_OCCURRENCE_WITHIN_MS: i64 = 400 * 24 * 60 * 60_000;
/// How many of the user's other events at the same time the card names.
const MAX_CONFLICTS: usize = 3;
/// How long an event without an end is taken to last, for clashes.
const DEFAULT_DURATION_MS: i64 = 60 * 60_000;

impl InvitationKind {
    /// What a calendar's METHOD asks (RFC 5546 section 1.4). A calendar
    /// without one, or with one RFC 5546 doesn't define, only shows an event.
    fn of(method: Option<&str>) -> Self {
        match method {
            Some("REQUEST" | "ADD") => Self::Request,
            Some("CANCEL") => Self::Cancel,
            Some("REPLY") => Self::Reply,
            Some("COUNTER") => Self::Counter,
            Some("DECLINECOUNTER") => Self::DeclineCounter,
            Some("REFRESH") => Self::Refresh,
            _ => Self::Publish,
        }
    }
}

/// The event as one message has it.
struct Shown {
    kind: InvitationKind,
    uid: String,
    title: Option<String>,
    starts_at: i64,
    ends_at: Option<i64>,
    all_day: bool,
    rrule: Option<String>,
    /// For a message about one occurrence of a repeating event, that
    /// occurrence's RECURRENCE-ID.
    recurrence_id: Option<i64>,
    /// That occurrence, as the message names it.
    named: Option<Named>,
    location: Option<String>,
    join_url: Option<String>,
    organizer: Option<Address>,
    attendees: Vec<EventAttendee>,
    cancelled: bool,
    sequence: i64,
    dtstamp: Option<i64>,
    /// The calendar the message carries, whose exceptions a repeating event
    /// skips.
    calendar: Option<String>,
    /// How many other events the calendar holds, such as the other tickets
    /// of an order. Occurrences of one event changed on their own don't
    /// count.
    more_events: usize,
}

impl Shown {
    /// The message's version of its event (see [`about`]).
    fn of_calendar(text: String) -> Option<Self> {
        let events = calendar::parse_ics(&text);
        let uid = events.first()?.uid.clone();
        let shown = about(&events, &uid)?;
        let more_events = events
            .iter()
            .map(|event| event.uid.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len()
            - 1;
        let kind = match InvitationKind::of(shown.method.as_deref()) {
            // An invitation is to one event (RFC 5546 section 3.2.2), and an
            // answer to it answers that event alone. Events of others are
            // only added, as Outlook imports such a file.
            InvitationKind::Request if more_events > 0 => InvitationKind::Publish,
            kind => kind,
        };
        Some(Self {
            kind,
            title: shown.summary.clone(),
            starts_at: shown.starts_at_ms,
            ends_at: shown.ends_at_ms,
            all_day: shown.all_day,
            rrule: shown.rrule.clone(),
            recurrence_id: shown.recurrence_id_ms,
            named: Named::of(shown),
            location: shown.location.clone(),
            join_url: shown.join_url.clone(),
            organizer: shown.organizer.clone().map(|email| Address {
                name: shown.organizer_name.clone(),
                email,
            }),
            attendees: shown.attendees.iter().map(EventAttendee::from).collect(),
            cancelled: shown.status.as_deref() == Some("CANCELLED"),
            sequence: shown.sequence,
            dtstamp: shown.dtstamp_ms,
            uid,
            calendar: Some(text),
            more_events,
        })
    }

    /// Mail from before messages kept their calendars: the event its
    /// invitation left in the calendar, which is still this message's.
    fn of_event(uid: String, version: &CalendarVersion) -> Self {
        let event = &version.event;
        let organizer = event
            .organizer
            .clone()
            .filter(|email| !email.is_empty())
            .map(|email| Address {
                // The organizer is often among the guests, with a name.
                name: event
                    .attendees
                    .iter()
                    .find(|attendee| attendee.email.eq_ignore_ascii_case(&email))
                    .and_then(|attendee| attendee.name.clone()),
                email,
            });
        Self {
            kind: InvitationKind::of(event.method.as_deref()),
            uid,
            title: event.summary.clone(),
            starts_at: event.starts_at,
            ends_at: event.ends_at,
            all_day: event.all_day,
            rrule: event.rrule.clone(),
            recurrence_id: None,
            named: None,
            location: event.location.clone(),
            join_url: event.join_url.clone(),
            organizer,
            attendees: event.attendees.clone(),
            cancelled: event.status.as_deref() == Some("CANCELLED"),
            sequence: version.sequence,
            dtstamp: version.dtstamp,
            calendar: None,
            more_events: 0,
        }
    }

    /// The occurrence a repeating event shows in its place once its first
    /// is over: its next.
    fn next_occurrence(&self, now: i64) -> Option<caldav::rrule::Occurrence> {
        let over = self.ends_at.unwrap_or(self.starts_at) <= now;
        let rrule = self
            .rrule
            .as_deref()
            .filter(|_| over && self.recurrence_id.is_none())?;
        let duration = self.ends_at.map_or(0, |end| end - self.starts_at);
        caldav::rrule::expand(
            rrule,
            self.starts_at,
            duration,
            self.all_day,
            self.calendar.as_deref(),
            now,
            now + NEXT_OCCURRENCE_WITHIN_MS,
        )?
        .into_iter()
        .min_by_key(|next| next.start)
    }

    /// The VEVENT the message's calendar holds of the occurrence `original`
    /// names, when that occurrence was changed on its own.
    fn changed_occurrence(&self, original: i64) -> Option<calendar::IcsEvent> {
        calendar::parse_ics(self.calendar.as_deref()?)
            .into_iter()
            .find(|vevent| vevent.is_occurrence(original))
    }
}

impl Core {
    /// The event of the invitation a message carries, in the user's
    /// calendar: added to it first when the calendar doesn't have it, as for
    /// an invitation held until answered (`AddInvitations`) or an event
    /// only shared with the user. The other events the message's calendar
    /// holds are added with it, and events the user removed from the
    /// calendar before come back. An event the calendar has changes only
    /// when its organizer sent the message, as the message's sender
    /// verification confirms.
    pub async fn add_invitation(&self, message_id: i64) -> Result<i64> {
        self.take_invitation(message_id, false, true).await
    }

    /// Change the event the calendar has as the message says, although its
    /// sender wasn't confirmed: the card said so, and the user chose to
    /// trust it (RFC 6047 section 3).
    pub async fn trust_invitation(&self, message_id: i64) -> Result<i64> {
        self.take_invitation(message_id, true, false).await
    }

    /// With `adding`, new events become the user's own and go up to their
    /// calendar (see [`repo::calendar::keep_added`]).
    async fn take_invitation(
        &self,
        message_id: i64,
        user_trusts: bool,
        adding: bool,
    ) -> Result<i64> {
        if self.mail_links_are_stale() {
            return Err(CoreError::NotFound("invitation".into()));
        }
        let (cal_account_id, text) = self
            .calendar_db
            .read(move |conn| repo::calendar::message_calendar_entry(conn, message_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("invitation".into()))?;
        let events = calendar::parse_ics(&text);
        let mut seen = std::collections::HashSet::new();
        let uids: Vec<String> = events
            .iter()
            .map(|event| event.uid.clone())
            .filter(|uid| seen.insert(uid.clone()))
            .collect();
        let uid = uids
            .first()
            .cloned()
            .ok_or_else(|| CoreError::NotFound("invitation".into()))?;
        let (account_id, own, from, confirmed) = self
            .db
            .read(move |conn| {
                let row = repo::messages::get_row(conn, message_id)?
                    .ok_or_else(|| CoreError::NotFound("message".into()))?;
                if row.account_id != cal_account_id {
                    return Err(CoreError::NotFound("invitation".into()));
                }
                // Calendar data in Spam, in Trash or from a blocked sender
                // stays out of the calendar (RFC 9671 section 5).
                if repo::messages::kept_from_calendar(conn, &[message_id])?.contains(&message_id) {
                    return Err(CoreError::Other(
                        "move the message out of Spam or Trash first".into(),
                    ));
                }
                let (from, confirmed) = repo::messages::senders(conn, &[message_id])?
                    .remove(&message_id)
                    .unwrap_or_default();
                Ok((
                    row.account_id,
                    repo::sender_identities::own_addresses(conn, row.account_id)?,
                    from,
                    confirmed,
                ))
            })
            .await?;
        let (event_id, added) = self
            .calendar_db
            .write(move |conn| {
                let tx = conn.transaction()?;
                for uid in &uids {
                    let mut known = vec![repo::calendar::version(&tx, account_id, uid)?];
                    for named in events
                        .iter()
                        .filter(|event| event.uid == *uid)
                        .filter_map(Named::of)
                    {
                        known.push(lone_occurrences::version(&tx, account_id, uid, named)?);
                    }
                    for removed in known.into_iter().flatten().filter(|stored| stored.deleted) {
                        let id = removed.event.id;
                        let on_server = repo::calendar::sync_row_for(&tx, id)?
                            .is_some_and(|row| row.caldav_href.is_some());
                        if removed.event.calendar_id.is_none() {
                            repo::calendar::hard_delete(&tx, id)?;
                        } else if removed.event.message_id.is_some() {
                            // Its deletion hasn't reached the server yet.
                            if on_server {
                                repo::calendar::restore_added(&tx, id)?;
                            } else {
                                repo::calendar::hard_delete(&tx, id)?;
                            }
                        }
                    }
                }
                // The user chose to add or answer this message, so an event
                // the calendar doesn't have joins it. One it has changes only
                // when its organizer sent the message, as its sender
                // verification confirms or the user chose to trust.
                repo::calendar::apply_invitation(
                    &tx,
                    account_id,
                    message_id,
                    &text,
                    &own,
                    NewEvents::Add,
                    repo::calendar::Originator {
                        email: &from,
                        trusted: confirmed || user_trusts,
                    },
                )?;
                let added = if adding {
                    repo::calendar::keep_added(&tx, account_id, message_id, &uids)?
                } else {
                    Vec::new()
                };
                for event_id in &added {
                    Self::queue_cal_push(&tx, *event_id, account_id, "cal_put", false)?;
                }
                let occurrence = about(&events, &uid).and_then(Named::of);
                let event_id = repo::calendar::version_about(&tx, account_id, &uid, occurrence)?
                    .filter(|stored| !stored.deleted)
                    .map(|stored| stored.event.id)
                    .ok_or_else(|| CoreError::Other("this message has no event to add".into()))?;
                tx.commit()?;
                Ok((event_id, added))
            })
            .await?;
        if !added.is_empty() {
            self.nudge_cal(Some(account_id)).await;
            self.put_added_in_outlook(account_id, &added).await?;
            self.bus.emit(CoreEvent::RemindersChanged);
        }
        self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        Ok(event_id)
    }

    /// Put the events just added in the calendar of a Microsoft account
    /// without a calendar connection, as one made there is (see
    /// [`Core::create_event_with_details`]).
    async fn put_added_in_outlook(&self, account_id: i64, added: &[i64]) -> Result<()> {
        let microsoft = self
            .db
            .read(move |conn| repo::accounts::get(conn, account_id))
            .await?
            .is_some_and(|account| account.provider == Provider::Microsoft);
        if !microsoft
            || self
                .calendar_db
                .read(move |conn| repo::caldav::account_has_connections(conn, account_id))
                .await?
        {
            return Ok(());
        }
        for event_id in added.iter().copied() {
            let takes = self
                .calendar_db
                .read(move |conn| repo::calendar::sync_row_for(conn, event_id))
                .await?
                .is_some_and(|row| crate::graphcal::takes(&row));
            if takes && let Err(e) = self.push_event_to_graph(account_id, event_id).await {
                tracing::warn!(error = %e, "graph: could not sync event to Outlook calendar");
            }
        }
        Ok(())
    }

    /// Answer the invitation a message carries, or with `occurrence` one
    /// occurrence of it, adding it to the calendar first when it isn't
    /// there. The organizer hears of it (see [`Core::rsvp_event`]).
    pub async fn answer_invitation(
        &self,
        message_id: i64,
        response: &str,
        occurrence: Option<i64>,
    ) -> Result<CalendarEvent> {
        let event_id = self.take_invitation(message_id, false, false).await?;
        let args = RsvpEventArgs {
            event_id,
            response: response.to_owned(),
            comment: None,
            notify: true,
            occurrence,
        };
        self.answer_event(args, Some(message_id)).await
    }

    /// The card above a message that carries a calendar, or None for a
    /// message without one.
    pub async fn invitation_card(&self, message_id: i64) -> Result<Option<InvitationCard>> {
        if self.mail_links_are_stale() {
            return Ok(None);
        }
        let (calendar_entry, recorded_uid) = self
            .calendar_db
            .read(move |conn| {
                let entry = repo::calendar::message_calendar_entry(conn, message_id)?;
                let uid = match entry {
                    Some(_) => None,
                    None => repo::calendar::message_meeting(conn, message_id)?,
                };
                Ok((entry, uid))
            })
            .await?;
        let (cal_account_id, shown) = match calendar_entry {
            Some((account_id, text)) => (Some(account_id), Shown::of_calendar(text)),
            None => (None, None),
        };
        let Some(uid) = shown
            .as_ref()
            .map(|shown| shown.uid.clone())
            .or(recorded_uid)
        else {
            return Ok(None);
        };
        let mail = self
            .db
            .read(move |conn| {
                let Some(row) = repo::messages::get_row(conn, message_id)? else {
                    return Ok(None);
                };
                let own = repo::sender_identities::own_addresses(conn, row.account_id)?;
                let kept_out =
                    repo::messages::kept_from_calendar(conn, &[message_id])?.contains(&message_id);
                let sender = repo::messages::senders(conn, &[message_id])?
                    .remove(&message_id)
                    .unwrap_or_default();
                let config = repo::accounts::get_config(conn, row.account_id)?;
                Ok(Some((row.account_id, own, kept_out, sender, config)))
            })
            .await?;
        let Some((account_id, mut own, kept_out, (from, confirmed), config)) = mail else {
            return Ok(None);
        };
        if cal_account_id.is_some_and(|owner| owner != account_id) {
            return Ok(None);
        }
        let alone = config.as_ref().is_none_or(|config| config.answers_alone());
        let lookup = uid.clone();
        let occurrence = shown.as_ref().and_then(|shown| shown.named);
        let unconfirmed_text = shown
            .as_ref()
            .and_then(|shown| shown.calendar.clone())
            .filter(|_| !confirmed);
        let (stored, held_by, scheduling, own, same_meeting, awaits_trust) = self
            .calendar_db
            .read(move |conn| {
                for calendar in repo::caldav::list_calendars(conn, Some(account_id))? {
                    if let (_, Some(scheduling)) = calendar_in(conn, Some(calendar.id))? {
                        event_edit::add_owner(&mut own, &calendar, &scheduling);
                    }
                }
                let mut stored =
                    repo::calendar::version_about(conn, account_id, &lookup, occurrence)?
                        .filter(|stored| !stored.deleted);
                if let Some(stored) = &mut stored {
                    let event = std::slice::from_mut(&mut stored.event);
                    repo::jmap_calendars::mark_private(conn, event)?;
                }
                let held_in = stored.as_ref().and_then(|stored| stored.event.calendar_id);
                let (held_by, scheduling) = calendar_in(conn, held_in)?;
                let same_meeting = repo::calendar::meeting_rows(conn, account_id, &lookup)?;
                let awaits_trust = match unconfirmed_text {
                    Some(text) => {
                        repo::calendar::awaits_trust(conn, account_id, &text, &from, &own)?
                    }
                    None => false,
                };
                Ok((stored, held_by, scheduling, own, same_meeting, awaits_trust))
            })
            .await?;
        let Some(mut shown) = shown.or_else(|| Some(Shown::of_event(uid, stored.as_ref()?))) else {
            return Ok(None);
        };
        // An answer, or a request for the latest version, may leave out the
        // event's details (RFC 5546 sections 3.2.3 and 3.2.6); the calendar
        // has them.
        if let Some(stored) = &stored {
            let event = &stored.event;
            if shown.starts_at == 0 {
                shown.starts_at = event.starts_at;
                shown.ends_at = event.ends_at;
                shown.all_day = event.all_day;
            }
            shown.title = shown.title.or_else(|| event.summary.clone());
            shown.location = shown.location.or_else(|| event.location.clone());
        }
        let kind = shown.kind;

        let invited = shown
            .attendees
            .iter()
            .find(|attendee| own.contains(&attendee.email));
        let owner =
            config
                .filter(|config| config.is_shared_mailbox())
                .map(|config| match invited {
                    Some(owner) => Address {
                        name: owner.name.clone(),
                        email: owner.email.clone(),
                    },
                    None => Address {
                        name: None,
                        email: config.email,
                    },
                });
        let invited_as = invited.map(|attendee| attendee.email.clone());
        let organized = shown
            .organizer
            .as_ref()
            .is_some_and(|organizer| own.contains(&organizer.email));
        // A version is out of date once the calendar has a later one: a
        // higher SEQUENCE, or the same one written later (RFC 5546 section
        // 2.1.5). An answer is, once the calendar heard a later one.
        let out_of_date = match (&stored, kind) {
            (Some(stored), InvitationKind::Reply) => {
                let answered = shown.attendees.first().and_then(|answer| {
                    stored
                        .event
                        .attendees
                        .iter()
                        .find(|attendee| attendee.email.eq_ignore_ascii_case(&answer.email))
                        .and_then(|attendee| attendee.answered_at)
                });
                matches!((answered, shown.dtstamp), (Some(newest), Some(this)) if newest > this)
            }
            (Some(stored), _) => {
                stored.sequence > shown.sequence
                    || (stored.sequence == shown.sequence
                        && matches!((stored.dtstamp, shown.dtstamp), (Some(newest), Some(this)) if newest > this))
            }
            (None, _) => false,
        };
        // An occurrence answered on its own has its own answer, on its own
        // VEVENT; otherwise the event's answer holds for it.
        let occurrence_answer = shown.recurrence_id.and_then(|original| {
            let raw = stored.as_ref()?.ical_raw.as_deref()?;
            let mine = invited_as.as_deref()?;
            calendar::parse_ics(raw)
                .into_iter()
                .find(|event| {
                    event
                        .recurrence_id_ms
                        .is_some_and(|id| (id - original).abs() < 60_000)
                })?
                .attendees
                .into_iter()
                .find(|attendee| attendee.email.eq_ignore_ascii_case(mine))?
                .partstat
                .filter(|answer| answer != "NEEDS-ACTION")
        });
        let my_answer = occurrence_answer.or_else(|| {
            stored
                .as_ref()
                .and_then(|stored| {
                    stored.event.rsvp_status.clone().or_else(|| {
                        let mine = invited_as.as_deref()?;
                        stored
                            .event
                            .attendees
                            .iter()
                            .find(|attendee| attendee.email.eq_ignore_ascii_case(mine))
                            .and_then(|attendee| attendee.partstat.clone())
                    })
                })
                .filter(|answer| answer != "NEEDS-ACTION")
        });
        let cancelled = kind == InvitationKind::Cancel
            || shown.cancelled
            || stored
                .as_ref()
                .is_some_and(|stored| stored.event.status.as_deref() == Some("CANCELLED"));
        // A change from the event's organizer whose sender wasn't confirmed,
        // which anyone who knows the event could have sent: the calendar
        // keeps its own version until the user trusts it.
        let unconfirmed = awaits_trust && !kept_out && !organized;
        // A repeating event whose first occurrence is over shows its next,
        // as that occurrence's own VEVENT has it when it was changed on its
        // own.
        let next = shown.next_occurrence(now_ms());
        if let Some(vevent) = next.and_then(|next| shown.changed_occurrence(next.original)) {
            shown.title = vevent.summary;
            shown.location = vevent.location;
            shown.join_url = vevent.join_url;
        }
        let (starts_at, ends_at) = next.map_or((shown.starts_at, shown.ends_at), |next| {
            (next.start, shown.ends_at.map(|_| next.end))
        });
        let conflicts = match kind {
            InvitationKind::Request | InvitationKind::Publish
                if !cancelled && !organized && !kept_out && starts_at != 0 =>
            {
                let end = ends_at
                    .filter(|end| *end > starts_at)
                    .unwrap_or(starts_at + DEFAULT_DURATION_MS);
                self.conflicts(account_id, starts_at, end, shown.all_day, &same_meeting)
                    .await?
            }
            _ => Vec::new(),
        };
        let answer = match kind {
            InvitationKind::Reply => shown.attendees.first().cloned(),
            _ => None,
        };
        Ok(Some(InvitationCard {
            kind,
            starts_at,
            ends_at,
            all_day: shown.all_day,
            repeats: shown.rrule.is_some()
                || shown.recurrence_id.is_some()
                || stored
                    .as_ref()
                    .is_some_and(|stored| stored.event.rrule.is_some()),
            occurrence: shown.recurrence_id.is_some(),
            recurrence_id: shown.recurrence_id,
            event_id: stored.as_ref().map(|stored| stored.event.id),
            title: shown.title,
            location: shown.location,
            join_url: shown.join_url,
            organizer: shown.organizer,
            attendees: shown.attendees,
            my_answer,
            invited_as,
            organized,
            owner,
            answerable: match &stored {
                Some(stored) => event_edit::answerable(
                    &stored.event,
                    held_by.as_ref(),
                    scheduling.as_ref(),
                    alone,
                ),
                None => alone,
            },
            removable: stored
                .as_ref()
                .is_none_or(|stored| event_edit::may_remove(&stored.event, held_by.as_ref())),
            out_of_date,
            unconfirmed,
            cancelled,
            answer,
            kept_out,
            conflicts,
            more_events: shown.more_events,
        }))
    }

    /// The titles of the other events between `start` and `end` that keep
    /// whoever is invited busy: not cancelled or declined, nor one that takes
    /// no time of theirs, and all-day only when the event is. An invitation in
    /// `account_id`, a JMAP shared mailbox, is to its owner, whose events are
    /// those there, and one they keep private has no title. Any other
    /// invitation is to the user, whose events are in all accounts but those,
    /// and not in the calendars that others share with them.
    async fn conflicts(
        &self,
        account_id: i64,
        start: i64,
        end: i64,
        all_day: bool,
        same_meeting: &[i64],
    ) -> Result<Vec<String>> {
        let others: HashSet<i64> = self
            .db
            .read(|conn| repo::accounts::list_configs(conn))
            .await?
            .into_iter()
            .filter(|config| config.jmap_shared_mailbox())
            .map(|config| config.id)
            .collect();
        let invited = |other: &CalendarEvent| {
            other.owner.is_none()
                && if others.contains(&account_id) {
                    other.account_id == account_id
                } else {
                    !others.contains(&other.account_id)
                }
        };
        let mut titles: Vec<String> = Vec::new();
        for other in self.list_events(start, end).await? {
            let busy = invited(&other)
                && other.status.as_deref() != Some("CANCELLED")
                && other.rsvp_status.as_deref() != Some("DECLINED")
                && other.all_day == all_day
                && other.starts_at < end
                && other.ends_at.unwrap_or(other.starts_at) > start;
            let title = if other.private {
                Some(String::new())
            } else {
                other.summary.filter(|title| !title.trim().is_empty())
            };
            if busy
                && !same_meeting.contains(&other.id)
                && let Some(title) = title
                && !titles.contains(&title)
                && !self.takes_no_time(other.id, other.recurrence_id).await?
            {
                titles.push(title);
            }
        }
        titles.truncate(MAX_CONFLICTS);
        Ok(titles)
    }

    /// Whether the copy of the event, or of its occurrence `occurrence`, says
    /// that whoever has it is free meanwhile.
    async fn takes_no_time(&self, event_id: i64, occurrence: Option<i64>) -> Result<bool> {
        let raw = self
            .calendar_db
            .read(move |conn| repo::calendar::ical_raw(conn, event_id))
            .await?;
        let vevents = raw.as_deref().map(calendar::parse_ics).unwrap_or_default();
        let changed = occurrence
            .and_then(|original| vevents.iter().find(|vevent| vevent.is_occurrence(original)));
        let series = || {
            vevents
                .iter()
                .find(|vevent| vevent.recurrence_id_ms.is_none())
        };
        Ok(changed
            .or_else(series)
            .or(vevents.first())
            .is_some_and(|vevent| vevent.transparent))
    }
}
