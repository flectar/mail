//! Trial only: plays events, lists where everything is and times frames before a snapshot.
use i_slint_core::accessibility::AccessibleStringProperty as Property;
use i_slint_core::api::{LogicalPosition, Window};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{ClippedImage, ComplexText, ImageItem, PointerEventButton, SimpleText, StyledTextItem, TextInput};
use i_slint_core::lengths::{LogicalPoint, LogicalRect, LogicalVector};
use i_slint_core::platform::WindowEvent;
use i_slint_core::renderer::RendererSealed;
use i_slint_core::window::{PopupWindowLocation, WindowInner};
use core::ops::ControlFlow;
use std::io::Write;
use std::string::{String, ToString};
use std::time::{Duration, Instant};
use std::vec::Vec;
use std::{env, eprintln, format, writeln};

fn settle(ms: u64) {
    let start = Instant::now();
    loop {
        i_slint_core::platform::update_timers_and_animations();
        if start.elapsed() >= Duration::from_millis(ms) {
            return;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

/// Every item of the window and its popups, back to front, with where the tree it's in starts.
fn each(window: &Window, mut visit: impl FnMut(&ItemRc, LogicalVector, usize)) {
    let inner = WindowInner::from_pub(window);
    let mut roots = std::vec![(ItemRc::new_root(inner.component()), LogicalVector::default())];
    for popup in inner.active_popups().iter() {
        if let PopupWindowLocation::ChildWindow(at) = &popup.location {
            roots.push((ItemRc::new_root(popup.component.clone()), at.to_vector()));
        }
    }
    for (layer, (root, offset)) in roots.into_iter().enumerate() {
        root.visit_descendants(|item| {
            visit(item, offset, layer);
            ControlFlow::<()>::Continue(())
        });
    }
}

fn place(item: &ItemRc, offset: LogicalVector) -> LogicalRect {
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_window(geometry.origin) + offset, geometry.size)
}

fn labelled(window: &Window, label: &str) -> Option<LogicalPoint> {
    let mut found = None;
    each(window, |item, offset, _| {
        if [Property::Label, Property::Id]
            .into_iter()
            .any(|what| item.accessible_string_property(what).as_deref() == Some(label))
            && item.is_visible()
        {
            found = Some(place(item, offset).center());
        }
    });
    if found.is_none() {
        eprintln!("trial: nothing visible is called {label:?}");
    }
    found
}

fn play(window: &Window, events: &str) {
    let at = |p: LogicalPoint| LogicalPosition::new(p.x as f32, p.y as f32);
    let button = PointerEventButton::Left;
    let moved = |p| window.dispatch_event(WindowEvent::PointerMoved { position: at(p) });
    let down = |p| window.dispatch_event(WindowEvent::PointerPressed { position: at(p), button });
    let up = |p| window.dispatch_event(WindowEvent::PointerReleased { position: at(p), button });
    let right = |p| {
        let button = PointerEventButton::Right;
        moved(p);
        window.dispatch_event(WindowEvent::PointerPressed { position: at(p), button });
        window.dispatch_event(WindowEvent::PointerReleased { position: at(p), button });
    };
    for event in events.split(';').map(str::trim).filter(|event| !event.is_empty()) {
        let (name, rest) = event.split_once(' ').unwrap_or((event, ""));
        let numbers: Vec<f32> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        let point = || LogicalPoint::new(numbers[0] as _, numbers[1] as _);
        match name {
            "wait" => settle(numbers[0] as u64),
            "move" => moved(point()),
            "down" => down(point()),
            "up" => up(point()),
            "click" => {
                moved(point());
                down(point());
                up(point());
            }
            "right-click" => right(point()),
            "right-click-on" => {
                if let Some(p) = labelled(window, rest) {
                    right(p);
                }
            }
            "wheel" => window.dispatch_event(WindowEvent::PointerScrolled {
                position: at(point()),
                delta_x: numbers[2],
                delta_y: numbers[3],
            }),
            "click-on" => {
                if let Some(p) = labelled(window, rest) {
                    moved(p);
                    down(p);
                    up(p);
                }
            }
            "point-at" => {
                if let Some(p) = labelled(window, rest) {
                    moved(p);
                }
            }
            "drag" => {
                // drag DX LABEL
                let (dx, label) = rest.split_once(' ').unwrap();
                let dx: f32 = dx.parse().unwrap();
                if let Some(p) = labelled(window, label) {
                    moved(p);
                    down(p);
                    for step in 1..=10 {
                        moved(p + LogicalVector::new((dx * step as f32 / 10.) as _, 0 as _));
                        settle(8);
                    }
                    up(p + LogicalVector::new(dx as _, 0 as _));
                }
            }
            "key" => {
                use i_slint_core::input::key_codes::Key;
                let text: i_slint_core::SharedString = match rest {
                    "left" => Key::LeftArrow.into(),
                    "right" => Key::RightArrow.into(),
                    "up" => Key::UpArrow.into(),
                    "down" => Key::DownArrow.into(),
                    "tab" => Key::Tab.into(),
                    "return" => Key::Return.into(),
                    "escape" => Key::Escape.into(),
                    "home" => Key::Home.into(),
                    "end" => Key::End.into(),
                    text => text.into(),
                };
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
            }
            _ => eprintln!("trial: what is {event:?}"),
        }
        settle(20);
    }
    settle(400);
}

fn list(window: &Window, path: &str) {
    let mut out = String::new();
    each(window, |item, offset, layer| {
        let text = |text: i_slint_core::SharedString| format!("{text:?}");
        let (kind, words) = if let Some(it) = item.downcast::<SimpleText>() {
            ("text", text(it.as_pin_ref().text()))
        } else if let Some(it) = item.downcast::<ComplexText>() {
            ("text", text(it.as_pin_ref().text()))
        } else if item.downcast::<StyledTextItem>().is_some() {
            ("styled", String::new())
        } else if let Some(it) = item.downcast::<TextInput>() {
            ("input", text(it.as_pin_ref().text()))
        } else if item.downcast::<ImageItem>().is_some() || item.downcast::<ClippedImage>().is_some() {
            ("image", String::new())
        } else {
            ("other", String::new())
        };
        let label = item.accessible_string_property(Property::Label).unwrap_or_default();
        let id = item.accessible_string_property(Property::Id).unwrap_or_default();
        let r = place(item, offset);
        let shown = item.is_visible();
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "{layer}\t{kind}\t{words}\t{:?}\t{:?}\t{}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\n",
                label.as_str(), id.as_str(), shown as u8, r.origin.x, r.origin.y, r.size.width, r.size.height
            ),
        );
    });
    let mut file = std::fs::File::create(path).unwrap();
    let _ = writeln!(file, "layer\tkind\twords\tlabel\tid\tshown\tx\ty\tw\th");
    let _ = file.write_all(out.as_bytes());
}

fn time(name: &str, rounds: usize, mut each: impl FnMut(usize)) {
    let mut took: Vec<f64> = (0..rounds)
        .map(|round| {
            let start = Instant::now();
            each(round);
            start.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    took.sort_by(f64::total_cmp);
    eprintln!(
        "trial: {name}\tmedian {:.1} us\tbest {:.1} us\tp90 {:.1} us",
        took[rounds / 2],
        took[0],
        took[rounds * 9 / 10]
    );
}

fn bench(renderer: &super::SoftwareRenderer, window: &Window, rounds: usize) {
    use super::RepaintBufferType::{NewBuffer, ReusedBuffer};
    let size = window.size();
    let stride = size.width as usize;
    let mut buffer = std::vec![super::PremultipliedRgbaColor::default(); stride * size.height as usize];
    let mut items = 0;
    let mut shown = 0;
    each(window, |item, _, _| {
        items += 1;
        shown += item.is_visible() as usize;
    });
    eprintln!("trial: items\t{items}\tshown {shown}");
    renderer.set_repaint_buffer_type(NewBuffer);
    for _ in 0..5 {
        renderer.render(&mut buffer, stride);
    }
    time("whole window painted", rounds, |_| {
        renderer.render(&mut buffer, stride);
    });
    renderer.set_repaint_buffer_type(ReusedBuffer);
    for _ in 0..3 {
        renderer.render(&mut buffer, stride);
    }
    time("nothing changed", rounds, |_| {
        renderer.render(&mut buffer, stride);
    });
    let row = LogicalRect::new(LogicalPoint::new(300 as _, 300 as _), euclid::size2(300 as _, 60 as _));
    time("one row painted", rounds, |_| {
        RendererSealed::mark_dirty_region(renderer, row.into());
        renderer.render(&mut buffer, stride);
    });
    let (w, h) = (size.width as f32, size.height as f32);
    let scale = window.scale_factor();
    time("pointer moved", rounds, |round| {
        let t = (round * 37 % 101) as f32 / 101.;
        let u = (round * 53 % 97) as f32 / 97.;
        window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(w * t / scale, h * u / scale),
        });
    });
    let mut sum = 0.;
    time("every place read once", rounds.min(200), |_| {
        each(window, |item, _, _| sum += item.geometry().origin.x as f64);
    });
    eprintln!("trial: sum {}", sum.to_string());
}

pub(crate) fn run(renderer: &super::SoftwareRenderer, window: &Window) {
    settle(50);
    if let Ok(events) = env::var("SLINT_TRIAL_EVENTS") {
        play(window, &events);
    }
    if let Ok(path) = env::var("SLINT_TRIAL_PLACES") {
        list(window, &path);
    }
    if let Some(rounds) = env::var("SLINT_TRIAL_BENCH").ok().and_then(|n| n.parse().ok()) {
        bench(renderer, window, rounds);
    }
}
