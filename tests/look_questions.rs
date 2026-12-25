//! Each system's look asks a question as that system does: which answer comes
//! first, and which one Return gives before Tab has chosen another. A long
//! label stays inside its button and its card, in a question and in a form,
//! and a finger has the room each system asks for. A list to choose from shows
//! which row Return takes, and which one a finger is on.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc, time::Duration};

/// A question, a form's buttons and a list to choose from as one look has them.
macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt $(, $global:ident)?) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                import { Palette } from "std-widgets.slint";
                import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
                import { SearchPicker } from "../ui/components/search-picker.slint";
                import { FormAnswers, ThreeAnswers } from "../ui/look-parts.slint";
                $(export { $global } from "../ui/look-host.slint";)?

                export component Picker inherits Window {
                    in property <bool> dark;
                    preferred-width: 800px;
                    preferred-height: 480px;
                    changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
                    init => { Palette.color-scheme = ColorScheme.light; }

                    SearchPicker {
                        title: "Fonts";
                        rows: [{ index: 0, label: "First" }, { index: 1, label: "Second" }, { index: 2, label: "Third" }];
                    }
                }

                export component Question inherits Window {
                    in-out property <bool> open;
                    in-out property <string> answer;
                    in property <string> confirm: "Confirm";
                    in property <string> alternative;
                    in property <bool> destructive;
                    in property <bool> safe;
                    in property <bool> ready: true;
                    preferred-width: 800px;
                    preferred-height: 480px;

                    if root.open : ConfirmationDialog {
                        open <=> root.open;
                        title: "Question";
                        confirm-label: root.confirm;
                        alternative-label: root.alternative;
                        cancel-label: "Cancel";
                        destructive: root.destructive;
                        safe-default: root.safe;
                        can-confirm: root.ready;
                        cancelled => { root.answer = "Cancel"; }
                        confirmed => { root.answer = "Confirm"; }
                        alternative-confirmed => { root.answer = "Alternative"; }
                    }
                }

                export component Form inherits Window {
                    in property <string> confirm;
                    in property <string> other;
                    preferred-width: 320px;
                    preferred-height: 480px;

                    // As a card, it doesn't take its width from its buttons.
                    VerticalLayout {
                        x: 0px;
                        width: root.width;
                        alignment: start;
                        if root.other == "" : FormAnswers {
                            confirm-label: root.confirm;
                            cancel-label: "Cancel";
                        }
                        if root.other != "" : ThreeAnswers {
                            confirm-label: root.confirm;
                            other-label: root.other;
                            cancel-label: "Cancel";
                        }
                    }
                }
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows", WindowsContrast);
look!(apple, "ui/looks/apple");
look!(material, "ui/looks/material");

/// A question that its system asks itself, as a Mac and an iPhone do in their
/// look.
mod asked_by_the_system {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/apple"]
        import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
        export { AlertAnswer, SystemAlerts } from "../ui/looks/apple/system-alert.slint";

        export component Question inherits Window {
            in-out property <bool> open;
            in-out property <string> answer;
            in property <bool> ready: true;

            ConfirmationDialog {
                open <=> root.open;
                title: "Question";
                can-confirm: root.ready;
                cancelled => { root.answer = "Cancel"; }
                confirmed => { root.answer = "Confirm"; }
            }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

/// A button as screen readers meet it, with its place in the window.
#[derive(Debug)]
struct Shown {
    label: String,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

fn buttons(window: &slint::Window) -> Vec<Shown> {
    let mut found = Vec::new();
    ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
        if item.accessible_role() == AccessibleRole::Button
            && item.is_visible()
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
        {
            let size = item.geometry().size;
            let place = item.map_to_window(item.geometry().origin);
            found.push(Shown {
                label: label.to_string(),
                left: place.x,
                top: place.y,
                right: place.x + size.width,
                bottom: place.y + size.height,
            });
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// Shows the look's window `$kind` at `$width` by 480 and gives it with what
/// draws it.
macro_rules! show {
    ($look:ident::$kind:ident, $width:expr) => {{
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = $look::$kind::new().unwrap();
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new($width, 480));
        let draw = move || {
            slint::platform::update_timers_and_animations();
            let mut pixels = vec![Rgb8Pixel::default(); $width as usize * 480];
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, $width as usize);
            });
            pixels
        };
        (ui, draw)
    }};
}

fn send(window: &slint::Window, event: WindowEvent) {
    window.dispatch_event(event);
    slint::platform::update_timers_and_animations();
}

fn press(window: &slint::Window, key: Key) {
    let text: slint::SharedString = key.into();
    send(window, WindowEvent::KeyPressed { text: text.clone() });
    send(window, WindowEvent::KeyReleased { text });
}

/// Asks in a look's own form in a wide window. `$orders` has the answers of a
/// question with two and of one with three, as they are read and as they stand,
/// from left to right or from the top. `$cases` has whether there are three,
/// whether the one that confirms destroys something, the keys pressed, and what
/// they answer. `$careful` is what Return answers where the question asks for
/// care although it destroys nothing.
macro_rules! check {
    ($look:ident, $orders:expr, $cases:expr, $careful:expr) => {{
        let (ui, draw) = show!($look::Question, 800);
        let (two, three): (&[&str], &[&str]) = $orders;
        let cases: &[(bool, bool, &[Key], &str)] = $cases;
        for (has_three, destructive, keys, answer) in cases {
            ui.set_alternative(if *has_three { "Alternative" } else { "" }.into());
            ui.set_destructive(*destructive);
            ui.set_answer("".into());
            ui.set_open(true);
            draw();
            let shown = buttons(ui.window());
            let read: Vec<&str> = shown.iter().map(|answer| answer.label.as_str()).collect();
            assert_eq!(read, if *has_three { three } else { two });
            assert!(
                shown.is_sorted_by(|one, next| (one.top, one.left) < (next.top, next.left)),
                "they are seen in the order they are read in: {shown:?}"
            );
            for key in *keys {
                press(ui.window(), *key);
            }
            assert_eq!(
                ui.get_answer(),
                *answer,
                "{:?}",
                (has_three, destructive, keys)
            );
            assert_eq!(
                ui.get_open(),
                answer.is_empty(),
                "it stays until it is answered"
            );
            ui.set_open(false);
            draw();
        }

        ui.set_alternative("".into());
        ui.set_destructive(false);
        ui.set_answer("".into());
        ui.set_safe(true);
        ui.set_open(true);
        draw();
        press(ui.window(), Key::Return);
        assert_eq!(ui.get_answer(), $careful);

        // A key held down since before the question came up answers nothing,
        // and neither does one with a modifier, such as the Ctrl+Return that
        // sends a message.
        ui.set_open(false);
        draw();
        ui.set_answer("".into());
        ui.set_safe(false);
        ui.set_open(true);
        draw();
        press(ui.window(), Key::Tab);
        for key in [Key::Return, Key::Space] {
            let text = slint::SharedString::from(key);
            send(ui.window(), WindowEvent::KeyPressRepeated { text });
            for modifier in [Key::Control, Key::Alt, Key::Meta] {
                let text = slint::SharedString::from(modifier);
                send(ui.window(), WindowEvent::KeyPressed { text: text.clone() });
                press(ui.window(), key);
                send(ui.window(), WindowEvent::KeyReleased { text });
            }
        }
        assert!(ui.get_open() && ui.get_answer() == "");
        press(ui.window(), Key::Return);
        assert_ne!(ui.get_answer(), "", "the chosen one is given by a press");

        // What can't be confirmed yet stays open, whichever answer has the keys.
        for ready in [true, false] {
            ui.set_ready(ready);
            let answers = [0, 1, 2].map(|tabs| {
                ui.set_open(false);
                draw();
                ui.set_answer("".into());
                ui.set_open(true);
                draw();
                for _ in 0..tabs {
                    press(ui.window(), Key::Tab);
                }
                press(ui.window(), Key::Return);
                assert_eq!(ui.get_open(), ui.get_answer().is_empty());
                ui.get_answer()
            });
            assert_eq!(answers.contains(&"Confirm".into()), ready, "{answers:?}");
            assert!(ready || answers.contains(&"".into()), "{answers:?}");
        }
    }};
}

fn assert_tall(shown: &[Shown], least: f32) {
    for button in shown {
        assert!(
            button.bottom - button.top >= least,
            "{button:?} is {least} tall"
        );
    }
}

/// Each button is inside the card, and clear of the one before it.
fn assert_inside(shown: &[Shown], left: f32, right: f32) {
    for button in shown {
        assert!(
            button.left >= left && button.right <= right && button.right - button.left >= 40.0,
            "{button:?} is between {left} and {right}"
        );
    }
    for pair in shown.windows(2) {
        assert!(
            pair[1].top >= pair[0].bottom || pair[1].left >= pair[0].right,
            "{pair:?} are clear of each other"
        );
    }
}

/// WCAG's contrast of two colors (https://www.w3.org/TR/WCAG22/#dfn-contrast-ratio).
fn contrast(one: Rgb8Pixel, other: Rgb8Pixel) -> f32 {
    let brightness = |color: Rgb8Pixel| {
        let part = |value: u8| {
            let value = value as f32 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(color.r) + 0.7152 * part(color.g) + 0.0722 * part(color.b) + 0.05
    };
    let (one, other) = (brightness(one), brightness(other));
    one.max(other) / one.min(other)
}

/// The row that Return takes has a fill the others don't have, on which its
/// text is readable, and so has a row while a finger is on it.
macro_rules! shows_its_rows {
    ($look:ident, $prepare:expr) => {{
        let (ui, draw) = show!($look::Picker, 800);
        let prepare: fn(&$look::Picker) = $prepare;
        prepare(&ui);
        for dark in [false, true] {
            ui.set_dark(dark);
            draw();
            let pixels = draw();
            let shown = buttons(ui.window());
            let row = |label: &str| shown.iter().find(|row| row.label == label).unwrap();
            let at = |pixels: &[Rgb8Pixel], x: f32, y: f32| pixels[y as usize * 800 + x as usize];
            let fill = |pixels: &[Rgb8Pixel], label: &str| {
                let row = row(label);
                at(pixels, row.left + 5.0, (row.top + row.bottom) / 2.0)
            };
            let differ = |one: Rgb8Pixel, other: Rgb8Pixel| {
                one.r
                    .abs_diff(other.r)
                    .max(one.g.abs_diff(other.g))
                    .max(one.b.abs_diff(other.b))
                    >= 4
            };
            let (marked, plain) = (fill(&pixels, "First"), fill(&pixels, "Second"));
            assert!(
                differ(marked, plain),
                "{marked:?} on {plain:?}, dark: {dark}"
            );
            let first = row("First");
            let text = (first.top as usize..first.bottom as usize)
                .flat_map(|y| {
                    (first.left as usize + 10..first.left as usize + 40).map(move |x| (x, y))
                })
                .map(|(x, y)| contrast(at(&pixels, x as f32, y as f32), marked))
                .fold(1.0, f32::max);
            // The edges of thin letters are paler than their color.
            assert!(text > 3.0, "the text on it has {text}:1, dark: {dark}");

            let third = row("Third");
            let place = LogicalPoint::new(third.left + 60.0, (third.top + third.bottom) / 2.0);
            let touch = |phase| {
                let event = InternalEvent::Touch {
                    id: 0,
                    position: place,
                    phase,
                    event_time: None,
                    history: Default::default(),
                };
                send(ui.window(), WindowEvent::internal(event));
                // A list waits a moment, as the finger may scroll it.
                CLOCK.set(CLOCK.get() + Duration::from_millis(200));
            };
            touch(TouchPhase::Started);
            let pixels = draw();
            let (pressed, plain) = (fill(&pixels, "Third"), fill(&pixels, "Second"));
            assert!(
                differ(pressed, plain),
                "{pressed:?} on {plain:?}, dark: {dark}"
            );
            touch(TouchPhase::Cancelled);
        }
    }};
}

#[test]
fn a_list_to_choose_from_in_the_default_look() {
    shows_its_rows!(flectar, |_| {});
}

#[test]
fn a_list_to_choose_from_in_the_windows_look() {
    shows_its_rows!(windows, |_| {});
}

/// A contrast theme's buttons have the window's own color, so only its color
/// for what is chosen shows the row.
#[test]
fn a_list_to_choose_from_in_a_contrast_theme() {
    shows_its_rows!(windows, |ui| ui
        .global::<windows::WindowsContrast>()
        .set_on(true));
}

#[test]
fn a_list_to_choose_from_in_the_apple_look() {
    shows_its_rows!(apple, |_| {});
}

#[test]
fn a_list_to_choose_from_in_the_material_look() {
    shows_its_rows!(material, |_| {});
}

/// A label as long as a site's name is no wider than a phone's question, and
/// each answer is at least `$tall`.
macro_rules! long_answers_stay_inside {
    ($look:ident, $tall:expr) => {{
        let (ui, draw) = show!($look::Question, 360);
        for alternative in ["", "Load the images this time only"] {
            ui.set_confirm(
                "Always load images from accountverificationsecuritychecksigninportal.example"
                    .into(),
            );
            ui.set_alternative(alternative.into());
            ui.set_open(true);
            draw();
            let shown = buttons(ui.window());
            assert_eq!(shown.len(), if alternative.is_empty() { 2 } else { 3 });
            // The card keeps 16 px from the window's sides.
            assert_inside(&shown, 17.0, 343.0);
            assert_tall(&shown, $tall);
            ui.set_open(false);
            draw();
        }
    }};
}

/// A form's buttons share a row where their labels fit, and stand one under
/// another where they don't, the one that confirms on top.
macro_rules! long_buttons_stack {
    ($look:ident) => {{
        let (ui, draw) = show!($look::Form, 320);
        for (confirm, other, stacks) in [
            ("Save", "", false),
            ("Save for every account on this device", "", true),
            ("Save", "Remove", false),
            ("Save settings", "Disconnect the calendar", true),
        ] {
            ui.set_confirm(confirm.into());
            ui.set_other(other.into());
            draw();
            let shown = buttons(ui.window());
            assert_eq!(shown.len(), if other.is_empty() { 2 } else { 3 });
            assert_inside(&shown, 0.0, 320.0);
            let one_row = shown.iter().all(|button| button.top == shown[0].top);
            assert_eq!(one_row, !stacks, "{shown:?}");
            if stacks {
                assert_eq!(shown[0].label, confirm);
                assert_eq!(shown.last().unwrap().label, "Cancel");
            }
        }
        // In no card between the two do they run past its end.
        for (confirm, other) in [("Save settings", ""), ("Save", "Remove")] {
            ui.set_confirm(confirm.into());
            ui.set_other(other.into());
            for width in 150..=320 {
                ui.window().set_size(slint::PhysicalSize::new(width, 480));
                slint::platform::update_timers_and_animations();
                assert_inside(&buttons(ui.window()), 0.0, width as f32);
            }
        }
    }};
}

/// A ContentDialog has the button that acts on the left and the safe one on the
/// right, and Return presses the one in the accent color.
#[test]
fn windows_starts_with_the_answer_that_confirms() {
    check!(
        windows,
        (
            &["Confirm", "Cancel"],
            &["Confirm", "Alternative", "Cancel"]
        ),
        &[
            (false, false, &[Key::Return], "Confirm"),
            (false, true, &[Key::Return], "Cancel"),
            (false, true, &[Key::Tab, Key::Return], "Confirm"),
            (true, true, &[Key::Tab, Key::Return], "Confirm"),
            (true, true, &[Key::Backtab, Key::Return], "Alternative"),
            (true, false, &[Key::Escape], "Cancel"),
        ],
        "Cancel"
    );
}

/// An alert's row ends with its default button. One that destroys something is
/// never the default.
#[test]
fn apple_has_no_default_answer_that_destroys() {
    check!(
        apple,
        (
            &["Cancel", "Confirm"],
            &["Confirm", "Alternative", "Cancel"]
        ),
        &[
            (false, false, &[Key::Return], "Confirm"),
            (false, true, &[Key::Return], ""),
            (false, true, &[Key::Tab, Key::Return], "Cancel"),
            (false, true, &[Key::Backtab, Key::Return], "Confirm"),
            (true, false, &[Key::Return], "Confirm"),
            (true, true, &[Key::Tab, Key::Return], "Confirm"),
            (true, true, &[Key::Backtab, Key::Return], "Cancel"),
            (true, true, &[Key::Escape], "Cancel"),
        ],
        ""
    );
}

/// Material marks no answer, so Return gives none until Tab has chosen one.
#[test]
fn material_waits_for_a_choice() {
    check!(
        material,
        (
            &["Cancel", "Confirm"],
            &["Cancel", "Alternative", "Confirm"]
        ),
        &[
            (false, false, &[Key::Return], ""),
            (false, true, &[Key::Return], ""),
            (false, false, &[Key::Tab, Key::Return], "Cancel"),
            (
                true,
                false,
                &[Key::Tab, Key::Tab, Key::Return],
                "Alternative"
            ),
            (true, false, &[Key::Backtab, Key::Return], "Confirm"),
            (true, true, &[Key::Escape], "Cancel"),
        ],
        ""
    );
}

#[test]
fn a_question_with_long_answers_in_the_default_look() {
    long_answers_stay_inside!(flectar, 44.0);
}

#[test]
fn a_question_with_long_answers_in_the_windows_look() {
    long_answers_stay_inside!(windows, 32.0);
}

#[test]
fn a_question_with_long_answers_in_the_apple_look() {
    long_answers_stay_inside!(apple, 24.0);
}

// Android asks for 48 dp to press
// (https://developer.android.com/guide/topics/ui/accessibility/apps#large-controls).
#[test]
fn a_question_with_long_answers_in_the_material_look() {
    long_answers_stay_inside!(material, 48.0);
}

#[test]
fn a_form_with_long_buttons_in_the_default_look() {
    long_buttons_stack!(flectar);
}

#[test]
fn a_form_with_long_buttons_in_the_windows_look() {
    long_buttons_stack!(windows);
}

#[test]
fn a_form_with_long_buttons_in_the_apple_look() {
    long_buttons_stack!(apple);
}

#[test]
fn a_form_with_long_buttons_in_the_material_look() {
    long_buttons_stack!(material);
}

/// What the system hears back only counts for the alert that is open. One that
/// goes without an answer comes back, as when a Mac takes it away to quit and
/// the app stays open, and so does one whose answer can't be done yet.
#[test]
fn an_alert_of_the_systems_comes_back_until_it_is_answered() {
    use asked_by_the_system::{AlertAnswer, SystemAlerts};

    let (ui, draw) = show!(asked_by_the_system::Question, 800);
    let shown = Rc::new(Cell::new(0));
    let alerts = ui.global::<SystemAlerts>();
    alerts.on_show({
        let shown = Rc::clone(&shown);
        move |request| {
            assert_eq!(request.title, "Question");
            shown.set(shown.get() + 1);
            ModelRc::new(VecModel::from(vec![shown.get()]))
        }
    });
    alerts.set_live(true);
    let hear = |alert, answer| {
        alerts.set_answer(AlertAnswer { alert, answer });
        draw();
        (shown.get(), ui.get_open(), ui.get_answer().to_string())
    };
    let heard = |alert, open, answer: &str| (alert, open, answer.to_owned());

    ui.set_open(true);
    draw();
    assert_eq!(shown.get(), 1);
    assert_eq!(hear(1, -1), heard(2, true, ""), "nobody answered");
    assert_eq!(hear(1, 2), heard(2, true, ""), "that one is gone");
    ui.set_ready(false);
    assert_eq!(hear(2, 2), heard(3, true, ""), "it can't be done yet");
    ui.set_ready(true);
    assert_eq!(hear(3, 2), heard(3, false, "Confirm"));
    ui.set_open(true);
    draw();
    assert_eq!(hear(4, 0), heard(4, false, "Cancel"));
}
