//! The software renderer draws a frame into the buffer that shows the last
//! one, or into another that shows the one before it, whichever the
//! compositor is done with. Every frame has to come out as if the whole
//! window were drawn again.
#[path = "../crates/i-slint-backend-winit/renderer/sw/kept_picture.rs"]
mod kept_picture;
#[cfg(linux_desktop)]
#[path = "../crates/softbuffer/src/backends/wayland/pages.rs"]
mod pages;

use i_slint_core::{
    lengths::{LogicalRect, logical_size_from_api},
    renderer::RendererSealed,
};
use kept_picture::KeptPicture;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{Color, ComponentHandle, Rgb8Pixel};
use std::{cell::RefCell, rc::Rc};

const WIDTH: u32 = 200;
const HEIGHT: u32 = 120;
const BLACK: Rgb8Pixel = Rgb8Pixel::new(0, 0, 0);

slint::slint! {
    #[edition = "1.19"]
    export component Moving inherits Window {
        in property <length> across;
        in property <length> down;
        in property <color> tint;
        in property <bool> shown;
        background: white;

        Rectangle {
            x: root.across;
            y: 4px;
            width: 21px;
            height: 13px;
            background: root.tint;
        }
        Rectangle {
            x: 110px;
            y: root.down;
            width: 30px;
            height: 17px;
            border-radius: 5px;
            background: blue;
            opacity: 0.4;
        }
        if root.shown: Rectangle {
            x: 40px;
            y: 50px;
            width: 90px;
            height: 24px;
            background: green;
        }
    }
}

thread_local! {
    static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(Vec::new()) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
        Ok(window)
    }
}

/// Numbers that look random and are the same in every run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % end
    }
}

struct Buffer {
    pixels: Vec<Rgb8Pixel>,
    age: u8,
}

/// The two buffers of a window, chosen from as the patched softbuffer does.
struct Surface {
    front: Buffer,
    back: Buffer,
}

impl Surface {
    /// Draws a frame. Returns the age of the buffer it went into.
    fn draw(&mut self, window: &MinimalSoftwareWindow, front_is_back: bool) -> u8 {
        if !front_is_back && !matches!(self.back.age, 1 | 2) && self.front.age == 1 {
            self.back.pixels.copy_from_slice(&self.front.pixels);
            self.back.age = 1;
        }
        let buffer = if front_is_back {
            &mut self.front
        } else {
            &mut self.back
        };
        let age = buffer.age;
        let mut changed = false;
        window.draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(match age {
                1 => RepaintBufferType::ReusedBuffer,
                2 => RepaintBufferType::SwappedBuffers,
                _ => RepaintBufferType::NewBuffer,
            });
            let region = renderer.render(&mut buffer.pixels, WIDTH as usize);
            changed = region.iter().next().is_some();
        });
        if changed {
            if !front_is_back {
                std::mem::swap(&mut self.front, &mut self.back);
            }
            self.front.age = 1;
            if self.back.age != 0 {
                self.back.age = self.back.age.saturating_add(1);
            }
        }
        age
    }
}

#[test]
fn frames_in_either_buffer_show_the_same() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let drawn = Moving::new().unwrap();
    let whole = Moving::new().unwrap();
    drawn.show().unwrap();
    whole.show().unwrap();
    let windows = WINDOWS.take();
    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let mut ages = [0; 3];

    for scale_factor in [1.0, 1.25, 2.0] {
        for window in &windows {
            window
                .window()
                .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        }
        let new = || Buffer {
            pixels: vec![BLACK; (WIDTH * HEIGHT) as usize],
            age: 0,
        };
        let mut surface = Surface {
            front: new(),
            back: new(),
        };
        for frame in 0..600 {
            let change = numbers.below(6);
            let value = numbers.below(97) as f32;
            let shown = numbers.below(2) == 0;
            for ui in [&drawn, &whole] {
                match change {
                    0 => ui.set_across(value),
                    1 => ui.set_down(value),
                    2 => ui.set_tint(Color::from_rgb_u8(value as u8 * 2, 90, 10)),
                    3 => ui.set_shown(shown),
                    4 => {
                        ui.set_across(value / 2.0);
                        ui.set_down(value);
                    }
                    // A frame in which nothing changes.
                    _ => {}
                }
                ui.window().request_redraw();
            }
            // After a rest, the pages of the buffer that isn't shown are gone.
            if numbers.below(12) == 0 {
                surface.back.pixels.fill(BLACK);
                surface.back.age = 0;
            }
            let age = surface.draw(&windows[0], numbers.below(2) == 0);
            ages[usize::from(age).min(2)] += 1;

            let mut expected = vec![BLACK; (WIDTH * HEIGHT) as usize];
            windows[1].draw_if_needed(|renderer| {
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.render(&mut expected, WIDTH as usize);
            });
            assert!(
                surface.front.pixels == expected,
                "frame {frame} at a scale of {scale_factor}, into a buffer of age {age}"
            );
        }
    }
    assert!(ages[1] > 200 && ages[2] > 200, "both kinds came: {ages:?}");
}

/// One of a window's pictures. Its rows are longer than the window, by another
/// length in each.
struct Picture {
    pixels: Vec<Rgb8Pixel>,
    stride: usize,
    /// What changed on screen since it was drawn, each as x, y, width and height.
    lacks: Vec<[usize; 4]>,
}

impl Picture {
    fn rows(&self) -> Vec<Rgb8Pixel> {
        let rows = self.pixels.chunks(self.stride);
        rows.flat_map(|row| &row[..WIDTH as usize])
            .copied()
            .collect()
    }
}

/// With two pictures it is a window on Wayland whose compositor keeps the one
/// it shows, and with three one on a Mac.
#[test]
fn a_frame_takes_over_what_its_buffer_lacks() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    // The first goes into the pictures, the second into one buffer, and the
    // third is drawn whole each time.
    let uis = [(); 3].map(|()| Moving::new().unwrap());
    for ui in &uis {
        ui.show().unwrap();
    }
    let windows = WINDOWS.take();
    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let (mut larger, mut unchanged) = (0, 0);

    for (scale_factor, count) in [1.0, 1.25, 2.0]
        .into_iter()
        .flat_map(|scale_factor| [(scale_factor, 2), (scale_factor, 3)])
    {
        for window in &windows {
            window
                .window()
                .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        }
        let draw = |window: &MinimalSoftwareWindow, kind, pixels: &mut [Rgb8Pixel]| {
            let mut drawn = Vec::new();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.set_repaint_buffer_type(kind);
                drawn = rectangles(renderer.render(pixels, WIDTH as usize));
            });
            drawn
        };
        let all = (WIDTH * HEIGHT) as usize;
        let mut one = vec![BLACK; all];
        draw(&windows[1], RepaintBufferType::NewBuffer, &mut one);
        draw(&windows[1], RepaintBufferType::ReusedBuffer, &mut one);
        let mut first = vec![BLACK; all];
        draw(&windows[0], RepaintBufferType::NewBuffer, &mut first);
        draw(&windows[0], RepaintBufferType::ReusedBuffer, &mut first);
        let mut shown = Picture {
            pixels: first,
            stride: WIDTH as usize,
            lacks: Vec::new(),
        };
        let mut others: Vec<Picture> = (1..count)
            .map(|number| {
                let stride = WIDTH as usize + 7 * number;
                Picture {
                    pixels: vec![BLACK; stride * HEIGHT as usize],
                    stride,
                    lacks: vec![[0, 0, WIDTH as usize, HEIGHT as usize]],
                }
            })
            .collect();

        for frame in 0..600 {
            let change = numbers.below(6);
            let value = numbers.below(97) as f32;
            let visible = numbers.below(2) == 0;
            for ui in &uis {
                match change {
                    0 => ui.set_across(value),
                    1 => ui.set_down(value),
                    2 => ui.set_tint(Color::from_rgb_u8(value as u8 * 2, 90, 10)),
                    3 => ui.set_shown(visible),
                    4 => {
                        ui.set_across(value / 2.0);
                        ui.set_down(value);
                    }
                    // A frame in which nothing changes.
                    _ => {}
                }
            }
            let mut next = others.remove(numbers.below(others.len() as u64) as usize);
            let mut changed = Vec::new();
            windows[0].request_redraw();
            windows[0].draw_if_needed(|renderer| {
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                changed = rectangles(renderer.render_after(
                    (&shown.pixels, shown.stride),
                    &next.lacks,
                    &mut next.pixels,
                    next.stride,
                ));
            });

            let own = draw(&windows[1], RepaintBufferType::ReusedBuffer, &mut one);
            assert_eq!(changed, own, "only what this frame changes is presented");
            let mut expected = vec![BLACK; all];
            draw(&windows[2], RepaintBufferType::NewBuffer, &mut expected);
            assert!(
                next.rows() == expected,
                "frame {frame} at a scale of {scale_factor}, one of {count}"
            );

            let area = |parts: &[[usize; 4]]| parts.iter().map(|[_, _, w, h]| w * h).sum::<usize>();
            larger += usize::from(area(&next.lacks) > area(&changed));
            next.lacks.clear();
            if changed.is_empty() {
                unchanged += 1;
                others.push(next);
            } else {
                for other in others.iter_mut().chain([&mut shown]) {
                    other.lacks.extend_from_slice(&changed);
                }
                others.push(std::mem::replace(&mut shown, next));
            }
        }
    }
    assert!(
        larger > 500 && unchanged > 500,
        "all of it came: {larger} {unchanged}"
    );
}

fn rectangles(region: slint::platform::software_renderer::PhysicalRegion) -> Vec<[usize; 4]> {
    let parts = region.iter();
    parts
        .map(|(at, size)| [at.x, at.y, size.width as i32, size.height as i32])
        .map(|part| part.map(|value| value as usize))
        .collect()
}

/// A window on X11, with one buffer.
struct Shown {
    screen: Vec<Rgb8Pixel>,
    buffer: Buffer,
    kept: KeptPicture,
    /// What the last frame drew.
    drawn: usize,
}

impl Shown {
    fn new() -> Self {
        let picture = vec![BLACK; (WIDTH * HEIGHT) as usize];
        Self {
            screen: picture.clone(),
            buffer: Buffer {
                pixels: picture,
                age: 0,
            },
            kept: KeptPicture::new(),
            drawn: 0,
        }
    }

    /// The server forgets what the window shows, as when it is mapped,
    /// minimized or covered.
    fn cover(&mut self) {
        self.screen.fill(BLACK);
        self.kept.discard();
    }

    /// Nothing was drawn for a while.
    fn rest(&mut self) {
        self.buffer.pixels.fill(BLACK);
        self.kept.give_back();
    }

    /// Draws a frame as the winit backend does.
    fn draw(&mut self, window: &MinimalSoftwareWindow) {
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            let age = self.buffer.age;
            let draws_all = self.kept.draws_all(age);
            if draws_all {
                let size = window.window().size();
                let all = logical_size_from_api(size.to_logical(window.window().scale_factor()));
                renderer.mark_dirty_region(LogicalRect::from_size(all).into());
            }
            renderer.set_repaint_buffer_type(if age == 1 || draws_all {
                RepaintBufferType::ReusedBuffer
            } else {
                RepaintBufferType::NewBuffer
            });
            let region = renderer.render(&mut self.buffer.pixels, WIDTH as usize);
            let mut parts = region
                .iter()
                .map(|(at, size)| (at.x as u32, at.y as u32, size.width, size.height))
                .collect::<Vec<_>>();
            self.drawn = parts.iter().map(|(_, _, w, h)| (w * h) as usize).sum();
            let everything = (0, 0, WIDTH, HEIGHT);
            if self.kept.begins_unseen() {
                self.kept.drawn_unseen(parts.contains(&everything));
                self.buffer.age = 1;
                return;
            }
            if self.kept.drawn(parts.contains(&everything)) {
                parts = vec![everything];
            }
            for (x, y, width, height) in parts {
                for row in y..y + height {
                    let row = (row * WIDTH + x) as usize..(row * WIDTH + x + width) as usize;
                    self.screen[row.clone()].copy_from_slice(&self.buffer.pixels[row]);
                    self.buffer.age = 1;
                }
            }
        });
    }
}

#[test]
fn a_window_shown_again_has_every_pixel() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let drawn = Moving::new().unwrap();
    let whole = Moving::new().unwrap();
    drawn.show().unwrap();
    whole.show().unwrap();
    let windows = WINDOWS.take();
    let all = (WIDTH * HEIGHT) as usize;
    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let mut only_presented = 0;

    for scale_factor in [1.0, 1.25, 2.0] {
        for window in &windows {
            window
                .window()
                .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        }
        let expected = || {
            let mut expected = vec![BLACK; all];
            windows[1].request_redraw();
            windows[1].draw_if_needed(|renderer| {
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.render(&mut expected, WIDTH as usize);
            });
            expected
        };

        // The first picture is drawn before the window is mapped.
        let mut shown = Shown::new();
        shown.draw(&windows[0]);
        assert_eq!(shown.drawn, all);
        shown.cover();
        shown.draw(&windows[0]);
        assert_eq!(shown.drawn, 0, "the first picture is drawn once");
        assert!(shown.screen == expected());

        // On X11 the window manager has it meanwhile, so the picture is not
        // put into the window before that is done.
        let mut mapped = Shown::new();
        mapped.kept.draw_unseen();
        mapped.draw(&windows[0]);
        assert_eq!(mapped.drawn, all);
        assert!(mapped.screen.iter().all(|pixel| *pixel == BLACK));
        mapped.draw(&windows[0]);
        assert_eq!(mapped.drawn, 0);
        assert!(mapped.screen == expected());

        // A small change after a rest doesn't bring the whole picture back.
        shown.rest();
        for ui in [&drawn, &whole] {
            ui.set_across(ui.get_across() + 3.0);
        }
        shown.draw(&windows[0]);
        assert!((1..all).contains(&shown.drawn));
        assert!(shown.screen == expected());
        shown.cover();
        shown.draw(&windows[0]);
        assert!(shown.screen == expected());

        for frame in 0..600 {
            let value = numbers.below(97) as f32;
            let change = numbers.below(4);
            for ui in [&drawn, &whole] {
                match change {
                    0 => ui.set_across(value),
                    1 => ui.set_down(value),
                    2 => ui.set_shown(value > 48.0),
                    _ => {}
                }
            }
            // In any order before a frame, and more than one of them.
            let mut covered = false;
            for _ in 0..numbers.below(3) {
                match numbers.below(6) {
                    0 | 1 => {
                        shown.cover();
                        covered = true;
                    }
                    2 => shown.rest(),
                    // Another size and back, which makes a new buffer.
                    3 => {
                        shown.buffer.pixels.fill(BLACK);
                        shown.buffer.age = 0;
                    }
                    _ => {}
                }
            }
            shown.draw(&windows[0]);
            if covered && shown.drawn < all {
                only_presented += 1;
            }
            assert!(
                shown.screen == expected(),
                "frame {frame} at a scale of {scale_factor}"
            );
        }
    }
    assert!(only_presented > 100, "{only_presented} weren't drawn whole");
}

#[cfg(linux_desktop)]
#[test]
fn pages_go_and_come_back() {
    use rustix::{
        fs::{MemfdFlags, SeekFrom, memfd_create, seek},
        mm::{MapFlags, ProtFlags, mmap, munmap},
    };
    use std::{fs::File, os::unix::fs::MetadataExt as _};

    const SIZE: usize = 16 * 1024 * 1024;
    let make = || {
        let file = File::from(memfd_create("window", MemfdFlags::CLOEXEC).unwrap());
        file.set_len(SIZE as u64).unwrap();
        // SAFETY: a new mapping of a file that nothing else uses or shortens.
        let map = unsafe {
            let map = mmap(
                std::ptr::null_mut(),
                SIZE,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &file,
                0,
            )
            .unwrap();
            std::slice::from_raw_parts_mut(map.cast::<u8>(), SIZE)
        };
        (file, map)
    };
    let held = |file: &File| file.metadata().unwrap().blocks() * 512;
    // What the system did, for a failure on one that isn't at hand.
    let state = |file: &File| {
        let read = |path| std::fs::read_to_string(path).unwrap_or_default();
        let mut parts = Vec::new();
        let mut at = 0;
        while let Ok(data) = seek(file, SeekFrom::Data(at)) {
            at = seek(file, SeekFrom::Hole(data)).unwrap();
            parts.push(data..at);
        }
        format!(
            "{} bytes held, data at {parts:?}, Linux {} with shared memory in large pages: {}",
            held(file),
            read("/proc/sys/kernel/osrelease").trim(),
            read("/sys/kernel/mm/transparent_hugepage/shmem_enabled").trim(),
        )
    };
    let (front_file, front) = make();
    let (back_file, back) = make();
    for (at, byte) in front.iter_mut().enumerate() {
        *byte = (at * 31 + at / 4096) as u8 | 1;
    }

    // Small enough for one thread, and large enough for two. None of them
    // ends with a page.
    for length in [4, 1320 * 800 * 4, 12 * 1024 * 1024 + 4] {
        pages::copy(&mut back[..length], &front[..length]);
        assert!(back[..length] == front[..length], "{length} bytes");
        assert!(
            held(&back_file) < length as u64 + 8192,
            "no more than {length} bytes: {}",
            state(&back_file)
        );
        pages::release(&back_file, 0, SIZE);
        assert_eq!(
            held(&back_file),
            0,
            "all pages of {length} bytes went: {}",
            state(&back_file)
        );
        assert!(back.iter().all(|byte| *byte == 0), "and it reads as empty");
        // Reading an empty page of shared memory makes one.
        pages::release(&back_file, 0, SIZE);
    }

    // A picture that got smaller keeps all of itself.
    let picture = 1320 * 800 * 4;
    let shown = front[..picture].to_vec();
    pages::release(&front_file, picture, SIZE);
    assert!(
        held(&front_file) < picture as u64 + 4096,
        "the rest went: {}",
        state(&front_file)
    );
    assert!(front[..picture] == shown);
    assert!(front[picture..].iter().all(|byte| *byte == 0));
    assert_eq!(front_file.metadata().unwrap().len(), SIZE as u64);

    for map in [front, back] {
        // SAFETY: mapped above, with this size, and not used again.
        unsafe { munmap(map.as_mut_ptr().cast(), SIZE).unwrap() };
    }
}
