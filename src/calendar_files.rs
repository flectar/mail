//! Importing events from a calendar file, as other calendars export them, and
//! exporting a calendar to one (ui/dialogs/calendar-files-dialog.slint).

use super::*;
use flectar_mail_core::calendar_files::MAX_FILE_BYTES;
use flectar_mail_core::models::{EventImport, EventImportPreview};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum Question {
    Import,
    Export,
}

/// A calendar to choose.
struct Choice {
    /// None is for the events on this device, which are in no calendar.
    calendar: Option<i64>,
    name: String,
    /// It is in Outlook, which has only a part of its events here and can't
    /// take every event.
    outlook: bool,
}

/// How what the dialog asked for ended.
enum Ended {
    Imported(EventImport),
    Told(UiMessage),
    Cancelled,
}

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
/// imported only to a calendar that takes them. The dialog starts with the
/// first, so for an import someone else's come after the user's own, or after
/// this device when there is none.
fn choices(
    rows: impl Iterator<Item = CalendarSourceRow>,
    question: Question,
    this_device: String,
) -> Vec<Choice> {
    let mut rows = rows
        .filter(|row| question == Question::Export || (row.enabled && !row.read_only))
        .collect::<Vec<_>>();
    if question == Question::Import {
        rows.sort_by_key(|row| row.someone_elses);
    }
    let only_others =
        question == Question::Import && rows.first().is_some_and(|row| row.someone_elses);
    let mut choices = rows
        .into_iter()
        .map(|row| {
            let name = if row.whose.is_empty() {
                row.name.to_string()
            } else {
                format!("{} · {}", row.name, row.whose)
            };
            Choice {
                calendar: Some(i64::from(row.id)),
                name,
                outlook: row.provider == "microsoft",
            }
        })
        .collect::<Vec<_>>();
    let at = if only_others { 0 } else { choices.len() };
    choices.insert(
        at,
        Choice {
            calendar: None,
            name: this_device,
            outlook: false,
        },
    );
    choices
}

/// What a picked file leads to instead of the dialog.
fn preview_notice(preview: &EventImportPreview) -> Option<UiMessage> {
    if preview.too_large {
        Some(UiMessage::detail(
            "This file is larger than {} MB.",
            MAX_FILE_BYTES / (1024 * 1024),
        ))
    } else if preview.events == 0 {
        Some(UiMessage::plain("No events found in this file."))
    } else {
        None
    }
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
        let core = self
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::file_core);
        let Some(core) = core else {
            return;
        };
        let import = self
            .documents
            .import_with(dialog(&app, UiMessage::plain("Import events")));
        let request: documents::DocumentFuture<Option<(Vec<u8>, EventImportPreview)>> =
            Box::pin(async move {
                // Read before the document is dropped, which may delete a copy.
                let Some(document) = import.await? else {
                    return Ok(None);
                };
                let file = contact_import::read_file(document.path(), MAX_FILE_BYTES).await?;
                let preview = core
                    .preview_event_import(file.clone())
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(Some((file, preview)))
            });
        let this = Rc::clone(self);
        documents::run_request(&self.runtime, request, move |result| {
            let Some(app) = this.app.upgrade() else {
                return;
            };
            match result {
                Ok(Some((file, preview))) => {
                    if let Some(notice) = preview_notice(&preview) {
                        undo::tell(&app, notice);
                        return;
                    }
                    let count = |count| i32::try_from(count).unwrap_or(i32::MAX);
                    let ui = app.global::<CalendarFiles>();
                    ui.set_event_count(count(preview.events));
                    ui.set_unreadable_count(count(preview.unreadable));
                    ui.set_not_in_outlook_count(count(preview.not_in_outlook));
                    this.picked.replace(file);
                    this.ask(&app, Question::Import);
                }
                Ok(None) => {}
                Err(error) => undo::tell(
                    &app,
                    UiMessage::detail("Could not read the calendar file: {}", error),
                ),
            }
        });
    }

    fn ask(&self, app: &AppWindow, question: Question) {
        let this_device = translated(app, &UiMessage::plain("Local calendar")).to_string();
        let choices = choices(app.get_calendar_sources().iter(), question, this_device);
        let names = choices
            .iter()
            .map(|choice| slint::SharedString::from(&choice.name))
            .collect::<Vec<_>>();
        let outlook = choices.iter().map(|choice| choice.outlook);
        let outlook = outlook.collect::<Vec<_>>();
        self.asked.replace(Some((question, choices)));
        let ui = app.global::<CalendarFiles>();
        ui.set_calendars(ModelRc::new(VecModel::from(names)));
        ui.set_in_outlook(ModelRc::new(VecModel::from(outlook)));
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
        let (Some(core), Some(chosen)) = (core, chosen) else {
            self.picked.take();
            ui.set_stage("".into());
            return;
        };
        ui.set_stage("working".into());
        let calendar_id = chosen.calendar;
        let request: documents::DocumentFuture<Ended> = match question {
            Question::Import => {
                let file = self.picked.take();
                Box::pin(async move {
                    core.import_events(file, calendar_id)
                        .await
                        .map(Ended::Imported)
                        .map_err(|error| error.to_string())
                })
            }
            Question::Export => {
                let dialog = dialog(&app, UiMessage::plain("Export a calendar"));
                let documents = Arc::clone(&self.documents);
                let staging = self.staging.clone();
                let file_name = documents::safe_name(&format!("{}.ics", chosen.name), None);
                Box::pin(async move {
                    let calendar = core
                        .export_events(calendar_id)
                        .await
                        .map_err(|error| error.to_string())?;
                    let Some(calendar) = calendar else {
                        return Ok(Ended::Told(UiMessage::plain(
                            "This calendar has no events.",
                        )));
                    };
                    let saved = documents::export_bytes(
                        documents,
                        staging,
                        calendar.into_bytes(),
                        file_name,
                        dialog,
                    )
                    .await?;
                    Ok(if saved {
                        Ended::Told(UiMessage::plain("Calendar exported."))
                    } else {
                        Ended::Cancelled
                    })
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
                Ok(Ended::Imported(import)) => undo::imported(&app, import),
                Ok(Ended::Told(message)) => undo::tell(&app, message),
                Ok(Ended::Cancelled) => {}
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

    fn ids(rows: &[CalendarSourceRow], question: Question) -> Vec<Option<i64>> {
        choices(rows.iter().cloned(), question, "This device".to_owned())
            .into_iter()
            .map(|choice| choice.calendar)
            .collect()
    }

    #[test]
    fn events_go_only_to_calendars_that_take_them() {
        let row = |id, name: &str| CalendarSourceRow {
            id,
            name: name.into(),
            whose: "me@example.com".into(),
            enabled: true,
            ..Default::default()
        };
        let mut shared = row(2, "Shared");
        shared.read_only = true;
        let mut paused = row(3, "Paused");
        paused.enabled = false;
        // A closed list in the sidebar hides a row, and takes no choice away.
        let mut collapsed = row(4, "Collapsed");
        collapsed.list_closed = true;
        let rows = [row(1, "Work"), shared, paused, collapsed];

        assert_eq!(ids(&rows, Question::Import), [Some(1), Some(4), None]);
        assert_eq!(
            ids(&rows, Question::Export),
            [Some(1), Some(2), Some(3), Some(4), None]
        );
        let named = choices(rows.iter().cloned(), Question::Import, "Here".to_owned());
        assert_eq!(named[0].name, "Work · me@example.com");
        assert_eq!(named[2].name, "Here");
    }

    #[test]
    fn an_import_starts_with_a_calendar_of_the_users_own() {
        let row = |id, someone_elses| CalendarSourceRow {
            id,
            someone_elses,
            enabled: true,
            ..Default::default()
        };
        let rows = [row(1, true), row(2, false), row(3, true)];
        assert_eq!(
            ids(&rows, Question::Import),
            [Some(2), Some(1), Some(3), None]
        );
        assert_eq!(ids(&rows[..1], Question::Import), [None, Some(1)]);
        assert_eq!(ids(&rows[..1], Question::Export), [Some(1), None]);
    }

    #[test]
    fn only_outlook_calendars_have_a_part_of_their_events_here() {
        let mut outlook = CalendarSourceRow {
            id: 1,
            enabled: true,
            provider: "microsoft".into(),
            ..Default::default()
        };
        let mut google = outlook.clone();
        (outlook.name, google.name) = ("Office".into(), "Home".into());
        google.provider = "gmail".into();
        let choices = choices(
            [outlook, google].into_iter(),
            Question::Export,
            "Here".to_owned(),
        );
        let outlook: Vec<_> = choices.iter().map(|choice| choice.outlook).collect();
        assert_eq!(outlook, [true, false, false]);
    }

    #[test]
    fn a_file_without_events_ends_in_a_notice() {
        let preview = |events, unreadable, too_large| EventImportPreview {
            events,
            unreadable,
            not_in_outlook: 0,
            too_large,
        };
        assert!(preview_notice(&preview(0, 0, true)).is_some());
        assert!(preview_notice(&preview(0, 3, false)).is_some());
        assert!(preview_notice(&preview(1, 3, false)).is_none());
    }
}
