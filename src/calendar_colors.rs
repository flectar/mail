//! The color of the calendar whose details are open (`CalendarColorChoice` in
//! ui/calendar-colors.slint). The core saves a choice on the calendar's server
//! where that keeps one, and tells the calendar view.

use super::*;
use crate::theme::{color_to_hex, parse_hex_color};
use flectar_mail_core::calendar_colors::{ON_THIS_DEVICE, PALETTE};
use flectar_mail_core::tasks::SpawnTask as _;
use slint::Color;
use std::collections::HashSet;

thread_local! {
    /// The calendars whose choice is on its way to their server.
    static SAVING: RefCell<HashSet<i32>> = RefCell::default();
}

/// The color stored for a calendar. One without any yet gets one by its id.
pub(crate) fn shown(stored: &str, fallback_id: i64) -> Color {
    // One from before colors were stored in one form may end in its opacity.
    let color = stored.get(..7).and_then(parse_hex_color);
    let fallback =
        || parse_hex_color(PALETTE[fallback_id.rem_euclid(PALETTE.len() as i64) as usize]);
    color.or_else(fallback).unwrap_or_default()
}

/// The color of the events in no calendar, such as an invitation known from
/// mail alone.
pub(crate) fn on_this_device() -> Color {
    parse_hex_color(ON_THIS_DEVICE).unwrap_or_default()
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let change = {
        let (app, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
        Rc::new(move |color| {
            if let Some(app) = app.upgrade() {
                change(&app, &state, &runtime, color);
            }
        })
    };
    let ui = app.global::<CalendarColorChoice>();
    let choose = Rc::clone(&change);
    ui.on_choose(move |color| choose(Some(color)));
    ui.on_reset(move || change(None));
}

/// Gives the calendar whose details are open `color`, or its server's again.
fn change(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    color: Option<Color>,
) {
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    let ui = app.global::<CalendarColorChoice>();
    let calendar_id = ui.get_calendar_id();
    if !SAVING.with_borrow_mut(|saving| saving.insert(calendar_id)) {
        return;
    }
    let before = ui.get_color();
    if let Some(color) = color {
        ui.set_color(color);
    }
    ui.set_saving(calendar_id);
    let app = app.as_weak();
    runtime.spawn_task(async move {
        let color = color.map(color_to_hex);
        let saved = core
            .set_calendar_color(i64::from(calendar_id), color.as_deref())
            .await;
        let _ = app.upgrade_in_event_loop(move |app| {
            SAVING.with_borrow_mut(|saving| saving.remove(&calendar_id));
            let ui = app.global::<CalendarColorChoice>();
            // Another calendar's may be on its way since.
            if ui.get_saving() == calendar_id {
                ui.set_saving(0);
            }
            let open = ui.get_calendar_id() == calendar_id;
            match saved {
                Ok(calendar) if open => {
                    ui.set_color(shown(
                        calendar.color.as_deref().unwrap_or_default(),
                        calendar.id,
                    ));
                    ui.set_here(calendar.color_here);
                }
                Ok(_) => {}
                Err(error) => {
                    if open {
                        ui.set_color(before);
                    }
                    undo::warn(
                        &app,
                        UiMessage::detail("Could not change the calendar's color: {}", error),
                    );
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl slint::platform::Platform for Headless {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn calendars_show_in_the_color_stored_for_them() {
        let blue = Color::from_rgb_u8(0x3b, 0x87, 0xe0);
        assert_eq!(shown("#3b87e0", 9), blue);
        assert_eq!(shown("#3B87E0FF", 9), blue);
        // Without one, in one of the palette's.
        let fallback = |id| color_to_hex(shown("", id)).to_ascii_lowercase();
        assert_eq!(fallback(2), PALETTE[2]);
        assert_eq!(fallback(24), PALETTE[0]);
        assert_eq!(fallback(-1), PALETTE[23]);
        assert_eq!(shown("tomato", 0), shown("", 0));
        assert_eq!(on_this_device(), shown("", 0));
    }

    /// Calendars get their colors from the same palette as people choose from.
    #[test]
    fn the_colors_to_choose_from_are_the_cores() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let mut offered: Vec<String> = app
            .global::<CalendarColors>()
            .get_palette()
            .iter()
            .map(|option| color_to_hex(option.value).to_ascii_lowercase())
            .collect();
        offered.sort();
        let mut palette = PALETTE.map(str::to_owned).to_vec();
        palette.sort();
        assert_eq!(offered, palette);
    }
}
