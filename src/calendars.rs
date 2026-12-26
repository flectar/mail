//! Calendars (#910): those of a JMAP account, as its server has them. The
//! user creates, renames, colors and deletes them, chooses which ones sync
//! to this device, and makes one the default, where new events go. Each
//! change goes to the server, and the list then shows what it answered,
//! with the colors and the default this device has.

use super::*;
use crate::calendar::calendar_color_index;
use flectar_mail_core::models::{CalendarChange, JmapCalendar, JmapCalendars};
use slint::SharedString;

/// The colors the calendar view draws calendars in, in the order of
/// `CalendarAgendaStyle.color` (see [`calendar_color_index`]).
const COLORS: [&str; 4] = ["#3478f6", "#8b5cf6", "#e87924", "#26a269"];

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<CalendarsUi>();
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_load(move |account_id| {
            let Some(app) = app.upgrade() else {
                return;
            };
            let ui = app.global::<CalendarsUi>();
            ui.set_account_id(account_id);
            ui.set_loading(true);
            ui.set_busy(false);
            ui.set_error(SharedString::default());
            ui.set_rows(ModelRc::default());
            ui.set_may_create(false);
            ui.set_has_default(false);
            ui.set_step(SharedString::default());
            ui.set_step_error(SharedString::default());
            if let Some(core) = state.borrow().core.clone() {
                run(&app, &runtime, core, account_id, None);
            }
        });
    }
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_submit_step(move |account_id, name| {
            let Some(app) = app.upgrade() else {
                return;
            };
            let ui = app.global::<CalendarsUi>();
            let id = ui.get_step_id().to_string();
            let name = name.to_string();
            let change = match ui.get_step().as_str() {
                "create" => CalendarChange::Create { name },
                "rename" => CalendarChange::Rename { id, name },
                "color" => {
                    let Some(color) = color_of(ui.get_step_color()) else {
                        return;
                    };
                    CalendarChange::Recolor {
                        id,
                        color: color.to_owned(),
                    }
                }
                "delete" => CalendarChange::Delete { id },
                _ => return,
            };
            ui.set_step_error(SharedString::default());
            make(&app, &state, &runtime, account_id, change);
        });
    }
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_set_subscribed(move |account_id, id, subscribed| {
            if let Some(app) = app.upgrade() {
                let change = CalendarChange::Subscribe {
                    id: id.to_string(),
                    subscribed,
                };
                make(&app, &state, &runtime, account_id, change);
            }
        });
    }
    let app = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    ui.on_make_default(move |account_id, id| {
        if let Some(app) = app.upgrade() {
            let change = CalendarChange::MakeDefault { id: id.to_string() };
            make(&app, &state, &runtime, account_id, change);
        }
    });
}

/// The color of `index` in [`COLORS`], as the color step chose it.
fn color_of(index: i32) -> Option<&'static str> {
    usize::try_from(index)
        .ok()
        .and_then(|index| COLORS.get(index))
        .copied()
}

/// Makes `change` to account `account_id`'s calendars, if the dialog still
/// shows them and no other change is on its way.
fn make(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    account_id: i32,
    change: CalendarChange,
) {
    let ui = app.global::<CalendarsUi>();
    if ui.get_account_id() != account_id || ui.get_busy() {
        return;
    }
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    ui.set_busy(true);
    run(app, runtime, core, account_id, Some(change));
}

/// Lists account `account_id`'s calendars, first making `change`, if any.
fn run(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    core: CoreMailSource,
    account_id: i32,
    change: Option<CalendarChange>,
) {
    let app = app.as_weak();
    runtime.spawn(async move {
        let account = i64::from(account_id);
        let calendars = match &change {
            Some(change) => core.change_jmap_calendars(account, change.clone()).await,
            None => core.jmap_calendars(account).await,
        };
        let _ = app.upgrade_in_event_loop(move |app| show(&app, account_id, change, calendars));
    });
}

fn show(
    app: &AppWindow,
    account_id: i32,
    change: Option<CalendarChange>,
    calendars: Result<JmapCalendars, String>,
) {
    let ui = app.global::<CalendarsUi>();
    // Closed, or opened for another account, since.
    if ui.get_account_id() != account_id {
        return;
    }
    ui.set_loading(false);
    ui.set_busy(false);
    let calendars = match calendars {
        Ok(calendars) => calendars,
        Err(error) => {
            let message = failure(change.as_ref(), error);
            match change {
                // The step stays open and says why.
                Some(
                    CalendarChange::Create { .. }
                    | CalendarChange::Rename { .. }
                    | CalendarChange::Recolor { .. }
                    | CalendarChange::Delete { .. },
                ) => ui.set_step_error(translated(app, &message)),
                _ => ui.set_error(translated(app, &message)),
            }
            // A switch flipped goes back to what the server has.
            let rows = ui.get_rows().iter().collect::<Vec<_>>();
            ui.set_rows(ModelRc::new(VecModel::from(rows)));
            return;
        }
    };
    // A server may keep its default, and says nothing then (draft section
    // 4.3).
    let kept = match &change {
        Some(CalendarChange::MakeDefault { id }) => !calendars
            .calendars
            .iter()
            .any(|calendar| calendar.id == *id && calendar.is_default),
        _ => false,
    };
    ui.set_error(if kept {
        translated(
            app,
            &UiMessage::plain("The server kept its default calendar."),
        )
    } else {
        SharedString::default()
    });
    ui.set_step(SharedString::default());
    ui.set_may_create(calendars.may_create);
    ui.set_has_default(calendars.has_default);
    ui.set_rows(ModelRc::new(VecModel::from(rows(&calendars))));
}

/// What says that `change`, or reading the calendars, failed, and why.
fn failure(change: Option<&CalendarChange>, error: String) -> UiMessage {
    match change {
        None => UiMessage::detail("Could not read the calendars: {}", error),
        Some(CalendarChange::Create { .. }) => {
            UiMessage::detail("Could not create the calendar: {}", error)
        }
        Some(CalendarChange::Rename { .. }) => {
            UiMessage::detail("Could not rename the calendar: {}", error)
        }
        Some(CalendarChange::Recolor { .. }) => {
            UiMessage::detail("Could not change the calendar's color: {}", error)
        }
        Some(CalendarChange::Delete { .. }) => {
            UiMessage::detail("Could not delete the calendar: {}", error)
        }
        Some(CalendarChange::Subscribe {
            subscribed: true, ..
        }) => UiMessage::detail("Could not sync the calendar: {}", error),
        Some(CalendarChange::Subscribe {
            subscribed: false, ..
        }) => UiMessage::detail("Could not stop syncing the calendar: {}", error),
        Some(CalendarChange::MakeDefault { .. }) => {
            UiMessage::detail("Could not make the calendar the default: {}", error)
        }
    }
}

fn rows(calendars: &JmapCalendars) -> Vec<CalendarRow> {
    calendars
        .calendars
        .iter()
        .map(|calendar| CalendarRow {
            id: calendar.id.as_str().into(),
            name: calendar.name.as_str().into(),
            color_index: color_index(calendar),
            is_default: calendar.is_default,
            subscribed: calendar.is_subscribed,
            here: calendar.calendar_id.is_some(),
            writable: calendar.may_write,
            deletable: calendar.may_delete,
            shared: calendar.shared,
        })
        .collect()
}

/// The color a calendar shows in, as the calendar view draws it while it's
/// here, else its color on the server, or -1 while it has none.
fn color_index(calendar: &JmapCalendar) -> i32 {
    let color = calendar.color.as_deref().unwrap_or_default();
    match calendar.calendar_id {
        Some(id) => calendar_color_index(color, id),
        None if !color.is_empty() => calendar_color_index(color, 0),
        None => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calendar(color: Option<&str>, calendar_id: Option<i64>) -> JmapCalendar {
        JmapCalendar {
            id: "c1".into(),
            name: "Team".into(),
            color: color.map(str::to_owned),
            calendar_id,
            is_default: true,
            is_subscribed: false,
            may_write: true,
            may_delete: false,
            shared: true,
        }
    }

    /// Each calendar becomes a row as the server and this device have it,
    /// and each change that fails says what failed.
    #[test]
    fn calendars_become_rows() {
        let calendars = JmapCalendars {
            may_create: true,
            has_default: true,
            calendars: vec![calendar(Some("#8b5cf6"), Some(7))],
        };
        let rows = rows(&calendars);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.id.as_str(), row.name.as_str()), ("c1", "Team"));
        assert_eq!(row.color_index, 1);
        assert!(row.is_default && !row.subscribed && row.here && row.writable);
        assert!(!row.deletable && row.shared);
        let delete = CalendarChange::Delete { id: "c1".into() };
        assert_eq!(
            failure(Some(&delete), "forbidden".into()).english(),
            "Could not delete the calendar: forbidden"
        );
        let read = failure(None, "offline".into());
        assert_eq!(read.key(), "Could not read the calendars: {}");
    }

    /// A calendar here without a color shows in the one the calendar view
    /// gives it, one elsewhere in its server's, and one with none in none.
    /// The colors to choose from are those the calendar view draws.
    #[test]
    fn calendars_show_in_the_colors_the_calendar_view_draws() {
        assert_eq!(color_index(&calendar(None, Some(6))), 2);
        assert_eq!(color_index(&calendar(Some("#26a269"), None)), 3);
        assert_eq!(color_index(&calendar(None, None)), -1);
        for (index, color) in COLORS.iter().enumerate() {
            let index = i32::try_from(index).unwrap();
            assert_eq!(calendar_color_index(color, 9), index);
            assert_eq!(color_of(index), Some(*color));
        }
        assert_eq!(color_of(-1), None);
        assert_eq!(color_of(4), None);
    }
}
