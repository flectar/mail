//! The buttons of a row stay inside their card or dialog on a phone, however
//! large the text, and are tall enough for a finger.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::{LogicalLength, LogicalRect};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel};
use std::{ops::ControlFlow, rc::Rc};

macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                import { AiSummary, SummaryCard } from "../ui/ai-summary.slint";
                import { CalendarDetailsDialog } from "../ui/dialogs/calendar-details-dialog.slint";
                import { AccountImport, ImportDialog } from "../ui/dialogs/import-dialog.slint";
                export { AccountImport, AiSummary }

                export component Phone inherits Window {
                    in property <string> page;
                    out property <string> answered;

                    if root.page == "calendar" : CalendarDetailsDialog {
                        width: parent.width;
                        height: parent.height;
                        open: true;
                        compact: true;
                        answerable: true;
                        repeats: true;
                        answer(response, all) => {
                            root.answered = response + (all ? " all" : " this");
                        }
                    }
                    if root.page == "summary" : VerticalLayout {
                        alignment: start;
                        padding: 16px;
                        SummaryCard { compact: true; }
                    }
                    if root.page == "import" : ImportDialog {
                        width: parent.width;
                        height: parent.height;
                        compact: true;
                    }
                }
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");

/// The least a finger needs on a phone.
const TOUCH_TARGET: f32 = 44.0;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn draw(window: &Rc<MinimalSoftwareWindow>, width: u32) {
    const HEIGHT: u32 = 1600;
    window.set_size(slint::PhysicalSize::new(width, HEIGHT));
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        let mut pixels = vec![Rgb8Pixel::default(); (width * HEIGHT) as usize];
        renderer.render(&mut pixels, width as usize);
    });
}

fn button(ui: &impl ComponentHandle, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let named = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() == AccessibleRole::Button
            && item.is_visible()
            && named.as_deref() == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

fn press(ui: &impl ComponentHandle, label: &str) {
    button(ui, label)
        .unwrap_or_else(|| panic!("{label} shows"))
        .accessible_action(&AccessibilityAction::Default);
}

/// Draws the page at the largest text size and tells which of the buttons are
/// out of sight, too near the side of the window, too low, or over another.
fn misplaced(
    window: &Rc<MinimalSoftwareWindow>,
    ui: &impl ComponentHandle,
    look: &str,
    (width, side): (u32, f32),
    labels: &[&str],
) -> Vec<String> {
    WindowInner::from_pub(ui.window())
        .context()
        .set_platform_default_font_size(Some(LogicalLength::new(21.0)));
    draw(window, width);
    let mut wrong = Vec::new();
    let mut places: Vec<LogicalRect> = Vec::new();
    for label in labels {
        let Some(item) = button(ui, label) else {
            wrong.push(format!("{label}, {look}, is out of sight"));
            continue;
        };
        let geometry = item.geometry();
        let place = LogicalRect::new(item.map_to_window(geometry.origin), geometry.size);
        if place.min_x() < side - 0.5
            || place.max_x() > width as f32 - side + 0.5
            || place.height() < TOUCH_TARGET
            || places.iter().any(|other| other.intersects(&place))
        {
            wrong.push(format!("{label}, {look}, {width} wide, is at {place:?}"));
        }
        places.push(place);
    }
    wrong
}

#[test]
fn rows_of_buttons_fit_a_phone_at_the_largest_text() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let mut wrong = Vec::new();
    macro_rules! check {
        ($look:ident) => {
            let look = stringify!($look);
            let ui = $look::Phone::new().unwrap();
            ui.show().unwrap();

            // The answer for one date or the whole series, and neither.
            ui.set_page("calendar".into());
            draw(&window, 390);
            for (choice, answered) in [
                ("Cancel", ""),
                ("This event", "accepted this"),
                ("All events", "accepted all"),
            ] {
                press(&ui, "Accept");
                let row = ["This event", "All events", "Cancel"];
                wrong.extend(misplaced(&window, &ui, look, (390, 24.0), &row));
                if button(&ui, choice).is_some() {
                    press(&ui, choice);
                    assert_eq!(ui.get_answered(), answered, "{choice}, {look}");
                } else {
                    press(&ui, "This event");
                }
                draw(&window, 390);
            }

            let summary = ui.global::<$look::AiSummary>();
            summary.set_state("shown".into());
            summary.set_proposed_reply("Friday works for me.".into());
            ui.set_page("summary".into());
            let row = ["Reply with this", "Suggest replies"];
            wrong.extend(misplaced(&window, &ui, look, (390, 28.0), &row));

            let import = ui.global::<$look::AccountImport>();
            import.set_folder_supported(true);
            ui.set_page("import".into());
            let row = ["Choose file…", "Choose folder…", "Cancel"];
            wrong.extend(misplaced(&window, &ui, look, (320, 22.0), &row));
            import.set_stage("importing".into());
            import.set_mail_progress(0.4);
            let row = ["Stop", "Continue in background"];
            wrong.extend(misplaced(&window, &ui, look, (320, 22.0), &row));
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
