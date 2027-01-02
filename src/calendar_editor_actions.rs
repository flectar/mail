//! The calendar's editor, opened for a new event and saved.
use super::*;

/// What the editor holds beside the fields it shows.
pub(crate) struct Editing {
    /// The event being edited, or none for a new one.
    pub(crate) event_id: Rc<Cell<Option<i64>>>,
    /// For one occurrence of a repeating event, its RECURRENCE-ID.
    pub(crate) occurrence: Rc<Cell<Option<i64>>>,
    /// The event as it was opened: a save changes only what the user changed
    /// since.
    pub(crate) opened: Rc<RefCell<Option<LocalCalendarEvent>>>,
    pub(crate) timing: Rc<RefCell<calendar_editor::EditorTiming>>,
    pub(crate) form: Rc<RefCell<calendar_form::CalendarForm>>,
}

pub(crate) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    calendar_state: &Rc<RefCell<LocalCalendarState>>,
    runtime: &tokio::runtime::Handle,
    editing: &Editing,
) {
    let app_weak = app.as_weak();
    let calendar_for_editor = Rc::clone(calendar_state);
    let inbox_for_editor = Rc::clone(state);
    let editing_event_for_new = Rc::clone(&editing.event_id);
    let editing_occurrence_for_new = Rc::clone(&editing.occurrence);
    let editing_opened_for_new = Rc::clone(&editing.opened);
    let timing_for_new = Rc::clone(&editing.timing);
    let form_for_new = Rc::clone(&editing.form);
    app.on_calendar_open_editor(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        // A new event from a message, as "Create event…" in its menu asks.
        let prefill = calendar_for_editor.borrow_mut().prefill.take();
        let calendar = calendar_for_editor.borrow();
        calendar::apply_editor_targets(
            &app,
            &calendar,
            None,
            &inbox_for_editor.borrow().calendar_connections,
        );
        if let Some(prefill) = &prefill {
            calendar::choose_editor_account(&app, prefill.account_id);
        }
        editing_event_for_new.set(None);
        editing_occurrence_for_new.set(None);
        editing_opened_for_new.replace(None);
        app.set_calendar_event_editing(false);
        app.set_calendar_event_repeats(false);
        app.set_calendar_event_untitled(false);
        app.set_calendar_event_title(
            prefill
                .as_ref()
                .map_or("", |prefill| prefill.title.as_str())
                .into(),
        );
        app.set_calendar_event_location("".into());
        // A new event lasts an hour from nine on the day selected.
        let date = calendar.selected_date.format("%Y-%m-%d").to_string();
        let times = prefill.as_ref().map_or_else(
            || calendar_editor::EditorFields {
                start_date: date.clone(),
                start_minutes: 9 * 60,
                end_date: date.clone(),
                end_minutes: 10 * 60,
                all_day: false,
            },
            |prefill| prefill.times.clone(),
        );
        let timing = calendar_editor::EditorTiming::of_fields(&times);
        let fields = app.global::<CalendarEditorTimes>();
        calendar_editor_times::show(&fields, &times);
        calendar_editor_times::open_zones(&fields, &timing, &times, false);
        calendar_editor_times::check(&fields, &timing, &times);
        timing_for_new.replace(timing);
        let mut form = form_for_new.borrow_mut();
        form.open(
            &app,
            Default::default(),
            prefill
                .as_ref()
                .map_or("", |prefill| prefill.notes.as_str()),
            calendar_form::CalendarForm::defaults(&app),
            false,
            true,
        );
        if let Some(prefill) = prefill {
            form.invite(&app, &prefill.attendees, prefill.link);
        }
        drop(form);
        app.global::<CalendarEditorForm>()
            .invoke_request_category_suggestions();
        app.set_calendar_editor_open(true);
    });

    let app_weak = app.as_weak();
    let calendar_for_save = Rc::clone(calendar_state);
    let runtime_for_calendar_save = runtime.clone();
    let inbox_for_calendar_save = Rc::clone(state);
    let editing_event_for_save = Rc::clone(&editing.event_id);
    let editing_occurrence_for_save = Rc::clone(&editing.occurrence);
    let editing_opened_for_save = Rc::clone(&editing.opened);
    let timing_for_save = Rc::clone(&editing.timing);
    let form_for_save = Rc::clone(&editing.form);
    app.on_calendar_save_event(move |series| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        app.global::<CalendarEditorForm>().set_error("".into());
        // For one occurrence of a repeating event, that occurrence: on its
        // own, or with `series` as every event of the series.
        let occurrence = editing_occurrence_for_save.get();
        let editing_id = editing_event_for_save.get();
        let editing_event = editing_id.and_then(|event_id| {
            calendar_for_save
                .borrow()
                .events
                .iter()
                .find(|event| {
                    i64::from(event.id) == event_id
                        && event.editable
                        && (occurrence.is_none() || event.recurrence_id == occurrence)
                })
                .cloned()
        });
        if editing_id.is_some()
            && (editing_event.is_none() || editing_opened_for_save.borrow().is_none())
        {
            // A sync took the event, or that occurrence of it, away while it
            // was open, or its rights changed: it is never saved as a new
            // event instead.
            undo::warn(
                &app,
                UiMessage::plain(
                    "This event changed since you opened it. Open it again to edit it.",
                ),
            );
            return;
        }
        let times = app.global::<CalendarEditorTimes>();
        let fields = calendar_editor_times::fields(&times);
        let all_day = fields.all_day;
        // The dialog saves only once each field holds a date and a time.
        let Some((start, end)) = fields.start().zip(fields.end()) else {
            return;
        };
        let title = app.get_calendar_event_title();
        // An event that came without a title may keep none.
        let opened = editing_opened_for_save
            .borrow()
            .clone()
            .filter(|_| editing_event.is_some());
        let title_needed = opened
            .as_ref()
            .is_none_or(|opened| !opened.title.trim().is_empty());
        if title_needed && title.trim().is_empty() {
            undo::warn(&app, UiMessage::plain("Add an event title."));
            return;
        }
        let show_time_error = |error| {
            let timing = timing_for_save.borrow();
            times.set_problem(calendar_editor_times::problem(
                error,
                &fields,
                timing.zones(),
            ));
        };
        let Some(core) = inbox_for_calendar_save.borrow().core.clone() else {
            undo::warn(&app, UiMessage::plain("Calendar storage is unavailable."));
            return;
        };
        let details_patch = match form_for_save.borrow().patch(&app) {
            Ok(patch) => patch,
            Err(error) => {
                app.global::<CalendarEditorForm>().set_error(error.into());
                return;
            }
        };
        let changed_description = form_for_save.borrow().changed_description();
        let result = if let Some((event, opened)) = editing_event.zip(opened) {
            let mode_changed = all_day != opened.all_day;
            let edited_times = {
                let timing = timing_for_save.borrow();
                if mode_changed || timing.zones_changed() {
                    timing.times(start, end)
                } else {
                    event.edited_times(&opened, start, end, timing.end_edited(), timing.zones())
                }
            };
            let (starts_at, ends_at) = match edited_times {
                Ok(times) => times,
                Err(error) => {
                    show_time_error(error);
                    return;
                }
            };
            // The event as it now reads, with what the user changed in the
            // editor since opening it, so that a change its calendar made
            // meanwhile stays.
            let summary = if title.trim() == opened.title.trim() {
                event.title
            } else {
                title.trim().to_owned()
            };
            let location = app.get_calendar_event_location();
            let location = if location.trim() == opened.location.trim() {
                event.location
            } else {
                location.trim().to_owned()
            };
            runtime_for_calendar_save.block_on(
                core.update_event_with_details(
                    UpdateEventArgs {
                        event_id: i64::from(event.id),
                        summary,
                        description: Some(changed_description.unwrap_or(event.description))
                            .filter(|text| !text.is_empty()),
                        location: (!location.is_empty()).then_some(location),
                        join_url: (!event.join_url.is_empty()).then_some(event.join_url),
                        starts_at,
                        ends_at,
                        all_day: if mode_changed { all_day } else { event.all_day },
                        attendees: event.attendee_addresses,
                        notify: true,
                        occurrence,
                        series,
                    },
                    details_patch,
                ),
            )
        } else {
            let (starts_at, ends_at) = match timing_for_save.borrow().new_event_times(start, end) {
                Ok(times) => times,
                Err(error) => {
                    show_time_error(error);
                    return;
                }
            };
            let calendars = app.global::<CalendarEditorCalendars>();
            let target = usize::try_from(calendars.get_current_index())
                .ok()
                .and_then(|index| calendars.get_targets().row_data(index));
            let destination = target.and_then(|target| {
                let account_id = target.account_id.parse::<i64>().ok()?;
                let calendar_id = if target.local {
                    None
                } else {
                    Some(target.calendar_id.parse::<i64>().ok()?)
                };
                Some((account_id, calendar_id))
            });
            let Some((account_id, calendar_id)) = destination else {
                undo::warn(&app, UiMessage::plain("Choose a calendar before saving."));
                return;
            };
            // The field says what isn't an address.
            let Ok(attendees) = form_for_save.borrow().attendees(&app) else {
                return;
            };
            let location = app.get_calendar_event_location().trim().to_owned();
            runtime_for_calendar_save.block_on(core.create_event_with_details(
                CreateEventArgs {
                    account_id,
                    calendar_id,
                    summary: title.trim().to_owned(),
                    description: changed_description.filter(|text| !text.is_empty()),
                    location: (!location.is_empty()).then_some(location),
                    join_url: None,
                    starts_at,
                    ends_at,
                    all_day,
                    attendees,
                    url: form_for_save.borrow().link(),
                },
                details_patch,
            ))
        };
        let saved = match result {
            Ok(event) => event,
            Err(error) => {
                // The editor stays open with what was typed.
                let form = app.global::<CalendarEditorForm>();
                form.set_error(match error.as_str() {
                    flectar_mail_core::calendar::editor::LOCAL_TIME_ZONE_ERROR => {
                        form.invoke_validation_error("time-zone".into())
                    }
                    flectar_mail_core::calendar::event_zones::KEPT_ZONE_ERROR => {
                        form.invoke_validation_error("kept-zone".into())
                    }
                    flectar_mail_core::calendar::editor::EXCEPTION_MODE_ERROR => {
                        form.invoke_validation_error("exception-mode".into())
                    }
                    flectar_mail_core::calendar::editor::START_DAY_ERROR => {
                        form.invoke_validation_error("start-day".into())
                    }
                    _ => ui_message::translated(
                        &app,
                        &UiMessage::detail("Could not save event: {}", error),
                    ),
                });
                return;
            }
        };
        // Where the event went, as the editor showed it.
        let device_only = app.global::<CalendarEditorCalendars>().get_local();
        let today = Local::now().date_naive();
        let mut calendar = calendar_for_save.borrow_mut();
        // The day it starts on here.
        let here = fields
            .start_on_device(timing_for_save.borrow().zones())
            .unwrap_or(start);
        calendar.selected_date = here.date();
        calendar.visible_month = first_of_month(here.date());
        let refresh_result = refresh_calendar_events(
            &core,
            &runtime_for_calendar_save,
            &mut calendar,
            &inbox_for_calendar_save.borrow().connected_accounts,
        );
        apply_calendar(&app, &calendar, today);
        editing_event_for_save.set(None);
        editing_occurrence_for_save.set(None);
        editing_opened_for_save.replace(None);
        app.set_calendar_event_editing(false);
        app.set_calendar_editor_open(false);
        let saved_in = saved.calendar_id.unwrap_or(calendar::ON_THIS_DEVICE);
        match refresh_result {
            Ok(()) if calendar.agenda_hidden.contains(&saved_in) => {
                undo::saved_out_of_view(&app, saved_in);
            }
            Ok(()) if device_only => undo::tell(
                &app,
                UiMessage::plain(
                    "Event saved on this device only. It will not sync to a calendar server.",
                ),
            ),
            Ok(()) => undo::tell(
                &app,
                UiMessage::plain("Event saved. Changes are queued for its calendar server."),
            ),
            Err(error) => undo::warn(
                &app,
                UiMessage::detail("Event saved, but refresh failed: {}", error),
            ),
        }
    });
}
