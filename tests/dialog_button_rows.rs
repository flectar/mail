//! The buttons of a row stay inside their card or dialog on a phone, however
//! large the text, and are tall enough for a finger. One that comes later never
//! takes a press meant for the one that was there.

use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::{LogicalLength, LogicalRect};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, ModelRc, Rgb8Pixel, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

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
                import { InviteDeviceDialog, JoinDeviceDialog, RecoveryWordsDialog, RedeemCodeDialog, SyncUi } from "../ui/device-sync.slint";
                export { AccountImport, AiSummary, SyncUi }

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
                    if root.page == "sync" : RecoveryWordsDialog {
                        width: parent.width;
                        height: parent.height;
                        compact: true;
                    }
                    if root.page == "sync" : InviteDeviceDialog {
                        width: parent.width;
                        height: parent.height;
                        compact: true;
                    }
                    if root.page == "sync" : JoinDeviceDialog {
                        width: parent.width;
                        height: parent.height;
                        compact: true;
                    }
                    if root.page == "sync" : RedeemCodeDialog {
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

thread_local! {
    static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        NOW.get()
    }
}

fn headless() -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window
}

/// Lets time go by as the event loop does, a few milliseconds a turn.
fn wait(milliseconds: u64) {
    for _ in 0..milliseconds / 10 {
        NOW.set(NOW.get() + Duration::from_millis(10));
        slint::platform::update_timers_and_animations();
    }
}

fn use_largest_text(ui: &impl ComponentHandle) {
    WindowInner::from_pub(ui.window())
        .context()
        .set_platform_default_font_size(Some(LogicalLength::new(21.0)));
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

fn place(item: &ItemRc) -> LogicalRect {
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_window(geometry.origin), geometry.size)
}

/// The middle of a button.
fn middle(ui: &impl ComponentHandle, label: &str) -> LogicalPosition {
    let button = button(ui, label).unwrap_or_else(|| panic!("{label} shows"));
    let middle = place(&button).center();
    LogicalPosition::new(middle.x, middle.y)
}

fn finger(ui: &impl ComponentHandle, position: LogicalPosition, down: bool) {
    let button = PointerEventButton::Left;
    ui.window().dispatch_event(if down {
        WindowEvent::PointerPressed { position, button }
    } else {
        WindowEvent::PointerReleased { position, button }
    });
}

fn tap(ui: &impl ComponentHandle, position: LogicalPosition) {
    finger(ui, position, true);
    finger(ui, position, false);
}

fn key(ui: &impl ComponentHandle, key: Key) {
    let text = SharedString::from(key);
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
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
    use_largest_text(ui);
    draw(window, width);
    let mut wrong = Vec::new();
    let mut places: Vec<LogicalRect> = Vec::new();
    for label in labels {
        let Some(item) = button(ui, label) else {
            wrong.push(format!("{label}, {look}, is out of sight"));
            continue;
        };
        let place = place(&item);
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
    let window = headless();
    let mut wrong = Vec::new();
    macro_rules! check {
        ($look:ident) => {
            let look = stringify!($look);
            let ui = $look::Phone::new().unwrap();
            ui.show().unwrap();

            // The answer for one date or the whole series, and neither.
            ui.set_page("calendar".into());
            let row = ["Accept", "Maybe", "Decline"];
            wrong.extend(misplaced(&window, &ui, look, (320, 24.0), &row));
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

#[test]
fn stop_takes_no_press_meant_for_continue_in_background() {
    let window = headless();
    macro_rules! check {
        ($look:ident) => {
            for by_finger in [false, true] {
                let look = stringify!($look);
                let ui = $look::Phone::new().unwrap();
                ui.show().unwrap();
                let import = ui.global::<$look::AccountImport>();
                let stopped = Rc::new(Cell::new(false));
                import.on_stop({
                    let stopped = stopped.clone();
                    move || stopped.set(true)
                });
                import.set_open(true);
                // Accounts are imported first, which can't be stopped.
                import.set_mail_progress(-1.0);
                import.set_stage("importing".into());
                ui.set_page("import".into());
                draw(&window, 390);
                assert!(button(&ui, "Stop").is_none(), "{look}");
                let at = middle(&ui, "Continue in background");
                if by_finger {
                    finger(&ui, at, true);
                } else {
                    key(&ui, Key::Tab);
                }
                import.set_mail_progress(0.4);
                draw(&window, 390);
                assert!(button(&ui, "Stop").is_some(), "{look}");
                if by_finger {
                    finger(&ui, at, false);
                    draw(&window, 390);
                    tap(&ui, at);
                } else {
                    wait(1000);
                    draw(&window, 390);
                    key(&ui, Key::Return);
                    assert!(import.get_in_background(), "{look}, it kept the focus");
                }
                assert!(!stopped.get(), "{look}, by finger: {by_finger}");
                ui.hide().unwrap();
            }
        };
    }
    check!(windows);
    check!(flectar);
}

#[test]
fn stop_held_as_the_import_ends_leaves_the_report() {
    let window = headless();
    macro_rules! check {
        ($look:ident) => {
            let look = stringify!($look);
            let ui = $look::Phone::new().unwrap();
            ui.show().unwrap();
            let import = ui.global::<$look::AccountImport>();
            import.on_back({
                let ui = ui.as_weak();
                move || {
                    let ui = ui.unwrap();
                    ui.global::<$look::AccountImport>()
                        .set_stage("choose".into());
                }
            });
            import.set_open(true);
            import.set_mail_progress(0.9);
            import.set_stage("importing".into());
            ui.set_page("import".into());
            draw(&window, 390);
            wait(1000);
            draw(&window, 390);
            let at = middle(&ui, "Stop");
            finger(&ui, at, true);
            import.set_stage("done".into());
            draw(&window, 390);
            finger(&ui, at, false);
            draw(&window, 390);
            assert_eq!(import.get_stage(), "done", "{look}");
            assert!(import.get_open(), "{look}");
            assert!(button(&ui, "Close").is_some(), "{look}");
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
}

#[test]
fn a_double_tap_on_import_does_not_stop_it() {
    let window = headless();
    macro_rules! check {
        ($look:ident) => {
            let look = stringify!($look);
            let ui = $look::Phone::new().unwrap();
            ui.show().unwrap();
            use_largest_text(&ui);
            let import = ui.global::<$look::AccountImport>();
            let events = Rc::new(RefCell::new(Vec::new()));
            import.on_confirm({
                let (events, ui) = (events.clone(), ui.as_weak());
                move || {
                    events.borrow_mut().push("import");
                    let ui = ui.unwrap();
                    let import = ui.global::<$look::AccountImport>();
                    import.set_mail_progress(0.0);
                    import.set_stage("importing".into());
                }
            });
            import.on_stop({
                let events = events.clone();
                move || events.borrow_mut().push("stop")
            });
            import.set_open(true);
            import.set_mail_selected_count(1);
            import.set_stage("mail".into());
            ui.set_page("import".into());
            draw(&window, 390);
            let at = middle(&ui, "Import");
            tap(&ui, at);
            draw(&window, 390);
            let stop = place(&button(&ui, "Stop").unwrap());
            assert!(
                stop.contains(i_slint_core::lengths::LogicalPoint::new(at.x, at.y)),
                "{look}, Stop is where Import was, {stop:?}"
            );
            for _ in 0..2 {
                wait(200);
                draw(&window, 390);
                tap(&ui, at);
            }
            assert_eq!(*events.borrow(), ["import"], "{look}");
            wait(200);
            draw(&window, 390);
            tap(&ui, at);
            assert_eq!(*events.borrow(), ["import", "stop"], "{look}");
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
}

#[test]
fn the_sync_dialogs_end_in_buttons_tall_enough_for_a_finger() {
    let window = headless();
    let mut low = Vec::new();
    macro_rules! check {
        ($look:ident) => {
            let ui = $look::Phone::new().unwrap();
            ui.show().unwrap();
            let sync = ui.global::<$look::SyncUi>();
            ui.set_page("sync".into());
            for (dialog, labels) in [
                ("words", &["I saved it"][..]),
                ("invite", &["Cancel"]),
                ("join", &["Cancel"]),
                ("redeem", &["Cancel", "Redeem"]),
            ] {
                let words: &[SharedString] = &["apple".into()];
                let shown = if dialog == "words" { words } else { &[] };
                sync.set_recovery_words(ModelRc::from(shown));
                sync.set_dialog(dialog.into());
                sync.set_pairing_stage(if dialog == "invite" { "code" } else { "" }.into());
                draw(&window, 390);
                for label in labels {
                    let button =
                        button(&ui, label).unwrap_or_else(|| panic!("{label} of {dialog} shows"));
                    let height = place(&button).height();
                    if height < TOUCH_TARGET {
                        let look = stringify!($look);
                        low.push(format!("{label} of {dialog}, {look}, is {height} tall"));
                    }
                }
            }
            ui.hide().unwrap();
        };
    }
    check!(windows);
    check!(flectar);
    assert!(low.is_empty(), "{}", low.join("\n"));
}
