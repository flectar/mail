//! A window that the #814 probe drives from stdin: colour swatches, a small animation and
//! a long list to scroll, with commands to minimize, restore, hide and force a full repaint.
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::io::BufRead;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

slint::slint! {
    import { ListView } from "std-widgets.slint";

    export component Probe inherits Window {
        title: "probe814";
        preferred-width: 1320px;
        preferred-height: 800px;
        background: #f4f4f4;
        in property <[string]> rows;
        in property <length> spin-x: 0px;
        in-out property <length> list-y: 0px;

        VerticalLayout {
            padding: 0px;
            spacing: 0px;
            HorizontalLayout {
                height: 64px;
                spacing: 0px;
                alignment: start;
                for swatch in [#ff0000, #00ff00, #0000ff, #808080, #3478f6, #f5a623, #ffffff, #000000]: Rectangle {
                    width: 64px;
                    background: swatch;
                }
                Rectangle {
                    width: 160px;
                    background: #f4f4f4;
                    Rectangle {
                        x: root.spin-x;
                        y: 22px;
                        width: 20px;
                        height: 20px;
                        background: #3478f6;
                    }
                }
            }
            ListView {
                viewport-y <=> root.list-y;
                for row[index] in root.rows: Rectangle {
                    height: 28px;
                    background: mod(index, 2) == 0 ? #ffffff : #eef2f7;
                    Text {
                        x: 12px;
                        width: parent.width - 24px;
                        height: parent.height;
                        text: row;
                        color: #202124;
                        font-size: 14px;
                        vertical-alignment: center;
                    }
                }
            }
        }
    }
}

thread_local! {
    static SCROLL: RefCell<Option<Timer>> = const { RefCell::new(None) };
    static SPIN: RefCell<Option<Timer>> = const { RefCell::new(None) };
}

fn now() -> String {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{}.{:06}", ts.as_secs(), ts.subsec_micros())
}

fn say(message: &str) {
    eprintln!("PROBEAPP ts={} {message}", now());
}

fn command(probe: &Probe, line: &str) {
    let words: Vec<&str> = line.split_whitespace().collect();
    let number = |i: usize| words.get(i).and_then(|w| w.parse::<f32>().ok()).unwrap_or(0.0);
    match words.first().copied() {
        Some("mark") => say(&format!("mark {}", words[1..].join(" "))),
        Some("scroll") => {
            // scroll TARGET MS: moves the list to TARGET pixels from the top in MS milliseconds.
            let target = -number(1);
            let duration = Duration::from_millis(number(2) as u64);
            let from = probe.get_list_y();
            let started = Instant::now();
            let weak = probe.as_weak();
            let timer = Timer::default();
            timer.start(TimerMode::Repeated, Duration::from_millis(4), move || {
                let Some(probe) = weak.upgrade() else { return };
                let t = (started.elapsed().as_secs_f32() / duration.as_secs_f32().max(0.001)).min(1.0);
                probe.set_list_y(from + (target - from) * t);
                if t >= 1.0 {
                    say("scroll-done");
                    SCROLL.with(|s| s.borrow_mut().take());
                }
            });
            SCROLL.with(|s| *s.borrow_mut() = Some(timer));
        }
        Some("spin") if words.get(1) == Some(&"on") => {
            let started = Instant::now();
            let weak = probe.as_weak();
            let timer = Timer::default();
            timer.start(TimerMode::Repeated, Duration::from_millis(8), move || {
                if let Some(probe) = weak.upgrade() {
                    let step = (started.elapsed().as_millis() / 16) as f32;
                    probe.set_spin_x((step * 3.0) % 140.0);
                }
            });
            SPIN.with(|s| *s.borrow_mut() = Some(timer));
        }
        Some("spin") => SPIN.with(|s| drop(s.borrow_mut().take())),
        Some("full") => {
            // A size change makes both presenters draw the whole window again.
            let size = probe.window().size();
            probe.window().set_size(slint::PhysicalSize::new(size.width + 2, size.height));
            let weak = probe.as_weak();
            Timer::single_shot(Duration::from_millis(400), move || {
                if let Some(probe) = weak.upgrade() {
                    probe.window().set_size(size);
                    say("full-done");
                }
            });
        }
        Some("pos") => probe
            .window()
            .set_position(slint::LogicalPosition::new(number(1), number(2))),
        Some("minimize") => probe.window().set_minimized(true),
        Some("restore") => probe.window().set_minimized(false),
        Some("hide") => probe.hide().unwrap(),
        Some("show") => probe.show().unwrap(),
        Some("info") => {
            let window = probe.window();
            say(&format!(
                "info size={}x{} scale={} position={},{}",
                window.size().width,
                window.size().height,
                window.scale_factor(),
                window.position().x,
                window.position().y
            ));
        }
        Some("quit") => slint::quit_event_loop().unwrap(),
        _ => say(&format!("unknown {line}")),
    }
    say(&format!("did {line}"));
}

fn main() {
    let probe = Probe::new().unwrap();
    let rows: Vec<SharedString> = (0..3000)
        .map(|i| {
            format!("Row {i:04}   The quick brown fox jumps over the lazy dog   {}", i * 7919 % 10007)
                .into()
        })
        .collect();
    probe.set_rows(ModelRc::new(VecModel::from(rows)));

    let weak = probe.as_weak();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let weak = weak.clone();
            let sent = slint::invoke_from_event_loop(move || {
                if let Some(probe) = weak.upgrade() {
                    command(&probe, &line);
                }
            });
            if sent.is_err() {
                break;
            }
        }
    });

    // PROBE_SIZE=WxH in logical pixels, for displays the default size doesn't fit.
    let size = std::env::var("PROBE_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    });
    if let Some((w, h)) = size {
        probe.window().set_size(slint::LogicalSize::new(w, h));
    }
    probe.show().unwrap();
    say(&format!("ready pid={}", std::process::id()));
    slint::run_event_loop_until_quit().unwrap();
    say("exit");
}
