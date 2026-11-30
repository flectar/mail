//! How round the interface's corners are. Every corner follows
//! `LayoutMetrics.corner-base` (ui/design-system.slint), and the chosen step
//! picks it there, so the whole app turns squarer or rounder at once.

use crate::{AppWindow, LayoutMetrics};
use flectar_mail_core::models::Corners;
use slint::ComponentHandle;

/// Draw the interface with `corners`.
pub(crate) fn apply(app: &AppWindow, corners: Corners) {
    app.global::<LayoutMetrics>()
        .set_corners(corners.as_str().into());
}
