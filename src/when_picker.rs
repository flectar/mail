//! The time picker Snooze, Schedule send and reply reminders share.
//!
//! Snooze: mail leaves the inbox until a time the user picks, then comes back
//! to the top of it. Send later: a message waits until a time, then goes out.
//! Remind me if no reply: unless someone replies by a time, the conversation
//! comes back to the top of the inbox. With Flectar Mail Sync all three
//! follow the user to every device, and any of the user's devices sends a
//! scheduled message.

use super::*;
use crate::mail::NotSent;
use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike, Weekday};

fn at_hour(date: NaiveDate, hour: u32) -> Option<chrono::DateTime<Local>> {
    Local
        .from_local_datetime(&date.and_hms_opt(hour, 0, 0)?)
        .earliest()
}

/// The preset snooze times, as Gmail offers them: later today while the day
/// is young, tomorrow morning, Saturday morning, and next Monday morning.
fn snooze_presets(now: chrono::DateTime<Local>) -> Vec<(&'static str, chrono::DateTime<Local>)> {
    let today = now.date_naive();
    let days = |count: u32| today + chrono::Duration::days(i64::from(count));
    let mut presets = Vec::new();
    if now.hour() < 17
        && let Some(evening) = at_hour(today, 18)
    {
        presets.push(("later-today", evening));
    }
    if let Some(tomorrow) = at_hour(days(1), 8) {
        presets.push(("tomorrow", tomorrow));
    }
    let weekday = today.weekday().num_days_from_monday();
    // Saturday, unless it is today or tomorrow already.
    let to_saturday = (Weekday::Sat.num_days_from_monday() + 7 - weekday) % 7;
    if to_saturday >= 2
        && let Some(saturday) = at_hour(days(to_saturday), 8)
    {
        presets.push(("weekend", saturday));
    }
    // The coming Monday, unless that is tomorrow.
    let to_monday = 7 - weekday;
    if to_monday >= 2
        && let Some(monday) = at_hour(days(to_monday), 8)
    {
        presets.push(("next-week", monday));
    }
    presets
}

/// The preset send times, as Gmail offers them: tomorrow morning and
/// afternoon, and Monday morning unless that is tomorrow.
fn send_presets(now: chrono::DateTime<Local>) -> Vec<(&'static str, chrono::DateTime<Local>)> {
    let today = now.date_naive();
    let tomorrow = today + chrono::Duration::days(1);
    let mut presets = Vec::new();
    if let Some(morning) = at_hour(tomorrow, 8) {
        presets.push(("tomorrow-morning", morning));
    }
    if let Some(afternoon) = at_hour(tomorrow, 13) {
        presets.push(("tomorrow-afternoon", afternoon));
    }
    let to_monday = 7 - today.weekday().num_days_from_monday();
    if to_monday >= 2
        && let Some(monday) = at_hour(today + chrono::Duration::days(i64::from(to_monday)), 8)
    {
        presets.push(("monday-morning", monday));
    }
    presets
}

/// The preset reminder times: tomorrow, in three days and in a week, each
/// in the morning.
fn remind_presets(now: chrono::DateTime<Local>) -> Vec<(&'static str, chrono::DateTime<Local>)> {
    let today = now.date_naive();
    [("tomorrow", 1), ("in-3-days", 3), ("in-a-week", 7)]
        .into_iter()
        .filter_map(|(kind, days)| Some((kind, at_hour(today + chrono::Duration::days(days), 8)?)))
        .collect()
}

/// When a preset or picked time is, as the picker and the status line say
/// it: a time today, otherwise a date and a time.
pub(super) fn when_label(at: chrono::DateTime<Local>, now: chrono::DateTime<Local>) -> String {
    mail_view_model::upcoming_time(at.timestamp_millis(), &now)
}

/// A picked date (ISO 8601) and time (minutes after midnight), as a local
/// time; `Err` names what is wrong with it.
fn picked(
    date: &str,
    minutes: i32,
    now: chrono::DateTime<Local>,
) -> Result<chrono::DateTime<Local>, &'static str> {
    let date = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").map_err(|_| "invalid")?;
    let minutes = u32::try_from(minutes).map_err(|_| "invalid")?;
    let naive = date
        .and_hms_opt(minutes / 60, minutes % 60, 0)
        .ok_or("invalid")?;
    // A time the clocks skip as they go forward is that time after the
    // change, as calendars take it.
    let at = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            Local
                .from_local_datetime(&(naive + chrono::Duration::hours(1)))
                .earliest()
        })
        .ok_or("invalid")?;
    if at <= now + chrono::Duration::minutes(1) {
        return Err("past");
    }
    Ok(at)
}

/// What the open picker's time is for.
#[derive(Default)]
enum Picking {
    #[default]
    Nothing,
    /// Snooze the mail of these rows.
    Snooze(Vec<MailMessage>),
    /// When a composer's message goes out, or reminds the user.
    Composer(composer::Asking),
    /// Move the open scheduled draft, by its row.
    Reschedule(MailMessage),
    /// Remind the user about the open conversation, by its row.
    RemindOpen(MailMessage),
}

#[derive(Default)]
pub(super) struct Picker {
    picking: Picking,
    /// The preset times; `None` drops the reminder already set.
    presets: Vec<Option<chrono::DateTime<Local>>>,
}

/// A window's picker: what the question it shows is for. The main window
/// has one, and so does each message in a window of its own.
pub(super) type PickerState = Rc<RefCell<Picker>>;

thread_local! {
    static MAIN_PICKER: RefCell<Option<PickerState>> = const { RefCell::new(None) };
}

/// The main window's picker, which its composer asks in too.
pub(super) fn main_picker() -> Option<PickerState> {
    MAIN_PICKER.with(|slot| slot.borrow().clone())
}

/// Open the picker `ui` shows for `picking` with its preset times, and with
/// "Don't remind me" last when `droppable`.
fn open(
    ui: &WhenUi<'_>,
    picker: &RefCell<Picker>,
    picking: Picking,
    presets: Vec<(&'static str, chrono::DateTime<Local>)>,
    droppable: bool,
) {
    let now = Local::now();
    ui.set_purpose(
        match &picking {
            Picking::Snooze(_) => "snooze",
            Picking::RemindOpen(_) => "remind",
            Picking::Composer(asking) if asking.reminds() => "remind",
            _ => "send",
        }
        .into(),
    );
    let mut choices = presets
        .iter()
        .map(|(kind, at)| WhenChoice {
            kind: (*kind).into(),
            when: when_label(*at, now).into(),
        })
        .collect::<Vec<_>>();
    let mut times = presets
        .into_iter()
        .map(|(_, at)| Some(at))
        .collect::<Vec<_>>();
    if droppable {
        choices.push(WhenChoice {
            kind: "none".into(),
            when: Default::default(),
        });
        times.push(None);
    }
    ui.set_choices(ModelRc::new(VecModel::from(choices)));
    let tomorrow = now.date_naive() + chrono::Duration::days(1);
    ui.set_earliest(now.date_naive().format("%Y-%m-%d").to_string().into());
    ui.set_date(tomorrow.format("%Y-%m-%d").to_string().into());
    ui.set_minutes(8 * 60);
    ui.set_error(Default::default());
    *picker.borrow_mut() = Picker {
        picking,
        presets: times,
    };
    ui.set_open(true);
}

/// Ask in `ui` when a composer's message goes out, or when it reminds the
/// user, with "Don't remind me" last when `droppable`.
pub(super) fn ask(
    ui: &WhenUi<'_>,
    picker: &PickerState,
    asking: composer::Asking,
    droppable: bool,
) {
    let now = Local::now();
    let presets = if asking.reminds() {
        remind_presets(now)
    } else {
        send_presets(now)
    };
    open(ui, picker, Picking::Composer(asking), presets, droppable);
}

/// Whether the picker `ui` shows asks when the message of `session` goes out.
pub(super) fn schedules(
    ui: &WhenUi<'_>,
    picker: &PickerState,
    session: &composer::ComposeSession,
) -> bool {
    ui.get_open()
        && matches!(&picker.borrow().picking, Picking::Composer(asking) if asking.schedules(session))
}

/// The picker closed without a time.
fn dismissed(picker: &RefCell<Picker>) {
    let Picker { picking, .. } = std::mem::take(&mut *picker.borrow_mut());
    if let Picking::Composer(asking) = picking {
        composer::dismissed(&asking);
    }
}

/// Whether the preset at `index` is a time the clock passed while the
/// picker was open, as "Later today" can.
fn passed(picker: &RefCell<Picker>, index: i32, now: chrono::DateTime<Local>) -> bool {
    usize::try_from(index)
        .ok()
        .and_then(|index| picker.borrow().presets.get(index).copied())
        .flatten()
        .is_some_and(|at| at <= now)
}

/// The picker's answer to its open question: the preset at `index`, or
/// "Don't remind me" as `None`. The question is answered only once.
fn chosen(
    picker: &RefCell<Picker>,
    index: i32,
) -> Option<(Picking, Option<chrono::DateTime<Local>>)> {
    let Picker { picking, presets } = std::mem::take(&mut *picker.borrow_mut());
    let at = usize::try_from(index)
        .ok()
        .and_then(|index| presets.get(index).copied())?;
    Some((picking, at))
}

/// The picker of a message's window of its own, which only its composer
/// asks in.
#[cfg(desktop)]
pub(super) fn attach(window: &ComposerWindow) -> PickerState {
    let picker = PickerState::default();
    let ui = window.global::<WhenUi>();
    let choose_picker = Rc::clone(&picker);
    let weak = window.as_weak();
    ui.on_choose(move |index| {
        if passed(&choose_picker, index, Local::now()) {
            if let Some(window) = weak.upgrade() {
                let ui = window.global::<WhenUi>();
                ui.set_error("past".into());
                ui.set_open(true);
            }
            return;
        }
        if let Some((Picking::Composer(asking), at)) = chosen(&choose_picker, index) {
            composer::answered(asking, at);
        }
    });
    let weak = window.as_weak();
    let custom_picker = Rc::clone(&picker);
    ui.on_choose_custom(move |date, minutes| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let ui = window.global::<WhenUi>();
        match picked(&date, minutes, Local::now()) {
            Ok(at) => {
                ui.set_open(false);
                let Picker { picking, .. } = std::mem::take(&mut *custom_picker.borrow_mut());
                if let Picking::Composer(asking) = picking {
                    composer::answered(asking, Some(at));
                }
            }
            Err(error) => ui.set_error(error.into()),
        }
    });
    let dismissed_picker = Rc::clone(&picker);
    ui.on_dismissed(move || dismissed(&dismissed_picker));
    picker
}

pub(super) fn register(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let picker = attach_reader(&ReaderRef::main(app), state, runtime);
    MAIN_PICKER.with(|slot| *slot.borrow_mut() = Some(picker));
}

/// Snooze, the reply reminder and a scheduled draft's time for the
/// conversation a reader shows, and for the list's rows in the main window.
pub(super) fn attach_reader(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) -> PickerState {
    let picker = PickerState::default();
    let key = reader.key();
    let snooze_ui = reader.global::<SnoozeUi>();
    let send_ui = reader.global::<SendLaterUi>();
    let when_ui = reader.global::<WhenUi>();
    let reminder_ui = reader.global::<ReminderUi>();

    let host = reader.host();
    let request_state = state.clone();
    let request_picker = picker.clone();
    snooze_ui.on_request(move |source, id| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        if !request_state.borrow().using_core {
            return;
        }
        let rows = move_picker::picker_rows_of(&request_state, key, &source, id);
        if rows.is_empty() {
            return;
        }
        open(
            &reader.global::<WhenUi>(),
            &request_picker,
            Picking::Snooze(rows),
            snooze_presets(Local::now()),
            false,
        );
    });

    let host = reader.host();
    let unsnooze_state = state.clone();
    snooze_ui.on_unsnooze(move |source, id| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let rows = move_picker::picker_rows_of(&unsnooze_state, key, &source, id);
        // Back where it was, the conversation stays open.
        snooze(reader.app(), &unsnooze_state, &rows, None);
    });

    let host = reader.host();
    let change_state = state.clone();
    let change_picker = picker.clone();
    send_ui.on_change_time(move || {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let Some(draft) = crate::reader_host::shown_draft(&change_state, key) else {
            return;
        };
        open(
            &reader.global::<WhenUi>(),
            &change_picker,
            Picking::Reschedule(draft),
            send_presets(Local::now()),
            false,
        );
    });

    let host = reader.host();
    let remind_state = state.clone();
    let remind_open_picker = picker.clone();
    reminder_ui.on_remind_open(move || {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let Some(row) = crate::reader_host::row(&remind_state, key) else {
            return;
        };
        let set = !reader.reminder().get_open_remind_time().is_empty();
        open(
            &reader.global::<WhenUi>(),
            &remind_open_picker,
            Picking::RemindOpen(row),
            remind_presets(Local::now()),
            set,
        );
    });

    let host = reader.host();
    let dismiss_state = state.clone();
    let dismiss_runtime = runtime.clone();
    reminder_ui.on_dismiss(move || {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let Some((core, row)) = open_row(&dismiss_state, key) else {
            return;
        };
        dismiss_reminder(reader.app(), &dismiss_state, &dismiss_runtime, &core, &row);
    });

    let host = reader.host();
    let now_state = state.clone();
    let now_runtime = runtime.clone();
    send_ui.on_send_now(move || {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let Some(draft) = crate::reader_host::shown_draft(&now_state, key) else {
            return;
        };
        let Some(core) = now_state.borrow().core.clone() else {
            return;
        };
        change_send(
            &reader.app().as_weak(),
            &now_state,
            &now_runtime,
            Box::pin(async move { core.send_scheduled_row_now(&draft).await }),
            |app, sent| {
                app.set_render_status(match sent {
                    Ok(true) => UiMessage::plain("Sending message…"),
                    // Sent, or cancelled on another device, meanwhile.
                    Ok(false) => UiMessage::plain("This message is no longer scheduled."),
                    Err(error) => UiMessage::detail("Could not send the message: {}", error),
                })
            },
        );
    });

    // As in Gmail, the message opens as a draft to edit: Continue editing
    // cancels the send first.
    let host = reader.host();
    send_ui.on_cancel(move || {
        if let Some(reader) = host.upgrade() {
            reader.compose_message_action("edit_draft".into());
        }
    });

    let dismissed_picker = picker.clone();
    when_ui.on_dismissed(move || dismissed(&dismissed_picker));

    let host = reader.host();
    let choose_state = state.clone();
    let choose_runtime = runtime.clone();
    let choose_picker = picker.clone();
    when_ui.on_choose(move |index| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        // Asked again, saying the time has passed.
        if passed(&choose_picker, index, Local::now()) {
            let ui = reader.global::<WhenUi>();
            ui.set_error("past".into());
            ui.set_open(true);
            return;
        }
        let Some((picking, at)) = chosen(&choose_picker, index) else {
            return;
        };
        let left = match at {
            Some(at) => picked_for(reader.app(), &choose_state, &choose_runtime, picking, at),
            None => {
                dropped_for(reader.app(), &choose_state, &choose_runtime, picking);
                false
            }
        };
        if left {
            crate::reader_host::conversation_left(key);
        }
    });

    let host = reader.host();
    let custom_state = state.clone();
    let custom_runtime = runtime.clone();
    let custom_picker = picker.clone();
    when_ui.on_choose_custom(move |date, minutes| {
        let Some(reader) = host.upgrade() else {
            return;
        };
        let ui = reader.global::<WhenUi>();
        match picked(&date, minutes, Local::now()) {
            Ok(at) => {
                ui.set_open(false);
                let Picker { picking, .. } = std::mem::take(&mut *custom_picker.borrow_mut());
                if picked_for(reader.app(), &custom_state, &custom_runtime, picking, at) {
                    crate::reader_host::conversation_left(key);
                }
            }
            Err(error) => ui.set_error(error.into()),
        }
    });
    picker
}

/// Send a scheduled message now, or move it, off the UI thread: the mail
/// server may be holding it, and letting go can take a while. `done` reports
/// the result, and the list shows the change. One change runs at a time.
fn change_send<T: Send + 'static>(
    app: &slint::Weak<AppWindow>,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    change: documents::DocumentFuture<T>,
    done: impl FnOnce(&AppWindow, Result<T, String>) + 'static,
) {
    if !state.borrow_mut().start_send_change() {
        return;
    }
    let app = app.clone();
    let state = state.clone();
    let list_runtime = runtime.clone();
    documents::run_request(runtime, change, move |result| {
        state.borrow_mut().changing_send = false;
        let Some(app) = app.upgrade() else {
            return;
        };
        let changed = result.is_ok();
        done(&app, result);
        if changed {
            crate::undo::sends_changed();
            refresh(&app, &state, &list_runtime);
        }
    });
}

/// The row of the conversation `reader` shows, and the core to act on it
/// with.
fn open_row(
    state: &Rc<RefCell<InboxState>>,
    reader: ReaderKey,
) -> Option<(CoreMailSource, MailMessage)> {
    let row = crate::reader_host::row(state, reader)?;
    Some((state.borrow().core.clone()?, row))
}

fn refresh(app: &AppWindow, state: &Rc<RefCell<InboxState>>, runtime: &tokio::runtime::Handle) {
    let _ = refresh_from_source(app, state, runtime, true, &[]);
}

fn dismiss_reminder(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    core: &CoreMailSource,
    row: &MailMessage,
) {
    match runtime.block_on(core.dismiss_reply_reminder(row)) {
        Ok(()) => {
            app.set_render_status(UiMessage::plain("Reminder removed."));
            refresh(app, state, runtime);
        }
        Err(error) => {
            app.set_render_status(UiMessage::detail("Could not set the reminder: {}", error));
        }
    }
}

/// Act on "Don't remind me" for `picking`.
fn dropped_for(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    picking: Picking,
) {
    match picking {
        Picking::Composer(asking) => composer::answered(asking, None),
        Picking::RemindOpen(row) => {
            if let Some(core) = state.borrow().core.clone() {
                dismiss_reminder(app, state, runtime, &core, &row);
            }
        }
        _ => {}
    }
}

/// Act on the time picked for `picking`. Returns whether the mail left
/// where it was, as snoozed mail does.
fn picked_for(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    picking: Picking,
    at: chrono::DateTime<Local>,
) -> bool {
    match picking {
        Picking::Nothing => {}
        Picking::Snooze(rows) => return snooze(app, state, &rows, Some(at)),
        Picking::Composer(asking) => composer::answered(asking, Some(at)),
        Picking::RemindOpen(row) => {
            let Some(core) = state.borrow().core.clone() else {
                return false;
            };
            match runtime.block_on(core.set_reply_reminder(&row, at.timestamp_millis())) {
                Ok(()) => {
                    app.set_render_status(UiMessage::detail(
                        "Reminds you {} if nobody replies",
                        when_label(at, Local::now()),
                    ));
                    refresh(app, state, runtime);
                }
                Err(error) => {
                    app.set_render_status(UiMessage::detail(
                        "Could not set the reminder: {}",
                        error,
                    ));
                }
            }
        }
        Picking::Reschedule(row) => {
            let Some(core) = state.borrow().core.clone() else {
                return false;
            };
            change_send(
                &app.as_weak(),
                state,
                runtime,
                // A schedule that ended with a question changed too, so the list is read again.
                Box::pin(async move { Ok(core.reschedule_row(&row, at.timestamp_millis()).await) }),
                move |app, moved| {
                    let moved = moved.unwrap_or_else(|error| Err(NotSent::Failed(error)));
                    app.set_render_status(match moved {
                        Ok(()) => {
                            UiMessage::detail("Scheduled to send {}", when_label(at, Local::now()))
                        }
                        Err(error) => error.not_queued(|error| {
                            UiMessage::detail("Could not schedule the message: {}", error)
                        }),
                    })
                },
            );
        }
    }
    false
}

/// Snooze the mail until `at`, or end its snooze; the rows leave the list
/// at once. Returns whether that started.
fn snooze(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    rows: &[MailMessage],
    at: Option<chrono::DateTime<Local>>,
) -> bool {
    let operations = rows
        .iter()
        .filter_map(|message| Some((message.id, MailTarget::of(message)?)))
        .map(|(id, target)| {
            (
                id,
                target,
                mail_work::Operation::Snooze(at.map(|at| at.timestamp_millis())),
            )
        })
        .collect::<Vec<_>>();
    let Some(core) = state.borrow().core.clone() else {
        return false;
    };
    // A notice tells when the mail comes back, or why it couldn't wait.
    match mail_work::enqueue(state, core, operations) {
        Ok(()) => {
            if let Some(at) = at {
                crate::undo::tell(
                    app,
                    UiMessage::detail("Snoozed until {}", when_label(at, Local::now())),
                );
            }
            true
        }
        Err(error) => {
            crate::undo::tell(app, UiMessage::detail("Could not snooze mail: {}", error));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(year: i32, month: u32, day: u32, hour: u32) -> chrono::DateTime<Local> {
        Local
            .with_ymd_and_hms(year, month, day, hour, 0, 0)
            .unwrap()
    }

    fn kinds(presets: Vec<(&'static str, chrono::DateTime<Local>)>) -> Vec<&'static str> {
        presets.into_iter().map(|(kind, _)| kind).collect()
    }

    #[test]
    fn snooze_presets_follow_the_day_and_week() {
        // Wednesday morning: all four.
        assert_eq!(
            kinds(snooze_presets(local(2026, 11, 4, 9))),
            ["later-today", "tomorrow", "weekend", "next-week"]
        );
        let wednesday = snooze_presets(local(2026, 11, 4, 9));
        assert_eq!(wednesday[2].1, local(2026, 11, 7, 8));
        assert_eq!(wednesday[3].1, local(2026, 11, 9, 8));
        // Friday evening: Saturday is tomorrow already.
        assert_eq!(
            kinds(snooze_presets(local(2026, 11, 6, 19))),
            ["tomorrow", "next-week"]
        );
        // Sunday: Monday is tomorrow.
        assert_eq!(
            kinds(snooze_presets(local(2026, 11, 8, 10))),
            ["later-today", "tomorrow", "weekend"]
        );
    }

    #[test]
    fn send_presets_follow_gmail() {
        // Wednesday: tomorrow morning and afternoon, and Monday morning.
        let wednesday = send_presets(local(2026, 11, 4, 9));
        assert_eq!(
            kinds(send_presets(local(2026, 11, 4, 9))),
            ["tomorrow-morning", "tomorrow-afternoon", "monday-morning"]
        );
        assert_eq!(wednesday[1].1, local(2026, 11, 5, 13));
        assert_eq!(wednesday[2].1, local(2026, 11, 9, 8));
        // Sunday: Monday morning is tomorrow morning.
        assert_eq!(
            kinds(send_presets(local(2026, 11, 8, 10))),
            ["tomorrow-morning", "tomorrow-afternoon"]
        );
    }

    #[test]
    fn reminder_presets_wait_a_day_three_days_and_a_week() {
        let presets = remind_presets(local(2026, 11, 4, 9));
        assert_eq!(
            kinds(remind_presets(local(2026, 11, 4, 9))),
            ["tomorrow", "in-3-days", "in-a-week"]
        );
        assert_eq!(presets[0].1, local(2026, 11, 5, 8));
        assert_eq!(presets[1].1, local(2026, 11, 7, 8));
        assert_eq!(presets[2].1, local(2026, 11, 11, 8));
    }

    #[test]
    fn a_preset_the_clock_passed_is_asked_again() {
        let now = local(2026, 11, 9, 18);
        let picker = RefCell::new(Picker {
            picking: Picking::Nothing,
            presets: vec![
                Some(local(2026, 11, 9, 18)),
                Some(local(2026, 11, 10, 8)),
                None,
            ],
        });
        assert!(passed(&picker, 0, now));
        assert!(!passed(&picker, 1, now));
        assert!(!passed(&picker, 2, now), "\"Don't remind me\" has no time");
        assert!(!passed(&picker, 7, now));
    }

    #[test]
    fn a_picked_time_must_be_ahead() {
        let now = local(2026, 11, 4, 9);
        assert_eq!(
            picked("2026-11-05", 8 * 60 + 30, now),
            Ok(local(2026, 11, 5, 8) + chrono::Duration::minutes(30))
        );
        assert_eq!(picked("2026-11-03", 8 * 60, now), Err("past"));
        assert_eq!(picked("11/05/2026", 8 * 60, now), Err("invalid"));
        assert_eq!(picked("2026-11-05", -1, now), Err("invalid"));
        assert_eq!(picked("2026-11-05", 24 * 60, now), Err("invalid"));
    }
}
