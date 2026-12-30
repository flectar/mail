//! The calendars published on the web that this device subscribed to: their
//! list in Settings, and the dialog that adds one (#258).

mod regions;

use crate::documents::{DocumentFuture, run_request};
use crate::mail::CoreMailSource;
use crate::{AppWindow, CalendarSubscriptionRow, CalendarSubscriptions, InboxState};
use flectar_mail_core::calendar_subscriptions::{
    CalendarSubscription, Login, holidays, without_login,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use tokio::sync::oneshot;

/// What the dialog holds besides its fields.
#[derive(Default)]
struct Form {
    /// The address of the link that opened it.
    linked: Option<String>,
    /// The subscription it asks for another password of, by its connection.
    signs_in: Option<i64>,
    /// The regions whose holidays it offers, by their codes.
    regions: Vec<&'static str>,
    /// Dropped to give up on the file that is being read.
    reading: Option<oneshot::Sender<()>>,
}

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
        if let Some((app, core)) = check_context() {
            check(&app, core, &check_runtime);
        }
    });

    let form = Rc::new(RefCell::new(Form::default()));
    let (weak, asked) = (app.as_weak(), Rc::clone(&form));
    ui.on_ask(move || {
        if let Some(app) = weak.upgrade() {
            ask(&app, &asked, None);
        }
    });
    let (weak, asked) = (app.as_weak(), Rc::clone(&form));
    ui.on_ask_for(move |address| {
        if let Some(app) = weak.upgrade() {
            if !app.global::<crate::SectionsUi>().get_calendar() {
                return crate::undo::tell(
                    &app,
                    crate::UiMessage::plain("Turn on Calendar in Settings to subscribe."),
                );
            }
            ask(&app, &asked, Some(address.into()));
        }
    });
    let (weak, asked) = (app.as_weak(), Rc::clone(&form));
    ui.on_sign_in(move |id, name| {
        if let Some(app) = weak.upgrade() {
            ask(&app, &asked, Some(name.into()));
            asked.borrow_mut().signs_in = Some(id.into());
            let ui = app.global::<CalendarSubscriptions>();
            ui.set_signs_in(true);
            ui.set_asks_login(true);
        }
    });
    let (weak, asked) = (app.as_weak(), Rc::clone(&form));
    ui.on_close(move || {
        if let Some(app) = weak.upgrade() {
            asked.take();
            clear(&app);
        }
    });
    let (weak, asked) = (app.as_weak(), Rc::clone(&form));
    ui.on_choose_region(move |index| {
        let form = asked.borrow();
        let region = usize::try_from(index)
            .ok()
            .and_then(|index| form.regions.get(index));
        if let (Some(app), Some(region)) = (weak.upgrade(), region)
            && let Some(address) = holidays::address(region, language(&app))
        {
            let ui = app.global::<CalendarSubscriptions>();
            ui.set_address(address.into());
        }
    });
    let (subscribe_context, subscribe_runtime) = (context.clone(), runtime.clone());
    ui.on_subscribe(move || {
        if let Some((app, core)) = subscribe_context() {
            subscribe(&app, core, &form, &subscribe_runtime);
        }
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

/// The name of the catalog the app shows its texts from.
fn language(app: &AppWindow) -> &'static str {
    let mode = crate::ui_language::normalized_language_preference(&app.get_language_mode());
    crate::ui_language::selected_language(mode)
}

/// Open the dialog, for the address in a link if there is one.
fn ask(app: &AppWindow, form: &RefCell<Form>, linked: Option<String>) {
    clear(app);
    let ui = app.global::<CalendarSubscriptions>();
    ui.set_address(linked.as_deref().unwrap_or_default().into());
    let regions = if crate::platform::REACHES_GOOGLE {
        let system = crate::platform::system_language();
        regions::named(language(app), system.as_deref())
    } else {
        Vec::new()
    };
    let names: Vec<_> = regions
        .iter()
        .map(|(_, name)| SharedString::from(*name))
        .collect();
    ui.set_regions(ModelRc::new(VecModel::from(names)));
    ui.set_holidays_in(-1);
    form.replace(Form {
        linked,
        regions: regions.into_iter().map(|(region, _)| region).collect(),
        ..Form::default()
    });
    ui.set_open(true);
}

/// Close the dialog and empty its fields: what was typed there lets others
/// read the calendar.
fn clear(app: &AppWindow) {
    let ui = app.global::<CalendarSubscriptions>();
    ui.set_open(false);
    ui.set_busy(false);
    ui.set_asks_login(false);
    ui.set_signs_in(false);
    ui.set_holidays_in(-1);
    ui.set_form_error("".into());
    ui.set_address("".into());
    ui.set_name("".into());
    ui.set_username("".into());
    ui.set_password("".into());
}

fn subscribe(
    app: &AppWindow,
    core: CoreMailSource,
    form: &Rc<RefCell<Form>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<CalendarSubscriptions>();
    let signs_in = form.borrow().signs_in;
    // A password typed in the address goes to a field that hides it.
    let (address, login) = without_login(&ui.get_address());
    if let Some(login) = login
        && signs_in.is_none()
    {
        ui.set_address(address.as_str().into());
        ui.set_username(login.username.into());
        ui.set_password(login.password.into());
        ui.set_asks_login(true);
    }
    let login = Login {
        username: ui.get_username().into(),
        password: ui.get_password().into(),
    };
    let signed_in = !login.username.is_empty() || !login.password.is_empty();
    let name = ui.get_name().into();
    let from_link = form.borrow().linked.as_deref().map(str::trim) == Some(address.as_str());
    let (reading, stopped) = oneshot::channel();
    form.borrow_mut().reading = Some(reading);
    ui.set_form_error("".into());
    ui.set_busy(true);

    // Whether it is subscribed to now, or someone gave up on it before.
    let request: DocumentFuture<bool> = Box::pin(async move {
        let read = async {
            if let Some(id) = signs_in {
                return core.sign_in_to_subscription(id, login).await;
            }
            let login = signed_in.then_some(login);
            core.subscribe_to_calendar(address, login, name, from_link)
                .await
        };
        tokio::select! {
            biased;
            _ = stopped => Ok(false),
            finished = read => finished.map(|()| true),
        }
    });
    let (weak, form) = (app.as_weak(), Rc::clone(form));
    run_request(runtime, request, move |finished| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let ui = app.global::<CalendarSubscriptions>();
        match finished {
            Ok(false) => {}
            Ok(true) => {
                form.take();
                clear(&app);
                ui.invoke_refresh();
            }
            Err(error) => {
                form.borrow_mut().reading = None;
                ui.set_busy(false);
                let refused = error == "needs_reauth";
                if refused {
                    ui.set_asks_login(true);
                }
                let error = if refused && !signed_in {
                    "asks_login".to_owned()
                } else {
                    error
                };
                ui.set_form_error(error.into());
            }
        }
    });
}

/// Read the files of the subscriptions now.
fn check(app: &AppWindow, core: CoreMailSource, runtime: &tokio::runtime::Handle) {
    let ui = app.global::<CalendarSubscriptions>();
    ui.set_error("".into());
    ui.set_checking(true);
    let request: DocumentFuture<()> = Box::pin(async move {
        core.refresh_calendars().await;
        Ok(())
    });
    let weak = app.as_weak();
    run_request(runtime, request, move |_| {
        if let Some(app) = weak.upgrade() {
            let ui = app.global::<CalendarSubscriptions>();
            ui.set_checking(false);
            ui.invoke_refresh();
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
