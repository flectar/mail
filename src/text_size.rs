//! The interface text size (#231). Every rem size in the interface and the
//! standard widgets follow the window's default font size, so the chosen step
//! multiplies the system's own text size there. At the default step the
//! window leaves that size unset and keeps following the system as it
//! changes. A chosen step is scaled again when the system's size changes.
//! Message zoom and the composer's text size stay separate.

use crate::{AppWindow, InterfaceText};
use flectar_mail_core::models::InterfaceTextSize;
use i_slint_core::{properties::ChangeTracker, window::WindowInner};
use slint::ComponentHandle;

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
