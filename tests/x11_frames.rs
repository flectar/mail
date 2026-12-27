//! Drawing on X11 keeps no memory with each frame, whatever happens to the
//! window between two of them, and a window that rested shows the same.
#![cfg(all(linux_desktop, glibc))]

use slint::winit_030::winit::raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WindowHandle, XcbDisplayHandle, XcbWindowHandle,
};
use std::{
    io::{BufRead as _, BufReader},
    num::NonZeroU32,
    process::{Child, Command, Stdio},
};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT,
    connection::Connection as _,
    protocol::xproto::{ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, WindowClass},
    wrapper::ConnectionExt as _,
};

/// The screen of `DISPLAY`, on a connection that softbuffer opens itself.
struct Screen;

impl HasDisplayHandle for Screen {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::Xcb(XcbDisplayHandle::new(None, 0));
        // SAFETY: it names no connection that could end.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

struct Window(NonZeroU32);

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Xcb(XcbWindowHandle::new(self.0));
        // SAFETY: the window stays until the test ends.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

/// Ends the X server with the test.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server() -> Option<(Server, String)> {
    let started = Command::new("Xvfb")
        .args(["-displayfd", "1", "-screen", "0", "640x480x24"])
        .args(["-nolisten", "tcp"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut server = match started {
        Ok(child) => Server(child),
        Err(error) => {
            assert!(std::env::var_os("CI").is_none(), "no Xvfb: {error}");
            eprintln!("skipped, as Xvfb isn't installed");
            return None;
        }
    };
    let mut number = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut number)
        .unwrap();
    Some((server, format!(":{}", number.trim())))
}

/// What the process has allocated, by Rust and by libxcb.
fn allocated() -> usize {
    // SAFETY: it only reads the allocator's own counts.
    let counts = unsafe { libc::mallinfo2() };
    counts.uordblks + counts.hblkhd
}

#[test]
fn frames_keep_no_memory() {
    let Some((_server, display)) = start_server() else {
        return;
    };
    // SAFETY: the only test of this program, and nothing else runs yet.
    unsafe { std::env::set_var("DISPLAY", &display) };
    let (x11, screen) = x11rb::connect(Some(&display)).unwrap();
    let id = x11.generate_id().unwrap();
    x11.create_window(
        COPY_DEPTH_FROM_PARENT,
        id,
        x11.setup().roots[screen].root,
        0,
        0,
        64,
        64,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )
    .unwrap();
    x11.sync().unwrap();

    let context = softbuffer::Context::new(Screen).unwrap();
    let window = || Window(NonZeroU32::new(id).unwrap());
    let size = |pixels: u32| NonZeroU32::new(pixels).unwrap();
    let mut surface = softbuffer::Surface::new(&context, window()).unwrap();
    let mut draw = |frames: u32| {
        for frame in 0..frames {
            // A new size now and then, which comes while the server may still
            // read the last frame.
            let width = if frame / 16 % 2 == 0 { 64 } else { 48 };
            surface.resize(size(width), size(64)).unwrap();
            let mut buffer = surface.buffer_mut().unwrap();
            buffer.fill(frame);
            buffer.present().unwrap();
        }
    };
    draw(200);
    let before = allocated();
    draw(8000);
    let kept = allocated().saturating_sub(before);
    assert!(kept < 8 * 1024, "8000 frames keep {kept} bytes");

    // Surfaces that go, or get a larger buffer, right after a frame.
    let come_and_go = |surfaces: u32| {
        for _ in 0..surfaces {
            let mut surface = softbuffer::Surface::new(&context, window()).unwrap();
            for width in [16, 64, 200] {
                surface.resize(size(width), size(64)).unwrap();
                surface.buffer_mut().unwrap().present().unwrap();
            }
        }
    };
    come_and_go(20);
    let before = allocated();
    come_and_go(1000);
    let kept = allocated().saturating_sub(before);
    assert!(kept < 8 * 1024, "1000 surfaces keep {kept} bytes");

    let (width, height) = (600, 400);
    x11.configure_window(id, &ConfigureWindowAux::new().width(width).height(height))
        .unwrap();
    // Only a window that is shown keeps what is drawn.
    x11.map_window(id).unwrap();
    x11.sync().unwrap();
    let surface = softbuffer::Surface::new(&context, window()).unwrap();
    frames_after_a_rest_show_the_same(surface, width, height);
}

/// Shared memory this process has in use, in KB.
fn shared_kb() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("RssShmem:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Frames that only draw and present their damage, with the buffer given back
/// between some of them.
fn frames_after_a_rest_show_the_same(
    mut surface: softbuffer::Surface<Screen, Window>,
    width: u32,
    height: u32,
) {
    let size = |pixels: u32| NonZeroU32::new(pixels).unwrap();
    surface.resize(size(width), size(height)).unwrap();
    let mut shown = vec![0x0011_2233; (width * height) as usize];
    let mut buffer = surface.buffer_mut().unwrap();
    buffer.copy_from_slice(&shown);
    buffer.present().unwrap();

    let before = shared_kb();
    assert!(surface.release_spare_memory());
    let given_back = before - shared_kb();
    assert!(given_back >= 900, "a rest gives back {given_back} KB");
    // The next frame, however small, brings all of it back for the one after.
    let small = softbuffer::Rect {
        x: 5,
        y: 5,
        width: size(1),
        height: size(1),
    };
    let mut buffer = surface.buffer_mut().unwrap();
    buffer[(5 * width + 5) as usize] = shown[0];
    buffer.present_with_damage(&[small]).unwrap();
    let missing = before.saturating_sub(shared_kb());
    assert!(missing < 100, "{missing} KB are still missing");

    let mut random = 1_u32;
    let mut below = |end: u32| {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (random >> 8) % end
    };
    for frame in 0..400 {
        // Up to three rectangles beside each other. What lies between them must
        // not come from the buffer, which may be empty there.
        let parts = 1 + below(3);
        let part = width / parts;
        let mut damage = Vec::new();
        let mut buffer = surface.buffer_mut().unwrap();
        assert_eq!(buffer.age(), 1);
        for left in (0..parts).map(|n| n * part) {
            let (x, y) = (below(part - 8), below(height));
            let (w, h) = (1 + below(part - 8 - x), 1 + below(height - y));
            let (x, color) = (left + x, below(1 << 24));
            for row in y..y + h {
                let row = (row * width + x) as usize..(row * width + x + w) as usize;
                buffer[row.clone()].fill(color);
                shown[row].fill(color);
            }
            damage.push(softbuffer::Rect {
                x,
                y,
                width: size(w),
                height: size(h),
            });
        }
        buffer.present_with_damage(&damage).unwrap();
        if below(3) == 0 {
            assert!(surface.release_spare_memory());
        }
        if frame % 40 == 39 {
            let on_screen = surface.fetch().unwrap();
            let same = on_screen
                .iter()
                .zip(&shown)
                .all(|(a, b)| a & 0xff_ffff == *b);
            assert!(same, "after {frame} frames");
        }
    }
}
