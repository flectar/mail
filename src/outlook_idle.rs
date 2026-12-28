//! Show the connection status separately from the persisted preference.
use crate::{AppWindow, OutlookIdle};
use flectar_mail_core::events::{EventBus, GraphIdleState};
use slint::ComponentHandle;

pub(super) fn bind(app: &AppWindow, runtime: &tokio::runtime::Handle, bus: &EventBus) {
    let mut changes = bus.graph_idle_states();
    let current = changes.clone();
    let ui = app.global::<OutlookIdle>();
    ui.on_status(move |id, _revision| {
        match current.borrow().get(i64::from(id)) {
            Some(GraphIdleState::Connecting) => "connecting",
            Some(GraphIdleState::Listening) => "listening",
            Some(GraphIdleState::Retrying) => "retrying",
            Some(GraphIdleState::Permission) => "permission",
            Some(GraphIdleState::Unsupported) => "unsupported",
            Some(GraphIdleState::Paused) | None => "paused",
        }
        .into()
    });
    ui.set_revision(ui.get_revision().wrapping_add(1));
    let weak = app.as_weak();
    runtime.spawn(async move {
        while changes.changed().await.is_ok() {
            if weak
                .upgrade_in_event_loop(|app| {
                    let ui = app.global::<OutlookIdle>();
                    ui.set_revision(ui.get_revision().wrapping_add(1));
                })
                .is_err()
            {
                break;
            }
        }
    });
}
