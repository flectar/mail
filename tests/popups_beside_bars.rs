//! What opens over a page stays clear of a phone's own bars, which take the
//! presses there. All of a date picker shows on a phone held sideways too.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::{LogicalPoint, LogicalRect, LogicalSize};
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{LogicalPosition, ModelRc, SharedString, VecModel};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// A small Android phone, and what its own bars leave of the screen.
#[derive(Clone, Copy, Debug)]
struct Phone {
    width: f32,
    height: f32,
    room: [f32; 4],
}

/// Three buttons are at the screen's end, or beside the page when the phone
/// is turned. The line for gestures is always at the end.
const PHONES: [Phone; 3] = [
    Phone {
        width: 360.0,
        height: 640.0,
        room: [0.0, 24.0, 360.0, 592.0],
    },
    Phone {
        width: 640.0,
        height: 360.0,
        room: [0.0, 24.0, 592.0, 360.0],
    },
    Phone {
        width: 640.0,
        height: 360.0,
        room: [0.0, 24.0, 640.0, 336.0],
    },
];

struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    phone: Cell<Phone>,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        Self {
            window,
            phone: Cell::new(PHONES[0]),
        }
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            let size = self.window.size();
            let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, size.width as usize);
            });
        }
    }

    fn click(&self, at: LogicalPoint) {
        let position = LogicalPosition::new(at.x, at.y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.window.dispatch_event(event);
        }
        self.settle();
    }

    /// Where the open popup is.
    fn popup(&self) -> LogicalRect {
        let inner = WindowInner::from_pub(&self.window);
        let popups = inner.active_popups();
        let popup = popups.last().expect("nothing is open");
        let PopupWindowLocation::ChildWindow(origin) = popup.location else {
            panic!("it is a window of its own");
        };
        let size = ItemRc::new_root(popup.component.clone()).geometry().size;
        LogicalRect::new(origin, size)
    }

    /// Where the element with this accessible label is, on the page or in what
    /// is open over it.
    fn place_of(&self, label: &str) -> LogicalRect {
        let inner = WindowInner::from_pub(&self.window);
        let mut roots = vec![ItemRc::new_root(inner.component())];
        roots.extend(
            inner
                .active_popups()
                .iter()
                .map(|popup| ItemRc::new_root(popup.component.clone())),
        );
        let shown = |item: &ItemRc| {
            let name = item.accessible_string_property(AccessibleStringProperty::Label);
            if item.is_visible() && name.as_deref() == Some(label) {
                let geometry = item.geometry();
                let origin = item.map_to_native_window(geometry.origin);
                ControlFlow::Break(LogicalRect::new(origin, geometry.size))
            } else {
                ControlFlow::Continue(())
            }
        };
        roots
            .iter()
            .rev()
            .find_map(|root| root.visit_descendants(shown))
            .unwrap_or_else(|| panic!("nothing shown is called {label:?}"))
    }

    #[track_caller]
    fn assert_clear(&self, place: LogicalRect, what: &str) {
        let phone = self.phone.get();
        let [left, top, right, bottom] = phone.room;
        let room = LogicalRect::new(
            LogicalPoint::new(left, top),
            LogicalSize::new(right - left, bottom - top),
        );
        assert!(
            place.height() > 20.0 && room.contains_rect(&place),
            "{what} is at {place:?}, and the bars of {phone:?} leave {room:?}"
        );
    }
}

fn entries(count: usize) -> ModelRc<SharedString> {
    let titles = (0..count).map(|index| format!("Entry {index}").into());
    ModelRc::new(VecModel::from(titles.collect::<Vec<_>>()))
}

macro_rules! looks {
    ($($look:ident: $folder:tt),*) => {$(
        mod $look {
            use super::*;
            use slint::ComponentHandle;

            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                export { DateGridDay, DateTimeFields, Page, PopupMenuSpace } from "popups_beside_bars.slint";
            }

            fn page() -> (Screen, Page) {
                let screen = Screen::new();
                let ui = Page::new().unwrap();
                ui.global::<PopupMenuSpace>().set_touch(true);
                let fields = ui.global::<DateTimeFields>();
                fields.on_time_choices(|_, _| entries(48));
                fields.on_month_days(|_, _, _, _, _, _| {
                    let day = |index| DateGridDay {
                        day: format!("{index}").into(),
                        label: format!("Day {index}").into(),
                        ..Default::default()
                    };
                    ModelRc::new(VecModel::from((0..42).map(day).collect::<Vec<_>>()))
                });
                ui.show().unwrap();
                (screen, ui)
            }

            fn turn(screen: &Screen, ui: &Page, phone: Phone) {
                let Phone { width, height, room: [left, top, right, bottom] } = phone;
                let space = ui.global::<PopupMenuSpace>();
                space.set_window_width(width);
                space.set_window_height(height);
                space.set_covered_left(left);
                space.set_covered_top(top);
                space.set_covered_right(width - right);
                space.set_covered_bottom(height - bottom);
                ui.window().set_size(slint::PhysicalSize::new(width as u32, height as u32));
                screen.phone.set(phone);
                screen.settle();
            }

            #[test]
            fn a_menu_stays_clear_of_the_bars() {
                let (screen, ui) = page();
                for phone in PHONES {
                    turn(&screen, &ui, phone);
                    let [left, top, right, bottom] = phone.room;
                    for count in [3, 9, 40] {
                        ui.set_entries(entries(count));
                        for (x, y) in [(left, top), (right - 44.0, (top + bottom) / 2.0), (left, bottom - 44.0)] {
                            ui.invoke_open_below(x, y);
                            screen.settle();
                            screen.assert_clear(screen.popup(), &format!("a menu of {count} at {x}, {y}"));
                            ui.invoke_close_menu();
                            ui.invoke_open_at(x + 40.0, y + 40.0);
                            screen.settle();
                            screen.assert_clear(screen.popup(), &format!("a menu of {count} at a point there"));
                            ui.invoke_close_menu();
                        }
                    }

                    // One that has no room below its button for the bar alone goes above it.
                    ui.set_entries(entries(2));
                    let height = {
                        ui.invoke_open_below(left, top);
                        screen.settle();
                        screen.popup().height()
                    };
                    ui.invoke_close_menu();
                    let button = bottom - height - 44.0;
                    ui.invoke_open_below(left, button);
                    screen.settle();
                    assert!(screen.popup().max_y() <= button, "{phone:?}");
                    // Its last entry can be tapped.
                    screen.click(screen.place_of("Entry 1").center());
                    assert_eq!(ui.get_chosen(), "Entry 1");
                    ui.set_chosen("".into());
                }
                ui.hide().unwrap();
            }

            #[test]
            fn a_fields_list_stays_clear_of_the_bars() {
                let (screen, ui) = page();
                for phone in PHONES {
                    turn(&screen, &ui, phone);
                    ui.set_entries(entries(20));
                    let [_, top, _, bottom] = phone.room;
                    for y in [top, (top + bottom) / 2.0, bottom - 48.0] {
                        ui.set_field_y(y);
                        for field in ["Repeats", "Choose a time"] {
                            screen.settle();
                            screen.click(screen.place_of(field).center());
                            screen.assert_clear(screen.popup(), &format!("the list of {field:?} at {y}"));
                            screen.click(LogicalPoint::new(2.0, 2.0));
                        }
                    }
                }
                ui.hide().unwrap();
            }

            #[test]
            fn all_of_a_date_picker_shows() {
                let (screen, ui) = page();
                for phone in PHONES {
                    turn(&screen, &ui, phone);
                    ui.set_field_y(100.0);
                    screen.settle();
                    screen.click(screen.place_of("Choose a date").center());
                    let shown = ["Previous month", "Next month", "Today", "Day 0", "Day 41"];
                    for part in shown {
                        screen.assert_clear(screen.place_of(part), part);
                    }
                    let [day, below, today] = ["Day 0", "Day 7", "Today"].map(|part| screen.place_of(part));
                    assert_eq!(day.max_y(), below.min_y(), "the weeks follow one another");
                    assert!(day.height() >= 40.0, "a finger can choose a day in {phone:?}");
                    let beside = today.max_x() <= day.min_x();
                    assert_eq!(beside, phone.width > phone.height, "{phone:?}");
                    screen.click(LogicalPoint::new(2.0, 2.0));
                }
                ui.hide().unwrap();
            }
        }
    )*};
}

looks!(flectar: "ui/looks/flectar", material: "ui/looks/material");
