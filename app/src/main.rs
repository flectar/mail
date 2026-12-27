//! A window driven from stdin: a list with a row under the pointer and rectangles that come and
//! go at any place, to compare how a window's surfaces rest.
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};
use std::io::BufRead;
use std::rc::Rc;
use std::time::Duration;

slint::slint! {
    import { ListView } from "std-widgets.slint";

    export struct Patch { x: length, y: length, w: length, h: length, ground: color, label: string }

    export component Probe inherits Window {
        title: "probe-rest";
        preferred-width: 900px;
        preferred-height: 560px;
        background: #f4f4f4;
        in property <[string]> rows;
        in property <[Patch]> patches;
        in property <int> hovered: -1;
        in-out property <length> list-y: 0px;

        ListView {
            viewport-y <=> root.list-y;
            for row[index] in root.rows: Rectangle {
                height: 28px;
                background: index == root.hovered ? #c8defa : mod(index, 2) == 0 ? #ffffff : #eef2f7;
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
        for patch in root.patches: Rectangle {
            x: patch.x;
            y: patch.y;
            width: patch.w;
            height: patch.h;
            background: patch.ground;
            border-radius: 6px;
            Text { text: patch.label; color: #202124; font-size: 13px; }
        }
    }
}

fn say(message: &str) {
    eprintln!("PROBEAPP {message}");
}

fn command(probe: &Probe, patches: &VecModel<Patch>, line: &str) {
    let words: Vec<&str> = line.split_whitespace().collect();
    let number = |i: usize| {
        words
            .get(i)
            .and_then(|w| w.parse::<f32>().ok())
            .unwrap_or(0.0)
    };
    match words.first().copied() {
        Some("mark") => say(&format!("mark {}", words[1..].join(" "))),
        Some("hover") => probe.set_hovered(number(1) as i32),
        Some("jump") => probe.set_list_y(-number(1)),
        Some("patch") => {
            let color = number(6) as u32;
            let patch = Patch {
                x: number(2),
                y: number(3),
                w: number(4),
                h: number(5),
                ground: slint::Color::from_argb_encoded(0xff00_0000 | color),
                label: format!("{color:06x}").into(),
            };
            let index = number(1) as usize;
            if index < patches.row_count() {
                patches.set_row_data(index, patch);
            } else {
                patches.push(patch);
            }
        }
        Some("rest") => {
            let again = probe.window().release_spare_frames();
            say(&format!("rested again={again}"));
        }
        Some("full") => {
            // A size change makes every presenter draw the whole window again.
            let size = probe.window().size();
            probe
                .window()
                .set_size(slint::PhysicalSize::new(size.width - 4, size.height));
            let weak = probe.as_weak();
            Timer::single_shot(Duration::from_millis(500), move || {
                if let Some(probe) = weak.upgrade() {
                    probe.window().set_size(size);
                }
            });
        }
        Some("pos") => probe
            .window()
            .set_position(slint::LogicalPosition::new(number(1), number(2))),
        Some("size") => probe
            .window()
            .set_size(slint::LogicalSize::new(number(1), number(2))),
        Some("hide") => probe.hide().unwrap(),
        Some("show") => probe.show().unwrap(),
        Some("minimize") => probe.window().set_minimized(true),
        Some("restore") => probe.window().set_minimized(false),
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
}

fn main() {
    let probe = Probe::new().unwrap();
    let rows: Vec<SharedString> = (0..3000)
        .map(|i| {
            format!(
                "Row {i:04}   The quick brown fox jumps over the lazy dog   {}",
                i * 7919 % 10007
            )
            .into()
        })
        .collect();
    probe.set_rows(ModelRc::new(VecModel::from(rows)));
    let patches = Rc::new(VecModel::<Patch>::default());
    probe.set_patches(ModelRc::from(patches.clone()));

    // The model stays on this thread, and lines reach it through a channel.
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    let weak = probe.as_weak();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
            if weak
                .upgrade_in_event_loop(|_| RUN.with_borrow(|run| run.as_ref().unwrap()()))
                .is_err()
            {
                break;
            }
        }
    });
    let weak = probe.as_weak();
    RUN.set(Some(Box::new(move || {
        let Some(probe) = weak.upgrade() else { return };
        for line in receiver.try_iter() {
            command(&probe, &patches, &line);
        }
    })));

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
}

thread_local! {
    static RUN: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}
