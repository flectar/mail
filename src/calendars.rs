//! Calendars (#910): those of a JMAP account, as its server has them, and
//! under their owners' names those others share with it (#1294). The user
//! creates, renames, colors and deletes them, chooses which ones sync to
//! this device, and makes one the default, where new events go. Each change
//! goes to the server, and the list then shows what it answered, with the
//! colors and the default this device has.

use super::*;
use crate::theme::color_to_hex;
use flectar_mail_core::models::{CalendarChange, JmapCalendar, JmapCalendars, SharedCalendars};
use slint::SharedString;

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
                "color" => CalendarChange::Recolor {
                    id,
                    color: color_to_hex(ui.get_step_color()),
                },
                "delete" => CalendarChange::Delete { id },
                _ => return,
            };
            let sharer = ui.get_step_sharer();
            ui.set_step_error(SharedString::default());
            make(&app, &state, &runtime, account_id, &sharer, change);
        });
    }
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_set_subscribed(move |account_id, sharer, id, subscribed| {
            if let Some(app) = app.upgrade() {
                let change = CalendarChange::Subscribe {
                    id: id.to_string(),
                    subscribed,
                };
                make(&app, &state, &runtime, account_id, &sharer, change);
            }
        });
    }
    let app = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    ui.on_make_default(move |account_id, id| {
        if let Some(app) = app.upgrade() {
            let change = CalendarChange::MakeDefault { id: id.to_string() };
            make(&app, &state, &runtime, account_id, "", change);
        }
    });
}

/// Makes `change` to account `account_id`'s calendars, or to those of
/// `sharer`, the server's id of someone who shares theirs with it, if the
/// dialog still shows them and no other change is on its way.
fn make(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    account_id: i32,
    sharer: &str,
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
    let sharer = (!sharer.is_empty()).then(|| sharer.to_owned());
    run(app, runtime, core, account_id, Some((sharer, change)));
}

/// Lists account `account_id`'s calendars, first making `change`, if any,
/// to its own or to those of the sharer named with it.
fn run(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    core: CoreMailSource,
    account_id: i32,
    change: Option<(Option<String>, CalendarChange)>,
) {
    let app = app.as_weak();
    runtime.spawn(async move {
        let account = i64::from(account_id);
        let calendars = match &change {
            Some((sharer, change)) => {
                core.change_jmap_calendars(account, sharer.as_deref(), change.clone())
                    .await
            }
            None => core.jmap_calendars(account).await,
        };
        let change = change.map(|(_, change)| change);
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

/// What a change to the calendars fails with when the server doesn't let
/// the user make it, such as a change to a calendar someone shares that
/// the server keeps as the owner has it.
pub(crate) const REFUSED: &str = "refused";

/// What says that `change`, or reading the calendars, failed, and why.
fn failure(change: Option<&CalendarChange>, error: String) -> UiMessage {
    if error == REFUSED
        && let Some(change) = change
    {
        return refused(change);
    }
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

/// What says that the server didn't let the user make `change`.
fn refused(change: &CalendarChange) -> UiMessage {
    match change {
        CalendarChange::Create { .. } => {
            UiMessage::plain("The server doesn't let you create calendars.")
        }
        CalendarChange::Rename { .. } => {
            UiMessage::plain("The server doesn't let you rename this calendar.")
        }
        CalendarChange::Recolor { .. } => {
            UiMessage::plain("The server doesn't let you change this calendar's color.")
        }
        CalendarChange::Delete { .. } => {
            UiMessage::plain("The server doesn't let you delete this calendar.")
        }
        CalendarChange::Subscribe {
            subscribed: true, ..
        } => UiMessage::plain("The server doesn't let you sync this calendar."),
        CalendarChange::Subscribe {
            subscribed: false, ..
        } => UiMessage::plain("The server doesn't let you stop syncing this calendar."),
        CalendarChange::MakeDefault { .. } => {
            UiMessage::plain("The server doesn't let you make this calendar the default.")
        }
    }
}

/// The account's own calendars, then those of each person who shares some
/// with it, under a heading with their name.
fn rows(calendars: &JmapCalendars) -> Vec<CalendarRow> {
    let own = calendars.calendars.iter().map(|calendar| row("", calendar));
    let theirs = calendars.others.iter().flat_map(|others| {
        std::iter::once(heading(others)).chain(
            others
                .calendars
                .iter()
                .map(|calendar| row(&others.remote_account_id, calendar)),
        )
    });
    own.chain(theirs).collect()
}

/// The heading over the calendars someone shares with the account. The
/// address is left out where it's all that is known as their name.
fn heading(others: &SharedCalendars) -> CalendarRow {
    let owner = &others.owner;
    let address = owner
        .address
        .as_deref()
        .filter(|address| *address != owner.name);
    CalendarRow {
        heading: true,
        sharer: others.remote_account_id.as_str().into(),
        name: owner.name.as_str().into(),
        address: address.unwrap_or_default().into(),
        ..Default::default()
    }
}

/// A calendar of the account's own, or of `sharer`, the server's id of whom
/// it belongs to.
fn row(sharer: &str, calendar: &JmapCalendar) -> CalendarRow {
    CalendarRow {
        id: calendar.id.as_str().into(),
        sharer: sharer.into(),
        name: calendar.name.as_str().into(),
        color: color(calendar),
        is_default: calendar.is_default,
        subscribed: calendar.is_subscribed,
        here: calendar.calendar_id.is_some(),
        writable: calendar.may_write,
        deletable: calendar.may_delete,
        shared: calendar.shared,
        ..Default::default()
    }
}

/// The color a calendar shows in, as the calendar view has it while it's
/// here, else its color on the server, or transparent while it has none.
fn color(calendar: &JmapCalendar) -> slint::Color {
    let color = calendar.color.as_deref().unwrap_or_default();
    match calendar.calendar_id {
        Some(id) => calendar_colors::shown(color, id),
        None if !color.is_empty() => calendar_colors::shown(color, 0),
        None => slint::Color::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::models::CalendarOwner;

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
            others: Vec::new(),
        };
        let rows = rows(&calendars);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.id.as_str(), row.name.as_str()), ("c1", "Team"));
        assert_eq!(row.color, slint::Color::from_rgb_u8(0x8b, 0x5c, 0xf6));
        assert!(row.is_default && !row.subscribed && row.here && row.writable);
        assert!(!row.deletable && row.shared);
        let delete = CalendarChange::Delete { id: "c1".into() };
        assert_eq!(
            failure(Some(&delete), "forbidden".into()).english(),
            "Could not delete the calendar: forbidden"
        );
        let read = failure(None, "offline".into());
        assert_eq!(read.key(), "Could not read the calendars: {}");
        // A change the server doesn't let the user make says so plainly.
        let rename = CalendarChange::Rename {
            id: "c1".into(),
            name: "Mine".into(),
        };
        assert_eq!(
            failure(Some(&rename), REFUSED.into()).english(),
            "The server doesn't let you rename this calendar."
        );
        let stop = CalendarChange::Subscribe {
            id: "c1".into(),
            subscribed: false,
        };
        assert_eq!(
            failure(Some(&stop), REFUSED.into()).key(),
            "The server doesn't let you stop syncing this calendar."
        );
        // Reading them has no change to name.
        assert_eq!(
            failure(None, REFUSED.into()).key(),
            "Could not read the calendars: {}"
        );
    }

    /// Those come after the account's own, under a heading with the name of
    /// whoever shares them, and each names the account it is in, as two of
    /// them may have the same id.
    #[test]
    fn calendars_of_others_come_under_their_names() {
        let shared = |id: &str, name: &str, address: Option<&str>| SharedCalendars {
            remote_account_id: id.into(),
            owner: CalendarOwner {
                name: name.into(),
                address: address.map(str::to_owned),
            },
            calendars: vec![calendar(None, None)],
        };
        let team = "team@example.com";
        let calendars = JmapCalendars {
            may_create: true,
            has_default: true,
            calendars: vec![calendar(None, None)],
            others: vec![
                shared("a2", "Alice Example", Some("alice@example.com")),
                shared("a3", team, Some(team)),
                shared("a4", "Bob", None),
            ],
        };
        let rows = rows(&calendars);
        let shown = rows
            .iter()
            .map(|row| {
                (
                    row.heading,
                    row.sharer.as_str(),
                    row.id.as_str(),
                    row.name.as_str(),
                    row.address.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            [
                (false, "", "c1", "Team", ""),
                (true, "a2", "", "Alice Example", "alice@example.com"),
                (false, "a2", "c1", "Team", ""),
                // An address known as the name isn't shown twice.
                (true, "a3", "", team, ""),
                (false, "a3", "c1", "Team", ""),
                (true, "a4", "", "Bob", ""),
                (false, "a4", "c1", "Team", ""),
            ]
        );
    }

    /// A calendar here without a color shows in the one the calendar view
    /// gives it, one elsewhere in its server's, and one with none in none.
    #[test]
    fn calendars_show_in_the_colors_the_calendar_view_draws() {
        let here = color(&calendar(None, Some(6)));
        assert_eq!(here, calendar_colors::shown("", 6));
        let elsewhere = color(&calendar(Some("#26a269"), None));
        assert_eq!(elsewhere, slint::Color::from_rgb_u8(0x26, 0xa2, 0x69));
        assert_eq!(color(&calendar(None, None)).alpha(), 0);
    }
}
