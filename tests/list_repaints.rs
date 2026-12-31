//! A list the pointer went over leaves nothing behind to paint again. Each
//! row's checkbox fades out as the pointer leaves the row, and the row loses its
//! selection only when another one is clicked. A checkbox that changed while it
//! couldn't be seen was never painted, so its place was painted again in every
//! picture from then on (patches/slint-core, 0057).
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, ComponentHandle, LogicalPosition, Model, Rgb8Pixel, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailRow, MailListEntry } from "../ui/models.slint";
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    export { MotionSettings } from "../ui/design-system.slint";

    export component ListBesideMessage inherits Window {
        in property <[MailListEntry]> entries;
        in property <color> message: white;
        callback selected(int);
        width: 600px;
        height: 1000px;

        MailListPane {
            x: 0px;
            width: 400px;
            height: parent.height;
            email_count: root.entries.length;
            list_entries: root.entries;
            surface: #18191a;
            heading: white;
            body-text: white;
            secondary-text: #cccccc;
            muted-text: #999999;
            border: #3a3b3c;
            border-subtle: #303030;
            accent: #5ca3ff;
            select_email(id) => { root.selected(id); }
        }
        Rectangle {
            x: 450px;
            y: 300px;
            width: 100px;
            height: 50px;
            background: root.message;
        }
    }
}

const ROWS: i32 = 10;
const WIDTH: usize = 600;
const HEIGHT: usize = 1000;

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

/// Lets `time` pass at 60 pictures a second.
fn pass(window: &MinimalSoftwareWindow, time: Duration) {
    let end = CLOCK.get() + time;
    let mut pixels = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
    while CLOCK.get() < end {
        CLOCK.set(CLOCK.get() + Duration::from_millis(16));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, WIDTH);
        });
    }
}

/// The rectangles of the next picture, each as its place and its size.
fn painted(window: &MinimalSoftwareWindow) -> Vec<(i32, i32, u32, u32)> {
    let mut areas = Vec::new();
    let mut pixels = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        let region = renderer.render(&mut pixels, WIDTH);
        areas.extend(
            region
                .iter()
                .map(|(place, size)| (place.x, place.y, size.width, size.height)),
        );
    });
    areas
}

fn rows_leave_nothing_to_paint(moving: bool) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = ListBesideMessage::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(moving);
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    let rows = Rc::new(VecModel::from_iter((0..ROWS).map(|row| MailListEntry {
        email_index: row,
        email: EmailRow {
            id: row + 1,
            sender: format!("Sender {row}").into(),
            subject: "Subject".into(),
            preview: "Preview".into(),
            ..Default::default()
        },
        ..Default::default()
    })));
    ui.set_entries(rows.clone().into());
    let clicked = Rc::new(Cell::new(0));
    ui.on_selected({
        let clicked = clicked.clone();
        move |id| {
            clicked.set(clicked.get() + 1);
            for row in 0..rows.row_count() {
                let mut entry = rows.row_data(row).unwrap();
                if entry.email.selected != (entry.email.id == id) {
                    entry.email.selected = entry.email.id == id;
                    rows.set_row_data(row, entry);
                }
            }
        }
    });
    ui.show().unwrap();
    pass(&window, Duration::from_millis(500));

    ui.set_message(Color::from_rgb_u8(200, 0, 0));
    assert_eq!(painted(&window), [(450, 300, 100, 50)], "before any click");

    // The pointer rests on a row before the click, as people do.
    for row in 0..ROWS {
        let position = LogicalPosition::new(200., 130. + 80. * row as f32);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        pass(&window, Duration::from_millis(300));
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        pass(&window, Duration::from_millis(300));
    }
    assert_eq!(clicked.get(), ROWS, "each row was clicked once");
    let position = LogicalPosition::new(500., 325.);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    pass(&window, Duration::from_millis(500));

    for shade in [0, 100, 200] {
        ui.set_message(Color::from_rgb_u8(0, shade, 0));
        assert_eq!(painted(&window), [(450, 300, 100, 50)], "after the clicks");
    }
}

#[test]
fn rows_the_pointer_left_are_not_painted_again() {
    rows_leave_nothing_to_paint(true);
}

#[test]
fn rows_the_pointer_left_are_not_painted_again_without_animations() {
    rows_leave_nothing_to_paint(false);
}
