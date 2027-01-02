//! Which buttons of the message toolbar show their names beside the icons
//! (#1931). The toolbar itself finds out how many names it has room for
//! (ui/views/mail-reading-pane.slint).

use crate::{AppWindow, ToolbarNames};
use slint::ComponentHandle;

/// Show `names` in the main window. Conversation windows follow it.
pub(crate) fn apply(app: &AppWindow, names: flectar_mail_core::models::ToolbarNames) {
    app.global::<ToolbarNames>()
        .set_shown(names.as_str().into());
}
