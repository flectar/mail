//! Calendar domain state and its projection into Slint models.

pub(crate) use crate::calendar_editor::EventTimeError;
use crate::calendar_editor::editor_timestamp;
#[cfg(test)]
use crate::calendar_editor::new_event_times;
use crate::{
    AppWindow, CalendarAgendaFilterRow, CalendarAgendaRow, CalendarBar, CalendarDay,
    CalendarEditorCalendars, CalendarEditorForm, CalendarEditorTarget, CalendarEventRow,
    CalendarSourceRow, CalendarTimedBlock, CalendarWeekDay, I18n,
    avatar_tone::avatar_tone,
    calendar_colors,
    calendar_layout::{self, EventSpan},
    date_format::{self, DateFormats, DateStyle},
    mail_render_projection::avatar_initials,
};
use chrono::{
    Datelike, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone,
    Timelike, Utc, Weekday,
};
use flectar_mail_core::models::{
    Account, Address, Calendar, CalendarConnection, CalendarConnectionKind, CalendarEvent,
    CalendarOwner, EventAttendee,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
};

#[derive(Clone)]
pub(crate) struct LocalCalendarEvent {
    pub(crate) id: i32,
    pub(crate) title: String,
    pub(crate) date: NaiveDate,
    pub(crate) occurrence_start: i64,
    /// The end its calendar gives it: none for an event that takes no time,
    /// or for an all-day one, its day.
    pub(crate) given_end: Option<i64>,
    pub(crate) end: NaiveDateTime,
    pub(crate) start_minutes: i32,
    /// The color it shows in while it is in no calendar known here.
    pub(crate) color: slint::Color,
    pub(crate) all_day: bool,
    pub(crate) account_id: i64,
    pub(crate) calendar_id: Option<i64>,
    pub(crate) location: String,
    pub(crate) organizer: String,
    pub(crate) description: String,
    pub(crate) attendees: Vec<EventAttendee>,
    pub(crate) attendee_addresses: Vec<Address>,
    pub(crate) join_url: String,
    /// The event's web page, when it has one.
    pub(crate) url: String,
    pub(crate) rsvp_status: String,
    pub(crate) recurrence: String,
    pub(crate) status: String,
    pub(crate) is_local: bool,
    pub(crate) editable: bool,
    pub(crate) deletable: bool,
    /// An invitation the user may answer.
    pub(crate) answerable: bool,
    /// One that someone else cancelled, which the user may take out of its
    /// calendar.
    pub(crate) removable: bool,
    /// Someone else's, of which only its time shows.
    pub(crate) private: bool,
    /// For one occurrence of a repeating event, its RECURRENCE-ID.
    pub(crate) recurrence_id: Option<i64>,
}

impl LocalCalendarEvent {
    /// The editor shows the actual end, not the fallback used to draw an
    /// event without one. All-day end dates are inclusive here; storage uses
    /// the following midnight UTC (RFC 5545).
    pub(crate) fn editor_end(&self) -> NaiveDateTime {
        let start = self.date.and_time(
            NaiveTime::from_num_seconds_from_midnight_opt(
                self.start_minutes.clamp(0, 1439) as u32 * 60,
                0,
            )
            .unwrap_or(NaiveTime::MIN),
        );
        let Some(end) = self.given_end else {
            return start;
        };
        if self.all_day {
            Utc.timestamp_millis_opt(end)
                .single()
                .and_then(|end| end.date_naive().pred_opt())
                .map(|date| date.and_time(NaiveTime::MIN))
                .unwrap_or(start)
        } else {
            Local
                .timestamp_millis_opt(end)
                .single()
                .map(|end| end.naive_local())
                .unwrap_or(start)
        }
    }

    /// Move an untouched end with the start, preserving the current length
    /// (and hidden seconds). An explicitly edited end is independent.
    pub(crate) fn edited_times(
        &self,
        opened: &LocalCalendarEvent,
        start: NaiveDateTime,
        end: NaiveDateTime,
        end_edited: bool,
    ) -> Result<(i64, Option<i64>), EventTimeError> {
        let minutes = start.hour() as i32 * 60 + start.minute() as i32;
        let moved =
            start.date() != opened.date || (!opened.all_day && minutes != opened.start_minutes);
        let starts_at = if !moved {
            self.occurrence_start
        } else {
            editor_timestamp(start, self.all_day, false)?
        };
        let opened_end = opened.editor_end();
        let end_changed = end.date() != opened_end.date()
            || (!opened.all_day
                && (end.hour(), end.minute()) != (opened_end.hour(), opened_end.minute()));
        let ends_at = if !end_edited {
            self.given_end
                .map(|end| end - self.occurrence_start + starts_at)
        } else if end_changed {
            Some(editor_timestamp(end, self.all_day, true)?)
        } else {
            self.given_end
        };
        if ends_at.is_some_and(|end| end <= starts_at) {
            return Err(EventTimeError::EndBeforeStart);
        }
        Ok((starts_at, ends_at))
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.status.eq_ignore_ascii_case("cancelled")
    }

    /// Its time as the day grids place it: local time, or for an all-day
    /// event its dates.
    pub(crate) fn span(&self) -> EventSpan {
        let start = self.date.and_time(
            NaiveTime::from_num_seconds_from_midnight_opt(
                self.start_minutes.clamp(0, 24 * 60 - 1) as u32 * 60,
                0,
            )
            .unwrap_or(NaiveTime::MIN),
        );
        EventSpan {
            start,
            end: self.end,
            all_day: self.all_day,
        }
    }
}

#[derive(Clone)]
pub(crate) struct LocalCalendarAccount {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) email: String,
    pub(crate) provider: String,
    /// A shared mailbox, whose calendars are someone else's.
    pub(crate) shared: bool,
}

#[derive(Clone)]
pub(crate) struct LocalCalendarSource {
    pub(crate) id: i64,
    pub(crate) account_id: i64,
    /// The service the calendar syncs with, named like account providers:
    /// a CalDAV calendar of a Gmail account is "generic", not "gmail".
    pub(crate) provider: &'static str,
    pub(crate) name: String,
    pub(crate) color: String,
    /// The user chose the color here, and the calendar's server doesn't have
    /// it.
    pub(crate) color_here: bool,
    pub(crate) read_only: bool,
    pub(crate) enabled: bool,
    pub(crate) is_default: bool,
    pub(crate) last_synced_at: Option<i64>,
    /// The calendar server connection it syncs through.
    pub(crate) connection_id: i64,
    /// Whose it is, where someone shares it with the user whose mailbox
    /// isn't open here.
    pub(crate) owner: Option<CalendarOwner>,
    /// Someone else's, where the user may add only events without guests.
    pub(crate) plain_events_only: bool,
    /// A CalDAV server says it is someone else's.
    pub(crate) shared_in: bool,
    /// Someone else's, whichever service says so: the sidebar lists it under
    /// "Other calendars", apart from the account's own.
    pub(crate) others: bool,
}

/// What the filter calls the events that are in no calendar of a server.
pub(crate) const ON_THIS_DEVICE: i64 = -1;

pub(crate) struct LocalCalendarState {
    pub(crate) selected_date: NaiveDate,
    pub(crate) visible_month: NaiveDate,
    pub(crate) view_mode: String,
    pub(crate) events: Vec<LocalCalendarEvent>,
    pub(crate) accounts: Vec<LocalCalendarAccount>,
    pub(crate) sources: Vec<LocalCalendarSource>,
    pub(crate) source_rows: Rc<crate::retained_model::RetainedModel<CalendarSourceRow>>,
    pub(crate) sidebar_rows: Rc<crate::retained_model::RetainedModel<CalendarSourceRow>>,
    pub(crate) agenda_rows: Rc<crate::retained_model::RetainedModel<CalendarAgendaRow>>,
    pub(crate) agenda_filters: Rc<crate::retained_model::RetainedModel<CalendarAgendaFilterRow>>,
    /// The calendars the filter hides in every view. They sync and remind as
    /// before, and `enabled` of their sources stays.
    pub(crate) agenda_hidden: HashSet<i64>,
    /// An event whose details open once the calendar has loaded, as asked
    /// from the card above an invitation (src/invitation.rs).
    pub(crate) reveal: Option<i64>,
    /// A new event the editor opens with once the calendar has loaded, as
    /// "Create event…" in a message's menu asks (src/event_from_message.rs).
    pub(crate) prefill: Option<EventPrefill>,
}

/// What the editor opens a new event with, such as one made from a message.
#[derive(Default)]
pub(crate) struct EventPrefill {
    /// The calendar to pick, rather than the one a new event usually goes to.
    pub(crate) place: Option<EventPlace>,
    pub(crate) title: String,
    pub(crate) location: String,
    /// The usual hour on the day selected without any.
    pub(crate) times: Option<crate::calendar_editor::EditorFields>,
    /// The people to invite, as the attendees field shows them.
    pub(crate) attendees: String,
    pub(crate) notes: String,
    /// Its categories and its formatted description.
    pub(crate) details: flectar_mail_core::calendar::editor::EventEditorDetails,
    /// The reminders in minutes, or the usual ones without any.
    pub(crate) reminders: Option<Vec<i64>>,
    /// The message's `mid:` address, which the event keeps.
    pub(crate) link: Option<String>,
}

/// Where a new event is to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventPlace {
    /// The account's default calendar, or else its first.
    Account(i64),
    Calendar(i64),
    ThisDevice,
}

impl LocalCalendarState {
    /// Take over which calendars the filter hides. What is known stays if
    /// that couldn't be read, so that nothing hidden shows by accident.
    pub(crate) fn keep_hidden(&mut self, read: Option<HashSet<i64>>) {
        if let Some(hidden) = read {
            self.agenda_hidden = hidden;
        }
    }

    pub(crate) fn new(today: NaiveDate) -> Self {
        Self {
            selected_date: today,
            visible_month: first_of_month(today),
            view_mode: "week".to_owned(),
            events: Vec::new(),
            accounts: Vec::new(),
            sources: Vec::new(),
            source_rows: Rc::default(),
            sidebar_rows: Rc::default(),
            agenda_rows: Rc::default(),
            agenda_filters: Rc::default(),
            agenda_hidden: HashSet::new(),
            reveal: None,
            prefill: None,
        }
    }

    /// Whether the account is a shared mailbox, whose calendars are someone
    /// else's.
    fn is_someone_elses(&self, account_id: i64) -> bool {
        self.accounts
            .iter()
            .any(|account| account.id == account_id && account.shared)
    }

    /// Whether the event is in someone else's calendar: of a shared mailbox,
    /// rather than known from its mail alone, or one someone shares with the
    /// user.
    pub(crate) fn in_someone_elses_calendar(&self, event: &LocalCalendarEvent) -> bool {
        event.calendar_id.is_some_and(|calendar_id| {
            self.is_someone_elses(event.account_id)
                || self
                    .sources
                    .iter()
                    .any(|source| source.id == calendar_id && source.owner.is_some())
        })
    }

    /// Whom a calendar is named with, to tell it from others of its name:
    /// its owner where someone shares it with the user, else its account.
    fn whose(&self, source: &LocalCalendarSource) -> String {
        self.sharer(source).unwrap_or_else(|| {
            self.accounts
                .iter()
                .find(|account| account.id == source.account_id)
                .map(|account| account.email.clone())
                .unwrap_or_default()
        })
    }

    /// Who shares the calendar with the user, if it is someone else's: their
    /// name, with their address when others here have the same one.
    fn sharer(&self, source: &LocalCalendarSource) -> Option<String> {
        let owner = source.owner.as_ref()?;
        let namesakes = self
            .sources
            .iter()
            .filter_map(|other| other.owner.as_ref())
            .any(|other| other.name == owner.name && other.address != owner.address);
        Some(match &owner.address {
            Some(address) if namesakes => format!("{} · {address}", owner.name),
            _ => owner.name.clone(),
        })
    }

    /// Recheck the selected event after confirmation. Only an empty
    /// recurrence id means the whole event, even if a sync changed the series.
    pub(crate) fn deletion_target(
        &self,
        id: i32,
        recurrence_id: &str,
    ) -> Option<(&LocalCalendarEvent, Option<i64>)> {
        let occurrence = if recurrence_id.is_empty() {
            None
        } else {
            Some(recurrence_id.parse().ok()?)
        };
        let event = self.events.iter().find(|event| {
            event.id == id
                && match occurrence {
                    Some(original) => event.deletable && event.recurrence_id == Some(original),
                    None => event.deletable || event.removable,
                }
        })?;
        Some((event, occurrence))
    }

    /// Take the events read in the background for `month` and `date`, unless
    /// the calendar has moved on since and read its own.
    pub(crate) fn take_events(
        &mut self,
        month: NaiveDate,
        date: NaiveDate,
        events: Vec<LocalCalendarEvent>,
    ) {
        if self.visible_month == month && self.selected_date == date {
            self.events = events;
        }
    }

    pub(crate) fn navigate(&mut self, scope: &str, direction: i32) {
        if scope == "month" || matches!(self.view_mode.as_str(), "month" | "agenda") {
            self.visible_month = shift_month(self.visible_month, direction);
            if matches!(self.view_mode.as_str(), "month" | "agenda") {
                self.selected_date = self.visible_month;
            }
        } else {
            let days = if self.view_mode == "day" { 1 } else { 7 };
            self.selected_date += ChronoDuration::days(i64::from(direction) * days);
            self.visible_month = first_of_month(self.selected_date);
        }
    }

    pub(crate) fn set_view(&mut self, view: &str) {
        self.view_mode = match view {
            "day" => "day",
            "month" => "month",
            "agenda" => "agenda",
            _ => "week",
        }
        .to_owned();
        if matches!(self.view_mode.as_str(), "day" | "week") {
            self.visible_month = first_of_month(self.selected_date);
        } else if first_of_month(self.selected_date) != self.visible_month {
            self.selected_date = self.visible_month;
        }
    }
}

pub(crate) fn calendar_accounts(accounts: &[Account]) -> Vec<LocalCalendarAccount> {
    accounts
        .iter()
        .map(|account| LocalCalendarAccount {
            id: account.id,
            name: account.label().to_owned(),
            email: account.email.clone(),
            provider: account.provider.as_str().to_owned(),
            shared: account.shared,
        })
        .collect()
}

/// The calendars of the accounts, then the subscriptions, which belong to
/// none.
pub(crate) fn calendar_sources(mut calendars: Vec<Calendar>) -> Vec<LocalCalendarSource> {
    calendars.sort_by_key(|calendar| calendar.kind == CalendarConnectionKind::Subscription);
    calendars
        .into_iter()
        .map(|calendar| LocalCalendarSource {
            connection_id: calendar.connection_id,
            owner: calendar.owner,
            plain_events_only: calendar.plain_events_only,
            shared_in: calendar.shared_in && calendar.kind == CalendarConnectionKind::Generic,
            others: calendar.shared_in,
            id: calendar.id,
            account_id: calendar.account_id,
            provider: match calendar.kind {
                CalendarConnectionKind::Google => "gmail",
                CalendarConnectionKind::Microsoft => "microsoft",
                CalendarConnectionKind::Generic => "generic",
                CalendarConnectionKind::Jmap => "jmap",
                CalendarConnectionKind::Exchange => "exchange",
                CalendarConnectionKind::Subscription => "subscription",
            },
            name: calendar.display_name.unwrap_or_default(),
            color: calendar.color.unwrap_or_default(),
            color_here: calendar.color_here,
            read_only: calendar.read_only,
            enabled: calendar.enabled,
            is_default: calendar.is_default,
            last_synced_at: calendar.last_synced_at,
        })
        .collect()
}

/// The calendars in the order of the sidebar's rows, each with the key of the
/// collapsible list it is in. An account has two, the user's own calendars
/// first, when it has both those and someone else's, and none otherwise.
/// Calendars with an `owner` are in neither, under that person's heading.
fn sidebar_sources(state: &LocalCalendarState) -> Vec<(&LocalCalendarSource, Option<String>)> {
    let mut rows = Vec::with_capacity(state.sources.len());
    for account in state
        .sources
        .chunk_by(|one, next| one.account_id == next.account_id)
    {
        let listed = |others| {
            let mut unheaded = account.iter().filter(|source| source.owner.is_none());
            unheaded.any(|source| source.others == others)
        };
        let lists = listed(false) && listed(true);
        let mut account: Vec<_> = account.iter().collect();
        if lists {
            account.sort_by_key(|source| (source.owner.is_some(), source.others));
        }
        rows.extend(account.into_iter().map(|source| {
            let key = (lists && source.owner.is_none()).then(|| {
                let list = if source.others { "other" } else { "mine" };
                format!("calendars-{list}:{}", source.account_id)
            });
            (source, key)
        }));
    }
    rows
}

/// Snapshot the editor's destinations so a background refresh cannot change
/// what its selected index means. A new event may go to any enabled calendar
/// it can write to, or stay on this device, and starts in a default calendar
/// of the user's own: those of others, such as a shared mailbox, come after
/// theirs, and after this device when they have none. An event edited stays
/// where it is: in its calendar, or, saved with an account but no calendar, in
/// the calendar an edit sends it to.
/// `paused` are the connections whose sync is off in Settings.
pub(crate) fn editor_targets(
    state: &LocalCalendarState,
    editing: Option<&LocalCalendarEvent>,
    paused: &HashSet<i64>,
    calendar_label: &str,
    local_label: &str,
) -> Vec<CalendarEditorTarget> {
    let target = |source: &LocalCalendarSource| {
        let name = if source.name.is_empty() {
            calendar_label
        } else {
            &source.name
        };
        let whose = state.whose(source);
        // A server sends no invitations for someone without an address.
        let sends = source
            .owner
            .as_ref()
            .is_some_and(|owner| owner.address.is_some());
        CalendarEditorTarget {
            calendar_id: source.id.to_string().into(),
            account_id: source.account_id.to_string().into(),
            shared: source.owner.is_some(),
            organizer: if sends { whose.as_str() } else { "" }.into(),
            label: if whose.is_empty() {
                name.to_owned()
            } else {
                format!("{name} · {whose}")
            }
            .into(),
            local: false,
            paused: paused.contains(&source.connection_id),
            provider: source.provider.into(),
            plain_events_only: source.plain_events_only,
        }
    };
    let local = || CalendarEditorTarget {
        calendar_id: "".into(),
        // Account zero is deliberately local: a real account without a
        // calendar id would route to that account's server default.
        account_id: "0".into(),
        shared: false,
        organizer: "".into(),
        label: local_label.into(),
        local: true,
        paused: false,
        provider: "".into(),
        plain_events_only: false,
    };
    if let Some(event) = editing {
        let calendar = match event.calendar_id {
            Some(id) => state.sources.iter().find(|source| source.id == id),
            None if event.account_id != 0 => push_destination(state, paused, event.account_id),
            None => None,
        };
        return vec![calendar.map_or_else(local, target)];
    }
    let mut sources = state
        .sources
        .iter()
        .filter(|source| source.enabled && !source.read_only)
        .collect::<Vec<_>>();
    let someone_elses = |source: &LocalCalendarSource| {
        state.is_someone_elses(source.account_id) || !may_choose(state, source)
    };
    sources.sort_by_key(|source| (someone_elses(source), !source.is_default));
    let none_of_their_own = sources.first().is_none_or(|source| someone_elses(source));
    let mut targets = sources.into_iter().map(target).collect::<Vec<_>>();
    let at = if none_of_their_own { 0 } else { targets.len() };
    targets.insert(at, local());
    targets
}

/// The addresses of the accounts whose calendars here are all read-only, in
/// the order of the accounts and each once: a new event can go to none of
/// them. Calendars whose sync is off in the calendar view count as none, and
/// so do other people's.
pub(crate) fn read_only_accounts(state: &LocalCalendarState) -> Vec<String> {
    let mut addresses: Vec<String> = Vec::new();
    for account in &state.accounts {
        let mut enabled = state
            .sources
            .iter()
            .filter(|source| {
                source.account_id == account.id && source.enabled && source.owner.is_none()
            })
            .peekable();
        if enabled.peek().is_some()
            && enabled.all(|source| source.read_only)
            && !addresses
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&account.email))
        {
            addresses.push(account.email.clone());
        }
    }
    addresses
}

/// The accounts the editor says a new event can't go to, as their calendars
/// are all read-only: only when this device's calendar is all it offers, so
/// that it doesn't speak up when the user chooses this device over a
/// calendar they could use.
pub(crate) fn read_only_hint(
    state: &LocalCalendarState,
    targets: &[CalendarEditorTarget],
) -> Vec<String> {
    if targets.iter().any(|target| !target.local) {
        return Vec::new();
    }
    read_only_accounts(state)
}

/// Whether an event may go to the calendar without the user choosing it: the
/// account's default calendar, or another of the user's own. The core gives an
/// account whose calendars are all someone else's no default.
fn may_choose(state: &LocalCalendarState, source: &LocalCalendarSource) -> bool {
    source.is_default
        || (!source.shared_in
            && source.owner.is_none()
            && state
                .sources
                .iter()
                .any(|other| other.account_id == source.account_id && other.is_default))
}

/// Where an edit sends an event that has an account but no calendar: the
/// account's default calendar, as the core picks it
/// (`repo::caldav::default_calendar`, which `caldav::route::destination`
/// falls back to).
fn push_destination<'a>(
    state: &'a LocalCalendarState,
    paused: &HashSet<i64>,
    account_id: i64,
) -> Option<&'a LocalCalendarSource> {
    state
        .sources
        .iter()
        .filter(|source| source.account_id == account_id && source.enabled && !source.read_only)
        .filter(|source| may_choose(state, source))
        .min_by_key(|source| {
            (
                !source.is_default,
                paused.contains(&source.connection_id),
                source.id,
            )
        })
}

/// What the calendar of the events that only this device has is called.
fn local_calendar_label(app: &AppWindow) -> SharedString {
    app.global::<I18n>().invoke_ui_message_calendar(
        "Local calendar".into(),
        "".into(),
        "".into(),
        "".into(),
    )
}

/// Shows the editor's destinations. `connections` are the calendar servers
/// as Settings lists them now, so a sync just paused there shows at once.
pub(crate) fn apply_editor_targets(
    app: &AppWindow,
    state: &LocalCalendarState,
    editing: Option<&LocalCalendarEvent>,
    connections: &[CalendarConnection],
) {
    let words = app.global::<I18n>();
    let calendar_label =
        words.invoke_ui_message_calendar("Calendar".into(), "".into(), "".into(), "".into());
    let local_label = local_calendar_label(app);
    let paused = paused_connections(state, connections);
    let targets = editor_targets(state, editing, &paused, &calendar_label, &local_label);
    let microsoft = targets
        .first()
        .is_some_and(|target| target.provider == "microsoft");
    let labels = targets
        .iter()
        .map(|target| target.label.clone())
        .collect::<Vec<_>>();
    let hint = if editing.is_none() {
        read_only_hint(state, &targets)
    } else {
        Vec::new()
    };
    let hint = hint.into_iter().map(SharedString::from).collect::<Vec<_>>();
    let editor = app.global::<CalendarEditorCalendars>();
    editor.set_targets(ModelRc::new(VecModel::from(targets)));
    editor.set_labels(ModelRc::new(VecModel::from(labels)));
    editor.set_read_only_accounts(ModelRc::new(VecModel::from(hint)));
    editor.set_current_index(0);
    app.global::<CalendarEditorForm>().set_microsoft(microsoft);
    app.global::<CalendarEditorForm>()
        .set_most_reminders(if microsoft { 1 } else { 5 });
}

/// Those of the calendars' connections whose sync is off, as `connections`,
/// which Settings lists, say. What others share with an account pauses with
/// its own calendars on their server, which Settings lists it with.
fn paused_connections(
    state: &LocalCalendarState,
    connections: &[CalendarConnection],
) -> HashSet<i64> {
    let syncs = |source: &LocalCalendarSource, connection: &CalendarConnection| {
        if source.owner.is_some() {
            connection.kind == CalendarConnectionKind::Jmap
                && connection.account_id == source.account_id
        } else {
            connection.id == source.connection_id
        }
    };
    state
        .sources
        .iter()
        .filter(|source| {
            connections
                .iter()
                .any(|connection| !connection.enabled && syncs(source, connection))
        })
        .map(|source| source.connection_id)
        .collect()
}

/// The editor's destination for `place`. Default calendars come first, so an
/// account's is its default one when it has one, and never one someone shares
/// with it. None for a calendar that takes no new events.
fn target_at(targets: &[CalendarEditorTarget], place: EventPlace) -> Option<usize> {
    targets.iter().position(|target| match place {
        EventPlace::Account(id) => {
            !target.local && !target.shared && target.account_id.as_str() == id.to_string()
        }
        EventPlace::Calendar(id) => !target.local && target.calendar_id.as_str() == id.to_string(),
        EventPlace::ThisDevice => target.local,
    })
}

/// Pick the calendar a new event is to go to in the editor, if it is there.
pub(crate) fn choose_editor_place(app: &AppWindow, place: EventPlace) {
    use slint::Model;
    let editor = app.global::<CalendarEditorCalendars>();
    let targets = editor.get_targets().iter().collect::<Vec<_>>();
    let Some(at) = target_at(&targets, place) else {
        return;
    };
    let Ok(index) = i32::try_from(at) else {
        return;
    };
    editor.set_current_index(index);
    let microsoft = targets[at].provider == "microsoft";
    let form = app.global::<CalendarEditorForm>();
    form.set_microsoft(microsoft);
    form.set_most_reminders(if microsoft { 1 } else { 5 });
}

/// An event's title in one short line, for the question that names it. The
/// question of a system look is one text, which can't cut a line itself.
pub(crate) fn short_title(title: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation as _;
    const MOST: usize = 40;
    let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.graphemes(true).count() <= MOST {
        return line;
    }
    let start: String = line.graphemes(true).take(MOST - 1).collect();
    format!("{}…", start.trim_end())
}

/// Whether the guests hear of a deletion, as the question before it shows it.
pub(crate) fn notice_row(
    notice: flectar_mail_core::models::CancellationNotice,
) -> crate::CancellationNotice {
    use flectar_mail_core::models::CancellationNotice as Core;
    match notice {
        Core::NoGuests => crate::CancellationNotice::NoGuests,
        Core::Told => crate::CancellationNotice::Told,
        Core::NotTold => crate::CancellationNotice::NotTold,
        Core::MayBeTold => crate::CancellationNotice::MayBeTold,
    }
}

pub(crate) fn core_calendar_event(event: CalendarEvent) -> LocalCalendarEvent {
    let start = if event.all_day {
        Utc.timestamp_millis_opt(event.starts_at)
            .single()
            .map(|value| value.naive_utc())
    } else {
        Local
            .timestamp_millis_opt(event.starts_at)
            .single()
            .map(|value| value.naive_local())
    }
    .unwrap_or_else(|| Local::now().naive_local());
    let attendee_addresses = event
        .attendees
        .iter()
        .map(|attendee| Address {
            name: attendee.name.clone(),
            email: attendee.email.clone(),
        })
        .collect();
    let end_ms = event
        .ends_at
        .filter(|end| *end > event.starts_at)
        .unwrap_or_else(|| event.starts_at.saturating_add(1_800_000));
    let end = if event.all_day {
        Utc.timestamp_millis_opt(end_ms)
            .single()
            .map(|value| value.naive_utc())
    } else {
        Local
            .timestamp_millis_opt(end_ms)
            .single()
            .map(|value| value.naive_local())
    }
    .unwrap_or(start + ChronoDuration::minutes(30));
    LocalCalendarEvent {
        id: i32::try_from(event.id).unwrap_or(i32::MAX),
        title: event.summary.unwrap_or_default(),
        date: start.date(),
        occurrence_start: event.starts_at,
        given_end: event.ends_at,
        end,
        start_minutes: if event.all_day {
            0
        } else {
            start.time().hour() as i32 * 60 + start.time().minute() as i32
        },
        color: calendar_colors::on_this_device(),
        all_day: event.all_day,
        account_id: event.account_id,
        calendar_id: event.calendar_id,
        location: event.location.unwrap_or_default(),
        organizer: event.organizer.unwrap_or_default(),
        description: event.description.unwrap_or_default(),
        attendees: event.attendees,
        attendee_addresses,
        join_url: event.join_url.unwrap_or_default(),
        url: event.url.unwrap_or_default(),
        rsvp_status: event.rsvp_status.unwrap_or_default(),
        recurrence: event.rrule.unwrap_or_default(),
        status: event.status.unwrap_or_default(),
        is_local: event.is_local,
        editable: event.editable,
        deletable: event.deletable,
        answerable: event.answerable,
        removable: event.removable,
        private: event.private,
        recurrence_id: event.recurrence_id,
    }
}

pub(crate) fn refresh_calendar_events(
    core: &crate::mail::CoreMailSource,
    runtime: &tokio::runtime::Handle,
    state: &mut LocalCalendarState,
    accounts: &[Account],
) -> Result<(), String> {
    let (events, calendars, hidden) = runtime.block_on(async {
        tokio::join!(
            load_shown_events(core, state.visible_month, state.selected_date),
            core.load_calendars(None),
            core.hidden_calendars(),
        )
    });
    state.events = events?;
    state.accounts = calendar_accounts(accounts);
    state.sources = calendar_sources(calendars?);
    state.agenda_hidden = hidden?;
    Ok(())
}

/// Hide a calendar in every view or show it again, or show them all with no
/// `id`, and keep that for the next start.
pub(crate) fn filter_calendar(
    app: &AppWindow,
    core: Option<&crate::mail::CoreMailSource>,
    runtime: &tokio::runtime::Handle,
    state: &mut LocalCalendarState,
    id: Option<i64>,
    shown: bool,
) {
    if let Some(core) = core
        && let Err(error) = runtime.block_on(core.filter_calendar(id, shown))
    {
        let failed = crate::ui_message::UiMessage::detail("Calendar update failed: {}", error);
        crate::undo::warn(app, failed);
        return;
    }
    match id {
        Some(id) if shown => {
            state.agenda_hidden.remove(&id);
        }
        Some(id) => {
            state.agenda_hidden.insert(id);
        }
        None => state.agenda_hidden.clear(),
    }
    if shown {
        crate::undo::back_in_view(id);
    }
    apply_calendar(app, state, Local::now().date_naive());
}

/// The events around `visible_month`, and those around `selected_date` where
/// the small month was turned away from the day or week that shows. Nothing
/// between the two is read, which can be years.
pub(crate) async fn load_shown_events(
    core: &crate::mail::CoreMailSource,
    visible_month: NaiveDate,
    selected_date: NaiveDate,
) -> Result<Vec<LocalCalendarEvent>, String> {
    let month = calendar_range(visible_month);
    // The week the day is in, whatever day weeks start on, and a day more.
    let shown = (
        selected_date - ChronoDuration::days(7),
        selected_date + ChronoDuration::days(8),
    );
    let (start_ms, end_ms) = range_millis(month)?;
    let mut events = core.load_events(start_ms, end_ms).await?;
    if shown.0 < month.0 || shown.1 > month.1 {
        let (start_ms, end_ms) = range_millis(shown)?;
        // A long event or one near both is in the first list already.
        let known: HashSet<_> = events
            .iter()
            .map(|event| (event.id, event.recurrence_id, event.starts_at))
            .collect();
        events.extend(
            core.load_events(start_ms, end_ms)
                .await?
                .into_iter()
                .filter(|event| !known.contains(&(event.id, event.recurrence_id, event.starts_at))),
        );
        events.sort_by_key(|event| event.starts_at);
    }
    Ok(events.into_iter().map(core_calendar_event).collect())
}

/// The days the events around a month are read for, the last one exclusive.
fn calendar_range(visible_month: NaiveDate) -> (NaiveDate, NaiveDate) {
    let month_start = first_of_month(visible_month);
    // Eight days before the month grid's first week, whatever day weeks
    // start on: that week starts at most six days before the month.
    let range_start = month_start - ChronoDuration::days(14);
    let range_end = shift_month(month_start, 2) + ChronoDuration::days(8);
    (range_start, range_end)
}

fn range_millis((range_start, range_end): (NaiveDate, NaiveDate)) -> Result<(i64, i64), String> {
    let start_ms = Local
        .from_local_datetime(&range_start.and_time(NaiveTime::MIN))
        .earliest()
        .ok_or_else(|| "calendar range has no local start".to_owned())?
        .timestamp_millis();
    let end_ms = Local
        .from_local_datetime(&range_end.and_time(NaiveTime::MIN))
        .latest()
        .ok_or_else(|| "calendar range has no local end".to_owned())?
        .timestamp_millis();
    Ok((start_ms, end_ms))
}

pub(crate) fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}

/// The first day of the week `date` is in, for weeks that start on
/// `first_weekday`.
pub(crate) fn start_of_week(date: NaiveDate, first_weekday: Weekday) -> NaiveDate {
    date - ChronoDuration::days(date.weekday().days_since(first_weekday) as i64)
}

/// The ISO 8601 number of the week that starts on `week_start`: that of its
/// Monday, so that a week starting on Sunday or Saturday takes the number of
/// most of its days.
pub(crate) fn week_number(week_start: NaiveDate) -> u32 {
    let monday =
        week_start + ChronoDuration::days(Weekday::Mon.days_since(week_start.weekday()) as i64);
    monday.iso_week().week()
}

pub(crate) fn shift_month(date: NaiveDate, delta: i32) -> NaiveDate {
    let month_index = date.year() * 12 + date.month0() as i32 + delta;
    let year = month_index.div_euclid(12);
    let month = month_index.rem_euclid(12) as u32 + 1;
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(date)
}

fn calendar_period_title(formats: &DateFormats, state: &LocalCalendarState) -> String {
    if matches!(state.view_mode.as_str(), "month" | "agenda") {
        return formats.date(DateStyle::MonthYear, state.visible_month);
    }
    if state.view_mode == "day" {
        return formats.date(DateStyle::WeekdayMedium, state.selected_date);
    }
    let start = start_of_week(state.selected_date, formats.first_weekday());
    formats.date_range(start, start + ChronoDuration::days(6))
}

/// Dates as the Day view's title writes them, one a line, for the toolbar to
/// measure the widest: every weekday in every month, on days of two digits.
fn date_samples(formats: &DateFormats) -> String {
    (1..=12)
        .flat_map(|month| {
            (20..=28).filter_map(move |day| NaiveDate::from_ymd_opt(2026, month, day))
        })
        .map(|date| formats.date(DateStyle::WeekdayMedium, date))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, PartialEq, Eq)]
struct AgendaOccurrence {
    event_index: usize,
    date: NaiveDate,
    start_minutes: i32,
    end_minutes: i32,
}

/// The events the views show, keyed by their place in `state.events`, with
/// their spans. Events of paused calendars and those the filter hides stay
/// out.
fn shown_spans(state: &LocalCalendarState) -> Vec<(usize, EventSpan)> {
    let paused: HashSet<i64> = state
        .sources
        .iter()
        .filter(|source| !source.enabled)
        .map(|source| source.id)
        .collect();
    state
        .events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            let id = event.calendar_id.unwrap_or(ON_THIS_DEVICE);
            !paused.contains(&id) && !state.agenda_hidden.contains(&id)
        })
        .map(|(index, event)| (index, event.span()))
        .collect()
}

/// The part of `date` each event takes, all-day events first, then by
/// start, the earlier end first.
fn day_occurrences(
    state: &LocalCalendarState,
    spans: &[(usize, EventSpan)],
    date: NaiveDate,
) -> Vec<AgendaOccurrence> {
    let mut occurrences: Vec<_> = spans
        .iter()
        .filter(|(_, span)| span.covers(date))
        .map(|&(event_index, span)| {
            let (start, end) = span.minutes_on(date);
            AgendaOccurrence {
                event_index,
                date,
                start_minutes: start as i32,
                end_minutes: end as i32,
            }
        })
        .collect();
    occurrences.sort_by_key(|occurrence| {
        let event = &state.events[occurrence.event_index];
        (
            !event.all_day,
            occurrence.start_minutes,
            event.end,
            event.id,
        )
    });
    occurrences
}

/// Split intervals at local midnight, clipping to the requested month. The
/// exclusive end prevents an all-day or midnight-ending event gaining a day.
fn agenda_occurrences(state: &LocalCalendarState) -> BTreeMap<NaiveDate, Vec<AgendaOccurrence>> {
    let start = first_of_month(state.visible_month);
    let end = shift_month(start, 1);
    let spans = shown_spans(state);
    let mut days = BTreeMap::new();
    let mut date = start;
    while date < end {
        let occurrences = day_occurrences(state, &spans, date);
        if !occurrences.is_empty() {
            days.insert(date, occurrences);
        }
        date += ChronoDuration::days(1);
    }
    days
}

/// A time of day from minutes after midnight, up to 1440 for the day's end.
fn minute_label(formats: &DateFormats, minutes: i32) -> String {
    let minutes = minutes.clamp(0, 24 * 60) as u32;
    formats.time(minutes / 60, minutes % 60)
}

pub(crate) fn apply_agenda(
    app: &AppWindow,
    state: &LocalCalendarState,
    today: NaiveDate,
    time: NaiveTime,
) {
    let mut days = agenda_occurrences(state);
    // Count occurrences once in the toolbar, even when they span several days.
    let event_count = days
        .values()
        .flatten()
        .map(|row| row.event_index)
        .collect::<HashSet<_>>()
        .len();
    let month_start = first_of_month(state.visible_month);
    if event_count > 0 && today >= month_start && today < shift_month(month_start, 1) {
        days.entry(today).or_default();
    }
    let now_minutes = minute_of_day(time);
    let formats = date_format::current();
    let mut rows = Vec::new();
    let mut anchor = 0;
    let mut height = 0;
    let mut anchored = false;
    let mut event_rows = HashMap::new();
    for (date, occurrences) in days {
        if !anchored && date >= state.selected_date {
            anchor = height;
            anchored = true;
        }
        let iso_date = date.format("%Y-%m-%d").to_string();
        rows.push(CalendarAgendaRow {
            key: format!("day:{date}").into(),
            kind: "day".into(),
            iso_date: iso_date.clone().into(),
            date_label: formats.date(DateStyle::WeekdayDayMonth, date).into(),
            is_today: date == today,
            count: occurrences.len() as i32,
            ..Default::default()
        });
        height += 68;
        let mut now_shown = date != today;
        let now_row = || CalendarAgendaRow {
            key: format!("now:{date}").into(),
            kind: "now".into(),
            iso_date: iso_date.clone().into(),
            time_label: minute_label(&formats, now_minutes).into(),
            ..Default::default()
        };
        for occurrence in occurrences {
            let event = &state.events[occurrence.event_index];
            if !now_shown && !event.all_day && occurrence.start_minutes >= now_minutes {
                rows.push(now_row());
                height += 68;
                now_shown = true;
            }
            rows.push(CalendarAgendaRow {
                key: format!("event:{date}:{}:{}", event.id, event.occurrence_start).into(),
                kind: "event".into(),
                iso_date: iso_date.clone().into(),
                time_label: if event.all_day {
                    app.global::<I18n>().invoke_calendar_all_day()
                } else {
                    minute_label(&formats, occurrence.start_minutes).into()
                },
                end_label: if event.all_day {
                    "".into()
                } else {
                    minute_label(&formats, occurrence.end_minutes).into()
                },
                event: event_rows
                    .entry(occurrence.event_index)
                    .or_insert_with(|| event_row(app, state, &formats, event))
                    .clone(),
                ..Default::default()
            });
            height += 68;
        }
        if !now_shown {
            rows.push(now_row());
            height += 68;
        }
    }
    if !anchored && event_count > 0 {
        anchor = height;
    }
    if event_count > 0 {
        rows.push(CalendarAgendaRow {
            key: "end".into(),
            kind: "end".into(),
            ..Default::default()
        });
    }
    let mut offset = 0;
    let mut previous = -1;
    for (index, row) in rows.iter_mut().enumerate() {
        row.offset = offset as f32;
        row.previous_event = previous;
        offset += 68;
        if row.kind == "event" {
            previous = index as i32;
        }
    }
    let mut next = -1;
    for (index, row) in rows.iter_mut().enumerate().rev() {
        row.next_event = next;
        if row.kind == "event" {
            next = index as i32;
        }
    }
    let mut filters = vec![CalendarAgendaFilterRow {
        id: ON_THIS_DEVICE as i32,
        name: local_calendar_label(app),
        color: calendar_colors::on_this_device(),
        source: -1,
        checked: !state.agenda_hidden.contains(&ON_THIS_DEVICE),
        ..Default::default()
    }];
    filters.extend(
        sidebar_sources(state)
            .into_iter()
            .enumerate()
            .filter(|(_, (source, _))| source.enabled)
            .map(|(index, (source, _))| CalendarAgendaFilterRow {
                source: index as i32,
                id: i32::try_from(source.id).unwrap_or(i32::MAX),
                name: if source.name.is_empty() {
                    app.global::<I18n>().invoke_ui_message_calendar(
                        "Calendar".into(),
                        "".into(),
                        "".into(),
                        "".into(),
                    )
                } else {
                    source.name.clone().into()
                },
                account: if source.provider == "subscription" {
                    app.global::<crate::CalendarSubscriptions>().get_published()
                } else {
                    state.whose(source).into()
                },
                color: calendar_colors::shown(&source.color, source.id),
                checked: !state.agenda_hidden.contains(&source.id),
            }),
    );
    app.set_calendar_agenda_filter_count(
        filters.iter().filter(|filter| !filter.checked).count() as i32
    );
    state
        .agenda_filters
        .reconcile_by(filters, |row| row.id, PartialEq::eq);
    state
        .agenda_rows
        .reconcile_by(rows, |row| row.key.clone(), PartialEq::eq);
    app.set_calendar_agenda_rows(Rc::clone(&state.agenda_rows).into());
    app.set_calendar_agenda_filters(Rc::clone(&state.agenda_filters).into());
    app.set_calendar_agenda_event_count(event_count as i32);
    app.set_calendar_agenda_anchor(anchor as f32);
    app.set_calendar_timezone(Local::now().format("UTC%:z").to_string().into());
}

pub(crate) fn agenda_row_index(rows: ModelRc<CalendarAgendaRow>, key: SharedString) -> i32 {
    use slint::Model;
    if key.is_empty() {
        return -1;
    }
    rows.iter()
        .position(|row| row.kind == "event" && row.key == key)
        .map(|index| index as i32)
        .unwrap_or(-1)
}

fn event_row(
    app: &AppWindow,
    state: &LocalCalendarState,
    formats: &DateFormats,
    event: &LocalCalendarEvent,
) -> CalendarEventRow {
    let source = event
        .calendar_id
        .and_then(|calendar_id| state.sources.iter().find(|source| source.id == calendar_id));
    let account = state
        .accounts
        .iter()
        .find(|account| account.id == event.account_id);
    let in_shared_calendar = state.in_someone_elses_calendar(event);
    // A link back to the email the event was made from opens the email
    // here, rather than showing as an address.
    let (url, message_link) = if flectar_mail_core::mid_url::message_id(&event.url).is_some() {
        (SharedString::default(), event.url.as_str().into())
    } else {
        (event.url.as_str().into(), SharedString::default())
    };
    CalendarEventRow {
        id: event.id,
        editable: event.editable,
        title: if !event.title.is_empty() {
            event.title.clone().into()
        } else if event.private {
            app.global::<I18n>().invoke_private_event()
        } else {
            app.global::<I18n>().invoke_untitled_event()
        },
        detail: if event.all_day {
            let last_day = (event.end - ChronoDuration::nanoseconds(1)).date();
            if last_day > event.date {
                format!(
                    "{} · {}",
                    app.global::<I18n>().invoke_calendar_all_day(),
                    formats.date_range(event.date, last_day)
                )
                .into()
            } else {
                app.global::<I18n>().invoke_calendar_all_day()
            }
        } else {
            let end = if event.end.date() == event.date {
                formats.time(event.end.hour(), event.end.minute())
            } else {
                formats.date_time(DateStyle::Medium, event.end)
            };
            formats
                .range(&minute_label(formats, event.start_minutes), &end)
                .into()
        },
        iso_date: event.date.format("%Y-%m-%d").to_string().into(),
        date_label: formats.date(DateStyle::WeekdayMedium, event.date).into(),
        color: source
            .map(|source| calendar_colors::shown(&source.color, source.id))
            .unwrap_or(event.color),
        all_day: event.all_day,
        provider: source
            .map(|source| source.provider)
            .or_else(|| account.map(|account| account.provider.as_str()))
            .unwrap_or("local")
            .into(),
        account: account
            .map(|account| {
                if account.name == account.email {
                    account.email.clone()
                } else {
                    format!("{} · {}", account.name, account.email)
                }
            })
            .unwrap_or_default()
            .into(),
        calendar: match source {
            Some(source) => match state.sharer(source) {
                None => source.name.as_str().into(),
                Some(sharer) if source.name.is_empty() => sharer.into(),
                Some(sharer) => format!("{} · {sharer}", source.name).into(),
            },
            // No account's: on this device alone (see `editor_targets`).
            None if event.account_id == 0 => local_calendar_label(app),
            None => SharedString::default(),
        },
        location: event.location.clone().into(),
        organizer: event.organizer.clone().into(),
        description: event.description.clone().into(),
        attendees: guest_list(app, &event.attendees).into(),
        // Join only by a link the app opens. The event keeps the one it has.
        join_url: crate::mail_render_projection::external_link(&event.join_url)
            .unwrap_or_default()
            .into(),
        url,
        message_link,
        rsvp_status: event.rsvp_status.clone().into(),
        recurrence: event.recurrence.clone().into(),
        status: event.status.clone().into(),
        source: if event.is_local { "local" } else { "provider" }.into(),
        answerable: event.answerable && !event.cancelled(),
        someone_elses: state.is_someone_elses(event.account_id) || in_shared_calendar,
        in_shared_calendar,
        removable: event.removable,
        deletable: event.deletable,
        recurrence_id: event
            .recurrence_id
            .map(|original| original.to_string())
            .unwrap_or_default()
            .into(),
    }
}

/// Open the details of the event asked for before the calendar loaded, now
/// that it shows. Its occurrence on the selected day is preferred.
pub(crate) fn reveal_asked_event(app: &AppWindow, state: &mut LocalCalendarState) {
    let Some(id) = state.reveal.take() else {
        return;
    };
    let Ok(id) = i32::try_from(id) else {
        return;
    };
    let mut occurrences = state.events.iter().filter(|event| event.id == id);
    let Some(event) = occurrences
        .clone()
        .find(|event| event.date == state.selected_date)
        .or_else(|| occurrences.next())
    else {
        return;
    };
    let row = event_row(app, state, &date_format::current(), event);
    app.set_calendar_reveal_event(row);
    app.set_calendar_reveal_request(app.get_calendar_reveal_request().wrapping_add(1));
}

/// An event's guests, one a line, each with their answer in the user's
/// language.
fn guest_list(app: &AppWindow, guests: &[EventAttendee]) -> String {
    let i18n = app.global::<I18n>();
    guests
        .iter()
        .map(|guest| {
            let identity = guest
                .name
                .as_ref()
                .filter(|name| !name.trim().is_empty())
                .map(|name| format!("{name} <{}>", guest.email))
                .unwrap_or_else(|| guest.email.clone());
            guest
                .partstat
                .as_ref()
                .filter(|answer| !answer.trim().is_empty())
                .map(|answer| {
                    let answer = answer.to_ascii_uppercase();
                    format!("{identity} · {}", i18n.invoke_guest_answer(answer.into()))
                })
                .unwrap_or(identity)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The event rows the grids and day lists show, built once per event
/// however many bars and lists hold it.
struct GridRows<'a> {
    app: &'a AppWindow,
    state: &'a LocalCalendarState,
    formats: &'a DateFormats,
    rows: HashMap<usize, CalendarEventRow>,
}

impl GridRows<'_> {
    fn event(&mut self, index: usize) -> CalendarEventRow {
        let Self {
            app,
            state,
            formats,
            rows,
        } = self;
        rows.entry(index)
            .or_insert_with(|| event_row(app, state, formats, &state.events[index]))
            .clone()
    }

    /// Every event on `date`, in agenda order.
    fn day(&mut self, spans: &[(usize, EventSpan)], date: NaiveDate) -> ModelRc<CalendarEventRow> {
        let rows: Vec<_> = day_occurrences(self.state, spans, date)
            .into_iter()
            .map(|occurrence| self.event(occurrence.event_index))
            .collect();
        ModelRc::new(VecModel::from(rows))
    }

    /// The bars of a week row. A timed event's start time shows on the bar
    /// where it starts.
    fn bars(&mut self, layout: &calendar_layout::Row, row: usize) -> Vec<CalendarBar> {
        layout
            .bars
            .iter()
            .map(|bar| {
                let event = &self.state.events[bar.event];
                let time_label = if event.all_day || bar.continues_before {
                    SharedString::new()
                } else {
                    let minutes = event.start_minutes.clamp(0, 24 * 60 - 1) as u32;
                    self.formats.time(minutes / 60, minutes % 60).into()
                };
                CalendarBar {
                    event: self.event(bar.event),
                    row: row as i32,
                    column: bar.column as i32,
                    span: bar.span as i32,
                    lane: bar.lane as i32,
                    continues_before: bar.continues_before,
                    continues_after: bar.continues_after,
                    time_label,
                }
            })
            .collect()
    }
}

fn int_model(values: &[usize]) -> ModelRc<i32> {
    ModelRc::new(VecModel::from(
        values
            .iter()
            .map(|&value| i32::try_from(value).unwrap_or(i32::MAX))
            .collect::<Vec<_>>(),
    ))
}

pub(crate) fn apply_calendar(app: &AppWindow, state: &LocalCalendarState, today: NaiveDate) {
    use slint::Model;
    let formats = date_format::current();
    let spans = shown_spans(state);
    let mut grid = GridRows {
        app,
        state,
        formats: &formats,
        rows: HashMap::new(),
    };

    let month_start = first_of_month(state.visible_month);
    let grid_start = start_of_week(month_start, formats.first_weekday());
    let weeks = calendar_layout::lay_out_weeks(&spans, grid_start, 6);
    let mut month_days = Vec::with_capacity(42);
    let mut month_bars = Vec::new();
    for (row, week) in weeks.iter().enumerate() {
        month_bars.extend(grid.bars(week, row));
        for (column, more_from) in week.from_lane.iter().enumerate() {
            let date = grid_start + ChronoDuration::days((row * 7 + column) as i64);
            month_days.push(CalendarDay {
                day: date.day().to_string().into(),
                iso_date: date.format("%Y-%m-%d").to_string().into(),
                date_label: formats.date(DateStyle::WeekdayMedium, date).into(),
                outside_month: date.month() != state.visible_month.month(),
                is_today: date == today,
                is_selected: date == state.selected_date,
                has_events: more_from[0] > 0,
                more_from: int_model(more_from),
                events: grid.day(&spans, date),
            });
        }
    }
    let month_row_lanes: Vec<_> = weeks.iter().map(|week| week.lanes).collect();

    let week_start = start_of_week(state.selected_date, formats.first_weekday());
    // The Day view is the week's grid with one day.
    let (first_day, days) = if state.view_mode == "day" {
        (state.selected_date, 1)
    } else {
        (week_start, calendar_layout::WEEK)
    };
    let strip_spans: Vec<_> = spans
        .iter()
        .copied()
        .filter(|(_, span)| span.in_day_strip())
        .collect();
    let strip = calendar_layout::lay_out_row(&strip_spans, first_day, days);
    let week_bars = grid.bars(&strip, 0);
    let week_days = strip
        .from_lane
        .iter()
        .take(days)
        .enumerate()
        .map(|(offset, more_from)| {
            let date = first_day + ChronoDuration::days(offset as i64);
            CalendarWeekDay {
                weekday: formats
                    .weekday(date.weekday().num_days_from_monday(), true)
                    .to_uppercase()
                    .into(),
                day: date.day().to_string().into(),
                iso_date: date.format("%Y-%m-%d").to_string().into(),
                date_label: formats.date(DateStyle::WeekdayMedium, date).into(),
                is_today: date == today,
                more_from: int_model(more_from),
                events: grid.day(&spans, date),
            }
        })
        .collect::<Vec<_>>();
    let timed_blocks = calendar_layout::lay_out_hours(&spans, first_day, days)
        .into_iter()
        .map(|block| CalendarTimedBlock {
            event: grid.event(block.event),
            column: block.column as i32,
            start_minutes: block.start_minutes as i32,
            end_minutes: block.end_minutes as i32,
            lane: block.lane as i32,
            lanes: block.lanes as i32,
            lane_span: block.lane_span as i32,
            continues_before: block.continues_before,
            continues_after: block.continues_after,
        })
        .collect::<Vec<_>>();
    let selected_day_events = grid.day(&spans, state.selected_date);

    let account_rows = app
        .get_connected_accounts()
        .iter()
        .map(|account| (i64::from(account.id), account))
        .collect();
    let source_rows = source_rows(state, &account_rows, &formats);

    apply_agenda(app, state, today, Local::now().time());
    app.set_calendar_month_days(ModelRc::new(VecModel::from(month_days)));
    app.set_calendar_month_bars(ModelRc::new(VecModel::from(month_bars)));
    app.set_calendar_month_row_lanes(int_model(&month_row_lanes));
    app.set_calendar_week_days(ModelRc::new(VecModel::from(week_days)));
    app.set_calendar_week_bars(ModelRc::new(VecModel::from(week_bars)));
    app.set_calendar_week_lanes(i32::try_from(strip.lanes).unwrap_or(i32::MAX));
    app.set_calendar_timed_blocks(ModelRc::new(VecModel::from(timed_blocks)));
    state.sidebar_rows.reconcile_by(
        sidebar_rows(&source_rows),
        |row| (row.id, row.heading_only, row.list_start),
        PartialEq::eq,
    );
    state
        .source_rows
        .reconcile_by(source_rows, |row| row.id, PartialEq::eq);
    app.set_calendar_selected_date_has_events(selected_day_events.row_count() > 0);
    app.set_calendar_selected_day_events(selected_day_events);
    app.set_calendar_month_title(
        formats
            .date(DateStyle::MonthYear, state.visible_month)
            .into(),
    );
    app.set_calendar_period_title(calendar_period_title(&formats, state).into());
    app.set_calendar_date_samples(date_samples(&formats).into());
    app.set_calendar_week_label(format!("W{:02}", week_number(week_start)).into());
    app.set_calendar_selected_date(state.selected_date.format("%Y-%m-%d").to_string().into());
    app.set_calendar_selected_date_label(
        formats
            .date(DateStyle::WeekdayMedium, state.selected_date)
            .into(),
    );
    apply_hour_labels(app, &formats);
    let shows_today = (first_day..first_day + ChronoDuration::days(days as i64)).contains(&today);
    app.set_calendar_now_minutes(if shows_today {
        minute_of_day(Local::now().time())
    } else {
        -1
    });
    app.set_calendar_view_mode(state.view_mode.clone().into());
}

/// Move the current time in the calendar on screen: the agenda's row, or the
/// line in the week or day while it has today.
pub(crate) fn follow_time(app: &AppWindow, state: &LocalCalendarState, now: NaiveDateTime) {
    if app.get_active_view() != "calendar" || app.get_render_suspended() {
        return;
    }
    if state.view_mode == "agenda" {
        apply_agenda(app, state, now.date(), now.time());
    } else if app.get_calendar_now_minutes() >= 0 {
        app.set_calendar_now_minutes(minute_of_day(now.time()));
    }
}

fn minute_of_day(time: NaiveTime) -> i32 {
    time.hour() as i32 * 60 + time.minute() as i32
}

/// The sidebar's calendars. An account heads its own as it heads its folders
/// and contacts in the other sidebars, with the same initials and picture,
/// and everyone who shares theirs with it heads those.
fn source_rows(
    state: &LocalCalendarState,
    account_rows: &HashMap<i64, crate::AccountRow>,
    formats: &DateFormats,
) -> Vec<CalendarSourceRow> {
    let accounts: HashMap<_, _> = state
        .accounts
        .iter()
        .map(|account| (account.id, account))
        .collect();
    let mut group = None;
    let mut previous_list = None;
    sidebar_sources(state)
        .into_iter()
        .map(|(source, list)| {
            let theirs = source.owner.as_ref().map(|_| source.connection_id);
            let whose = Some((source.account_id, theirs));
            let group_start = group != whose;
            group = whose;
            let list_start = list.is_some() && previous_list != list;
            previous_list.clone_from(&list);
            let list_key = list.unwrap_or_default();
            let account = accounts.get(&source.account_id);
            let row = CalendarSourceRow {
                id: i32::try_from(source.id).unwrap_or(i32::MAX),
                account_id: i32::try_from(source.account_id).unwrap_or(i32::MAX),
                group_start,
                list_others: source.others && !list_key.is_empty(),
                list_start,
                list_closed: !list_key.is_empty() && crate::sidebar_state::is_closed(&list_key),
                list_key: list_key.into(),
                name: source.name.clone().into(),
                account_name: account
                    .map(|account| account.name.as_str())
                    .unwrap_or_default()
                    .into(),
                email: account
                    .map(|account| account.email.as_str())
                    .unwrap_or_default()
                    .into(),
                whose: state.whose(source).into(),
                someone_elses: source.owner.is_some() || state.is_someone_elses(source.account_id),
                provider: source.provider.into(),
                color: calendar_colors::shown(&source.color, source.id),
                color_here: source.color_here,
                read_only: source.read_only,
                enabled: source.enabled,
                is_default: source.is_default,
                last_synced: source
                    .last_synced_at
                    .and_then(|millis| Local.timestamp_millis_opt(millis).single())
                    .map(|value| formats.date_time(DateStyle::Medium, value.naive_local()))
                    .unwrap_or_default()
                    .into(),
                ..Default::default()
            };
            if let Some(owner) = &source.owner {
                let address = owner.address.as_deref().unwrap_or_default();
                CalendarSourceRow {
                    owner_name: owner.name.as_str().into(),
                    owner_address: if address == owner.name { "" } else { address }.into(),
                    initials: avatar_initials(&owner.name).into(),
                    avatar_tone: avatar_tone(if address.is_empty() {
                        &owner.name
                    } else {
                        address
                    }),
                    ..row
                }
            } else {
                let account = account_rows.get(&source.account_id);
                CalendarSourceRow {
                    initials: account.map(|row| row.initials.clone()).unwrap_or_default(),
                    avatar: account
                        .map(|row| row.avatar_small.clone())
                        .unwrap_or_default(),
                    has_avatar: account.is_some_and(|row| row.has_avatar),
                    avatar_tone: account.map_or(-1, |row| row.avatar_tone),
                    ..row
                }
            }
        })
        .collect()
}

/// The rows the sidebar draws: without the calendars of closed lists, and with
/// the headings above lists in rows of their own. A `ListView` takes its length
/// from the average height of the rows on screen, so hidden or much taller rows
/// make the scrollbar jump.
fn sidebar_rows(sources: &[CalendarSourceRow]) -> Vec<CalendarSourceRow> {
    let mut rows = Vec::with_capacity(sources.len());
    for source in sources {
        if source.list_key.is_empty() {
            rows.push(source.clone());
            continue;
        }
        let row = |heading_only, group_start, list_start| CalendarSourceRow {
            heading_only,
            group_start,
            list_start,
            ..source.clone()
        };
        if source.group_start {
            rows.push(row(true, true, false));
        }
        if source.list_start {
            rows.push(row(true, false, true));
        }
        if !source.list_closed {
            rows.push(row(false, false, false));
        }
    }
    rows
}

/// The week view's hour ruler. The model is replaced only when the labels
/// change, since a new model recreates every ruler row.
fn apply_hour_labels(app: &AppWindow, formats: &DateFormats) {
    use slint::Model;
    let labels = (0..24)
        .map(|hour| SharedString::from(formats.hour(hour)))
        .collect::<Vec<_>>();
    if !app
        .get_calendar_hour_labels()
        .iter()
        .eq(labels.iter().cloned())
    {
        app.set_calendar_hour_labels(ModelRc::new(VecModel::from(labels)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use std::slice;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
    }

    #[test]
    fn editor_destinations_use_each_calendars_account_and_exclude_unwritable_ones() {
        let mut state = LocalCalendarState::new(date(8));
        state.accounts = vec![
            LocalCalendarAccount {
                id: 1,
                name: "Mail only".into(),
                email: "mail@first.example".into(),
                provider: "generic".into(),
                shared: false,
            },
            LocalCalendarAccount {
                id: 2,
                name: "Calendar account".into(),
                email: "owner@calendar.example".into(),
                provider: "generic".into(),
                shared: false,
            },
        ];
        let source = |id, read_only, enabled, is_default| LocalCalendarSource {
            id,
            account_id: 2,
            provider: "generic",
            name: format!("Calendar {id}"),
            color: String::new(),
            color_here: false,
            read_only,
            enabled,
            is_default,
            last_synced_at: None,
            connection_id: id,
            owner: None,
            plain_events_only: false,
            shared_in: false,
            others: false,
        };
        // Calendar 7's connection has its sync turned off.
        let paused = HashSet::from([7]);
        state.sources = vec![
            source(7, false, true, false),
            source(8, false, true, true),
            source(9, true, true, false),
            source(10, false, false, false),
        ];
        let targets = editor_targets(&state, None, &paused, "Calendar", "Local calendar");
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].calendar_id, "8");
        assert_eq!(targets[1].calendar_id, "7");
        assert!(!targets[0].paused);
        assert!(targets[1].paused, "its connection's sync is off");
        for target in &targets[..2] {
            assert_eq!(target.account_id, "2", "never the first mail account");
            assert!(target.label.ends_with("owner@calendar.example"));
            assert!(!target.local);
        }
        assert!(targets[2].local);
        assert_eq!(targets[2].account_id, "0");
        assert!(targets[2].calendar_id.is_empty());
        // The snapshot used by an open editor keeps its meaning during sync.
        state.sources.reverse();
        assert_eq!(targets[0].calendar_id, "8");
        let mut editing = event(1, 8, 540, 60, false);
        editing.calendar_id = Some(7);
        let targets = editor_targets(&state, Some(&editing), &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].calendar_id, "7", "an edit never moves calendars");
        editing.calendar_id = None;
        let targets = editor_targets(&state, Some(&editing), &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 1);
        assert!(targets[0].local);
        // An event with an account but no calendar goes to the account's
        // default calendar when edited, so the editor names that one.
        editing.account_id = 2;
        let targets = editor_targets(&state, Some(&editing), &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].calendar_id, "8");
        assert!(!targets[0].local);
        editing.account_id = 1;
        let targets = editor_targets(&state, Some(&editing), &paused, "Calendar", "Local");
        assert!(
            targets[0].local,
            "an account without calendars keeps it here"
        );
        assert!(
            read_only_accounts(&state).is_empty(),
            "its calendars take events"
        );
        // When every calendar of an account that syncs is read-only, a new
        // event stays here, and the editor names the account. One whose
        // sync is off doesn't count, and an account without calendars isn't
        // named.
        state.sources = vec![
            source(9, true, true, false),
            source(10, false, false, false),
        ];
        let targets = editor_targets(&state, None, &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 1);
        assert!(targets[0].local);
        assert_eq!(read_only_hint(&state, &targets), ["owner@calendar.example"]);
        state.sources.clear();
        let targets = editor_targets(&state, None, &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 1);
        assert!(targets[0].local);
        assert!(read_only_accounts(&state).is_empty(), "none at all");
    }

    #[test]
    fn the_editor_names_read_only_accounts_only_when_events_can_only_stay_here() {
        let mut state = LocalCalendarState::new(date(8));
        let account = |id, email: &str| LocalCalendarAccount {
            id,
            name: format!("Account {id}"),
            email: email.into(),
            provider: "generic".into(),
            shared: false,
        };
        state.accounts = vec![
            account(1, "work@first.example"),
            account(2, "shared@second.example"),
            account(3, "Shared@Second.example"),
        ];
        let source = |id, account_id, read_only| LocalCalendarSource {
            id,
            account_id,
            provider: "generic",
            name: format!("Calendar {id}"),
            color: String::new(),
            read_only,
            enabled: true,
            is_default: true,
            last_synced_at: None,
            connection_id: id,
            plain_events_only: false,
            shared_in: false,
            others: false,
            owner: None,
            color_here: false,
        };
        let paused = HashSet::new();
        // A writable calendar of one account: the user may still choose
        // this device for an event, and the editor says nothing of the
        // other account's read-only calendars.
        state.sources = vec![source(1, 1, false), source(2, 2, true)];
        let targets = editor_targets(&state, None, &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 2);
        assert!(!targets[0].local);
        assert_eq!(read_only_accounts(&state), ["shared@second.example"]);
        assert!(read_only_hint(&state, &targets).is_empty());

        // All read-only: each account is named once, in their order, an
        // address that differs only in case as one.
        state.sources = vec![source(1, 1, true), source(2, 2, true), source(3, 3, true)];
        let targets = editor_targets(&state, None, &paused, "Calendar", "Local");
        assert_eq!(targets.len(), 1);
        assert_eq!(
            read_only_hint(&state, &targets),
            ["work@first.example", "shared@second.example"]
        );

        // Someone else's calendar is no calendar of the account.
        state.sources[0].owner = Some(CalendarOwner {
            name: "Carol".into(),
            address: None,
        });
        let targets = editor_targets(&state, None, &paused, "Calendar", "Local");
        assert_eq!(read_only_hint(&state, &targets), ["shared@second.example"]);
    }

    #[test]
    fn subscriptions_come_after_the_calendars_of_the_accounts() {
        let calendar = |id, account_id, kind| Calendar {
            id,
            account_id,
            connection_id: id,
            kind,
            url: String::new(),
            display_name: None,
            color: None,
            color_here: false,
            read_only: false,
            keeps_events: false,
            shared_in: false,
            owner: None,
            plain_events_only: false,
            enabled: true,
            is_default: false,
            last_synced_at: None,
        };
        let sources = calendar_sources(vec![
            calendar(1, 0, CalendarConnectionKind::Subscription),
            calendar(3, 1, CalendarConnectionKind::Google),
            calendar(2, 2, CalendarConnectionKind::Generic),
        ]);
        let ids: Vec<_> = sources.iter().map(|source| source.id).collect();
        assert_eq!(ids, [3, 2, 1]);
    }

    #[test]
    fn an_accounts_own_calendars_are_listed_before_those_of_others() {
        use CalendarConnectionKind::{Generic, Google, Subscription};
        let calendar = |id, account_id, kind, is_default, shared_in| Calendar {
            id,
            account_id,
            connection_id: id,
            kind,
            url: String::new(),
            display_name: None,
            color: None,
            color_here: false,
            read_only: false,
            keeps_events: false,
            shared_in,
            owner: None,
            plain_events_only: false,
            enabled: true,
            is_default,
            last_synced_at: None,
        };
        let (app, _window) = week_window();
        let mut state = LocalCalendarState::new(date(14));
        // As the core lists them: by account, the default first.
        state.sources = calendar_sources(vec![
            calendar(1, 1, Google, true, true),
            calendar(2, 1, Google, false, false),
            calendar(3, 1, Generic, false, false),
            calendar(4, 1, Generic, false, true),
            calendar(5, 2, Generic, true, true),
            calendar(6, 2, Generic, false, false),
            calendar(7, 0, Subscription, false, false),
        ]);
        app.set_calendar_sources(state.source_rows.clone().into());
        apply_calendar(&app, &state, date(14));

        let rows: Vec<_> = (0..state.source_rows.row_count())
            .map(|index| state.source_rows.row_data(index).unwrap())
            .collect();
        let listed: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.id,
                    row.list_key.as_str(),
                    row.group_start,
                    row.list_start,
                    row.list_others,
                    row.list_closed,
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                (2, "calendars-mine:1", true, true, false, false),
                (3, "calendars-mine:1", false, false, false, false),
                (1, "calendars-other:1", false, true, true, false),
                (4, "calendars-other:1", false, false, true, false),
                (6, "calendars-mine:2", true, true, false, false),
                (5, "calendars-other:2", false, true, true, false),
                (7, "", true, false, false, false),
            ]
        );
        // The sidebar gives headings rows of their own, and leaves out the
        // calendars of a closed list, which the full rows keep.
        let drawn = |rows: &[CalendarSourceRow]| {
            sidebar_rows(rows)
                .iter()
                .map(|row| (row.id, row.heading_only, row.group_start, row.list_start))
                .collect::<Vec<_>>()
        };
        let subscription = [(7, false, true, false)];
        let open = [
            (2, true, true, false),
            (2, true, false, true),
            (2, false, false, false),
            (3, false, false, false),
            (1, true, false, true),
            (1, false, false, false),
            (4, false, false, false),
            (6, true, true, false),
            (6, true, false, true),
            (6, false, false, false),
            (5, true, false, true),
            (5, false, false, false),
        ];
        assert_eq!(drawn(&rows), [&open[..], &subscription].concat());
        let mut closed = rows.clone();
        for row in closed.iter_mut().filter(|row| row.list_others) {
            row.list_closed = true;
        }
        assert_eq!(
            drawn(&closed),
            [&open[..5], &open[7..11], &subscription].concat()
        );

        // The agenda's filters point at the full rows.
        let filters = app.get_calendar_agenda_filters();
        for filter in filters.iter().filter(|filter| filter.source >= 0) {
            assert_eq!(rows[filter.source as usize].id, filter.id);
        }
        // The editor keeps the order it was given.
        let ids: Vec<_> = state.sources.iter().map(|source| source.id).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7]);
    }

    fn event(id: i32, day: u32, start: i32, duration: i64, all_day: bool) -> LocalCalendarEvent {
        let starts = date(day)
            .and_hms_opt((start / 60) as u32, (start % 60) as u32, 0)
            .unwrap();
        LocalCalendarEvent {
            id,
            title: format!("Event {id}"),
            date: date(day),
            occurrence_start: starts.and_utc().timestamp_millis(),
            given_end: Some(
                (starts + ChronoDuration::minutes(duration))
                    .and_utc()
                    .timestamp_millis(),
            ),
            end: starts + ChronoDuration::minutes(duration),
            start_minutes: start,
            color: calendar_colors::shown("", i64::from(id)),
            all_day,
            account_id: 0,
            calendar_id: None,
            location: String::new(),
            organizer: String::new(),
            description: String::new(),
            attendees: Vec::new(),
            attendee_addresses: Vec::new(),
            join_url: String::new(),
            url: String::new(),
            rsvp_status: String::new(),
            recurrence: String::new(),
            status: String::new(),
            is_local: true,
            editable: true,
            deletable: true,
            answerable: false,
            removable: false,
            private: false,
            recurrence_id: None,
        }
    }

    fn timed_editor_event(day: u32, start: i32, duration: i64) -> LocalCalendarEvent {
        let mut event = event(1, day, start, duration, false);
        let start = event
            .date
            .and_hms_opt(start as u32 / 60, start as u32 % 60, 0)
            .unwrap();
        event.occurrence_start = Local
            .from_local_datetime(&start)
            .earliest()
            .unwrap()
            .timestamp_millis();
        event.given_end = Some(event.occurrence_start + duration * 60_000);
        event.end = Local
            .timestamp_millis_opt(event.given_end.unwrap())
            .single()
            .unwrap()
            .naive_local();
        event
    }

    #[test]
    fn editor_shows_the_stored_zero_length_end_instead_of_the_drawing_fallback() {
        let mut point = timed_editor_event(8, 600, 0);
        let start = date(8).and_hms_opt(10, 0, 0).unwrap();
        point.end = start + ChronoDuration::minutes(30); // the views' fallback
        assert_eq!(point.editor_end(), start);
        assert_eq!(
            point.edited_times(&point, start, point.editor_end(), false),
            Err(EventTimeError::EndBeforeStart),
        );
    }

    #[test]
    fn moving_only_the_start_keeps_the_length_and_updates_the_visible_end() {
        use crate::calendar_editor::EditorTiming;
        let opened = timed_editor_event(6, 600, 60);
        let timing = EditorTiming::new(
            opened.given_end.map(|end| end - opened.occurrence_start),
            false,
        );
        for start in [
            date(5).and_hms_opt(10, 0, 0).unwrap(), // Tuesday -> Monday
            date(7).and_hms_opt(10, 0, 0).unwrap(), // Tuesday -> Wednesday
            date(6).and_hms_opt(10, 30, 0).unwrap(),
            date(6).and_hms_opt(23, 30, 0).unwrap(), // crosses midnight
        ] {
            let visible_end = timing.followed_end(start).unwrap();
            let (start_ms, end_ms) = opened
                .edited_times(&opened, start, visible_end, false)
                .unwrap();
            assert_eq!(end_ms.unwrap() - start_ms, 3_600_000);
            assert_eq!(
                Local
                    .timestamp_millis_opt(end_ms.unwrap())
                    .single()
                    .unwrap()
                    .naive_local(),
                visible_end
            );
        }
        // A set end sets the length the end then keeps.
        let mut explicit = EditorTiming::new(
            opened.given_end.map(|end| end - opened.occurrence_start),
            false,
        );
        let set = crate::calendar_editor::EditorFields {
            start_date: "2026-10-06".into(),
            start_minutes: 600,
            end_date: "2026-10-06".into(),
            end_minutes: 690,
            all_day: false,
        };
        assert_eq!(explicit.end_changed(&set), Ok(()));
        assert!(explicit.end_edited());
        assert_eq!(
            explicit.followed_end(opened.date.and_hms_opt(12, 0, 0).unwrap()),
            Some(opened.date.and_hms_opt(13, 30, 0).unwrap())
        );
        // Opening a different event resets the explicit-end state.
        assert!(!EditorTiming::default().end_edited());
    }

    #[test]
    fn following_the_start_preserves_new_event_multi_day_and_all_day_lengths() {
        use crate::calendar_editor::EditorTiming;
        let start = date(9).and_hms_opt(23, 30, 0).unwrap();
        for minutes in [60, 3 * 1440 + 30] {
            let timing = EditorTiming::new(Some(minutes * 60_000), false);
            let end = timing.followed_end(start).unwrap();
            let (start, end) = new_event_times(start, end).unwrap();
            assert_eq!(end - start, minutes * 60_000);
        }
        let midnight = |day| date(day).and_time(NaiveTime::MIN);
        assert_eq!(
            EditorTiming::new(Some(3 * 86_400_000), true).followed_end(midnight(9)),
            Some(midnight(11)),
        );
        assert_eq!(
            EditorTiming::new(None, true).followed_end(midnight(9)),
            Some(midnight(9)),
        );
        assert_eq!(
            EditorTiming::new(None, false).followed_end(start),
            Some(start)
        );
        let mut explicit = EditorTiming::default();
        let set = crate::calendar_editor::EditorFields {
            start_date: "2026-10-09".into(),
            start_minutes: 23 * 60 + 30,
            end_date: "2026-10-10".into(),
            end_minutes: 60,
            all_day: false,
        };
        assert_eq!(explicit.end_changed(&set), Ok(()));
        let end = start + ChronoDuration::minutes(90);
        assert_eq!(
            explicit.new_event_times(start, end),
            new_event_times(start, end)
        );
        assert_eq!(
            explicit.new_event_times(start, start),
            Err(EventTimeError::EndBeforeStart)
        );
    }

    /// A new event that opens with times of its own is saved with them, and
    /// keeps their length when its start moves.
    #[test]
    fn a_new_event_lasts_as_long_as_it_opened() {
        use crate::calendar_editor::{EditorFields, EditorTiming};
        let mut shown = EditorFields {
            start_date: "2026-10-09".into(),
            start_minutes: 14 * 60,
            end_date: "2026-10-09".into(),
            end_minutes: 16 * 60,
            all_day: false,
        };
        let timing = EditorTiming::of_fields(&shown);
        let (start, end) = (shown.start().unwrap(), shown.end().unwrap());
        let saved = timing.new_event_times(start, end).unwrap();
        assert_eq!(saved.1 - saved.0, 2 * 3_600_000);
        assert!(!timing.end_edited());
        shown.start_minutes = 9 * 60;
        assert_eq!(
            timing.start_changed(&shown),
            Some(("2026-10-09".into(), 11 * 60))
        );
        // Days last as many days, from midnight to midnight.
        shown.all_day = true;
        shown.end_date = "2026-10-11".into();
        let timing = EditorTiming::of_fields(&shown);
        let (start, end) = (shown.start().unwrap(), shown.end().unwrap());
        let saved = timing.new_event_times(start, end).unwrap();
        assert_eq!(saved.1 - saved.0, 3 * 86_400_000);
        assert_eq!(saved.0 % 86_400_000, 0);
    }

    /// Also over the hour the clocks change: it is saved as if its times were
    /// typed, or not at all with one that the clocks skip.
    #[test]
    fn a_new_event_opens_on_a_day_the_clocks_change() {
        use crate::calendar_editor::{EditorFields, EditorTiming, new_event_times};
        for day in ["2026-03-08", "2026-03-29", "2026-10-25", "2026-11-01"] {
            for start_minutes in (0..240).step_by(15) {
                for end_minutes in (start_minutes + 15..=300).step_by(15) {
                    let fields = EditorFields {
                        start_date: day.into(),
                        start_minutes,
                        end_date: day.into(),
                        end_minutes,
                        all_day: false,
                    };
                    let (start, end) = (fields.start().unwrap(), fields.end().unwrap());
                    assert_eq!(
                        EditorTiming::of_fields(&fields).new_event_times(start, end),
                        new_event_times(start, end),
                        "{fields:?}"
                    );
                }
            }
        }
    }

    /// Times marked in the hours, also to the end of the day.
    #[test]
    fn marked_hours_end_with_the_day() {
        use crate::calendar_editor::{EditorFields, EditorTiming};
        let marked = EditorFields::marked("2026-10-31", 22 * 60 + 15, 24 * 60).unwrap();
        assert_eq!((marked.start_minutes, marked.end_minutes), (1335, 0));
        assert_eq!(
            (&*marked.start_date, &*marked.end_date),
            ("2026-10-31", "2026-11-01")
        );
        let (start, end) = (marked.start().unwrap(), marked.end().unwrap());
        let saved = EditorTiming::of_fields(&marked).new_event_times(start, end);
        assert_eq!(saved.map(|(start, end)| end - start), Ok(105 * 60_000));
        let marked = EditorFields::marked("2026-10-09", 600, 615).unwrap();
        assert_eq!(marked.start_date, marked.end_date);
        assert_eq!(marked.end_minutes, 615);
        assert!(EditorFields::marked("", 600, 615).is_none());
    }

    /// A new event goes to the calendar asked for, and to none when that one
    /// takes no events.
    #[test]
    fn a_new_event_finds_its_place() {
        let mut state = LocalCalendarState::new(date(8));
        let mut read_only = source(12, 1, 1, None);
        read_only.read_only = true;
        state.sources = vec![
            LocalCalendarSource {
                is_default: true,
                ..source(10, 1, 1, None)
            },
            source(11, 1, 1, None),
            read_only,
            source(13, 2, 2, Some(("Alice Example", None))),
        ];
        let targets = editor_targets(&state, None, &HashSet::new(), "Calendar", "Local");
        let found = |place| target_at(&targets, place).map(|at| targets[at].label.to_string());
        assert_eq!(
            found(EventPlace::Calendar(11)).as_deref(),
            Some("Calendar 11")
        );
        assert_eq!(found(EventPlace::Calendar(12)), None);
        assert_eq!(
            found(EventPlace::Account(1)).as_deref(),
            Some("Calendar 10")
        );
        // Never one that someone else shares.
        assert_eq!(found(EventPlace::Account(2)), None);
        assert!(found(EventPlace::Calendar(13)).is_some());
        assert_eq!(found(EventPlace::ThisDevice).as_deref(), Some("Local"));
    }

    /// The question before an event goes names it in one line.
    #[test]
    fn a_question_names_an_event_in_one_line() {
        for (title, name) in [
            ("Planning", "Planning"),
            ("Planning\nof the\tyear ", "Planning of the year"),
            (
                "The quarterly planning with everyone from the design team",
                "The quarterly planning with everyone fr…",
            ),
            // No space before the mark.
            (
                "The quarterly planning with everyone a week earlier",
                "The quarterly planning with everyone a…",
            ),
            // Letters that are made of several characters stay whole.
            (
                "👩‍👩‍👧‍👦👩‍👩‍👧‍👦 Dinner with the whole big family at noon",
                "👩‍👩‍👧‍👦👩‍👩‍👧‍👦 Dinner with the whole big family at…",
            ),
        ] {
            assert_eq!(short_title(title), name);
        }
    }

    /// A copy says what its event says and is a new event: it doesn't repeat,
    /// has no answers of the guests and none of the event's own links.
    #[test]
    fn a_copied_event_is_a_new_one() {
        use flectar_mail_core::calendar::editor::EventEditorDetails;
        let guest = Address {
            name: Some("Guest".into()),
            email: "guest@calendar.example".into(),
        };
        let mut meeting = timed_editor_event(9, 14 * 60, 90);
        meeting.title = "Planning".into();
        meeting.location = "Room 2".into();
        meeting.description = "Agenda".into();
        meeting.account_id = 1;
        meeting.calendar_id = Some(11);
        meeting.recurrence = "FREQ=DAILY".into();
        meeting.recurrence_id = Some(1000);
        meeting.status = "CANCELLED".into();
        meeting.rsvp_status = "DECLINED".into();
        meeting.join_url = "https://meet.example/1".into();
        meeting.url = "https://calendar.example/1".into();
        let details = EventEditorDetails {
            categories: vec!["Work".into()],
            html: Some("<p><b>Agenda</b></p>".into()),
            rrule: Some("FREQ=DAILY".into()),
            has_overrides: true,
            floating: true,
            class: Some("PRIVATE".into()),
            free: true,
        };
        let copy = crate::event_copy::prefill(
            &meeting,
            details.clone(),
            vec![15],
            slice::from_ref(&guest),
        );
        assert_eq!(copy.place, Some(EventPlace::Calendar(11)));
        assert_eq!(
            (&*copy.title, &*copy.location, &*copy.notes),
            ("Planning", "Room 2", "Agenda")
        );
        assert_eq!(copy.attendees, "Guest <guest@calendar.example>");
        assert_eq!(copy.reminders, Some(vec![15]));
        assert_eq!(copy.link, None);
        assert_eq!(
            copy.details,
            EventEditorDetails {
                categories: details.categories.clone(),
                html: details.html.clone(),
                // A private event's copy is private too.
                class: Some("PRIVATE".into()),
                free: true,
                ..Default::default()
            }
        );
        let times = copy.times.unwrap();
        assert_eq!((times.start_minutes, times.end_minutes), (840, 930));
        assert_eq!(times.start_date, times.end_date);

        // Without an end it gets the half hour it is drawn with.
        meeting.given_end = None;
        meeting.calendar_id = None;
        let copy = crate::event_copy::prefill(&meeting, details.clone(), vec![], &[]);
        assert_eq!(copy.place, Some(EventPlace::Account(1)));
        assert_eq!(copy.times.unwrap().end_minutes, 870);

        // Days stay days, and the last one is the last one shown.
        let days = event(2, 9, 0, 3 * 1440, true);
        let copy = crate::event_copy::prefill(&days, details, vec![], &[]);
        assert_eq!(copy.place, Some(EventPlace::ThisDevice));
        let times = copy.times.unwrap();
        assert!(times.all_day);
        assert_eq!(
            (&*times.start_date, &*times.end_date),
            ("2026-10-09", "2026-10-11")
        );
        // Unticking All day gives the usual hour.
        assert_eq!((times.start_minutes, times.end_minutes), (540, 600));
    }

    #[test]
    fn followed_ends_keep_elapsed_time_across_both_dst_transitions() {
        use crate::calendar_editor::EditorTiming;
        for (month, day, hour) in [(3, 29, 1), (3, 29, 2), (10, 25, 1), (10, 25, 2)] {
            let start = NaiveDate::from_ymd_opt(2026, month, day)
                .unwrap()
                .and_hms_opt(hour, 30, 0)
                .unwrap();
            let timing = EditorTiming::default();
            let Some(end) = timing.followed_end(start) else {
                assert_eq!(
                    timing.new_event_times(start, start),
                    Err(EventTimeError::MissingLocalTime),
                );
                continue;
            };
            let start_ms = Local
                .from_local_datetime(&start)
                .earliest()
                .unwrap()
                .timestamp_millis();
            // Compare the displayed local end, not a naive +1h across a gap
            // or fold. In a fold the unchanged stored duration disambiguates it.
            assert_eq!(
                end,
                Local
                    .timestamp_millis_opt(start_ms + 3_600_000)
                    .single()
                    .unwrap()
                    .naive_local(),
            );
            assert_eq!(
                timing.new_event_times(start, end),
                Ok((start_ms, start_ms + 3_600_000))
            );
        }
    }

    #[test]
    fn editing_changes_only_what_the_user_changed() {
        let ten = NaiveTime::from_hms_opt(10, 0, 0).unwrap();
        let eleven = NaiveTime::from_hms_opt(11, 0, 0).unwrap();
        let start = date(8).and_time(ten);
        let end = date(8).and_time(eleven);
        let mut timed = timed_editor_event(8, 600, 60);
        timed.occurrence_start += 45_000;
        timed.given_end = timed.given_end.map(|end| end + 55_000);
        timed.end += ChronoDuration::seconds(55);
        // Saved as it opened, it keeps the seconds the editor hides.
        assert_eq!(
            timed.edited_times(&timed, start, end, false),
            Ok((timed.occurrence_start, timed.given_end)),
        );
        // Moved by its calendar while the editor was open, it stays so.
        let mut synced = timed.clone();
        synced.occurrence_start += 3_600_000;
        synced.given_end = synced.given_end.map(|end| end + 3_600_000);
        assert_eq!(
            synced.edited_times(&timed, start, end, false),
            Ok((synced.occurrence_start, synced.given_end)),
        );
        // Changing the end keeps the start its calendar gave it.
        let new_end = date(9).and_time(eleven);
        assert_eq!(
            synced.edited_times(&timed, start, new_end, true),
            Ok((
                synced.occurrence_start,
                Some(
                    Local
                        .from_local_datetime(&new_end)
                        .earliest()
                        .unwrap()
                        .timestamp_millis()
                )
            )),
        );
        // Moving the start keeps the current duration, including hidden seconds.
        let new_start = date(7).and_time(ten);
        let moved_start = Local
            .from_local_datetime(&new_start)
            .earliest()
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            synced.edited_times(&timed, new_start, end - ChronoDuration::days(1), false),
            Ok((
                moved_start,
                synced
                    .given_end
                    .map(|end| moved_start + end - synced.occurrence_start),
            )),
        );
        // Explicitly editing To leaves it fixed, even when it matches the
        // original visible end, preserving the stored end's hidden seconds.
        assert_eq!(
            synced.edited_times(&timed, new_start, end, true),
            Ok((moved_start, synced.given_end)),
        );
    }

    #[test]
    fn editing_preserves_missing_ends_until_an_end_is_chosen() {
        let mut point = timed_editor_event(8, 600, 0);
        point.given_end = None;
        let shown_end = point.editor_end();
        assert_eq!(shown_end, date(8).and_hms_opt(10, 0, 0).unwrap());
        let moved = date(9).and_hms_opt(11, 0, 0).unwrap();
        let (start, end) = point.edited_times(&point, moved, moved, false).unwrap();
        assert_eq!(end, None);
        let new_end = moved + ChronoDuration::minutes(30);
        assert_eq!(
            point.edited_times(&point, moved, new_end, true),
            Ok((start, Some(start + 30 * 60_000))),
        );
    }

    #[test]
    fn all_day_editor_uses_inclusive_dates_and_utc_midnights() {
        let all_day = event(2, 8, 0, 3 * 1440, true);
        let midnight = |day| date(day).and_time(NaiveTime::MIN);
        assert_eq!(all_day.editor_end(), midnight(10));
        assert_eq!(
            all_day.edited_times(&all_day, midnight(9), midnight(11), false),
            Ok((
                midnight(9).and_utc().timestamp_millis(),
                Some(midnight(12).and_utc().timestamp_millis())
            )),
        );
        // A one-day event ends at midnight on the following day.
        assert_eq!(
            all_day.edited_times(&all_day, midnight(9), midnight(9), true),
            Ok((
                midnight(9).and_utc().timestamp_millis(),
                Some(midnight(10).and_utc().timestamp_millis())
            )),
        );
        let mut no_end = event(3, 8, 0, 1440, true);
        no_end.given_end = None;
        assert_eq!(no_end.editor_end(), midnight(8));
        assert_eq!(
            no_end.edited_times(&no_end, midnight(9), midnight(9), false),
            Ok((midnight(9).and_utc().timestamp_millis(), None)),
        );
        assert_eq!(
            all_day.edited_times(&all_day, midnight(9), midnight(7), true),
            Err(EventTimeError::EndBeforeStart),
        );
    }

    #[test]
    fn new_events_accept_explicit_overnight_multi_day_and_short_ranges() {
        let start = date(8).and_hms_opt(23, 30, 0).unwrap();
        for end in [
            start + ChronoDuration::minutes(1),
            date(9).and_hms_opt(1, 0, 0).unwrap(),
            date(12).and_hms_opt(10, 15, 0).unwrap(),
        ] {
            assert_eq!(
                new_event_times(start, end),
                Ok((
                    Local
                        .from_local_datetime(&start)
                        .earliest()
                        .unwrap()
                        .timestamp_millis(),
                    Local
                        .from_local_datetime(&end)
                        .earliest()
                        .unwrap()
                        .timestamp_millis(),
                )),
            );
        }
        for end in [
            start,
            start - ChronoDuration::minutes(1),
            start - ChronoDuration::days(1),
        ] {
            assert_eq!(
                new_event_times(start, end),
                Err(EventTimeError::EndBeforeStart)
            );
        }
    }

    #[test]
    fn editing_rejects_an_end_before_the_current_start() {
        let opened = timed_editor_event(8, 600, 60);
        let mut synced = opened.clone();
        synced.occurrence_start = date(10)
            .and_time(NaiveTime::MIN)
            .and_utc()
            .timestamp_millis();
        assert_eq!(
            synced.edited_times(
                &opened,
                date(8).and_hms_opt(10, 0, 0).unwrap(),
                date(9).and_hms_opt(11, 0, 0).unwrap(),
                true,
            ),
            Err(EventTimeError::EndBeforeStart),
        );
    }

    #[test]
    fn local_endpoints_respect_daylight_saving_changes() {
        // Run in UTC as well as TZ=Europe/Copenhagen. Resolve the endpoints,
        // rather than adding 24 hours to the first timestamp.
        let start = NaiveDate::from_ymd_opt(2026, 3, 28)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let end = start + ChronoDuration::days(1);
        let (start_ms, end_ms) = new_event_times(start, end).unwrap();
        assert_eq!(
            start_ms,
            Local
                .from_local_datetime(&start)
                .earliest()
                .unwrap()
                .timestamp_millis()
        );
        assert_eq!(
            end_ms,
            Local
                .from_local_datetime(&end)
                .earliest()
                .unwrap()
                .timestamp_millis()
        );
        let gap = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(2, 30, 0)
            .unwrap();
        if Local.from_local_datetime(&gap).earliest().is_none() {
            assert_eq!(
                new_event_times(gap, end),
                Err(EventTimeError::MissingLocalTime)
            );
            assert_eq!(
                new_event_times(start, gap),
                Err(EventTimeError::MissingLocalTime)
            );
            let opened = event(1, 8, 600, 60, false);
            assert_eq!(
                opened.edited_times(&opened, gap, end, false),
                Err(EventTimeError::MissingLocalTime)
            );
        }
    }

    /// A calendar of an account, which it syncs through `connection_id`: its
    /// own, or one that `owner` shares with it.
    fn source(
        id: i64,
        account_id: i64,
        connection_id: i64,
        owner: Option<(&str, Option<&str>)>,
    ) -> LocalCalendarSource {
        LocalCalendarSource {
            id,
            account_id,
            provider: "jmap",
            name: format!("Calendar {id}"),
            color: String::new(),
            color_here: false,
            read_only: false,
            enabled: true,
            is_default: false,
            last_synced_at: None,
            connection_id,
            owner: owner.map(|(name, address)| CalendarOwner {
                name: name.into(),
                address: address.map(str::to_owned),
            }),
            plain_events_only: false,
            shared_in: false,
            others: false,
        }
    }

    #[test]
    fn new_events_start_in_a_calendar_of_the_users_own() {
        let mut state = LocalCalendarState::new(date(8));
        let account = |id, email: &str, shared| LocalCalendarAccount {
            id,
            name: String::new(),
            email: email.into(),
            provider: "generic".into(),
            shared,
        };
        state.accounts = vec![
            account(1, "team@calendar.example", true),
            account(2, "me@calendar.example", false),
        ];
        let source = |id, account_id, is_default| LocalCalendarSource {
            is_default,
            ..source(id, account_id, account_id, None)
        };
        let order = |state: &LocalCalendarState| {
            editor_targets(state, None, &HashSet::new(), "Calendar", "Local")
                .iter()
                .map(|target| target.calendar_id.to_string())
                .collect::<Vec<_>>()
        };
        state.sources = vec![
            source(10, 1, true),
            source(11, 1, false),
            source(20, 2, false),
            source(21, 2, true),
        ];
        // This device comes last, without a calendar id.
        assert_eq!(order(&state), ["21", "20", "10", "11", ""]);
        // Nor does one start in a calendar somebody shares by itself.
        state.sources[2].shared_in = true;
        state.sources[3].is_default = false;
        state.sources[3].shared_in = true;
        assert_eq!(order(&state), ["", "10", "11", "20", "21"]);
        state.sources[3].is_default = true;
        assert_eq!(order(&state)[..2], ["21", "10"]);
        // With calendars of a shared mailbox alone, an event stays here
        // unless the user picks one of them.
        state.sources.truncate(2);
        assert_eq!(order(&state), ["", "10", "11"]);
    }

    /// Those come after the user's own calendars, and after this device when
    /// the user has none, and are named with whose they are. An event of the
    /// account without a calendar never goes to one.
    #[test]
    fn events_go_to_someone_elses_calendar_only_when_the_user_chooses_it() {
        let mut state = LocalCalendarState::new(date(8));
        state.accounts = vec![LocalCalendarAccount {
            id: 1,
            name: String::new(),
            email: "me@calendar.example".into(),
            provider: "jmap".into(),
            shared: false,
        }];
        let alice = Some(("Alice Example", Some("alice@calendar.example")));
        let mine = LocalCalendarSource {
            is_default: true,
            ..source(11, 1, 1, None)
        };
        state.sources = vec![source(12, 1, 2, alice), mine];
        let targets = |state: &LocalCalendarState, editing: Option<&LocalCalendarEvent>| {
            editor_targets(state, editing, &HashSet::new(), "Calendar", "Local")
                .iter()
                .map(|target| (target.label.to_string(), target.organizer.to_string()))
                .collect::<Vec<_>>()
        };
        let [own, theirs, local] = [
            ("Calendar 11 · me@calendar.example", ""),
            ("Calendar 12 · Alice Example", "Alice Example"),
            ("Local", ""),
        ]
        .map(|(label, organizer)| (label.to_owned(), organizer.to_owned()));
        assert_eq!(
            targets(&state, None),
            [own.clone(), theirs.clone(), local.clone()]
        );
        let mut editing = LocalCalendarEvent {
            account_id: 1,
            calendar_id: Some(12),
            ..event(1, 8, 540, 60, false)
        };
        assert_eq!(
            targets(&state, Some(&editing)),
            std::slice::from_ref(&theirs)
        );
        editing.calendar_id = None;
        assert_eq!(targets(&state, Some(&editing)), [own]);
        state.sources.truncate(1);
        assert_eq!(
            targets(&state, Some(&editing)),
            std::slice::from_ref(&local)
        );
        assert_eq!(targets(&state, None), [local, theirs]);

        // Two of the same name go by their addresses too, and no server
        // sends invitations for someone without one.
        state.sources.extend([
            source(
                13,
                1,
                3,
                Some(("Alice Example", Some("alice@home.example"))),
            ),
            source(14, 1, 4, Some(("Alice Example", None))),
        ]);
        let theirs = targets(&state, None).split_off(1);
        assert_eq!(
            theirs,
            [
                ("Calendar 12", "Alice Example · alice@calendar.example"),
                ("Calendar 13", "Alice Example · alice@home.example"),
                ("Calendar 14", "Alice Example"),
            ]
            .map(|(name, whose)| {
                let organizer = if name == "Calendar 14" { "" } else { whose };
                (format!("{name} · {whose}"), organizer.to_owned())
            })
        );
    }

    /// Settings lists what others share with an account under its own
    /// calendars on their server, whose switch pauses them all.
    #[test]
    fn calendars_of_others_pause_with_the_accounts_own() {
        let mut state = LocalCalendarState::new(date(8));
        let alice = Some(("Alice Example", None));
        state.sources = vec![
            source(10, 1, 1, None),
            source(11, 1, 2, alice),
            source(12, 1, 3, None),
            source(20, 2, 4, alice),
        ];
        let connection = |id, account_id, kind, enabled| CalendarConnection {
            id,
            account_id,
            kind,
            base_url: String::new(),
            username: String::new(),
            enabled,
            last_error: None,
            calendars: Vec::new(),
            switches_to_jmap: false,
        };
        let (jmap, caldav) = (
            CalendarConnectionKind::Jmap,
            CalendarConnectionKind::Generic,
        );
        let paused = |own, other| {
            let connections = [
                connection(1, 1, jmap, own),
                connection(3, 1, caldav, other),
                connection(5, 2, jmap, true),
            ];
            paused_connections(&state, &connections)
        };
        assert!(paused(true, true).is_empty());
        assert_eq!(paused(false, true), HashSet::from([1, 2]));
        assert_eq!(paused(true, false), HashSet::from([3]));
    }

    /// An account heads its own calendars in the sidebar, and each person
    /// those they share with it, also when two of them have the same name.
    #[test]
    fn the_sidebar_heads_calendars_with_whose_they_are() {
        let mut state = LocalCalendarState::new(date(8));
        state.accounts = [(1, "Me"), (2, "Work")]
            .map(|(id, name)| LocalCalendarAccount {
                id,
                name: name.into(),
                email: format!("{id}@calendar.example"),
                provider: "jmap".into(),
                shared: false,
            })
            .into();
        let alice = "alice@calendar.example";
        state.sources = vec![
            source(10, 1, 1, None),
            source(11, 1, 4, None),
            source(12, 1, 2, Some(("Alice Example", Some(alice)))),
            source(13, 1, 2, Some(("Alice Example", Some(alice)))),
            source(14, 1, 3, Some(("Alice Example", None))),
            source(
                15,
                1,
                5,
                Some(("team@calendar.example", Some("team@calendar.example"))),
            ),
            source(20, 2, 6, None),
        ];
        let account = crate::AccountRow {
            initials: "M".into(),
            has_avatar: true,
            avatar_tone: 3,
            ..Default::default()
        };
        let rows = source_rows(
            &state,
            &HashMap::from([(1, account)]),
            &date_format::current(),
        );
        let headings = rows
            .iter()
            .filter(|row| row.group_start)
            .map(|row| {
                (
                    row.id,
                    row.owner_name.as_str(),
                    row.owner_address.as_str(),
                    row.initials.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            headings,
            [
                (10, "", "", "M"),
                (12, "Alice Example", alice, "AE"),
                (14, "Alice Example", "", "AE"),
                // An address known as the name isn't shown twice.
                (15, "team@calendar.example", "", "T"),
                (20, "", "", ""),
            ]
        );
        // Lists of calendars tell the two of the same name apart.
        let whose = rows.iter().map(|row| row.whose.as_str());
        assert_eq!(
            whose.collect::<Vec<_>>(),
            [
                "1@calendar.example",
                "1@calendar.example",
                "Alice Example · alice@calendar.example",
                "Alice Example · alice@calendar.example",
                "Alice Example",
                "team@calendar.example",
                "2@calendar.example",
            ]
        );
        // Each row has the user's account, whose picture heads only its own.
        assert!(rows[..6].iter().all(|row| row.account_name == "Me"));
        assert!(rows[0].has_avatar && !rows[2].has_avatar);
        assert_eq!(rows[0].avatar_tone, 3);
        assert_eq!(rows[2].avatar_tone, avatar_tone(alice));
        assert_eq!(rows[5].avatar_tone, avatar_tone("team@calendar.example"));

        // A shared mailbox's are someone else's too.
        state.accounts[1].shared = true;
        let rows = source_rows(&state, &HashMap::new(), &date_format::current());
        let theirs = rows.iter().filter(|row| row.someone_elses);
        assert_eq!(
            theirs.map(|row| row.id).collect::<Vec<_>>(),
            [12, 13, 14, 15, 20]
        );
    }

    /// Two lists tell nothing apart where all of an account's calendars are
    /// the user's own, or none is.
    #[test]
    fn only_an_account_with_calendars_of_both_kinds_lists_them_apart() {
        let listed = |sources: &[(i64, &'static str, bool, Option<&str>)]| {
            let mut state = LocalCalendarState::new(date(8));
            state.sources = sources
                .iter()
                .map(|&(id, provider, others, owner)| LocalCalendarSource {
                    provider,
                    others,
                    ..source(
                        id,
                        1,
                        if owner.is_some() { 2 } else { 1 },
                        owner.map(|owner| (owner, None)),
                    )
                })
                .collect();
            source_rows(&state, &HashMap::new(), &date_format::current())
                .iter()
                .map(|row| {
                    let list = row.list_key.split(':').next().unwrap_or_default();
                    (row.id, list.to_owned(), row.group_start, row.list_start)
                })
                .collect::<Vec<_>>()
        };
        let plain = |id, group_start| (id, String::new(), group_start, false);
        let mine = |id, first| (id, "calendars-mine".to_owned(), first, first);
        let other = |id, list_start| (id, "calendars-other".to_owned(), false, list_start);

        // One Google calendar, and an account whose list of calendars hasn't
        // been read since the app keeps whose they are.
        assert_eq!(listed(&[(1, "gmail", false, None)]), [plain(1, true)]);
        assert_eq!(
            listed(&[(1, "gmail", false, None), (2, "gmail", false, None)]),
            [plain(1, true), plain(2, false)]
        );
        for provider in ["gmail", "generic"] {
            assert_eq!(
                listed(&[
                    (1, provider, true, None),
                    (2, provider, false, None),
                    (3, provider, true, None),
                ]),
                [mine(2, true), other(1, true), other(3, false)],
                "{provider}"
            );
        }
        // A shared mailbox's are all someone else's.
        assert_eq!(
            listed(&[(1, "jmap", true, None), (2, "jmap", true, None)]),
            [plain(1, true), plain(2, false)]
        );
        // What a person shares stands under their name, and makes no lists.
        let alice = Some("Alice Example");
        assert_eq!(
            listed(&[(1, "jmap", false, None), (2, "jmap", true, alice)]),
            [plain(1, true), plain(2, true)]
        );
        assert_eq!(
            listed(&[
                (1, "generic", true, None),
                (2, "jmap", false, None),
                (3, "jmap", true, alice),
            ]),
            [mine(2, true), other(1, true), plain(3, true)]
        );
    }

    /// The answer to one is its owner's all the same.
    #[test]
    fn an_event_known_from_a_shared_mailboxs_mail_is_in_no_calendar_of_its() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let formats = date_format::current();
        let mut state = LocalCalendarState::new(date(8));
        state.accounts = [(1, true), (2, false)]
            .map(|(id, shared)| LocalCalendarAccount {
                id,
                name: String::new(),
                email: String::new(),
                provider: "generic".into(),
                shared,
            })
            .into();
        state.sources = vec![
            source(20, 2, 2, None),
            source(21, 2, 3, Some(("Alice Example", None))),
        ];
        for (account_id, calendar_id, someone_elses, in_shared_calendar) in [
            (1, Some(10), true, true),
            (1, None, true, false),
            (2, Some(20), false, false),
            // In one that someone shares with the account.
            (2, Some(21), true, true),
        ] {
            let event = LocalCalendarEvent {
                account_id,
                calendar_id,
                ..event(1, 8, 600, 60, false)
            };
            let row = event_row(&app, &state, &formats, &event);
            assert_eq!(
                (row.someone_elses, row.in_shared_calendar),
                (someone_elses, in_shared_calendar)
            );
            let named = if calendar_id == Some(21) {
                "Calendar 21 · Alice Example"
            } else if calendar_id == Some(20) {
                "Calendar 20"
            } else {
                ""
            };
            assert_eq!(row.calendar, named);
        }
        // One that only this device has names no server's calendar.
        let row = event_row(&app, &state, &formats, &event(1, 8, 600, 60, false));
        assert_eq!(
            (&*row.provider, &*row.calendar),
            ("local", "Local calendar")
        );
    }

    #[test]
    fn deletion_checks_the_selected_occurrence_and_its_current_rights() {
        let mut state = LocalCalendarState::new(date(8));
        let mut first = event(42, 8, 600, 60, false);
        first.is_local = false;
        first.recurrence_id = Some(1000);
        let mut second = first.clone();
        second.recurrence_id = Some(2000);
        state.events = vec![first, second];
        assert_eq!(state.deletion_target(42, "2000").unwrap().1, Some(2000));
        assert_eq!(state.deletion_target(42, "").unwrap().1, None);
        state.events[1].deletable = false;
        assert!(state.deletion_target(42, "2000").is_none());
        assert!(state.deletion_target(42, "3000").is_none());
        assert!(state.deletion_target(42, "invalid").is_none());
        assert!(state.deletion_target(43, "").is_none());
    }

    #[test]
    fn synced_events_take_their_rights_from_the_core() {
        let mut event = CalendarEvent {
            id: 1,
            account_id: 1,
            message_id: None,
            summary: Some("Appointment".into()),
            location: None,
            organizer: None,
            description: None,
            attendees: Vec::new(),
            join_url: None,
            url: None,
            rsvp_status: None,
            is_local: false,
            editable: true,
            deletable: true,
            calendar_id: Some(1),
            rrule: None,
            starts_at: 1_000,
            ends_at: None,
            all_day: false,
            status: None,
            method: None,
            invited: false,
            answerable: false,
            removable: false,
            private: false,
            owner: None,
            recurrence_id: None,
        };
        let shown = core_calendar_event(event.clone());
        assert!(shown.editable && !shown.answerable && !shown.private);
        assert!(shown.deletable && !shown.removable);
        assert_eq!(shown.given_end, None);
        assert_eq!(shown.editor_end().date(), shown.date);
        // One occurrence of a series asks which events the change is for.
        event.rrule = Some("FREQ=WEEKLY".into());
        event.recurrence_id = Some(event.starts_at);
        assert!(core_calendar_event(event.clone()).deletable);
        event.deletable = false;
        let restricted = core_calendar_event(event.clone());
        assert!(restricted.editable && !restricted.deletable);
        event.editable = false;
        // The core says which invitations the user may answer, and which
        // cancelled events they may take out of their calendar.
        event.invited = true;
        assert!(!core_calendar_event(event.clone()).answerable);
        event.answerable = true;
        event.private = true;
        let theirs = core_calendar_event(event.clone());
        assert!(theirs.answerable && theirs.private);
        event.status = Some("CANCELLED".into());
        event.removable = true;
        let cancelled = core_calendar_event(event.clone());
        assert!(!cancelled.editable && cancelled.removable && !cancelled.deletable);
        event.is_local = true;
        event.editable = true;
        event.deletable = true;
        event.removable = false;
        event.all_day = true;
        let local = core_calendar_event(event);
        assert!(local.deletable && !local.removable);
        assert_eq!(local.editor_end().date(), local.date);
    }

    #[test]
    fn agenda_orders_busy_days_and_preserves_simultaneous_events() {
        let mut state = LocalCalendarState::new(date(8));
        state.events = vec![
            event(3, 8, 600, 30, false),
            event(1, 8, 0, 1440, true),
            event(2, 8, 600, 30, false),
            event(4, 9, 480, 30, false),
        ];
        let days = agenda_occurrences(&state);
        assert_eq!(
            days[&date(8)]
                .iter()
                .map(|row| state.events[row.event_index].id)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(days[&date(9)].len(), 1);
        state.events = (0..1500).map(|id| event(id, 8, 600, 30, false)).collect();
        assert_eq!(agenda_occurrences(&state)[&date(8)].len(), 1500);
    }

    #[test]
    fn agenda_splits_overnight_and_all_day_events_with_exclusive_ends() {
        let mut state = LocalCalendarState::new(date(8));
        state.events = vec![
            event(1, 8, 1380, 120, false),
            event(2, 8, 0, 2880, true),
            event(3, 8, 1380, 60, false),
        ];
        let days = agenda_occurrences(&state);
        assert_eq!(days[&date(8)].len(), 3);
        assert_eq!(days[&date(9)].len(), 2);
        assert!(!days.contains_key(&date(10)));
        let overnight = days[&date(9)]
            .iter()
            .find(|row| state.events[row.event_index].id == 1)
            .unwrap();
        assert_eq!((overnight.start_minutes, overnight.end_minutes), (0, 60));
        let midnight = days[&date(8)]
            .iter()
            .find(|row| state.events[row.event_index].id == 3)
            .unwrap();
        assert_eq!(midnight.end_minutes, 1440);
    }

    #[test]
    fn agenda_clips_events_to_month_and_filters_without_changing_sources() {
        let mut state = LocalCalendarState::new(date(8));
        let mut carry = event(1, 1, 0, 2880, true);
        carry.date -= ChronoDuration::days(1);
        state.events = vec![
            carry,
            event(2, 31, 1380, 120, false),
            event(3, 8, 600, 30, false),
        ];
        state.events[2].calendar_id = Some(12);
        state.sources.push(LocalCalendarSource {
            id: 12,
            account_id: 0,
            provider: "generic",
            name: "Work".into(),
            color: String::new(),
            color_here: false,
            read_only: true,
            enabled: true,
            is_default: false,
            last_synced_at: None,
            connection_id: 0,
            owner: None,
            plain_events_only: false,
            shared_in: false,
            others: false,
        });
        let days = agenda_occurrences(&state);
        assert_eq!(days.keys().next(), Some(&date(1)));
        assert_eq!(days.keys().last(), Some(&date(31)));
        state.agenda_hidden.insert(12);
        assert!(!agenda_occurrences(&state).contains_key(&date(8)));
        assert!(state.sources[0].enabled);
        state.agenda_hidden.insert(-1);
        assert!(agenda_occurrences(&state).is_empty());
        state.agenda_hidden.clear();
        state.sources[0].enabled = false;
        assert!(!agenda_occurrences(&state).contains_key(&date(8)));
    }

    #[test]
    fn agenda_navigation_and_mode_changes_preserve_the_browsed_month() {
        let mut state = LocalCalendarState::new(date(8));
        state.set_view("agenda");
        state.navigate("period", 2);
        assert_eq!(
            state.visible_month,
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
        );
        state.navigate("month", 1);
        assert_eq!(
            state.selected_date,
            NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()
        );
        state.set_view("month");
        assert_eq!(state.visible_month, state.selected_date);
        state.set_view("week");
        state.navigate("month", 1);
        state.set_view("agenda");
        assert_eq!(
            state.selected_date,
            NaiveDate::from_ymd_opt(2027, 2, 1).unwrap()
        );
        state.set_view("invalid");
        assert_eq!(state.view_mode, "week");
        state.navigate("period", 1);
        assert_eq!(state.selected_date.day(), 8);
    }

    #[test]
    fn the_day_view_moves_by_a_day_and_follows_its_month() {
        let mut state = LocalCalendarState::new(date(31));
        state.set_view("day");
        assert_eq!(state.view_mode, "day");
        assert_eq!(state.selected_date, date(31));
        state.navigate("period", 1);
        let next = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        assert_eq!((state.selected_date, state.visible_month), (next, next));
        state.navigate("period", -2);
        assert_eq!(
            (state.selected_date, state.visible_month),
            (date(30), date(1))
        );

        // The small month beside it turns its pages without moving the day.
        state.navigate("month", 2);
        assert_eq!(state.selected_date, date(30));
        state.set_view("day");
        assert_eq!(state.visible_month, date(1));
    }

    struct Headless(Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn agenda_projection_updates_now_without_losing_occurrences_or_model_identity() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let mut state = LocalCalendarState::new(date(8));
        state.events = vec![
            event(1, 8, 0, 1440, true),
            event(2, 8, 540, 30, false),
            event(2, 9, 540, 30, false),
            event(3, 8, 720, 30, false),
        ];
        apply_agenda(
            &app,
            &state,
            date(8),
            NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
        );
        let model = app.get_calendar_agenda_rows();
        let rows: Vec<_> = model.iter().collect();
        assert_eq!(
            rows.iter().map(|row| row.kind.as_str()).collect::<Vec<_>>(),
            [
                "day", "event", "event", "now", "event", "day", "event", "end"
            ]
        );
        assert_eq!(rows[3].time_label, "10:00");
        assert_ne!(rows[2].key, rows[6].key); // recurring occurrences share a database id
        assert_eq!(rows[4].previous_event, 2);
        assert_eq!(rows[2].next_event, 4);
        apply_agenda(
            &app,
            &state,
            date(8),
            NaiveTime::from_hms_opt(13, 0, 0).unwrap(),
        );
        assert_eq!(app.get_calendar_agenda_rows(), model);
        let rows: Vec<_> = model.iter().collect();
        assert_eq!(rows[4].kind, "now");
        assert_eq!(rows[4].time_label, "13:00");
        state.selected_date = date(9);
        apply_agenda(
            &app,
            &state,
            date(8),
            NaiveTime::from_hms_opt(13, 0, 0).unwrap(),
        );
        assert_eq!(app.get_calendar_agenda_anchor(), rows[5].offset);
        // Today still gets a marker when there are only events on another day.
        state.events.retain(|event| event.date != date(8));
        apply_agenda(
            &app,
            &state,
            date(8),
            NaiveTime::from_hms_opt(13, 0, 0).unwrap(),
        );
        assert!(model.iter().any(|row| row.kind == "now"));
        state.agenda_hidden.insert(-1);
        apply_agenda(
            &app,
            &state,
            date(8),
            NaiveTime::from_hms_opt(13, 0, 0).unwrap(),
        );
        assert_eq!(model.row_count(), 0);
        assert_eq!(app.get_calendar_agenda_event_count(), 0);
        assert_eq!(app.get_calendar_agenda_filter_count(), 1);
    }

    /// An event over several days shows on each of them in every view, also
    /// when it began in an earlier week (#394).
    #[test]
    fn multi_day_events_reach_every_view() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        // All day from Monday Oct 5 through Saturday Oct 17, and a timed
        // event from Tuesday Oct 13, 23:00 to 01:00.
        let mut state = LocalCalendarState::new(date(14));
        state.events = vec![
            event(1, 5, 0, 13 * 24 * 60, true),
            event(2, 13, 23 * 60, 120, false),
        ];
        apply_calendar(&app, &state, date(14));

        let bars: Vec<_> = app.get_calendar_week_bars().iter().collect();
        assert_eq!(
            bars.iter()
                .map(|bar| (
                    bar.column,
                    bar.span,
                    bar.continues_before,
                    bar.continues_after
                ))
                .collect::<Vec<_>>(),
            [(0, 6, true, false)]
        );
        assert_eq!(app.get_calendar_week_lanes(), 1);
        let blocks: Vec<_> = app
            .get_calendar_timed_blocks()
            .iter()
            .map(|block| (block.column, block.start_minutes, block.end_minutes))
            .collect();
        assert_eq!(blocks, [(1, 23 * 60, 1440), (2, 0, 60)]);
        let week_days: Vec<_> = app.get_calendar_week_days().iter().collect();
        assert_eq!(week_days[2].events.row_count(), 2);
        assert_eq!(week_days[6].events.row_count(), 0);
        assert_eq!(app.get_calendar_selected_day_events().row_count(), 2);
        assert!(app.get_calendar_selected_date_has_events());

        state.set_view("day");
        apply_calendar(&app, &state, date(14));
        let bars: Vec<_> = app.get_calendar_week_bars().iter().collect();
        assert_eq!(
            bars.iter()
                .map(|bar| (
                    bar.column,
                    bar.span,
                    bar.continues_before,
                    bar.continues_after
                ))
                .collect::<Vec<_>>(),
            [(0, 1, true, true)]
        );
        let blocks: Vec<_> = app
            .get_calendar_timed_blocks()
            .iter()
            .map(|block| (block.column, block.start_minutes, block.end_minutes))
            .collect();
        assert_eq!(blocks, [(0, 0, 60)]);
        let shown: Vec<_> = app.get_calendar_week_days().iter().collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].iso_date, "2026-10-14");
        assert_eq!(shown[0].events.row_count(), 2);
        assert_eq!(
            app.get_calendar_period_title(),
            date_format::current().date(DateStyle::WeekdayMedium, date(14))
        );
        let samples = app.get_calendar_date_samples();
        assert!(
            samples
                .lines()
                .any(|line| line == date_format::current().date(DateStyle::WeekdayMedium, date(21)))
        );
        assert!(app.get_calendar_now_minutes() >= 0);
        apply_calendar(&app, &state, date(15));
        assert_eq!(app.get_calendar_now_minutes(), -1);

        state.set_view("month");
        apply_calendar(&app, &state, date(14));
        // October 2026's grid starts on Monday Sep 28.
        let bars: Vec<_> = app
            .get_calendar_month_bars()
            .iter()
            .filter(|bar| bar.event.id == 1)
            .map(|bar| {
                (
                    bar.row,
                    bar.column,
                    bar.span,
                    bar.continues_before,
                    bar.continues_after,
                )
            })
            .collect();
        assert_eq!(bars, [(1, 0, 7, false, true), (2, 0, 6, true, false)]);
        let overnight: Vec<_> = app
            .get_calendar_month_bars()
            .iter()
            .filter(|bar| bar.event.id == 2)
            .map(|bar| (bar.row, bar.column, bar.span, bar.lane, bar.time_label))
            .collect();
        assert_eq!(overnight, [(2, 1, 2, 1, "23:00".into())]);
        assert_eq!(
            app.get_calendar_month_row_lanes()
                .iter()
                .collect::<Vec<_>>(),
            [0, 1, 2, 0, 0, 0]
        );
        let days: Vec<_> = app.get_calendar_month_days().iter().collect();
        let covered: Vec<_> = days
            .iter()
            .filter(|day| day.has_events)
            .map(|day| day.day.to_string())
            .collect();
        assert_eq!(
            covered,
            [
                "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17"
            ]
        );
        // Tuesday Oct 13 holds the bar in lane 0 and the timed one in lane 1.
        assert_eq!(days[15].more_from.iter().collect::<Vec<_>>(), [2, 1, 0]);
    }

    /// What the filter hides is hidden in every view, whichever it was
    /// hidden in, and the other calendars stay.
    #[test]
    fn the_filter_holds_in_every_view() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut state = LocalCalendarState::new(date(14));
        // Two events in the calendar Work on the chosen day and one the day
        // after, and one on this device on the chosen day.
        state.events = vec![
            event(1, 14, 0, 24 * 60, true),
            event(2, 14, 9 * 60, 30, false),
            event(3, 15, 9 * 60, 30, false),
            event(4, 14, 10 * 60, 30, false),
        ];
        for event in &mut state.events[..3] {
            event.calendar_id = Some(12);
        }
        state.sources.push(LocalCalendarSource {
            id: 12,
            account_id: 0,
            provider: "generic",
            name: "Work".into(),
            color: String::new(),
            color_here: false,
            read_only: false,
            enabled: true,
            is_default: false,
            last_synced_at: None,
            connection_id: 0,
            owner: None,
            plain_events_only: false,
            shared_in: false,
            others: false,
        });
        let shown = |app: &AppWindow| {
            let ids = |mut ids: Vec<i32>| {
                ids.sort_unstable();
                ids
            };
            let day = &app.get_calendar_month_days().row_data(16).unwrap();
            assert_eq!(day.day, "14");
            let days = app.get_calendar_month_days();
            [
                ids(app
                    .get_calendar_month_bars()
                    .iter()
                    .map(|bar| bar.event.id)
                    .collect()),
                ids(day.events.iter().map(|event| event.id).collect()),
                ids(app
                    .get_calendar_week_bars()
                    .iter()
                    .map(|bar| bar.event.id)
                    .chain(
                        app.get_calendar_timed_blocks()
                            .iter()
                            .map(|block| block.event.id),
                    )
                    .collect()),
                ids(app
                    .get_calendar_selected_day_events()
                    .iter()
                    .map(|event| event.id)
                    .collect()),
                ids(app
                    .get_calendar_agenda_rows()
                    .iter()
                    .filter(|row| row.kind == "event")
                    .map(|row| row.event.id)
                    .collect()),
                // The days with a dot.
                days.iter()
                    .filter(|day| day.has_events)
                    .map(|day| day.day.parse().unwrap())
                    .collect(),
            ]
        };
        let everything = [
            vec![1, 2, 3, 4],
            vec![1, 2, 4],
            vec![1, 2, 3, 4],
            vec![1, 2, 4],
            vec![1, 2, 3, 4],
            vec![14, 15],
        ];
        apply_calendar(&app, &state, date(14));
        assert_eq!(shown(&app), everything);
        assert_eq!(app.get_calendar_agenda_filter_count(), 0);

        let filter = |state: &mut LocalCalendarState, id, shown| {
            filter_calendar(&app, None, runtime.handle(), state, id, shown);
        };
        state.set_view("agenda");
        filter(&mut state, Some(12), false);
        for view in ["agenda", "month", "week"] {
            state.set_view(view);
            apply_calendar(&app, &state, date(14));
            let rest = [vec![4], vec![4], vec![4], vec![4], vec![4], vec![14]];
            assert_eq!(shown(&app), rest, "{view}");
            assert_eq!(app.get_calendar_agenda_filter_count(), 1, "{view}");
        }
        assert!(state.sources[0].enabled);

        filter(&mut state, Some(ON_THIS_DEVICE), false);
        assert_eq!(shown(&app), [const { Vec::<i32>::new() }; 6]);
        assert!(!app.get_calendar_selected_date_has_events());
        filter(&mut state, Some(12), true);
        assert_eq!(shown(&app)[0], [1, 2, 3]);
        filter(&mut state, None, true);
        assert_eq!(shown(&app), everything);
        assert_eq!(app.get_calendar_agenda_filter_count(), 0);
    }

    /// The next start finds the filter as it was left.
    #[test]
    fn the_filter_is_kept_for_the_next_start() {
        let inbox = crate::reader_window_tests::inbox();
        let core = inbox.state.borrow().core.clone().unwrap();
        let runtime = inbox.runtime.handle();
        let filter = |id, shown| {
            let mut state = LocalCalendarState::new(date(8));
            filter_calendar(&inbox.app, Some(&core), runtime, &mut state, id, shown);
        };
        // A start opens the calendar with a snapshot. What changes after
        // that is read by itself.
        let started = || {
            let mut state = LocalCalendarState::new(date(8));
            // The calendar's store opens in a task, which only the runtime
            // itself runs, not its handle.
            let snapshot = inbox
                .runtime
                .block_on(crate::startup::load_startup_calendar_snapshot(
                    &core,
                    &[],
                    date(1),
                    date(8),
                ));
            state.keep_hidden(snapshot.hidden_calendars);
            let opened = std::mem::take(&mut state.agenda_hidden);
            refresh_calendar_events(&core, runtime, &mut state, &[]).unwrap();
            assert_eq!(state.agenda_hidden, opened);
            opened
        };
        assert!(started().is_empty());
        filter(Some(ON_THIS_DEVICE), false);
        assert_eq!(started(), HashSet::from([ON_THIS_DEVICE]));
        filter(Some(ON_THIS_DEVICE), true);
        assert!(started().is_empty());
        filter(Some(ON_THIS_DEVICE), false);
        filter(None, true);
        assert!(started().is_empty());

        // Not read, what is known stays.
        let mut state = LocalCalendarState::new(date(8));
        state.agenda_hidden.insert(12);
        state.keep_hidden(None);
        assert_eq!(state.agenda_hidden, HashSet::from([12]));
    }

    /// The day on screen keeps its events, each once, as the small month beside
    /// it is turned, and what lies between the two isn't read.
    #[test]
    fn the_shown_day_keeps_its_events_as_the_small_month_turns() {
        let inbox = crate::reader_window_tests::inbox();
        let core = inbox.state.borrow().core.clone().unwrap();
        let runtime = &inbox.runtime;
        let at = |date: NaiveDate| {
            let noon = date.and_hms_opt(12, 0, 0).unwrap();
            Local
                .from_local_datetime(&noon)
                .earliest()
                .unwrap()
                .timestamp_millis()
        };
        let day = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        for (summary, start, end) in [
            ("Review", day(3, 10), day(3, 10)),
            ("Between", day(6, 10), day(6, 10)),
            ("Later", day(10, 10), day(10, 10)),
            ("Exhibition", day(3, 1), day(12, 1)),
        ] {
            runtime
                .block_on(
                    core.create_event(flectar_mail_core::models::CreateEventArgs {
                        account_id: 0,
                        calendar_id: None,
                        summary: summary.into(),
                        description: None,
                        location: None,
                        join_url: None,
                        starts_at: at(start),
                        ends_at: at(end) + 3_600_000,
                        all_day: false,
                        attendees: Vec::new(),
                        url: None,
                    }),
                )
                .unwrap();
        }
        let mut state = LocalCalendarState::new(day(3, 10));
        state.set_view("day");
        let mut shown = |turns| {
            state.navigate("month", turns);
            let events =
                runtime.block_on(load_shown_events(&core, state.visible_month, day(3, 10)));
            let mut titles: Vec<_> = events
                .unwrap()
                .into_iter()
                .map(|event| event.title)
                .collect();
            titles.sort();
            titles
        };
        assert_eq!(shown(0), ["Exhibition", "Review"]);
        assert_eq!(shown(7), ["Exhibition", "Later", "Review"]);
    }

    /// Events read in the background for another day don't replace those of the
    /// day on screen, also when the small month is back where it was.
    #[test]
    fn events_read_for_another_day_are_not_taken() {
        let day = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        let mut state = LocalCalendarState::new(day(3, 10));
        state.selected_date = day(9, 10);
        state.events = vec![event(1, 10, 600, 60, false)];
        let ids = |state: &LocalCalendarState| -> Vec<i32> {
            state.events.iter().map(|event| event.id).collect()
        };
        let read = vec![event(2, 10, 600, 60, false)];
        state.take_events(day(3, 1), day(3, 10), read.clone());
        assert_eq!(ids(&state), [1]);
        state.take_events(day(3, 1), day(9, 10), read);
        assert_eq!(ids(&state), [2]);
    }

    /// Switched on in the sidebar, a calendar shows, also if the filter hid
    /// it before. Switched off, it changes nothing in the filter.
    #[test]
    fn a_calendar_switched_on_is_out_of_the_filter() {
        let inbox = crate::reader_window_tests::inbox();
        let core = inbox.state.borrow().core.clone().unwrap();
        // The calendar's store opens in a task, which a handle doesn't run.
        let runtime = &inbox.runtime;
        runtime
            .block_on(core.file_core().calendar_db.write(|conn| {
                conn.execute_batch(
                    "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                     VALUES (1, 1, 'generic', 'https://dav.example.test/');
                     INSERT INTO calendars (id, account_id, connection_id, url)
                     VALUES (12, 1, 1, 'https://dav.example.test/work/');",
                )?;
                Ok(())
            }))
            .unwrap();
        let hidden = || runtime.block_on(core.hidden_calendars()).unwrap();
        for id in [12, ON_THIS_DEVICE] {
            runtime
                .block_on(core.filter_calendar(Some(id), false))
                .unwrap();
        }
        runtime
            .block_on(core.set_calendar_enabled(12, false))
            .unwrap();
        assert_eq!(hidden(), HashSet::from([12, ON_THIS_DEVICE]));
        runtime
            .block_on(core.set_calendar_enabled(12, true))
            .unwrap();
        assert_eq!(hidden(), HashSet::from([ON_THIS_DEVICE]));
    }

    /// Before Slint 1.19, the software renderer panicked when it painted a
    /// rectangle reaching past ±32767 physical pixels (#35). Synced timed
    /// events can span weeks, and go in the all-day strip.
    #[test]
    fn week_view_paints_multi_week_timed_events() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.window()
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::AccountRow {
                id: 1,
                ..Default::default()
            },
        ])));
        app.set_active_view("calendar".into());
        let (width, height) = (2560, 1800);
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.show().unwrap();
        let mut state = LocalCalendarState::new(date(8));
        state.events = vec![event(1, 8, 540, 28 * 24 * 60, false)];
        apply_calendar(&app, &state, date(8));
        assert_eq!(app.get_calendar_view_mode(), "week");
        assert_eq!(app.get_calendar_week_bars().row_count(), 1);
        assert_eq!(app.get_calendar_timed_blocks().row_count(), 0);
        let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
        window.draw_if_needed(|r| {
            r.render(&mut pixels, width as usize);
        });
        app.hide().unwrap();
    }

    fn week_window() -> (
        AppWindow,
        std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    ) {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::AccountRow {
                id: 1,
                ..Default::default()
            },
        ])));
        app.set_active_view("calendar".into());
        (app, window)
    }

    #[test]
    fn week_now_line_follows_the_displayed_week() {
        let (app, window) = week_window();
        let (width, height) = (1280u32, 800u32);
        app.window()
            .set_size(slint::PhysicalSize::new(width, height));
        app.show().unwrap();
        let today = date(14);
        let mut state = LocalCalendarState::new(today);
        apply_calendar(&app, &state, today);
        assert!((0..24 * 60).contains(&app.get_calendar_now_minutes()));

        // How many pixels of each row the line changes, whatever the look's
        // colors are.
        let draw = |minutes| {
            app.set_calendar_now_minutes(minutes);
            let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut pixels, width as usize);
            });
            pixels
        };
        let without = draw(-1);
        let changed = |minutes| {
            draw(minutes)
                .chunks(width as usize)
                .zip(without.chunks(width as usize))
                .map(|(with, without)| with.iter().zip(without).filter(|(a, b)| a != b).count())
                .collect::<Vec<_>>()
        };
        // Hours the week view opens on.
        let ten = changed(10 * 60);
        let week = *ten.iter().max().unwrap();
        assert!(week > width as usize / 2, "the line crosses the week");
        let rows = |least: usize| ten.iter().filter(|changed| **changed >= least).count();
        assert_eq!(rows(week / 2), 1, "it is thin over the other days");
        assert_eq!(rows(week / 8), 2, "and thicker over today");
        assert!(rows(1) > 2, "where a dot starts it");
        let row = |rows: &[usize]| rows.iter().position(|changed| *changed == week).unwrap();
        assert!(row(&changed(11 * 60)) > row(&ten));

        // An event's title stays whole: struck through it reads as cancelled.
        state.events = vec![event(1, 14, 600, 60, false)];
        apply_calendar(&app, &state, today);
        let title = app.global::<crate::AppTheme>().get_title().to_argb_u8();
        let without = draw(-1);
        // How far the pixel is from the title's color. Where a letter covers
        // all but a hundredth of it, the ground decides how that rounds.
        let off_ink = |p: &slint::Rgb8Pixel| {
            let red = p.r.abs_diff(title.red);
            red.max(p.g.abs_diff(title.green))
                .max(p.b.abs_diff(title.blue))
        };
        for minutes in (600..630).step_by(3) {
            let with = draw(minutes);
            assert!(with != without);
            assert!(
                without
                    .iter()
                    .zip(&with)
                    .all(|(before, after)| off_ink(before) > 0 || off_ink(after) <= 1),
                "at minute {minutes}"
            );
        }

        state.navigate("period", 1);
        apply_calendar(&app, &state, today);
        assert_eq!(app.get_calendar_now_minutes(), -1);
        app.hide().unwrap();
    }

    #[test]
    fn the_current_time_moves_in_the_calendar_on_screen() {
        let (app, _window) = week_window();
        let today = date(14);
        let at = |hour, minute| today.and_hms_opt(hour, minute, 30).unwrap();
        let mut state = LocalCalendarState::new(today);
        apply_calendar(&app, &state, today);
        follow_time(&app, &state, at(0, 0));
        assert_eq!(app.get_calendar_now_minutes(), 0);
        follow_time(&app, &state, at(23, 59));
        assert_eq!(app.get_calendar_now_minutes(), 23 * 60 + 59);

        // Nothing moves where nobody sees it.
        app.set_render_suspended(true);
        follow_time(&app, &state, at(9, 0));
        app.set_render_suspended(false);
        app.set_active_view("mail".into());
        follow_time(&app, &state, at(9, 0));
        app.set_active_view("calendar".into());
        assert_eq!(app.get_calendar_now_minutes(), 23 * 60 + 59);

        // Another week has no line, and the time passing brings none.
        state.navigate("period", -1);
        apply_calendar(&app, &state, today);
        follow_time(&app, &state, at(9, 0));
        assert_eq!(app.get_calendar_now_minutes(), -1);

        state.navigate("period", 1);
        state.events = vec![event(1, 14, 600, 60, false)];
        state.set_view("agenda");
        apply_calendar(&app, &state, today);
        let now = || {
            app.get_calendar_agenda_rows()
                .iter()
                .find(|row| row.kind == "now")
                .unwrap()
                .time_label
        };
        follow_time(&app, &state, at(9, 0));
        let nine = now();
        follow_time(&app, &state, at(9, 1));
        assert_ne!(now(), nine);
    }
}
