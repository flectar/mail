//! How large the text of a message shows while it is written (#1932). The
//! message itself never knows of it: only `ComposeEditorStyle` has the zoom,
//! so what is sent, saved and printed stays the same. One zoom holds for all
//! messages, and each device keeps its own.

use super::*;
use crate::shortcuts::Press;
use flectar_mail_core::models::{MAX_COMPOSE_ZOOM, MIN_COMPOSE_ZOOM};
use std::cell::Cell;
use std::sync::atomic::{AtomicU16, Ordering};

/// What changes the zoom, with the names the reader's zoom has.
const ACTIONS: [&str; 3] = ["zoom-in", "zoom-out", "zoom-reset"];

struct Installed {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    /// The last choice, for the device to keep.
    chosen: Arc<AtomicU16>,
}

thread_local! {
    static INSTALLED: RefCell<Option<Installed>> = const { RefCell::new(None) };
    static PERCENT: Cell<u16> = const { Cell::new(MIN_COMPOSE_ZOOM) };
}

pub(crate) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    INSTALLED.set(Some(Installed {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        chosen: Arc::default(),
    }));
    attach(&app.global());
}

/// How many times its size a message being written shows at.
pub(crate) fn factor() -> f32 {
    f32::from(PERCENT.get()) / 100.0
}

/// A window with a message or a reply to write in shows the zoom and changes it.
pub(crate) fn attach(ui: &ComposeZoom<'_>) {
    ui.set_factor(factor());
    ui.on_change(|action| {
        change(&action);
    });
    ui.on_action_of(|text, control, alt, shift, meta| {
        let press = Press {
            text: text.into(),
            control,
            alt,
            shift,
            meta,
        };
        let action = ACTIONS
            .into_iter()
            .find(|action| crate::shortcuts::runs_while_writing(&press, action));
        action.unwrap_or_default().into()
    });
}

/// Shows every message being written at `percent`.
pub(crate) fn apply(app: &AppWindow, percent: u16) {
    PERCENT.set(percent.clamp(MIN_COMPOSE_ZOOM, MAX_COMPOSE_ZOOM));
    app.global::<ComposeZoom>().set_factor(factor());
    #[cfg(desktop)]
    reader_window::compose_zoom_changed(factor());
    composer::zoom_changed(factor());
}

/// Whether `action` would change anything.
pub(crate) fn can(action: &str) -> bool {
    after(action) != PERCENT.get()
}

/// The zoom after `action`, in the reader's steps and as whole percents.
fn after(action: &str) -> u16 {
    let share = |percent: u16| f32::from(percent) / 100.0;
    let (least, most) = (share(MIN_COMPOSE_ZOOM), share(MAX_COMPOSE_ZOOM));
    preview_controls::resolve_zoom(action, factor(), least, most)
        .map_or(PERCENT.get(), |zoom| (zoom * 100.0).round() as u16)
}

/// Zooms every message being written, and keeps the choice on this device.
pub(crate) fn change(action: &str) {
    if !can(action) {
        return;
    }
    let percent = after(action);
    INSTALLED.with_borrow(|installed| {
        let Some(installed) = installed else {
            return;
        };
        let Some(app) = installed.app.upgrade() else {
            return;
        };
        apply(&app, percent);
        let Some(core) = installed.state.borrow().core.clone() else {
            return;
        };
        installed.chosen.store(percent, Ordering::Relaxed);
        let chosen = Arc::clone(&installed.chosen);
        installed.runtime.spawn(async move {
            let latest = move || chosen.load(Ordering::Relaxed);
            // It holds until the app ends, so there is nothing to ask of anyone.
            if let Err(error) = core.set_compose_zoom(latest).await {
                tracing::warn!(%error, "could not save the zoom for writing");
            }
        });
    });
}
