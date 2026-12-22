//! Older encryption in the mail account form (#721): DHE key exchange for
//! one of the account's servers, which offers nothing newer. A connection
//! test that finds a server offering only DHE, with parameters the app
//! checked in advance, offers it in the form, and the user may allow it
//! there. The form keeps the servers in `OlderEncryption.servers` and saves
//! them with the account.

use super::*;
use flectar_mail_core::models::DheServer;

thread_local! {
    /// The server the form offers it for.
    static PENDING: RefCell<Option<DheServer>> = const { RefCell::new(None) };
}

pub(super) fn register(app: &AppWindow) {
    let older = app.global::<OlderEncryption>();
    let weak = app.as_weak();
    older.on_allow(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let older = app.global::<OlderEncryption>();
        older.set_pending(false);
        let Some(allowed) = PENDING.with_borrow_mut(Option::take) else {
            return;
        };
        let mut servers = form_servers(&app);
        if !servers
            .iter()
            .any(|server| server.is_for(&allowed.host, allowed.port))
        {
            servers.push(allowed);
        }
        older.set_servers(rows(&servers));
    });
    let weak = app.as_weak();
    older.on_remove(move |index| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let mut servers = form_servers(&app);
        if let Some(index) = usize::try_from(index)
            .ok()
            .filter(|index| *index < servers.len())
        {
            servers.remove(index);
            app.global::<OlderEncryption>().set_servers(rows(&servers));
        }
    });
}

/// Offer older encryption for `server` in the form.
pub(super) fn show(app: &AppWindow, server: DheServer) {
    let older = app.global::<OlderEncryption>();
    older.set_server(row(&server));
    older.set_pending(true);
    PENDING.with_borrow_mut(|pending| *pending = Some(server));
}

/// Take the offer away, as when the form connects again.
pub(super) fn dismiss(app: &AppWindow) {
    app.global::<OlderEncryption>().set_pending(false);
    PENDING.with_borrow_mut(|pending| *pending = None);
}

/// The servers the form allows it.
pub(super) fn form_servers(app: &AppWindow) -> Vec<DheServer> {
    app.global::<OlderEncryption>()
        .get_servers()
        .iter()
        .map(|row| DheServer {
            host: row.host.to_string(),
            port: u16::try_from(row.port).unwrap_or_default(),
        })
        .collect()
}

/// `servers` as the form shows them.
pub(super) fn rows(servers: &[DheServer]) -> ModelRc<OlderEncryptionRow> {
    ModelRc::new(VecModel::from(servers.iter().map(row).collect::<Vec<_>>()))
}

fn row(server: &DheServer) -> OlderEncryptionRow {
    OlderEncryptionRow {
        host: server.host.as_str().into(),
        port: i32::from(server.port),
    }
}
