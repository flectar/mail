//! The profile menu's New folder. Nothing is selected by default. Keep the
//! core's requests in the same order as the rows until the person confirms.

use super::*;
use flectar_mail_core::profile_folder::{Availability, Outcome, Request, valid_name};
use ProfileFolderState as Status;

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
        requests: RefCell::default(),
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
    ui.on_create(move || this.create());
    ui.on_back(move || controller.back());
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    profile: RefCell<Option<MailProfile>>,
    requests: RefCell<Vec<Request>>,
}

impl Controller {
    fn start(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let ui = app.global::<ProfileFolderUi>();
        let state = self.state.borrow();
        let Some(profile) = state.account_presentation.active_profile() else { return };
        if !ui.get_stage().is_empty() || profile.account_ids.len() < 2 || state.core.is_none() {
            return;
        }
        self.profile.replace(Some(profile.clone()));
        ui.set_profile(profile.name.as_str().into());
        ui.set_name("".into());
        ui.set_error("".into());
        ui.set_stage("name".into());
    }

    fn review(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_stage() != "name" || ui.get_preparing() {
            return;
        }
        let name = ui.get_name().trim().to_owned();
        if !valid_name(&name) {
            ui.set_error("name".into());
            return;
        }
        let (Some(profile), Some(source)) =
            (self.profile.borrow().clone(), self.state.borrow().core.clone())
        else {
            ui.set_error("accounts".into());
            return;
        };
        ui.set_name(name.as_str().into());
        ui.set_error("".into());
        ui.set_preparing(true);
        let task = self.runtime.spawn(async move {
            source.profile_folder_core().plan_profile_folder(profile, name).await
        });
        let this = self.clone();
        let spawned = slint::spawn_local(async move {
            let result = task.await;
            let Some(app) = this.app.upgrade() else { return };
            let ui = app.global::<ProfileFolderUi>();
            ui.set_preparing(false);
            let Ok(Ok(requests)) = result else {
                ui.set_error("accounts".into());
                return;
            };
            let rows: Vec<_> = requests.iter().map(row).collect();
            ui.set_available(requests.iter().filter(|r| r.availability().selectable()).count() as i32);
            ui.set_selected(0);
            this.requests.replace(requests);
            ui.set_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_stage("review".into());
        });
        if spawned.is_err() {
            ui.set_preparing(false);
            ui.set_error("accounts".into());
        }
    }

    fn choose(&self, index: Option<i32>, checked: bool) {
        let Some(app) = self.app.upgrade() else { return };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_stage() != "review" {
            return;
        }
        let rows = ui.get_rows();
        for (i, request) in self.requests.borrow().iter().enumerate() {
            if index.is_none_or(|index| i as i32 == index)
                && request.availability().selectable()
                && let Some(mut row) = rows.row_data(i)
            {
                row.selected = checked;
                rows.set_row_data(i, row);
            }
        }
        ui.set_selected(rows.iter().filter(|row| row.selected).count() as i32);
    }

    fn back(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_preparing() { return; }
        match ui.get_stage().as_str() {
            "running" => ui.set_stopping(true),
            "review" => {
                self.requests.take();
                ui.set_rows(ModelRc::default());
                ui.set_stage("name".into());
            }
            _ => {
                self.profile.take();
                ui.set_stage("".into());
                ui.set_profile("".into());
                ui.set_name("".into());
                ui.set_rows(ModelRc::default());
            }
        }
    }

    fn create(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let ui = app.global::<ProfileFolderUi>();
        if ui.get_stage() != "review" || ui.get_selected() == 0 { return; }
        let Some(source) = self.state.borrow().core.clone() else { return };
        let rows = ui.get_rows();
        let mut selected = Vec::new();
        for (i, request) in self.requests.take().into_iter().enumerate() {
            if !request.availability().selectable() { continue; }
            if rows.row_data(i).is_some_and(|row| row.selected) {
                status(&rows, i, Status::Waiting);
                selected.push((i, request));
            } else {
                status(&rows, i, Status::Skipped);
            }
        }
        ui.set_stage("running".into());
        let this = self.clone();
        let spawned = slint::spawn_local(async move {
            for (i, request) in selected {
                let Some(stopping) = this.app.upgrade().map(|app| app.global::<ProfileFolderUi>().get_stopping()) else {
                    return;
                };
                if stopping {
                    status(&rows, i, Status::Stopped);
                    continue;
                }
                status(&rows, i, Status::Creating);
                let core = source.profile_folder_core();
                let result = this.runtime.spawn(async move {
                    core.create_profile_folder(request).await
                }).await;
                let outcome = match result {
                    Ok(Ok(Outcome::Created)) => Status::Created,
                    Ok(Ok(Outcome::Exists)) => Status::Existing,
                    Ok(Ok(Outcome::Changed)) => Status::Changed,
                    // A server can complete a request even when the reply is lost.
                    Ok(Err(_)) | Err(_) => Status::Unconfirmed,
                };
                status(&rows, i, outcome);
            }
            let Some(app) = this.app.upgrade() else { return };
            let ui = app.global::<ProfileFolderUi>();
            ui.set_stopping(false);
            ui.set_stage("done".into());
            if let Err(error) = refresh_from_source(&app, &this.state, &this.runtime, true, &[]) {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            }
        });
        if spawned.is_err() {
            ui.set_stage("name".into());
            ui.set_error("accounts".into());
        }
    }
}

fn row(request: &Request) -> ProfileFolderRow {
    ProfileFolderRow {
        address: request.email().into(),
        selected: false,
        status: match request.availability() {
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

fn status(rows: &ModelRc<ProfileFolderRow>, i: usize, status: Status) {
    if let Some(mut row) = rows.row_data(i) {
        row.status = status;
        rows.set_row_data(i, row);
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::reader_window_tests::{Inbox, inbox_with_events, until, write};

    fn setup(inbox: &Inbox) {
        write(inbox, "UPDATE accounts SET mail_protocol='pop3' WHERE id=1;
            INSERT INTO accounts (id, email, provider, auth_kind, mail_protocol, username,
                incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json)
            SELECT 2, 'two@example.test', 'generic', 'password', 'pop3', 'two',
                'h', 995, 'h', 587, 1, settings_json FROM accounts WHERE id=1");
        let settings = inbox.runtime.block_on(async {
            let (_, team) = inbox.core.save_mail_profile(None, "Team".into(), "#123456".into()).await.unwrap();
            for id in [1, 2] {
                inbox.core.assign_account_profile(id, Some(team.id.clone())).await.unwrap();
            }
            inbox.core.set_active_mail_profile(Some(team.id)).await.unwrap()
        });
        inbox.state.borrow_mut().account_presentation = AccountPresentationSettings::from_settings(&settings);
        install(&inbox.app, &inbox.state, inbox.runtime.handle());
    }

    fn has_folder(inbox: &Inbox, id: i64) -> bool {
        inbox.runtime.block_on(inbox.core.profile_folder_core().list_folders(Some(id)))
            .unwrap().iter().any(|folder| folder.path == "Team news")
    }

    #[test]
    fn only_a_selected_account_gets_the_folder_and_back_discards_the_choice() {
        let (inbox, events) = inbox_with_events();
        setup(&inbox);
        let ui = inbox.app.global::<ProfileFolderUi>();
        ui.invoke_start();
        assert_eq!(ui.get_stage(), "name");
        ui.set_name("  Team news ".into());
        ui.invoke_review();
        until(&inbox, &events, || ui.get_stage() == "review");
        assert_eq!(ui.get_selected(), 0);
        ui.invoke_create();
        assert_eq!(ui.get_stage(), "review");
        ui.invoke_choose_all(true);
        assert_eq!(ui.get_selected(), 2);
        ui.invoke_back();
        assert_eq!(ui.get_stage(), "name");
        assert_eq!(ui.get_name(), "Team news");
        ui.invoke_review();
        until(&inbox, &events, || ui.get_stage() == "review");
        assert_eq!(ui.get_selected(), 0);
        ui.invoke_choose(1, true);
        ui.invoke_create();
        ui.invoke_create();
        until(&inbox, &events, || ui.get_stage() == "done");
        assert_eq!(ui.get_rows().row_data(0).unwrap().status, Status::Skipped);
        assert_eq!(ui.get_rows().row_data(1).unwrap().status, Status::Created);
        assert!(!has_folder(&inbox, 1));
        assert!(has_folder(&inbox, 2));
        ui.invoke_back();
        ui.invoke_start();
        ui.set_name("Team news".into());
        ui.invoke_review();
        until(&inbox, &events, || ui.get_stage() == "review");
        ui.invoke_choose_all(true);
        assert_eq!(ui.get_available(), 1);
        assert_eq!(ui.get_selected(), 1);
        assert!(!ui.get_rows().row_data(1).unwrap().selected);
    }

    #[test]
    fn stop_before_the_first_request_leaves_every_account_untouched() {
        let (inbox, events) = inbox_with_events();
        setup(&inbox);
        let ui = inbox.app.global::<ProfileFolderUi>();
        ui.invoke_start();
        ui.set_name("Team news".into());
        ui.invoke_review();
        until(&inbox, &events, || ui.get_stage() == "review");
        ui.invoke_choose_all(true);
        ui.invoke_create();
        ui.invoke_back();
        until(&inbox, &events, || ui.get_stage() == "done");
        assert!(ui.get_rows().iter().all(|row| row.status == Status::Stopped));
        assert!(!has_folder(&inbox, 1));
        assert!(!has_folder(&inbox, 2));
    }
}
