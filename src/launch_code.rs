//! Reads the code of a launch from the disk in one go.
//!
//! Linux reads a program piece by piece as it runs, so the first launch after
//! a restart waits for the disk at each new piece. In the Linux packages
//! `scripts/link-in-order.py` puts the functions of a launch next to each
//! other, in the order it needs them, between the two marks here. The app can
//! thus ask for them all at once, and most are in memory by the time it gets
//! to them. Chromium does the same with its code:
//! https://chromium.googlesource.com/chromium/src/+/refs/heads/main/base/android/library_loader/library_prefetcher.cc

use std::ops::Range;

/// How far apart the marks can be, in bytes. In any other build they lie next
/// to each other, or anywhere.
const SIZE: Range<usize> = 1024 * 1024..64 * 1024 * 1024;

/// How much each request is for. Linux reads less of a longer one if the disk
/// doesn't take that much at once, and leaves out the rest.
const STEP: usize = 128 * 1024;

// What they return differs so that they stay two functions.
#[unsafe(no_mangle)]
extern "C" fn flectar_launch_code_start() -> u8 {
    1
}

#[unsafe(no_mangle)]
extern "C" fn flectar_launch_code_end() -> u8 {
    2
}

pub(crate) fn read_ahead() {
    // Pages have up to 64 KiB, and requests begin with one.
    let start = flectar_launch_code_start as *const () as usize & !(64 * 1024 - 1);
    let end = flectar_launch_code_end as *const () as usize;
    // An AppImage unpacks what it reads in one thread, for which the app would
    // wait as long.
    if !SIZE.contains(&end.wrapping_sub(start)) || std::env::var_os("APPIMAGE").is_some() {
        return;
    }
    // The requests take a while when the disk is slow, so the app goes on
    // meanwhile. Without the thread it starts as it would without them.
    let _ = std::thread::Builder::new()
        .name("launch-code".into())
        .spawn(move || {
            for from in (start..end).step_by(STEP) {
                // SAFETY: this doesn't change the program's memory. It only
                // tells Linux what to read soon.
                unsafe { libc::madvise(from as *mut libc::c_void, STEP, libc::MADV_WILLNEED) };
            }
        });
}
