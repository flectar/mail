//! Throwaway: drives the window by itself, for comparing buffers on compositors without test input.
use slint::{ComponentHandle, LogicalPosition, LogicalSize, platform::{PointerEventButton, WindowEvent}};
use std::{path::{Path, PathBuf}, rc::Rc, cell::RefCell, time::Duration};

struct Drive { app: slint::Weak<crate::AppWindow>, dir: PathBuf, steps: u32, at: u32, seed: u64, wide: f32, high: f32, small: bool }

pub(crate) fn start(app: &crate::AppWindow) {
    let Ok(dir) = std::env::var("TRY_DRIVE") else { return };
    let number = |name: &str, or: f32| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let drive = Rc::new(RefCell::new(Drive { app: app.as_weak(), dir: dir.into(), steps: number("TRY_STEPS", 300.0) as u32, at: 0, seed: 0x9e37_79b9_7f4a_7c15, wide: number("TRY_W", 1320.0), high: number("TRY_H", 800.0), small: false }));
    slint::Timer::single_shot(Duration::from_secs(7), move || { size(&drive, 1.0); after(1500, move || step(drive)); });
}
fn after(ms: u64, f: impl FnOnce() + 'static) { slint::Timer::single_shot(Duration::from_millis(ms), f); }
fn size(drive: &Rc<RefCell<Drive>>, part: f32) {
    let d = drive.borrow(); let (w, h) = (d.wide * part, d.high * part);
    if let Some(app) = d.app.upgrade() { drop(d); app.window().set_size(LogicalSize::new(w.round(), h.round())); }
}
fn step(drive: Rc<RefCell<Drive>>) {
    let mut d = drive.borrow_mut();
    let Some(app) = d.app.upgrade() else { return };
    if d.at == d.steps { drop(d); return end(drive); }
    d.at += 1;
    let mut below = |n: u64| { d.seed ^= d.seed << 13; d.seed ^= d.seed >> 7; d.seed ^= d.seed << 17; d.seed % n };
    let (kind, a, b) = (below(20), below(1000) as f32 / 1000.0, below(1000) as f32 / 1000.0);
    let up = below(2) == 0;
    let (w, h, at) = (d.wide, d.high, d.at);
    let message = LogicalPosition::new(740.0 + a * (w * 0.8 - 740.0), 360.0 + b * (h * 0.8 - 360.0));
    let row = LogicalPosition::new(480.0, 160.0 + 96.0 * (b * 5.0).floor());
    let window = app.window();
    let moved = |position| window.dispatch_event(WindowEvent::PointerMoved { position });
    let by = if up { 90.0 } else { -90.0 };
    let mut wait = 150;
    let mut resize = None;
    let name = match kind {
        0..=3 => { moved(row); "hover-list" }
        4..=6 => { moved(message); "hover-message" }
        7..=12 => { moved(message); window.dispatch_event(WindowEvent::PointerScrolled { position: message, delta_x: 0.0, delta_y: by }); wait = 350; "wheel-message" }
        13 | 14 => { moved(row); window.dispatch_event(WindowEvent::PointerScrolled { position: row, delta_x: 0.0, delta_y: by }); wait = 350; "wheel-list" }
        15..=17 => { moved(row); for event in [WindowEvent::PointerPressed { position: row, button: PointerEventButton::Left }, WindowEvent::PointerReleased { position: row, button: PointerEventButton::Left }] { window.dispatch_event(event); } wait = 450; "click" }
        _ => { d.small = !d.small; resize = Some(if d.small { 0.86 } else { 1.0 }); wait = 400; "resize" }
    };
    drop(d);
    eprintln!("TRY-STEP {at} {name}");
    if let Some(part) = resize { size(&drive, part); }
    crate::memory::release_free_heap_when_idle();
    if at % 40 == 0 { wait = 4500; }
    after(wait, move || step(drive));
}
fn full(dir: &Path, on: bool) { let f = dir.join("full"); let _ = if on { std::fs::write(f, "") } else { std::fs::remove_file(f) }; }
/// Prints `what` and goes on once the file `what` is there.
fn told(drive: Rc<RefCell<Drive>>, what: &'static str, then: impl FnOnce(Rc<RefCell<Drive>>) + 'static) {
    eprintln!("TRY-AT {what}");
    fn wait(file: PathBuf, then: Box<dyn FnOnce()>) { if file.exists() { then() } else { after(200, move || wait(file, then)) } }
    let file = drive.borrow().dir.join(what);
    wait(file, Box::new(move || then(drive)));
}
fn end(drive: Rc<RefCell<Drive>>) {
    size(&drive, 1.0);
    let Some(app) = drive.borrow().app.upgrade() else { return };
    app.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(3.0, 3.0) });
    crate::memory::release_free_heap_when_idle();
    after(7000, move || told(drive, "mixed", move |drive| {
        full(&drive.borrow().dir, true);
        app.window().request_redraw();
        after(1500, move || { full(&drive.borrow().dir, false); after(6000, move || told(drive, "whole", |drive| {
            size(&drive, 2.6);
            crate::memory::release_free_heap_when_idle();
            after(2000, move || { size(&drive, 1.0); after(700, move || told(drive, "shrunk", |drive| after(7000, move || told(drive, "shrunk-rest", |_| {})))) });
        })) });
    }));
}
