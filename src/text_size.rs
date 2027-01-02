//! The interface text size (#231). Every rem size in the interface and the
//! standard widgets follow the window's default font size, so the chosen step
//! multiplies the system's own text size there. At the default step the
//! window leaves that size unset and keeps following the system as it
//! changes. A chosen step is scaled again when the system's size changes.
//! Message zoom and the composer's text size stay separate.

use crate::{AppWindow, EmailReader, InboxState, InterfaceText};
use flectar_mail_core::models::InterfaceTextSize;
use i_slint_core::{properties::ChangeTracker, window::WindowInner};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU16, Ordering};

static MESSAGE_ZOOM_PERCENT: AtomicU16 = AtomicU16::new(0);
static COMPOSE_DISPLAY_ZOOM_PERCENT: AtomicU16 = AtomicU16::new(100);

/// Default opening zoom factor for message reading (`None` = fit to width,
/// `Some(factor)` = fixed scale 0.5–3.0).
pub(crate) fn message_zoom() -> Option<f32> {
    let percent = MESSAGE_ZOOM_PERCENT.load(Ordering::Relaxed);
    (percent > 0).then(|| f32::from(percent) / 100.0)
}

/// On-screen display scale factor for the composer and plain-text replies
/// (0.5–3.0).
pub(crate) fn compose_display_zoom() -> f32 {
    f32::from(COMPOSE_DISPLAY_ZOOM_PERCENT.load(Ordering::Relaxed)) / 100.0
}

/// Applies the device's default message viewing zoom (`0` = fit to width,
/// `50`–`300` = fixed percentage) to the main reader, kept conversation
/// messages, and all open reader windows.
pub(crate) fn apply_message_zoom(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    percent: u16,
) {
    let percent = if percent == 0 {
        0
    } else {
        percent.clamp(50, 300)
    };
    MESSAGE_ZOOM_PERCENT.store(percent, Ordering::Relaxed);
    app.global::<InterfaceText>()
        .set_message_zoom(i32::from(percent));
    let zoom = (percent > 0).then(|| f32::from(percent) / 100.0);
    let renderer = {
        let mut inbox = state.borrow_mut();
        inbox.kept.set_default_zoom(zoom);
        Rc::clone(&inbox.email_renderer)
    };
    let (auto_fit, current_zoom) = {
        let mut renderer = renderer.borrow_mut();
        renderer.set_default_zoom(zoom);
        (renderer.auto_fit, renderer.zoom)
    };
    let reader = app.global::<EmailReader>();
    reader.set_auto_fit(auto_fit);
    reader.set_zoom(current_zoom);
    reader.set_zoom_revision(reader.get_zoom_revision().wrapping_add(1));
    reader.invoke_command("viewport".into());
    #[cfg(desktop)]
    crate::reader_window::apply_default_zoom(zoom);
}

/// Applies the device's on-screen composer display scale to Settings and all
/// open composer sessions.
pub(crate) fn apply_compose_display_zoom(app: &AppWindow, percent: u16) {
    let percent = percent.clamp(50, 300);
    COMPOSE_DISPLAY_ZOOM_PERCENT.store(percent, Ordering::Relaxed);
    app.global::<InterfaceText>()
        .set_compose_display_zoom(i32::from(percent));
    crate::composer::refresh_display_zoom();
}

/// Show the interface at `size`.
pub(crate) fn apply(app: &AppWindow, size: InterfaceTextSize) {
    app.global::<InterfaceText>().set_size(size.as_str().into());
    // Unset, the window resolves rem to the system's text size, which is the
    // size to scale.
    app.set_interface_text_size(0.0);
    let factor = size.factor();
    if factor != 1.0 {
        let system = app.get_base_text_size();
        app.set_interface_text_size(system * factor);
    }
}

/// Scale the system's text size again. It may have changed while the app was
/// away, and a chosen step holds the size it scaled. UI thread only.
pub(crate) fn refresh(app: &AppWindow) {
    let size =
        InterfaceTextSize::parse(&app.global::<InterfaceText>().get_size()).unwrap_or_default();
    if size != InterfaceTextSize::Default {
        apply(app, size);
    }
}

/// Scale a chosen step again whenever the platform reports a new system text
/// size, for as long as the returned tracker lives. Linux's desktop portal
/// reports it only once the event loop runs, so a step applied before then
/// scaled Slint's fallback size.
#[must_use = "the text size follows the system only while the tracker lives"]
pub(crate) fn follow_system(app: &AppWindow) -> ChangeTracker {
    #[cfg(target_os = "windows")]
    windows::follow(app);
    let tracker = ChangeTracker::default();
    tracker.init(
        app.as_weak(),
        |app| {
            app.upgrade().and_then(|app| {
                WindowInner::from_pub(app.window())
                    .context()
                    .platform_default_font_size()
            })
        },
        |app, _| {
            if let Some(app) = app.upgrade() {
                refresh(&app);
            }
        },
    );
    tracker
}

/// "Text size" in Windows' accessibility settings. Slint reads it once, as the
/// app starts. Windows tells every top-level window of a change, which their
/// subclasses pass on (src/window_chrome/windows.rs).
#[cfg(target_os = "windows")]
pub(crate) mod windows {
    use super::{AppWindow, ComponentHandle, WindowInner};
    use i_slint_core::lengths::LogicalLength;
    use std::cell::{Cell, RefCell};
    use windows_sys::Win32::UI::HiDpi::SystemParametersInfoForDpi;
    use windows_sys::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};

    thread_local! {
        static APP: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
        /// The size when it was last read.
        static LAST: Cell<Option<u32>> = const { Cell::new(None) };
    }

    pub(super) fn follow(app: &AppWindow) {
        APP.with_borrow_mut(|weak| *weak = Some(app.as_weak()));
        LAST.set(read());
    }

    /// A window was made, or heard that Windows' fonts changed.
    pub(crate) fn system_changed() {
        let size = read();
        if size.is_none() || size == LAST.replace(size) {
            return;
        }
        // The window procedure is mid-dispatch, so update the interface after it.
        slint::Timer::single_shot(std::time::Duration::ZERO, || {
            let app = APP.with_borrow(|weak| weak.as_ref().and_then(slint::Weak::upgrade));
            if let (Some(app), Some(size)) = (app, LAST.get()) {
                WindowInner::from_pub(app.window())
                    .context()
                    .set_platform_default_font_size(Some(LogicalLength::new(size as f32)));
            }
        });
    }

    /// The size of the font of Windows' own messages at 96 DPI, where a pixel
    /// is Slint's.
    fn read() -> Option<u32> {
        // SAFETY: a plain structure of numbers, for which zeros are valid.
        let mut metrics: NONCLIENTMETRICSW = unsafe { std::mem::zeroed() };
        metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
        // SAFETY: Windows writes as many bytes as `cbSize` says there are.
        let read = unsafe {
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                std::ptr::from_mut(&mut metrics).cast(),
                0,
                96,
            )
        };
        let size = metrics.lfMessageFont.lfHeight.unsigned_abs();
        (read != 0 && size != 0).then_some(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_slint_core::lengths::LogicalLength;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use std::rc::Rc;

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_chosen_step_follows_the_system_text_size() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let _following = follow_system(&app);
        apply(&app, InterfaceTextSize::Large);

        // The platform reports the system's size after the step was applied,
        // as Linux's desktop portal can.
        WindowInner::from_pub(app.window())
            .context()
            .set_platform_default_font_size(Some(LogicalLength::new(16.0)));
        slint::platform::update_timers_and_animations();

        assert_eq!(
            app.get_interface_text_size(),
            16.0 * InterfaceTextSize::Large.factor()
        );
    }
}
