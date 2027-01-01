//! The view of a message as its text shows at another zoom (#1932).

use super::*;

/// The space above the text, and below it.
const MARGIN: f32 = 14.0;

impl ComposeSession {
    /// Shows the message at the zoom that was just chosen. The line with the cursor stays in
    /// view when it is there. Otherwise what is at the top of the view stays at its top.
    ///
    /// The text field hears of it by its handler for `cursor-moves`, which keeps the view as
    /// chosen here, so that the system knows at once where the cursor is.
    pub(super) fn zoomed(&self) {
        let Some(host) = self.host() else {
            return;
        };
        let view = host.view();
        let ui = &view.ui;
        if view.suspended || !ui.get_open() {
            self.zoomed_away.set(view.suspended);
            return;
        }
        self.take_field_selection();
        // The last zoom may be so recent that the view isn't there yet.
        let (mut original, mut top) = match ui.get_view_keeps().as_str() {
            "" => (false, ui.get_editor_scroll_y() - MARGIN),
            place => (place == "original", ui.get_view_top()),
        };
        let room = ui.get_editor_viewport_height() + 2.0 * MARGIN;
        let caret_height = ui.get_editor_caret_height();
        let caret = ui.get_editor_caret_y();
        let caret_in_view = !original && caret + caret_height > top && caret < top + room;
        let line = (!original)
            .then(|| self.editor.borrow().line_at(top))
            .flatten();
        if !original && !caret_in_view && line.is_none() && top > 0.0 {
            original = true;
            top += MARGIN - ui.get_quote_top();
        }
        let shown_width = ui.get_editor_width();
        let before = self.quote_zoom.get();
        let place = self
            .quote_renderer
            .borrow()
            .as_ref()
            .filter(|_| original && top > 0.0)
            .and_then(|quote| quote.place_at(top / before, shown_width / before));

        self.layout_changed();

        if caret_in_view {
            let caret = ui.get_editor_caret_y();
            let height = ui.get_editor_caret_height();
            let margin = ((room - height) / 2.0).clamp(0.0, MARGIN);
            if caret < top || height > room {
                top = caret - margin;
            } else if caret + height > top + room {
                top = caret + height + margin - room;
            }
        } else if let Some(line) = line {
            top = self.editor.borrow().place_of(line).unwrap_or(top);
        } else if let Some(place) = place {
            let zoom = self.quote_zoom.get();
            let quote = self.quote_renderer.borrow();
            let now = quote
                .as_ref()
                .and_then(|quote| quote.top_of(place, shown_width / zoom));
            top = now.map_or(top, |now| now * zoom);
        }
        ui.set_view_top(top);
        ui.set_view_keeps(if original { "original" } else { "text" }.into());
        ui.set_view_stays_at(ui.get_editor_caret_y());
        ui.set_view_stays(true);
        ui.set_cursor_moves(ui.get_cursor_moves().wrapping_add(1));
    }

    /// The message shows again, at its cursor when the zoom changed meanwhile. The text field
    /// then hears of its new place.
    pub(super) fn back_in_sight(&self, host: &HostRef) {
        if self.zoomed_away.take() {
            host.ui().set_view_stays(false);
            self.place_field_cursor();
        }
    }
}
