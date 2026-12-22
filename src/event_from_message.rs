//! A message and the calendar (#260). "Create event…" in a message's menu
//! opens the calendar's editor in the main window with the message's subject
//! as the title, the people on it to invite, what its sender wrote as the
//! description, and the day and time its text gives, which
//! [`crate::date_format::finder`] finds. The event keeps the message's
//! `mid:` address (RFC 2392) as its URL, as other calendar apps do, and its
//! details open the message from it.

use super::*;
use crate::calendar::EventPrefill;
use crate::calendar_editor::EditorFields;
use crate::date_format::finder::{self, FoundTime};
use chrono::NaiveDateTime;
use flectar_mail_core::models::{Address, EventFromMessage, LinkedMessage};

/// How long an event lasts when the message gives no end, as Thunderbird's
/// events made from a message do.
const MINUTES: i64 = 60;

/// How many contacts the attendees field suggests, as a composer's
/// recipient fields do.
const SUGGESTIONS: i64 = 6;

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    calendar: Rc<RefCell<LocalCalendarState>>,
    runtime: tokio::runtime::Handle,
    /// The contacts the attendees field suggests, in the order shown.
    suggestions: RefCell<Vec<Address>>,
    /// Counts the lookups of suggestions, so an earlier answer is dropped.
    lookups: Cell<u64>,
}

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
}

fn with_controller(f: impl FnOnce(&Rc<Controller>)) {
    let controller = CONTROLLER.with(|slot| slot.borrow().clone());
    if let Some(controller) = controller {
        f(&controller);
    }
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    calendar: &Rc<RefCell<LocalCalendarState>>,
    runtime: &tokio::runtime::Handle,
) {
    CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(Controller {
            app: app.as_weak(),
            state: Rc::clone(state),
            calendar: Rc::clone(calendar),
            runtime: runtime.clone(),
            suggestions: RefCell::default(),
            lookups: Cell::new(0),
        }));
    });
    attach(&ReaderRef::main(app));
    app.global::<MessageEvent>().on_open(|link| {
        with_controller(|controller| controller.open(link.to_string()));
    });
    let form = app.global::<CalendarEditorForm>();
    form.on_attendees_edited(|text| {
        with_controller(|controller| controller.attendees_edited(&text));
    });
    form.on_select_attendee(|index| {
        with_controller(|controller| controller.select_attendee(index));
    });
    form.on_dismiss_attendee_suggestions(|| {
        with_controller(|controller| controller.suggest(Vec::new()));
    });
}

/// "Create event…" in a reader's menu.
pub(super) fn attach(reader: &ReaderRef) {
    let host = reader.host();
    reader.global::<MessageEvent>().on_create(move || {
        with_controller(|controller| controller.create(&host));
    });
}

impl Controller {
    fn core(&self) -> Option<CoreMailSource> {
        self.state.borrow().core.clone()
    }

    /// Read the message a reader shows, then open the editor with it.
    fn create(&self, host: &ReaderHost) {
        let Some(core) = self.core() else {
            return;
        };
        let key = host.key();
        let Some(row) = crate::reader_host::row(&self.state, key)
            .as_ref()
            .and_then(MailTarget::of)
        else {
            return;
        };
        // The message shown, or while its conversation loads, the newest.
        let target = match crate::reader_host::shown_conversation_message(&self.state, key) {
            Some(id) => MailTarget::Message {
                id,
                thread_id: row.thread_id(),
            },
            None => row,
        };
        let host = host.clone();
        let task = self
            .runtime
            .spawn(async move { core.event_from_message(target).await });
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            let Some(reader) = host.upgrade() else {
                return;
            };
            match result {
                Ok(found) => with_controller(|controller| controller.show(&reader, found)),
                Err(error) => crate::undo::tell(
                    reader.app(),
                    UiMessage::detail("Could not load the message: {}", error),
                ),
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }

    /// The calendar in the main window, on the event's day, with the editor
    /// open on what the message says. An event being written there stays,
    /// unless it is as it opened.
    fn show(&self, reader: &ReaderRef, found: EventFromMessage) {
        let app = reader.app();
        reader.raise_main();
        if app.get_calendar_editor_open() && !app.global::<CalendarEditorForm>().invoke_unchanged()
        {
            app.set_active_view("calendar".into());
            crate::undo::tell(
                app,
                UiMessage::plain("Save or close the event you're editing first."),
            );
            return;
        }
        let now = Local::now().naive_local();
        let sent = Local
            .timestamp_millis_opt(found.sent_at)
            .earliest()
            .map_or(now, |sent| sent.naive_local());
        let local = |utc: i64| {
            Local
                .timestamp_opt(utc, 0)
                .earliest()
                .map(|at| at.naive_local())
        };
        let times = editor_times(
            finder::find(
                &crate::date_format::current(),
                crate::number_format::language(),
                &found.title,
                &found.notes,
                sent,
                &local,
            ),
            now,
        );
        let day = times.start().map_or(now.date(), |start| start.date());
        let shown = app.get_active_view() == "calendar";
        {
            let mut calendar = self.calendar.borrow_mut();
            calendar.prefill = Some(EventPrefill {
                account_id: found.account_id,
                title: found.title,
                times,
                attendees: crate::calendar_form::attendees_text(&found.people),
                notes: found.notes,
                link: found.link,
            });
            calendar.selected_date = day;
            calendar.visible_month = first_of_month(day);
        }
        if shown {
            // No view change loads the calendar, so the date does.
            app.invoke_calendar_select_date(day.format("%Y-%m-%d").to_string().into());
            app.invoke_calendar_open_editor();
        } else {
            // The editor opens once the calendar has loaded.
            app.set_active_view("calendar".into());
        }
    }

    /// The contacts that match the address being typed in the attendees
    /// field, without those it has already.
    fn attendees_edited(&self, text: &str) {
        let (Some(app), Some(core)) = (self.app.upgrade(), self.core()) else {
            return;
        };
        let ui = app.global::<CalendarEditorForm>();
        ui.set_inviting(!text.trim().is_empty());
        ui.set_attendees_error("".into());
        let lookup = self.lookups.get().wrapping_add(1);
        self.lookups.set(lookup);
        let query = crate::compose_controller::compose_recipient_query(text);
        if query.is_empty() {
            self.suggest(Vec::new());
            return;
        }
        let targets = app.global::<CalendarEditorCalendars>();
        let account_id = usize::try_from(targets.get_current_index())
            .ok()
            .and_then(|index| targets.get_targets().row_data(index))
            .and_then(|target| target.account_id.parse::<i64>().ok())
            .filter(|account_id| *account_id > 0);
        let typed = text.to_lowercase();
        let task = self
            .runtime
            .spawn(async move { core.list_contacts(query, account_id, SUGGESTIONS).await });
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            with_controller(|controller| {
                if controller.lookups.get() != lookup {
                    return;
                }
                let mut contacts = result.unwrap_or_default();
                contacts.retain(|contact| !typed.contains(&contact.email.to_lowercase()));
                controller.suggest(contacts);
            });
        })
        .is_err()
        {
            abort.abort();
        }
    }

    /// The suggested contact at `index` in place of the address being typed.
    fn select_attendee(&self, index: i32) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let Some(contact) = usize::try_from(index)
            .ok()
            .and_then(|index| self.suggestions.borrow().get(index).cloned())
        else {
            return;
        };
        let ui = app.global::<CalendarEditorForm>();
        let attendees =
            crate::compose_controller::complete_compose_recipient(&ui.get_attendees(), &contact);
        ui.set_attendees(attendees.into());
        ui.set_inviting(true);
        ui.set_attendees_error("".into());
        self.lookups.set(self.lookups.get().wrapping_add(1));
        self.suggest(Vec::new());
    }

    /// Suggest `contacts` under the attendees field.
    fn suggest(&self, contacts: Vec<Address>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let rows = contacts
            .iter()
            .map(|contact| ComposeContact {
                name: contact.name.clone().unwrap_or_default().into(),
                email: contact.email.clone().into(),
                initials: crate::compose_controller::contact_initials(contact).into(),
                avatar_tone: crate::avatar_tone::avatar_tone(&contact.email),
                directory: false,
            })
            .collect::<Vec<_>>();
        *self.suggestions.borrow_mut() = contacts;
        app.global::<CalendarEditorForm>()
            .set_attendee_suggestions(ModelRc::new(VecModel::from(rows)));
    }

    /// "Open email" in an event's details: the message its `mid:` link
    /// names, found by its Message-ID in the mail list wherever it is, as
    /// Gmail's `rfc822msgid:` search does.
    fn open(&self, link: String) {
        let (Some(app), Some(core)) = (self.app.upgrade(), self.core()) else {
            return;
        };
        let Some(header_id) = flectar_mail_core::mid_url::message_id(&link) else {
            return;
        };
        // The event's own account comes first, though any of the user's
        // has the message.
        let account_id = self
            .calendar
            .borrow()
            .events
            .iter()
            .find(|event| event.url == link)
            .map_or(0, |event| event.account_id);
        let state = Rc::clone(&self.state);
        let weak = app.as_weak();
        let task = self
            .runtime
            .spawn(async move { core.message_for_link(link, account_id).await });
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            let Some(app) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(Some(message)) => reveal(&app, &state, message, &header_id),
                Ok(None) => crate::undo::tell(
                    &app,
                    UiMessage::plain("The email isn't on this device. It may have been deleted."),
                ),
                Err(error) => crate::undo::tell(
                    &app,
                    UiMessage::detail("Could not show the message: {}", error),
                ),
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }
}

/// The times the editor opens with for what the message gives, at `now`: a
/// whole day or days, a time with its end or an hour from it, and with
/// nothing the next full hour, as Thunderbird's events made from a message
/// start.
fn editor_times(found: Option<FoundTime>, now: NaiveDateTime) -> EditorFields {
    let fields = |start: NaiveDateTime, end: NaiveDateTime| EditorFields {
        start_date: start.date().format("%Y-%m-%d").to_string(),
        start_minutes: minutes(start),
        end_date: end.date().format("%Y-%m-%d").to_string(),
        end_minutes: minutes(end),
        all_day: false,
    };
    match found {
        Some(FoundTime::Days { first, last }) => EditorFields {
            start_date: first.format("%Y-%m-%d").to_string(),
            // Unticking All day gives the editor's usual hour from nine.
            start_minutes: 9 * 60,
            end_date: last.format("%Y-%m-%d").to_string(),
            end_minutes: 10 * 60,
            all_day: true,
        },
        Some(FoundTime::At { start, end }) => fields(
            start,
            end.filter(|end| *end > start)
                .unwrap_or(start + ChronoDuration::minutes(MINUTES)),
        ),
        None => {
            let hour =
                now.date().and_hms_opt(now.hour(), 0, 0).unwrap_or(now) + ChronoDuration::hours(1);
            fields(hour, hour + ChronoDuration::minutes(MINUTES))
        }
    }
}

fn minutes(at: NaiveDateTime) -> i32 {
    i32::try_from(at.hour() * 60 + at.minute()).unwrap_or_default()
}

/// Show the message in the mail list with a search for its Message-ID, in
/// every folder and every account the list shows, and open it once its page
/// arrives, as a notification's message opens.
fn reveal(app: &AppWindow, state: &Rc<RefCell<InboxState>>, message: LinkedMessage, id: &str) {
    app.set_active_view("mail".into());
    // The active mail profile can leave the account out; every account's
    // mail shows without one.
    if !state.borrow().shows_account(message.account_id) {
        app.invoke_select_mail_profile("".into());
    }
    // A search keeps to the account of the list shown.
    if !matches!(state.borrow().scope, Scope::Unified(_)) {
        app.invoke_select_scope(Scope::UNIFIED_INBOX.to_string().into());
    }
    let query = format!("rfc822msgid:{id} in:anywhere");
    app.set_search_query(query.as_str().into());
    app.invoke_search_changed(query.into());
    let mut state = state.borrow_mut();
    let row = match state.grouping {
        MailGrouping::Conversations => message.thread_id,
        MailGrouping::Messages => message.message_id,
    };
    state.pending_selection = i32::try_from(row).ok();
    state.pending_selection_opens = state.pending_selection.is_some();
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn shown(fields: &EditorFields) -> (String, i32, String, i32, bool) {
        (
            fields.start_date.clone(),
            fields.start_minutes,
            fields.end_date.clone(),
            fields.end_minutes,
            fields.all_day,
        )
    }

    #[test]
    fn the_editor_opens_on_what_the_message_gives_or_the_next_hour() {
        let now = at(10, 9, 41);
        // Nothing found: the next full hour, for an hour.
        assert_eq!(
            shown(&editor_times(None, now)),
            (
                "2026-12-10".into(),
                10 * 60,
                "2026-12-10".into(),
                11 * 60,
                false
            )
        );
        // Past 23:00 it runs into the next day.
        assert_eq!(
            shown(&editor_times(None, at(10, 23, 5))),
            ("2026-12-11".into(), 0, "2026-12-11".into(), 60, false)
        );
        // A time without an end lasts an hour, across midnight too.
        let found = FoundTime::At {
            start: at(15, 23, 30),
            end: None,
        };
        assert_eq!(
            shown(&editor_times(Some(found), now)),
            (
                "2026-12-15".into(),
                23 * 60 + 30,
                "2026-12-16".into(),
                30,
                false
            )
        );
        let found = FoundTime::At {
            start: at(15, 14, 0),
            end: Some(at(15, 15, 30)),
        };
        assert_eq!(
            shown(&editor_times(Some(found), now)),
            (
                "2026-12-15".into(),
                14 * 60,
                "2026-12-15".into(),
                15 * 60 + 30,
                false
            )
        );
        // Days are all-day, the last one shown as the end.
        let found = FoundTime::Days {
            first: NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(),
            last: NaiveDate::from_ymd_opt(2026, 12, 17).unwrap(),
        };
        let fields = editor_times(Some(found), now);
        assert_eq!(
            (
                fields.start_date.as_str(),
                fields.end_date.as_str(),
                fields.all_day
            ),
            ("2026-12-15", "2026-12-17", true)
        );
    }
}
