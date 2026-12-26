//! The calendars published on the web that this device subscribed to, in Settings (#258).

use crate::documents::{DocumentFuture, run_request};
use crate::mail::CoreMailSource;
use crate::{AppWindow, CalendarSubscriptionRow, CalendarSubscriptions, InboxState};
use flectar_mail_core::calendar_subscriptions::CalendarSubscription;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<CalendarSubscriptions>();
    // The window and the open store, or None while one of them is gone.
    let context = {
        let (weak, state) = (app.as_weak(), Rc::clone(state));
        move || Some((weak.upgrade()?, state.borrow().core.clone()?))
    };

    let (refresh_context, refresh_runtime) = (context.clone(), runtime.clone());
    ui.on_refresh(move || {
        if let Some((app, core)) = refresh_context() {
            refresh(&app, core, &refresh_runtime);
        }
    });

    let (check_context, check_runtime) = (context.clone(), runtime.clone());
    ui.on_check(move || {
        let Some((app, core)) = check_context() else {
            return;
        };
        let request: DocumentFuture<_> = Box::pin(async move {
            core.refresh_calendars().await;
            Ok(())
        });
        start(&app, &check_runtime, request, |_| {});
    });

    let (subscribe_context, subscribe_runtime) = (context.clone(), runtime.clone());
    ui.on_subscribe(move || {
        let Some((app, core)) = subscribe_context() else {
            return;
        };
        let ui = app.global::<CalendarSubscriptions>();
        let (address, name) = (ui.get_address().into(), ui.get_name().into());
        let request: DocumentFuture<_> =
            Box::pin(async move { core.subscribe_to_calendar(address, name).await });
        start(&app, &subscribe_runtime, request, |app| {
            let ui = app.global::<CalendarSubscriptions>();
            ui.set_address("".into());
            ui.set_name("".into());
            ui.set_country(-1);
        });
    });

    let runtime = runtime.clone();
    ui.on_set_reminders(move |id, on| {
        let Some((app, core)) = context() else {
            return;
        };
        let request: DocumentFuture<_> =
            Box::pin(async move { core.set_subscription_reminders(id.into(), on).await });
        let weak = app.as_weak();
        run_request(&runtime, request, move |saved| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            // The switch shows what was chosen already. Listing the
            // subscriptions again would take the keyboard focus from it.
            if let Err(error) = saved {
                let ui = app.global::<CalendarSubscriptions>();
                ui.set_error(error.into());
                ui.invoke_refresh();
            }
        });
    });
}

/// Run `request` with the form waiting for it, then list the subscriptions
/// again and say what went wrong, or call `done`.
fn start(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    request: DocumentFuture<()>,
    done: impl FnOnce(&AppWindow) + 'static,
) {
    let ui = app.global::<CalendarSubscriptions>();
    ui.set_error("".into());
    ui.set_busy(true);
    let weak = app.as_weak();
    run_request(runtime, request, move |finished| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let ui = app.global::<CalendarSubscriptions>();
        ui.set_busy(false);
        ui.invoke_refresh();
        match finished {
            Ok(()) => done(&app),
            Err(error) => ui.set_error(error.into()),
        }
    });
}

fn refresh(app: &AppWindow, core: CoreMailSource, runtime: &tokio::runtime::Handle) {
    let weak = app.as_weak();
    let request: DocumentFuture<_> = Box::pin(async move { core.calendar_subscriptions().await });
    run_request(runtime, request, move |listed| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let ui = app.global::<CalendarSubscriptions>();
        match listed {
            Ok(subscriptions) => {
                let rows: Vec<_> = subscriptions.into_iter().filter_map(row).collect();
                ui.set_subscriptions(ModelRc::new(VecModel::from(rows)));
            }
            Err(error) => ui.set_error(error.into()),
        }
    });
}

fn row(subscription: CalendarSubscription) -> Option<CalendarSubscriptionRow> {
    Some(CalendarSubscriptionRow {
        id: i32::try_from(subscription.connection_id).ok()?,
        name: subscription.name.unwrap_or_default().into(),
        error: subscription.last_error.unwrap_or_default().into(),
        reminders: subscription.reminders,
    })
}
