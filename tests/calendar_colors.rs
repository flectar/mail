//! A calendar shows in any color its server names, and what is written on it
//! stays readable: in every look and theme, and wherever the calendar view
//! writes on a calendar's color. Its details offer the colors to choose from.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_rendering::{PlainOrStyledText, RenderString, RenderText};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{
    AccessibleRole, BasicBorderRectangle, BorderRectangle, ComplexText, Rectangle, SimpleText,
};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

/// The window of `calendar_colors.slint` in one look.
macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                export { AppTheme, MotionSettings } from "../ui/design-system.slint";
                export { ThemeUtilities } from "../ui/theme-utilities.slint";
                export { CalendarColorChoice, CalendarColors } from "../ui/calendar-colors.slint";
                export { CalendarAgendaRow, CalendarBar, CalendarEventRow, CalendarSourceRow, CalendarTimedBlock } from "../ui/models.slint";
                export { Calendar } from "calendar_colors.slint";
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");
look!(apple, "ui/looks/apple");
look!(material, "ui/looks/material");

/// Colors a server may name that are hard to write on or to see.
const DIFFICULT: [u32; 9] = [
    0x000000, 0xffffff, 0xffff00, 0x00ffff, 0x00ff00, 0xff0000, 0x0000ff, 0xff00ff, 0x808080,
];

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

/// Draws the window. Its pixels.
fn draw(window: &slint::Window, adapter: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let size = window.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    adapter.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    });
    pixels
}

/// The color of the nearest surface a text stands on.
fn ground(text: &ItemRc) -> Option<Color> {
    let mut current = text.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(item) = current {
        let background = if let Some(surface) = item.downcast::<Rectangle>() {
            Some(surface.as_pin_ref().background())
        } else if let Some(surface) = item.downcast::<BasicBorderRectangle>() {
            Some(surface.as_pin_ref().background())
        } else {
            item.downcast::<BorderRectangle>()
                .map(|surface| surface.as_pin_ref().background())
        };
        match background {
            Some(background) if !background.is_transparent() => return Some(background.color()),
            _ => current = item.parent_item(ParentItemTraversalMode::StopAtPopups),
        }
    }
    None
}

/// A color as it shows on a surface, which a translucent one lets through.
fn over(color: Color, surface: Color) -> Color {
    color
        .with_alpha(1.0)
        .mix(&surface, f32::from(color.alpha()) / 255.0)
}

/// Every text in sight, with its color and its ground's.
fn texts(window: &slint::Window) -> Vec<(String, Color, Color)> {
    fn read<T: RenderText>(text: std::pin::Pin<&T>) -> (String, Color) {
        let words = match RenderString::text(text) {
            PlainOrStyledText::Plain(words) => words.to_string(),
            PlainOrStyledText::Styled(_) => String::new(),
        };
        (words, RenderText::color(text).color())
    }
    let mut found = Vec::new();
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        if !item.is_visible() {
            return ControlFlow::<()>::Continue(());
        }
        let text = if let Some(text) = item.downcast::<SimpleText>() {
            Some(read(text.as_pin_ref()))
        } else {
            item.downcast::<ComplexText>()
                .map(|text| read(text.as_pin_ref()))
        };
        if let Some((words, color)) = text
            && let Some(ground) = ground(item)
        {
            found.push((words, over(color, ground), ground));
        }
        ControlFlow::Continue(())
    });
    found
}

/// What a screen reader says after a control's name.
fn described(window: &slint::Window, label: &str) -> Vec<String> {
    let mut found = Vec::new();
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        let text = |property| item.accessible_string_property(property);
        if item.is_visible()
            && text(AccessibleStringProperty::Label).is_some_and(|text| text == label)
        {
            found.extend(
                text(AccessibleStringProperty::Description)
                    .map(|description| description.to_string()),
            );
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// Checks a look's calendar in both themes and in each of `presets`.
macro_rules! check_look {
    ($look:ident, $presets:expr) => {{
        use crate::$look::*;
        let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(adapter.clone()))).unwrap();
        let ui = Calendar::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        ui.window().set_size(slint::PhysicalSize::new(1200, 3000));
        let look = stringify!($look);
        let colors = ui.global::<CalendarColors>();
        let utilities = ui.global::<ThemeUtilities>();
        let palette: Vec<Color> = colors
            .get_palette()
            .iter()
            .map(|color| color.value)
            .collect();
        let every: Vec<Color> = palette
            .iter()
            .copied()
            .chain(DIFFICULT.map(|color| Color::from_argb_encoded(0xff00_0000 | color)))
            .collect();

        // An event in each color, that stands as `status` says.
        let show = |status: &str| {
            let events: Vec<CalendarEventRow> = every
                .iter()
                .enumerate()
                .map(|(index, &color)| CalendarEventRow {
                    id: index as i32 + 1,
                    title: format!("Title {index}.").into(),
                    detail: format!("Detail {index}.").into(),
                    calendar: format!("Calendar {index}.").into(),
                    color,
                    status: status.into(),
                    ..Default::default()
                })
                .collect();
            let place = |index: usize| ((index / 7) as i32, (index % 7) as i32);
            ui.set_blocks(model(
                events
                    .iter()
                    .enumerate()
                    .map(|(index, event)| CalendarTimedBlock {
                        event: event.clone(),
                        column: place(index).1,
                        // From 8:00, where the week opens.
                        start_minutes: 480 + place(index).0 * 120,
                        end_minutes: 600 + place(index).0 * 120,
                        lanes: 1,
                        lane_span: 1,
                        ..Default::default()
                    })
                    .collect(),
            ));
            ui.set_bars(model(
                events
                    .iter()
                    .enumerate()
                    .map(|(index, event)| CalendarBar {
                        event: event.clone(),
                        row: place(index).0,
                        column: place(index).1,
                        span: 1,
                        ..Default::default()
                    })
                    .collect(),
            ));
            ui.set_agenda(model(
                events
                    .iter()
                    .map(|event| CalendarAgendaRow {
                        key: event.title.clone(),
                        kind: "event".into(),
                        event: event.clone(),
                        ..Default::default()
                    })
                    .collect(),
            ));
            ui.set_day(model(events));
        };
        show("");
        ui.show().unwrap();

        for (preset, dark) in $presets
            .into_iter()
            .flat_map(|preset| [(preset, false), (preset, true)])
        {
            ui.global::<AppTheme>().set_preset(preset.into());
            ui.set_dark(dark);
            draw(ui.window(), &adapter);
            let theme = format!("{look}, {preset}, dark {dark}");
            assert_eq!(ui.global::<AppTheme>().get_dark(), dark, "{theme}");

            // What each view writes on an event's color, and how often. The
            // week has each event in its hours and among the all-day ones.
            for (view, compact, part, times) in [
                ("week", false, "Title", 2),
                ("week", false, "Detail", 1),
                ("month", false, "Title", 1),
                ("agenda", false, "Calendar", 1),
                ("week", true, "Title", 1),
                ("week", true, "Detail", 1),
            ] {
                ui.set_view_mode(view.into());
                ui.set_compact(compact);
                draw(ui.window(), &adapter);
                let texts = texts(ui.window());
                for (index, &color) in every.iter().enumerate() {
                    let words = format!("{part} {index}.");
                    let case = format!("{words} on {color:?}: {theme}, {view}, compact {compact}");
                    let fill = colors.invoke_fill(color);
                    assert_eq!(fill.alpha(), 255, "{case}");
                    let written: Vec<Color> = texts
                        .iter()
                        .filter(|(text, _, ground)| *text == words && *ground == fill)
                        .map(|&(_, ink, _)| ink)
                        .collect();
                    assert_eq!(written.len(), times, "{case}");
                    for ink in written {
                        // At rest, and lighter under the pointer.
                        for ground in [fill, fill.brighter(0.08)] {
                            let contrast = utilities.invoke_contrast(ink, ground);
                            assert!(contrast >= 4.5, "{contrast}: {case}");
                        }
                    }
                }
            }

            // A cancelled event has no fill, and can be read all the same.
            let surface = ui.global::<AppTheme>().get_surface();
            show("CANCELLED");
            for (view, compact, part, times) in [
                ("week", false, "Title 3.", 2),
                ("week", false, "Detail 3.", 1),
                ("month", false, "Title 3.", 1),
                ("week", true, "Title 3.", 1),
                ("week", true, "Cancelled · Detail 3.", 1),
                ("agenda", false, "Title 3.", 1),
            ] {
                ui.set_view_mode(view.into());
                ui.set_compact(compact);
                draw(ui.window(), &adapter);
                let case = format!("cancelled, {part}: {theme}, {view}, compact {compact}");
                let written: Vec<(Color, Color)> = texts(ui.window())
                    .into_iter()
                    .filter(|(text, _, _)| text == part)
                    .map(|(_, ink, ground)| (ink, ground))
                    .collect();
                assert_eq!(written.len(), times, "{case}");
                // Whose event it is can also be heard where only its color
                // says it.
                if view != "agenda" {
                    let heard = described(ui.window(), "View details for Title 3.");
                    assert!(!heard.is_empty(), "{case}");
                    for heard in heard {
                        assert!(
                            heard.starts_with("Cancelled · Calendar 3."),
                            "{heard}: {case}"
                        );
                    }
                }
                for (ink, ground) in written {
                    let ground = over(ground, surface);
                    assert_ne!(ground, colors.invoke_fill(every[3]), "{case}");
                    let contrast = utilities.invoke_contrast(ink, ground);
                    assert!(contrast >= 4.5, "{contrast}: {case}");
                }
            }
            show("");

            // Its dot, edge and check box can be seen, and the check in it.
            for &color in &every {
                let mark = over(colors.invoke_mark(color), surface);
                let seen = utilities.invoke_contrast(mark, surface);
                assert!(seen >= 1.5, "{theme}: {color:?} has {seen}");
                // An empty box and an outline can be seen by themselves.
                let sidebar = ui.global::<AppTheme>().get_sidebar_tint();
                for ground in [surface, sidebar] {
                    let line = colors.invoke_line(color, ground);
                    let seen = utilities.invoke_contrast(line, ground);
                    assert!(seen >= 3.0, "{theme}: a line in {color:?} has {seen}");
                }
                let check = utilities.invoke_contrast(colors.invoke_check(mark), mark);
                assert!(check >= 3.0, "{theme}: the check on {color:?} has {check}");
            }
            for &color in &palette {
                assert_eq!(colors.invoke_mark(color), color, "{theme}");
            }
        }
    }};
}

#[test]
fn titles_can_be_read_on_every_color() {
    check_look!(flectar, ["default", "teal", "green", "purple"]);
}

#[test]
fn titles_can_be_read_on_every_color_in_the_windows_look() {
    check_look!(windows, ["default"]);
}

#[test]
fn titles_can_be_read_on_every_color_in_the_apple_look() {
    check_look!(apple, ["default"]);
}

#[test]
fn titles_can_be_read_on_every_color_in_the_material_look() {
    check_look!(material, ["default"]);
}

/// The element of a role by its label, and whether it is checked.
fn labelled(window: &slint::Window, role: AccessibleRole, label: &str) -> Option<(ItemRc, bool)> {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        let text = |property| item.accessible_string_property(property);
        if item.accessible_role() == role
            && item.is_visible()
            && text(AccessibleStringProperty::Label).is_some_and(|text| text == label)
        {
            let checked = text(AccessibleStringProperty::Checked);
            return ControlFlow::Break((item.clone(), checked.is_some_and(|text| text == "true")));
        }
        ControlFlow::Continue(())
    })
}

#[test]
fn a_calendars_details_offer_every_color() {
    use flectar::*;
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(adapter.clone()))).unwrap();
    let ui = Calendar::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 900));
    ui.set_view_mode("week".into());
    let palette = ui.global::<CalendarColors>().get_palette();
    let (first, last) = (
        palette.row_data(0).unwrap(),
        palette.row_data(palette.row_count() - 1).unwrap(),
    );
    ui.set_sources(model(vec![CalendarSourceRow {
        id: 7,
        name: "Work".into(),
        color: first.value,
        color_here: true,
        enabled: true,
        ..Default::default()
    }]));
    let choice = ui.global::<CalendarColorChoice>();
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let result = chosen.clone();
    choice.on_choose(move |color| result.borrow_mut().push(color));
    ui.show().unwrap();
    draw(ui.window(), &adapter);
    let radio = |label: &str| labelled(ui.window(), AccessibleRole::RadioButton, label);
    assert!(radio(&first.name).is_none(), "the details are closed");

    let (row, _) = labelled(ui.window(), AccessibleRole::Button, "View details for Work").unwrap();
    row.accessible_action(&AccessibilityAction::Default);
    draw(ui.window(), &adapter);
    assert_eq!(choice.get_calendar_id(), 7);
    for option in palette.iter() {
        let (_, checked) = radio(&option.name).unwrap_or_else(|| panic!("no {}", option.name));
        assert_eq!(checked, option.value == first.value, "{}", option.name);
    }

    let choose = || {
        let (swatch, _) = radio(&last.name).unwrap();
        swatch.accessible_action(&AccessibilityAction::Default);
    };
    choose();
    assert_eq!(*chosen.borrow(), [last.value]);
    // One at a time, as the server takes them.
    choice.set_saving(7);
    choose();
    assert_eq!(chosen.borrow().len(), 1);
    // One of another calendar doesn't keep this one waiting.
    choice.set_saving(8);

    // From a color the arrow keys go to the others, row by row, and the
    // space bar chooses. Tab stops at the picker once.
    let press = |text: slint::SharedString| {
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
        draw(ui.window(), &adapter);
    };
    let (swatch, _) = radio(&first.name).unwrap();
    let at = swatch.map_to_window(swatch.geometry().center());
    let position = slint::LogicalPosition::new(at.x, at.y);
    let button = slint::platform::PointerEventButton::Left;
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    draw(ui.window(), &adapter);
    assert_eq!(chosen.borrow().last(), Some(&first.value));
    use slint::platform::Key;
    // The chosen color shows the keyboard's focus apart from its own mark. No
    // color is before the first, so nothing else changes.
    let clicked = draw(ui.window(), &adapter);
    press(Key::LeftArrow.into());
    assert!(clicked != draw(ui.window(), &adapter), "the focus shows");
    press(Key::RightArrow.into());
    press(Key::DownArrow.into());
    press(" ".into());
    let thirteenth = palette.row_data(13).unwrap().value;
    assert_eq!(chosen.borrow().last(), Some(&thirteenth));
    press(Key::End.into());
    press(" ".into());
    assert_eq!(chosen.borrow().last(), Some(&last.value));

    // This device alone has the color, so there is a way back to the
    // server's, which is the next stop for Tab.
    let resets = Rc::new(Cell::new(0));
    let result = resets.clone();
    choice.on_reset(move || result.set(result.get() + 1));
    press(Key::Tab.into());
    press(" ".into());
    assert_eq!(resets.get(), 1);
    let reset = || labelled(ui.window(), AccessibleRole::Button, "Reset");
    assert!(reset().is_some());
    choice.set_here(false);
    draw(ui.window(), &adapter);
    assert!(reset().is_none(), "the color is the server's");
}
