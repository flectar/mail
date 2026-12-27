//! Live company directory results are window-local, not ContactRecords.
//! Only Add opens a new contact, and saving uses the ordinary editor.
mod server;

use super::*;
use flectar_mail_core::{
    directory_server::DirectoryServer,
    error::CoreError,
    graph::directory::{self, Person},
    models::{Address, ContactName},
};
use slint::{Model, ModelRc, VecModel};

pub(super) const DEBOUNCE: Duration = Duration::from_millis(300);

/// Cancel obsolete HTTP requests. Check the generation as well: a response
/// can already be waiting for its turn in the UI event loop when cancelled.
#[derive(Default)]
pub(super) struct Lookup {
    generation: Cell<u64>,
    task: RefCell<Option<tokio::task::AbortHandle>>,
}

impl Lookup {
    pub(super) fn cancel(&self) -> u64 {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);
        next
    }

    pub(super) fn current(&self, generation: u64) -> bool {
        self.generation.get() == generation
    }

    pub(super) fn track<T>(&self, task: &tokio::task::JoinHandle<T>) {
        self.task.replace(Some(task.abort_handle()));
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn accounts(app: &AppWindow) -> Vec<AccountRow> {
    app.get_connected_accounts()
        .iter()
        .filter(|a| a.directory_available)
        .collect()
}

pub(super) fn accounts_changed(app: &AppWindow) {
    let ui = app.global::<CompanyDirectory>();
    let accounts = accounts(app);
    let id = ui.get_account_id();
    if id > 0 {
        if let Some((index, row)) = accounts.iter().enumerate().find(|(_, a)| a.id == id) {
            ui.set_account_index(index as i32);
            ui.set_can_compose(!row.receive_only);
            if !ui.get_saving() && row.directory_enabled != ui.get_connected() {
                ui.invoke_close();
            }
        } else {
            ui.invoke_close();
        }
    }
    let names = accounts.into_iter().map(|a| a.email).collect::<Vec<_>>();
    ui.set_accounts(ModelRc::new(VecModel::from(names)));
}

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    contacts: Rc<RefCell<ContactDirectoryState>>,
    runtime: tokio::runtime::Handle,
    updates: UiSender<UiTaskUpdate>,
    opener: ExternalUrlOpener,
    lookup: Lookup,
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    contacts: &Rc<RefCell<ContactDirectoryState>>,
    runtime: &tokio::runtime::Handle,
    updates: UiSender<UiTaskUpdate>,
    opener: ExternalUrlOpener,
) {
    let controller = Rc::new(Controller {
        app: app.as_weak(),
        state: state.clone(),
        contacts: contacts.clone(),
        runtime: runtime.clone(),
        updates,
        opener,
        lookup: Lookup::default(),
    });
    let ui = app.global::<CompanyDirectory>();
    let c = controller.clone();
    ui.on_open_for(move |id| {
        let Some(app) = c.app.upgrade() else { return };
        let accounts = accounts(&app);
        let selected = if id > 0 {
            Some(id)
        } else {
            c.contacts
                .borrow()
                .scope
                .strip_prefix("Account:")
                .and_then(|s| s.parse().ok())
        };
        // An explicit Settings action must never act on a different account.
        if id > 0 && !accounts.iter().any(|a| a.id == id) {
            return;
        }
        let index = accounts
            .iter()
            .position(|a| Some(a.id) == selected)
            .or_else(|| accounts.iter().position(|a| a.directory_enabled))
            .unwrap_or_default();
        c.select(index);
    });
    let c = controller.clone();
    ui.on_switch_account(move |index| c.select(index as usize));
    let c = controller.clone();
    ui.on_close(move || {
        c.lookup.cancel();
        if let Some(app) = c.app.upgrade() {
            let ui = app.global::<CompanyDirectory>();
            ui.set_account_id(-1);
            ui.set_query("".into());
            ui.set_server(server::blank());
            clear(&ui);
        }
    });
    let c = controller.clone();
    ui.on_set_enabled(move |enabled| c.connect(enabled));
    let c = controller.clone();
    ui.on_search(move |query| c.search(query.to_string()));
    let c = controller.clone();
    ui.on_add(move |index| c.use_result(index, false));
    ui.on_compose(move |index| controller.use_result(index, true));
    accounts_changed(app);
}

fn clear(ui: &CompanyDirectory<'_>) {
    ui.set_status(DirectoryStatus::Idle);
    ui.set_server_error("".into());
    ui.set_rows(ModelRc::default());
    ui.set_more(false);
}

fn show_server_error(app: &AppWindow, error: &CoreError) {
    let message = UiMessage::detail("Could not set up the LDAP server: {}", error);
    app.global::<CompanyDirectory>()
        .set_server_error(translated(app, &message));
}

fn status(error: &CoreError) -> DirectoryStatus {
    match error {
        CoreError::NeedsReauth => DirectoryStatus::SignIn,
        CoreError::Auth(_) => DirectoryStatus::Denied,
        CoreError::Offline => DirectoryStatus::Offline,
        CoreError::RateLimited { .. } => DirectoryStatus::Busy,
        _ => DirectoryStatus::Failed,
    }
}

pub(super) fn address(person: &Person) -> Address {
    Address {
        email: person.email.clone(),
        name: (!person.name.is_empty()).then(|| person.name.clone()),
    }
}

fn row(person: &Person) -> DirectoryRow {
    DirectoryRow {
        name: person.name.clone().into(),
        given: person.given.clone().into(),
        surname: person.surname.clone().into(),
        email: person.email.clone().into(),
        job_title: person.job_title.clone().into(),
        detail: [person.job_title.as_str(), person.department.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
            .into(),
        initials: compose_controller::contact_initials(&address(person)).into(),
        avatar_tone: avatar_tone::avatar_tone(&person.email),
        ..Default::default()
    }
}

impl Controller {
    fn select(self: &Rc<Self>, index: usize) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let Some(row) = accounts(&app).into_iter().nth(index) else {
            return;
        };
        self.lookup.cancel();
        let ui = app.global::<CompanyDirectory>();
        clear(&ui);
        ui.set_query("".into());
        ui.set_server(server::blank());
        ui.set_account_index(index as i32);
        ui.set_connected(row.directory_enabled);
        ui.set_ldap(row.directory_server);
        ui.set_can_compose(!row.receive_only);
        ui.set_account_id(row.id);
        if row.directory_server && row.directory_enabled {
            self.show_server(row.id);
        }
    }

    /// Fills the form in with the account's server.
    fn show_server(self: &Rc<Self>, id: i32) {
        let Some(source) = self.state.borrow().core.clone() else {
            return;
        };
        let ticket = self.lookup.cancel();
        let core = source.account_preferences_core();
        let task = self
            .runtime
            .spawn(async move { core.directory_server(i64::from(id)).await });
        self.lookup.track(&task);
        let weak = Rc::downgrade(self);
        let _ = slint::spawn_local(async move {
            let Ok(saved) = task.await else { return };
            let Some(app) = weak
                .upgrade()
                .filter(|c| c.lookup.current(ticket))
                .and_then(|c| c.app.upgrade())
            else {
                return;
            };
            match saved {
                Ok(Some(saved)) => app
                    .global::<CompanyDirectory>()
                    .set_server(server::form(&saved)),
                Ok(None) => {}
                Err(error) => show_server_error(&app, &error),
            }
        });
    }

    fn connect(&self, enabled: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<CompanyDirectory>();
        if app.get_oauth_in_progress() || app.get_oauth_settings_saving() || ui.get_saving() {
            return;
        }
        let Some(source) = self.state.borrow().core.clone() else {
            return;
        };
        let id = ui.get_account_id();
        let ldap = ui.get_ldap();
        let server: DirectoryServer = server::typed(&ui.get_server());
        let signs_in = enabled && !ldap;
        self.lookup.cancel();
        clear(&ui);
        ui.set_query("".into());
        ui.set_saving(true);
        if signs_in {
            app.set_oauth_authorization_url("".into());
            app.set_oauth_browser_error(false);
            app.set_oauth_in_progress(true);
        }
        let opener = self.opener.clone();
        let browser = self.app.clone();
        let window = self.app.clone();
        let updates = self.updates.clone();
        self.runtime.spawn(async move {
            let core = source.account_preferences_core();
            let account = i64::from(id);
            let result = if !ldap {
                core.set_company_directory(account, enabled, move |url| {
                    oauth_browser::begin(browser, url, opener)
                })
                .await
            } else if enabled {
                core.set_directory_server(account, server).await
            } else {
                core.remove_directory_server(account).await
            };
            if result.is_ok() {
                source.account_change_notice().note();
            }
            let accounts = source.load_account_snapshot().await.ok();
            let message = match &result {
                Ok(()) if enabled => UiMessage::plain("Company directory search enabled."),
                Ok(()) => UiMessage::plain("Company directory search turned off."),
                Err(_) => UiMessage::EMPTY,
            };
            let _ = window.upgrade_in_event_loop(move |app| {
                let ui = app.global::<CompanyDirectory>();
                ui.set_saving(false);
                if ui.get_account_id() != id {
                    return;
                }
                match result {
                    Ok(()) => {
                        ui.set_connected(enabled);
                        if !enabled || app.get_active_view() == "settings" {
                            ui.invoke_close();
                        }
                    }
                    Err(CoreError::Auth(ref reason)) if reason == "sign-in cancelled" => {
                        ui.set_status(DirectoryStatus::Idle)
                    }
                    Err(error) if ldap && enabled => show_server_error(&app, &error),
                    Err(error) => ui.set_status(status(&error)),
                }
            });
            let _ = updates
                .send(UiTaskUpdate {
                    message,
                    accounts,
                    account_removal: None,
                    calendar_connections: None,
                    carddav_connections: None,
                    calendar_error: None,
                    clear_account_form: false,
                    finishes_account_setup: false,
                    finishes_oauth: signs_in,
                })
                .await;
        });
    }

    fn search(self: &Rc<Self>, query: String) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<CompanyDirectory>();
        let ticket = self.lookup.cancel();
        clear(&ui);
        if ui.get_saving() || !ui.get_connected() || !directory::searchable(&query) {
            return;
        }
        let Some(source) = self.state.borrow().core.clone() else {
            return;
        };
        let core = source.account_preferences_core();
        let id = ui.get_account_id();
        ui.set_status(DirectoryStatus::Searching);
        let task = self.runtime.spawn(async move {
            tokio::time::sleep(DEBOUNCE).await;
            core.search_company_directory(i64::from(id), &query).await
        });
        self.lookup.track(&task);
        let weak = Rc::downgrade(self);
        let _ = slint::spawn_local(async move {
            let result = task.await;
            let Some(c) = weak.upgrade().filter(|c| c.lookup.current(ticket)) else {
                return;
            };
            let Some(app) = c.app.upgrade() else { return };
            let ui = app.global::<CompanyDirectory>();
            let matches = match result {
                Ok(Ok(found)) => found,
                Ok(Err(error)) => {
                    ui.set_status(status(&error));
                    return;
                }
                Err(_) => {
                    ui.set_status(DirectoryStatus::Failed);
                    return;
                }
            };
            let rows = Rc::new(VecModel::from(
                matches.people.iter().map(row).collect::<Vec<_>>(),
            ));
            ui.set_rows(rows.clone().into());
            ui.set_more(matches.more);
            ui.set_status(DirectoryStatus::Ready);
            if !app.get_show_avatars() || matches.people.is_empty() {
                return;
            }
            // Display names first. Thumbnails are optional, bounded and never written to disk.
            let task = c.runtime.spawn(async move {
                let mut images = Vec::new();
                if let Ok(photos) = source
                    .account_preferences_core()
                    .company_directory_photos(&matches)
                    .await
                {
                    for (i, bytes) in photos {
                        if let Ok(images_for_row) =
                            favicon::decode_profile_avatars(bytes, 72, 72).await
                        {
                            images.push((i, images_for_row.small));
                        }
                    }
                }
                images
            });
            c.lookup.track(&task);
            drop(app);
            drop(c);
            let Ok(images) = task.await else { return };
            let Some(c) = weak.upgrade().filter(|c| c.lookup.current(ticket)) else {
                return;
            };
            if !c.app.upgrade().is_some_and(|app| app.get_show_avatars()) {
                return;
            }
            for (index, data) in images {
                if let Some(mut item) = rows.row_data(index) {
                    item.avatar =
                        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                            &data.pixels,
                            data.width,
                            data.height,
                        ));
                    item.has_avatar = true;
                    rows.set_row_data(index, item);
                }
            }
        });
    }

    fn use_result(&self, index: i32, compose: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let ui = app.global::<CompanyDirectory>();
        if !ui.get_connected() || ui.get_saving() {
            return;
        }
        let Some(person) = ui.get_rows().row_data(index as usize) else {
            return;
        };
        if compose {
            let opened = composer::with_composers(|c| {
                c.open_directory_message(&app, ui.get_account_id(), &person.email)
            });
            if opened != Some(true) {
                ui.set_status(DirectoryStatus::Composing);
                return;
            }
        } else {
            if contacts::has_unsaved_edits(&app, &self.contacts.borrow()) {
                ui.set_status(DirectoryStatus::Unsaved);
                return;
            }
            // Never silently upload another organization's details to the
            // address book that happened to be selected before the search.
            app.invoke_select_contact_scope("All contacts".into());
            app.invoke_new_contact();
            let parts = ContactName {
                given: person.given.into(),
                surname: person.surname.into(),
                ..Default::default()
            };
            contacts::fill_in_name(&app, &self.contacts, &person.name, parts);
            app.set_contact_job_title(person.job_title);
            app.set_contact_emails(ModelRc::new(VecModel::from(vec![ContactValueRow {
                value: person.email,
                ..Default::default()
            }])));
            app.invoke_show_contact_editor();
        }
        ui.invoke_close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_a_search_stops_pending_work_and_rejects_late_replies() {
        let lookup = Lookup::default();
        let first = lookup.cancel();
        let task = tokio::spawn(std::future::pending::<()>());
        lookup.track(&task);
        let second = lookup.cancel();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!lookup.current(first));
        assert!(lookup.current(second));

        let ready = tokio::spawn(async { 42 });
        lookup.track(&ready);
        let reply = ready.await.unwrap();
        lookup.cancel();
        assert_eq!(reply, 42);
        assert!(!lookup.current(second));
    }
}
