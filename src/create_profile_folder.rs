//! The profile menu's New folder. Keep the checked accounts and the core's
//! requests together, including while a name temporarily disables a row.

use super::*;
use ProfileFolderState as Status;
use flectar_mail_core::profile_folder::{Availability, Outcome, Request, valid_name};

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<ProfileFolderUi>();
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        profile: RefCell::default(),
        choices: RefCell::default(),
        retry: RefCell::default(),
    });
    let this = controller.clone();
    ui.on_start(move || this.start());
    let this = controller.clone();
    ui.on_review(move || this.review());
    let this = controller.clone();
    ui.on_choose(move |index, checked| this.choose(Some(index), checked));
    let this = controller.clone();
    ui.on_choose_all(move |checked| this.choose(None, checked));
    let this = controller.clone();
    ui.on_retry(move || this.load(true));
    let this = controller.clone();
    ui.on_create(move || this.create());
    ui.on_back(move || controller.back());
}

struct Choice {
    request: Request,
    checked: bool,
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    profile: RefCell<Option<MailProfile>>,
    choices: RefCell<Vec<Choice>>,
    retry: RefCell<HashSet<i64>>,
}

impl Controller {
    fn start(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<ProfileFolderUi>();
        let state = self.state.borrow();
        let Some(profile) = state.account_presentation.active_profile() else {
            return;
        };
        if !ui.get_stage().is_empty() || profile.account_ids.len() < 2 || state.core.is_none() {
            return;
        }
        self.profile.replace(Some(profile.clone()));
        ui.set_profile(profile.name.as_str().into());
        ui.set_name("".into());
        self.load(false);
    }

    fn load(self: &Rc<Self>, retry: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_preparing() || (retry && (ui.get_stage() != "done" || !ui.get_can_retry())) {
            return;
        }
        let (Some(profile), Some(source)) = (
            self.profile.borrow().clone(),
            self.state.borrow().core.clone(),
        ) else {
            return;
        };
        ui.set_rows(ModelRc::default());
        ui.set_available(0);
        ui.set_selected(0);
        ui.set_created(0);
        ui.set_can_retry(false);
        ui.set_error("".into());
        ui.set_preparing(true);
        ui.set_stage("review".into());
        let task = self.runtime.spawn(async move {
            source
                .profile_folder_core()
                .profile_folder_accounts(profile)
                .await
        });
        let this = self.clone();
        let spawned = slint::spawn_local(async move {
            let result = task.await;
            let Some(app) = this.app.upgrade() else {
                return;
            };
            let ui = app.global::<ProfileFolderUi>();
            ui.set_preparing(false);
            let Ok(Ok(requests)) = result else {
                ui.set_error("accounts".into());
                return;
            };
            let failed = this.retry.take();
            let choices = requests
                .into_iter()
                .map(|request| {
                    let checked = if retry {
                        failed.contains(&request.account_id())
                    } else {
                        request.availability() == Availability::Server
                    };
                    Choice { request, checked }
                })
                .collect();
            this.choices.replace(choices);
            this.review();
        });
        if spawned.is_err() {
            ui.set_preparing(false);
            ui.set_error("accounts".into());
        }
    }

    fn review(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_stage() != "review" || ui.get_preparing() || ui.get_error() == "accounts" {
            return;
        }
        let name = ui.get_name();
        ui.set_error(
            if name.is_empty() || valid_name(&name) {
                ""
            } else {
                "name"
            }
            .into(),
        );
        let mut choices = self.choices.borrow_mut();
        let rows: Vec<_> = choices
            .iter_mut()
            .map(|choice| {
                choice.request.set_name(&name);
                choice.row()
            })
            .collect();
        ui.set_available(
            choices
                .iter()
                .filter(|c| c.request.availability().selectable())
                .count() as i32,
        );
        ui.set_selected(rows.iter().filter(|row| row.selected).count() as i32);
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn choose(&self, index: Option<i32>, checked: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_stage() != "review" || ui.get_preparing() {
            return;
        }
        let rows = ui.get_rows();
        for (i, choice) in self.choices.borrow_mut().iter_mut().enumerate() {
            if index.is_none_or(|index| i as i32 == index)
                && choice.request.availability().selectable()
                && let Some(mut row) = rows.row_data(i)
            {
                choice.checked = checked;
                row.selected = checked;
                rows.set_row_data(i, row);
            }
        }
        ui.set_selected(rows.iter().filter(|row| row.selected).count() as i32);
    }

    fn back(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_preparing() {
            return;
        }
        if ui.get_stage() == "running" {
            ui.set_stopping(true);
            return;
        }
        self.profile.take();
        self.choices.take();
        self.retry.take();
        ui.set_stage("".into());
        ui.set_profile("".into());
        ui.set_name("".into());
        ui.set_rows(ModelRc::default());
    }

    fn create(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_stage() != "review" || ui.get_preparing() || !valid_name(&ui.get_name()) {
            return;
        }
        let Some(source) = self.state.borrow().core.clone() else {
            return;
        };
        // Include the last edit made by an input method before Enter.
        self.review();
        if ui.get_selected() == 0 {
            return;
        }
        let rows = ui.get_rows();
        let mut selected = Vec::new();
        for (i, choice) in self.choices.take().into_iter().enumerate() {
            if !choice.request.availability().selectable() {
                continue;
            }
            if choice.checked {
                status(&rows, i, Status::Waiting, "");
                selected.push((i, choice.request));
            } else {
                status(&rows, i, Status::Skipped, "");
            }
        }
        ui.set_name(ui.get_name().trim().into());
        ui.set_stage("running".into());
        let this = self.clone();
        let spawned = slint::spawn_local(async move {
            for (i, request) in selected {
                let Some(stopping) = this
                    .app
                    .upgrade()
                    .map(|app| app.global::<ProfileFolderUi>().get_stopping())
                else {
                    return;
                };
                let id = request.account_id();
                if stopping {
                    this.retry.borrow_mut().insert(id);
                    status(&rows, i, Status::Stopped, "");
                    continue;
                }
                status(&rows, i, Status::Creating, "");
                let core = source.profile_folder_core();
                let result = this
                    .runtime
                    .spawn(async move { core.create_profile_folder(request).await })
                    .await;
                let outcome = match result {
                    Ok(Outcome::Created) => Status::Created,
                    Ok(Outcome::Exists) => Status::Existing,
                    Ok(Outcome::Changed) => Status::Changed,
                    Ok(Outcome::NotCreated(reason)) => {
                        this.retry.borrow_mut().insert(id);
                        status(&rows, i, Status::Failed, &reason);
                        continue;
                    }
                    Ok(Outcome::Unconfirmed) | Err(_) => Status::Unconfirmed,
                };
                status(&rows, i, outcome, "");
            }
            let Some(app) = this.app.upgrade() else {
                return;
            };
            let ui = app.global::<ProfileFolderUi>();
            ui.set_stopping(false);
            ui.set_created(
                rows.iter()
                    .filter(|row| row.status == Status::Created)
                    .count() as i32,
            );
            ui.set_can_retry(
                !this.retry.borrow().is_empty()
                    || rows.iter().any(|row| row.status == Status::Changed),
            );
            ui.set_stage("done".into());
            if let Err(error) = refresh_from_source(&app, &this.state, &this.runtime, true, &[]) {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            }
        });
        if spawned.is_err() {
            ui.set_stage("review".into());
            ui.set_error("accounts".into());
            ui.set_selected(0);
        }
    }
}

impl Choice {
    fn row(&self) -> ProfileFolderRow {
        let request = &self.request;
        let availability = request.availability();
        ProfileFolderRow {
            label: request.label().into(),
            address: request.email().into(),
            detail: request.similar_name().unwrap_or_default().into(),
            selected: self.checked && availability.selectable(),
            status: match availability {
                Availability::Server => Status::Server,
                Availability::OnDevice => Status::OnDevice,
                Availability::Exists => Status::Existing,
                Availability::Labels => Status::Labels,
                Availability::Shared => Status::Shared,
                Availability::NoPermission => Status::NoPermission,
                Availability::Unavailable => Status::Unavailable,
                Availability::InvalidName => Status::InvalidName,
            },
        }
    }
}

fn status(rows: &ModelRc<ProfileFolderRow>, i: usize, status: Status, detail: &str) {
    if let Some(mut row) = rows.row_data(i) {
        row.status = status;
        row.detail = detail.into();
        rows.set_row_data(i, row);
    }
}
#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::reader_window_tests::{Inbox, inbox_with_events, until, write};

    fn setup(inbox: &Inbox) {
        write(
            inbox,
            "UPDATE accounts SET mail_protocol='pop3' WHERE id=1;
            INSERT INTO accounts (id, email, provider, auth_kind, mail_protocol, username,
                incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json)
            SELECT 2, 'two@example.test', 'generic', 'password', 'pop3', 'two',
                'h', 995, 'h', 587, 1, settings_json FROM accounts WHERE id=1",
        );
        let settings = inbox.runtime.block_on(async {
            let (_, team) = inbox
                .core
                .save_mail_profile(None, "Team".into(), "#123456".into())
                .await
                .unwrap();
            for id in [1, 2] {
                inbox
                    .core
                    .assign_account_profile(id, Some(team.id.clone()))
                    .await
                    .unwrap();
            }
            inbox
                .core
                .set_active_mail_profile(Some(team.id))
                .await
                .unwrap()
        });
        inbox.state.borrow_mut().account_presentation =
            AccountPresentationSettings::from_settings(&settings);
        install(&inbox.app, &inbox.state, inbox.runtime.handle());
    }

    fn has_folder(inbox: &Inbox, id: i64) -> bool {
        inbox
            .runtime
            .block_on(inbox.core.profile_folder_core().list_folders(Some(id)))
            .unwrap()
            .iter()
            .any(|folder| folder.path == "Team news")
    }

    #[test]
    fn review_defaults_to_server_accounts_and_keeps_each_choice_while_typing() {
        let (inbox, events) = inbox_with_events();
        setup(&inbox);
        write(
            &inbox,
            "UPDATE accounts SET mail_protocol='imap' WHERE id=1",
        );
        let ui = inbox.app.global::<ProfileFolderUi>();
        ui.invoke_start();
        until(&inbox, &events, || !ui.get_preparing());
        assert_eq!(ui.get_stage(), "review");
        assert_eq!(ui.get_selected(), 1);
        assert!(ui.get_rows().row_data(0).unwrap().selected);
        assert!(!ui.get_rows().row_data(1).unwrap().selected);
        ui.invoke_create();
        assert_eq!(ui.get_stage(), "review");
        ui.invoke_choose(0, false);
        ui.invoke_choose(1, true);
        ui.set_name("A/B".into());
        ui.invoke_review();
        assert_eq!(ui.get_selected(), 0);
        ui.set_name("  Team news ".into());
        ui.invoke_review();
        assert_eq!(ui.get_selected(), 1);
        ui.invoke_create();
        ui.invoke_create();
        until(&inbox, &events, || ui.get_stage() == "done");
        assert_eq!(ui.get_rows().row_data(0).unwrap().status, Status::Skipped);
        assert_eq!(ui.get_rows().row_data(1).unwrap().status, Status::Created);
        assert!(!has_folder(&inbox, 1));
        assert!(has_folder(&inbox, 2));
        ui.invoke_back();
        assert_eq!(ui.get_stage(), "");
    }

    #[test]
    fn try_again_reviews_only_the_account_that_failed() {
        let (inbox, events) = inbox_with_events();
        setup(&inbox);
        write(
            &inbox,
            "CREATE TRIGGER refuse_second BEFORE INSERT ON folders
            WHEN NEW.account_id=2 BEGIN SELECT RAISE(ABORT, 'No room'); END;",
        );
        let ui = inbox.app.global::<ProfileFolderUi>();
        ui.invoke_start();
        until(&inbox, &events, || !ui.get_preparing());
        assert_eq!(ui.get_selected(), 0);
        ui.set_name("Team news".into());
        ui.invoke_review();
        ui.invoke_choose_all(true);
        ui.invoke_create();
        until(&inbox, &events, || ui.get_stage() == "done");
        assert_eq!(ui.get_rows().row_data(0).unwrap().status, Status::Created);
        let failed = ui.get_rows().row_data(1).unwrap();
        assert_eq!(failed.status, Status::Failed);
        assert!(failed.detail.contains("No room"));
        assert!(ui.get_can_retry());
        write(&inbox, "DROP TRIGGER refuse_second");
        ui.invoke_retry();
        until(&inbox, &events, || !ui.get_preparing());
        assert_eq!(ui.get_stage(), "review");
        assert_eq!(ui.get_name(), "Team news");
        assert_eq!(ui.get_rows().row_data(0).unwrap().status, Status::Existing);
        assert_eq!(ui.get_selected(), 1);
        assert!(ui.get_rows().row_data(1).unwrap().selected);
        ui.invoke_create();
        until(&inbox, &events, || ui.get_stage() == "done");
        assert!(has_folder(&inbox, 1));
        assert!(has_folder(&inbox, 2));
        assert!(!ui.get_can_retry());
    }

    #[test]
    fn stop_before_the_first_request_leaves_every_account_untouched() {
        let (inbox, events) = inbox_with_events();
        setup(&inbox);
        let ui = inbox.app.global::<ProfileFolderUi>();
        ui.invoke_start();
        until(&inbox, &events, || !ui.get_preparing());
        ui.set_name("Team news".into());
        ui.invoke_review();
        ui.invoke_choose_all(true);
        ui.invoke_create();
        ui.invoke_back();
        until(&inbox, &events, || ui.get_stage() == "done");
        assert!(
            ui.get_rows()
                .iter()
                .all(|row| row.status == Status::Stopped)
        );
        assert!(!has_folder(&inbox, 1));
        assert!(!has_folder(&inbox, 2));
    }
}
