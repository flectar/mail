//! Whether an account's archived mail goes to folders by its date, chosen
//! with its folders in the settings (ui/archive-by-date.slint).

use flectar_mail_core::tasks::SpawnTask as _;
use std::{cell::RefCell, rc::Rc};

use flectar_mail_core::archive_by_date::ArchiveBy;
use slint::{ComponentHandle, SharedString};
use tokio::runtime::Handle;

use crate::{
    AppWindow, ArchiveByDate, InboxState, UiMessage, mail::CoreMailSource, ui_message::translated,
};

/// The choices, in the order of the list.
const CHOICES: [ArchiveBy; 3] = [ArchiveBy::OneFolder, ArchiveBy::Year, ArchiveBy::Month];

pub(crate) fn install(app: &AppWindow, state: &Rc<RefCell<InboxState>>, runtime: &Handle) {
    let ui = app.global::<ArchiveByDate>();
    let (weak, loading_state, loading_runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    ui.on_load(move |account_id| {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<ArchiveByDate>();
        ui.set_account_id(account_id);
        ui.set_ready(false);
        ui.set_error(SharedString::default());
        read(&app, &loading_state, &loading_runtime, account_id, None);
    });
    let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    ui.on_choose(move |account_id, choice| {
        let chosen = usize::try_from(choice)
            .ok()
            .and_then(|choice| CHOICES.get(choice));
        if let (Some(app), Some(chosen)) = (weak.upgrade(), chosen) {
            read(&app, &state, &runtime, account_id, Some(*chosen));
        }
    });
}

/// Shows the account's choice, once `change` is saved.
fn read(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &Handle,
    account_id: i32,
    change: Option<ArchiveBy>,
) {
    let Some(core) = state
        .borrow()
        .core
        .as_ref()
        .map(CoreMailSource::account_preferences_core)
    else {
        return;
    };
    let app = app.as_weak();
    runtime.spawn_task(async move {
        let account = i64::from(account_id);
        let saved = match change {
            Some(change) => core.set_archive_by(account, change).await,
            None => Ok(()),
        };
        // Read either way, so the list shows what is saved.
        let current = core.archive_by(account).await;
        let _ = app.upgrade_in_event_loop(move |app| {
            let ui = app.global::<ArchiveByDate>();
            // Closed, or opened for another account, since.
            if ui.get_account_id() != account_id {
                return;
            }
            let refused = current.as_ref().ok().and_then(|it| it.refused.as_ref());
            let error = match (&saved, &current, refused) {
                (Err(error), ..) => {
                    Some(UiMessage::detail("Could not update folder settings: {}", error))
                }
                (_, Err(error), _) => {
                    Some(UiMessage::detail("Could not read the folders: {}", error))
                }
                (.., Some(refused)) => {
                    Some(UiMessage::detail("Could not create folder: {}", refused))
                }
                _ => None,
            };
            ui.set_error(
                error
                    .map(|error| translated(&app, &error))
                    .unwrap_or_default(),
            );
            if let Ok(current) = current {
                let place = CHOICES.iter().position(|choice| *choice == current.by);
                ui.set_choice(
                    place
                        .and_then(|place| i32::try_from(place).ok())
                        .unwrap_or(0),
                );
                ui.set_ready(true);
            }
        });
    });
}
