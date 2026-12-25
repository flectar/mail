//! Importing events from a calendar file, as other calendars export them, and
//! exporting a calendar to one (ui/dialogs/calendar-files-dialog.slint).

use super::*;
use flectar_mail_core::calendar_files::MAX_FILE_BYTES;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum Question {
    Import,
    Export,
}

/// A calendar to choose, with its name. None is for the events on this
/// device, which are in no calendar.
type Choice = (Option<i64>, String);

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
    staging: PathBuf,
    /// What the dialog asks and the calendars it offers.
    asked: RefCell<Option<(Question, Vec<Choice>)>>,
    /// The picked file, until its events are imported.
    picked: RefCell<Vec<u8>>,
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: &Arc<dyn documents::DocumentProvider>,
    staging: PathBuf,
) {
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        documents: Arc::clone(documents),
        staging,
        asked: RefCell::default(),
        picked: RefCell::default(),
    });
    let ui = app.global::<CalendarFiles>();
    let this = Rc::clone(&controller);
    ui.on_start_import(move || this.choose_file());
    let this = Rc::clone(&controller);
    ui.on_start_export(move || {
        if let Some(app) = this.app.upgrade() {
            this.ask(&app, Question::Export);
        }
    });
    let this = Rc::clone(&controller);
    ui.on_confirm(move |choice| this.confirm(choice));
    ui.on_close(move || controller.close());
}

/// The calendars to choose from, the events on this device last. Events are
/// imported only to a calendar that takes them.
fn choices(
    rows: impl Iterator<Item = CalendarSourceRow>,
    question: Question,
    this_device: String,
) -> Vec<Choice> {
    rows.filter(|row| question == Question::Export || (row.enabled && !row.read_only))
        .map(|row| {
            let name = if row.email.is_empty() {
                row.name.to_string()
            } else {
                format!("{} · {}", row.name, row.email)
            };
            (Some(i64::from(row.id)), name)
        })
        .chain([(None, this_device)])
        .collect()
}

fn failure(question: Question, error: String) -> UiMessage {
    match question {
        Question::Import => UiMessage::detail("Could not import events: {}", error),
        Question::Export => UiMessage::detail("Could not export the calendar: {}", error),
    }
}

impl Controller {
    fn choose_file(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let import = self
            .documents
            .import_with(dialog(&app, UiMessage::plain("Import events")));
        let request: documents::DocumentFuture<Option<Vec<u8>>> = Box::pin(async move {
            // Read before the document is dropped, which may delete a copy.
            let Some(document) = import.await? else {
                return Ok(None);
            };
            contact_import::read_file(document.path(), MAX_FILE_BYTES)
                .await
                .map(Some)
        });
        let this = Rc::clone(self);
        documents::run_request(&self.runtime, request, move |result| {
            let Some(app) = this.app.upgrade() else {
                return;
            };
            match result {
                Ok(Some(file)) => {
                    this.picked.replace(file);
                    this.ask(&app, Question::Import);
                }
                Ok(None) => {}
                Err(error) => undo::tell(&app, failure(Question::Import, error)),
            }
        });
    }

    fn ask(&self, app: &AppWindow, question: Question) {
        let this_device = translated(app, &UiMessage::plain("Local calendar")).to_string();
        let choices = choices(app.get_calendar_sources().iter(), question, this_device);
        let names = choices
            .iter()
            .map(|(_, name)| slint::SharedString::from(name))
            .collect::<Vec<_>>();
        self.asked.replace(Some((question, choices)));
        let ui = app.global::<CalendarFiles>();
        ui.set_calendars(ModelRc::new(VecModel::from(names)));
        ui.set_stage(
            match question {
                Question::Import => "import",
                Question::Export => "export",
            }
            .into(),
        );
    }

    fn confirm(self: &Rc<Self>, choice: i32) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let Some((question, mut choices)) = self.asked.take() else {
            return;
        };
        let ui = app.global::<CalendarFiles>();
        let core = self
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::file_core);
        let chosen = usize::try_from(choice)
            .ok()
            .filter(|choice| *choice < choices.len())
            .map(|choice| choices.swap_remove(choice));
        let (Some(core), Some((calendar_id, name))) = (core, chosen) else {
            self.picked.take();
            ui.set_stage("".into());
            return;
        };
        ui.set_stage("working".into());
        let request: documents::DocumentFuture<Option<UiMessage>> = match question {
            Question::Import => {
                let file = self.picked.take();
                Box::pin(async move {
                    let added = core
                        .import_events(file, calendar_id)
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok(Some(match added {
                        0 => UiMessage::plain("No new events to import."),
                        _ => UiMessage::detail("Imported {} events.", added),
                    }))
                })
            }
            Question::Export => {
                let dialog = dialog(&app, UiMessage::plain("Export a calendar"));
                let documents = Arc::clone(&self.documents);
                let staging = self.staging.clone();
                let file_name = documents::safe_name(&format!("{name}.ics"), None);
                Box::pin(async move {
                    let calendar = core
                        .export_events(calendar_id)
                        .await
                        .map_err(|error| error.to_string())?;
                    let Some(calendar) = calendar else {
                        return Ok(Some(UiMessage::plain("This calendar has no events.")));
                    };
                    let saved = documents::export_bytes(
                        documents,
                        staging,
                        calendar.into_bytes(),
                        file_name,
                        dialog,
                    )
                    .await?;
                    Ok(saved.then(|| UiMessage::plain("Calendar exported.")))
                })
            }
        };
        let weak = self.app.clone();
        documents::run_request(&self.runtime, request, move |result| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            app.global::<CalendarFiles>().set_stage("".into());
            match result {
                Ok(Some(message)) => undo::tell(&app, message),
                Ok(None) => {}
                Err(error) => undo::tell(&app, failure(question, error)),
            }
        });
    }

    fn close(&self) {
        // While it works, nothing is asked any more.
        if self.asked.take().is_none() {
            return;
        }
        self.picked.take();
        if let Some(app) = self.app.upgrade() {
            app.global::<CalendarFiles>().set_stage("".into());
        }
    }
}

fn dialog(app: &AppWindow, title: UiMessage) -> documents::DocumentDialog {
    documents::DocumentDialog {
        title: translated(app, &title).to_string(),
        filter: Some((
            translated(app, &UiMessage::plain("Calendar files")).to_string(),
            &["ics"],
        )),
        directory: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_go_only_to_calendars_that_take_them() {
        let row = |id, name: &str| CalendarSourceRow {
            id,
            name: name.into(),
            email: "me@example.com".into(),
            enabled: true,
            ..Default::default()
        };
        let mut shared = row(2, "Shared");
        shared.read_only = true;
        let mut paused = row(3, "Paused");
        paused.enabled = false;
        let rows = [row(1, "Work"), shared, paused];
        let ids = |question| {
            choices(rows.iter().cloned(), question, "This device".to_owned())
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        };

        assert_eq!(ids(Question::Import), [Some(1), None]);
        assert_eq!(ids(Question::Export), [Some(1), Some(2), Some(3), None]);
        let named = choices(rows.iter().cloned(), Question::Import, "Here".to_owned());
        assert_eq!(named[0].1, "Work · me@example.com");
        assert_eq!(named[1].1, "Here");
    }
}
