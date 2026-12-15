//! The reminders in an event's details (`EventReminderChoice` in
//! ui/event-reminders.slint): what they are, and the user's choice of them
//! for every occurrence. The core applies a choice at once and sends it to
//! the event's calendar server, for the user's other devices.

use super::*;
use crate::settings_controller::{REMINDER_LEADS, next_lead};
use flectar_mail_core::ReminderChoice;
use slint::SharedString;

/// The event whose reminders show, and what they are.
#[derive(Debug, Default)]
struct Shown {
    event_id: i64,
    /// The occurrence shown, by its RECURRENCE-ID; none for the whole
    /// event.
    occurrence: Option<i64>,
    /// Its reminders, in minutes before it starts, the nearest first.
    minutes: Vec<i64>,
    /// What each choice is, in minutes.
    choices: Vec<i64>,
    most: usize,
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let shown = Rc::new(RefCell::new(Shown::default()));
    let ui = app.global::<EventReminderChoice>();

    let (app_weak, load_state, load_runtime, load_shown) = (
        app.as_weak(),
        Rc::clone(state),
        runtime.clone(),
        Rc::clone(&shown),
    );
    ui.on_load(move |event_id, occurrence| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let event_id = i64::from(event_id);
        // An occurrence of a repeating event comes by its RECURRENCE-ID, or
        // empty for the whole event.
        let occurrence = occurrence.parse::<i64>().ok();
        {
            let mut shown = load_shown.borrow_mut();
            shown.event_id = event_id;
            shown.occurrence = occurrence;
        }
        let core = load_state.borrow().core.clone();
        let choice = match core {
            Some(core) => load_runtime
                .block_on(core.event_reminder_choice(event_id, occurrence))
                .unwrap_or_else(|error| {
                    crate::undo::warn(
                        &app,
                        UiMessage::detail("Could not load the event's reminders: {}", error),
                    );
                    ReminderChoice::default()
                }),
            None => ReminderChoice::default(),
        };
        apply(&app, &mut load_shown.borrow_mut(), choice);
    });

    let choose = {
        let (app_weak, state, runtime, shown) = (
            app.as_weak(),
            Rc::clone(state),
            runtime.clone(),
            Rc::clone(&shown),
        );
        Rc::new(move |minutes: Vec<i64>| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let Some(core) = state.borrow().core.clone() else {
                return;
            };
            let (event_id, occurrence) = {
                let shown = shown.borrow();
                (shown.event_id, shown.occurrence)
            };
            let choice = runtime
                .block_on(core.choose_event_reminders(event_id, occurrence, minutes))
                .unwrap_or_else(|error| {
                    crate::undo::warn(
                        &app,
                        UiMessage::detail("Could not change the event's reminders: {}", error),
                    );
                    // What it still has, as a select shows the choice.
                    runtime
                        .block_on(core.event_reminder_choice(event_id, occurrence))
                        .unwrap_or_default()
                });
            apply(&app, &mut shown.borrow_mut(), choice);
        })
    };

    let (added_shown, choose_added) = (Rc::clone(&shown), Rc::clone(&choose));
    // Each works out the reminders before choosing them, so that `shown`
    // is free again when the choice comes back to it.
    ui.on_add(move || {
        let minutes = added(&added_shown.borrow());
        if let Some(minutes) = minutes {
            choose_added(minutes);
        }
    });

    let (changed_shown, choose_changed) = (Rc::clone(&shown), Rc::clone(&choose));
    ui.on_change(move |row, choice| {
        let minutes = {
            let shown = changed_shown.borrow();
            let choice = usize::try_from(choice)
                .ok()
                .and_then(|choice| shown.choices.get(choice).copied());
            usize::try_from(row)
                .ok()
                .zip(choice)
                .and_then(|(row, choice)| changed(&shown.minutes, row, choice))
        };
        if let Some(minutes) = minutes {
            choose_changed(minutes);
        }
    });

    let (removed_shown, choose_removed) = (shown, choose);
    ui.on_remove(move |row| {
        let mut minutes = removed_shown.borrow().minutes.clone();
        if let Some(row) = usize::try_from(row).ok().filter(|&row| row < minutes.len()) {
            minutes.remove(row);
            choose_removed(minutes);
        }
    });
}

/// Show `choice` in the details, and keep it for the user's changes.
fn apply(app: &AppWindow, shown: &mut Shown, choice: ReminderChoice) {
    let choices = choices_with(&choice.minutes);
    let leads = app.global::<EventReminders>();
    let names: Vec<SharedString> = choices
        .iter()
        .map(|&minutes| leads.invoke_lead_label(i32::try_from(minutes).unwrap_or(i32::MAX)))
        .collect();
    let chosen: Vec<i32> = choice
        .minutes
        .iter()
        .filter_map(|minutes| choices.iter().position(|choice| choice == minutes))
        .filter_map(|choice| i32::try_from(choice).ok())
        .collect();
    let ui = app.global::<EventReminderChoice>();
    ui.set_choices(ModelRc::new(VecModel::from(names)));
    ui.set_chosen(ModelRc::new(VecModel::from(chosen)));
    ui.set_most(i32::try_from(choice.most).unwrap_or(i32::MAX));
    ui.set_changeable(choice.changeable);
    ui.set_defaults(choice.defaults);
    ui.set_others(choice.others > 0);
    shown.minutes = choice.minutes;
    shown.choices = choices;
    shown.most = choice.most;
}

/// What a reminder can be: those Settings offers, and the event's own, the
/// nearest to the start first.
fn choices_with(minutes: &[i64]) -> Vec<i64> {
    let mut choices: Vec<i64> = REMINDER_LEADS.iter().chain(minutes).copied().collect();
    choices.sort_unstable();
    choices.dedup();
    choices
}

/// The reminders with one more, as Settings adds one; none when it has as
/// many as it can.
fn added(shown: &Shown) -> Option<Vec<i64>> {
    if shown.minutes.len() >= shown.most {
        return None;
    }
    let lead = next_lead(&shown.minutes)?;
    let mut minutes = shown.minutes.clone();
    minutes.push(lead);
    Some(minutes)
}

/// The reminders once the one in `row` is `choice` minutes before; none
/// when nothing changes. Chosen twice is the same reminder: the row merges
/// with the other.
fn changed(minutes: &[i64], row: usize, choice: i64) -> Option<Vec<i64>> {
    if *minutes.get(row)? == choice {
        return None;
    }
    let mut minutes = minutes.to_vec();
    if minutes.contains(&choice) {
        minutes.remove(row);
    } else {
        minutes[row] = choice;
    }
    Some(minutes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headless_app() -> AppWindow {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        AppWindow::new().unwrap()
    }

    #[test]
    fn reminders_show_in_words_among_the_choices() {
        let app = headless_app();
        let mut shown = Shown::default();
        let choice = ReminderChoice {
            minutes: vec![45, 1440],
            defaults: false,
            others: 1,
            most: 5,
            changeable: true,
        };
        apply(&app, &mut shown, choice);
        let ui = app.global::<EventReminderChoice>();
        let choices: Vec<String> = ui.get_choices().iter().map(String::from).collect();
        assert_eq!(
            choices,
            [
                "At the time of the event",
                "5 minutes before",
                "10 minutes before",
                "15 minutes before",
                "30 minutes before",
                "45 minutes before",
                "1 hour before",
                "2 hours before",
                "1 day before",
                "2 days before",
                "1 week before",
            ]
        );
        assert_eq!(ui.get_chosen().iter().collect::<Vec<_>>(), [5, 8]);
        assert!(ui.get_changeable() && ui.get_others() && !ui.get_defaults());
        assert_eq!(ui.get_most(), 5);
        assert_eq!(shown.minutes, [45, 1440]);
        assert_eq!(
            app.global::<EventReminders>()
                .invoke_lead_label(3 * 7 * 24 * 60),
            "3 weeks before"
        );
        assert_eq!(
            app.global::<EventReminders>().invoke_lead_label(90),
            "90 minutes before"
        );
    }

    #[test]
    fn an_events_own_reminders_are_among_the_choices() {
        assert_eq!(choices_with(&[]), REMINDER_LEADS);
        // 45 minutes, set in another app, and a quarter of an hour, which
        // Settings offers anyway.
        assert_eq!(
            choices_with(&[45, 15]),
            [0, 5, 10, 15, 30, 45, 60, 120, 1440, 2880, 10_080]
        );
    }

    #[test]
    fn a_reminder_is_added_only_while_there_is_room() {
        let mut shown = Shown {
            most: 1,
            ..Shown::default()
        };
        assert_eq!(added(&shown), Some(vec![15]));
        shown.minutes = vec![15];
        assert_eq!(added(&shown), None);
        shown.most = 5;
        assert_eq!(added(&shown), Some(vec![15, 30]));
    }

    #[test]
    fn choosing_a_reminder_already_there_merges_the_rows() {
        assert_eq!(changed(&[10, 60], 0, 30), Some(vec![30, 60]));
        assert_eq!(changed(&[10, 60], 0, 60), Some(vec![60]));
        assert_eq!(changed(&[10, 60], 1, 60), None);
        assert_eq!(changed(&[10], 3, 60), None);
    }
}
