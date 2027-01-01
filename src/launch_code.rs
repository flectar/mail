//! Reads the code of a launch from the disk in one go, and lets go of what only
//! the launch needs.
//!
//! Linux reads a program piece by piece as it runs, so the first launch after
//! a restart waits for the disk at each new piece. In the Linux packages
//! `scripts/link-in-order.py` puts the functions of a launch next to each
//! other, in the order it needs them, between the two marks here. The app can
//! thus ask for them all at once, and most are in memory by the time it gets
//! to them. Chromium does the same with its code:
//! https://chromium.googlesource.com/chromium/src/+/refs/heads/main/base/android/library_loader/library_prefetcher.cc
//!
//! About half of that code never runs again. It comes first, up to a third
//! mark, and leaves the app's memory at its first rest. An app that stays in
//! the tray lets go of the whole program at each rest. When a window comes back,
//! Linux reads what it needs again, mostly from its own cache.

use std::{
    ops::Range,
    sync::{
        Once,
        atomic::{AtomicBool, Ordering},
    },
};

/// Whether the app has been in the tray for a while.
static IN_TRAY: AtomicBool = AtomicBool::new(false);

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

/// Where what only a launch uses ends. A list of functions from before this
/// mark doesn't put it between the other two.
#[unsafe(no_mangle)]
extern "C" fn flectar_launch_only_end() -> u8 {
    3
}

/// The code of a launch, if the functions lie in the list's order.
fn launch_code() -> Option<Range<usize>> {
    let start = flectar_launch_code_start as *const () as usize;
    let end = flectar_launch_code_end as *const () as usize;
    SIZE.contains(&end.wrapping_sub(start)).then_some(start..end)
}

pub(crate) fn read_ahead() {
    let Some(Range { start, end }) = launch_code() else {
        return;
    };
    // An AppImage unpacks what it reads in one thread, for which the app would
    // wait as long.
    if std::env::var_os("APPIMAGE").is_some() {
        return;
    }
    // Pages have up to 64 KiB, and requests begin with one.
    let start = start & !(64 * 1024 - 1);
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

/// The app stays in the tray: from now on [`let_go`] takes the whole program.
/// Not from an AppImage, which would unpack each piece again, in one thread.
pub(crate) fn stays_in_tray() {
    if std::env::var_os("APPIMAGE").is_some() {
        return;
    }
    IN_TRAY.store(true, Ordering::Relaxed);
}

/// A window is about to show.
pub(crate) fn leaves_tray() {
    IN_TRAY.store(false, Ordering::Relaxed);
}

/// Takes what the app doesn't need out of its memory: in the tray the whole
/// program but for what was written to, and else, once, what only the launch
/// needed, which is its code and the loader's table of the addresses to adjust.
/// Call it when the app rests. Linux reads a page again if it is needed after
/// all, mostly from its own cache.
pub(crate) fn let_go() {
    if IN_TRAY.load(Ordering::Relaxed) {
        for pages in unwritten() {
            // SAFETY: the program can't write to these pages of its file.
            unsafe { take_out(pages) };
        }
        return;
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let only = flectar_launch_only_end as *const () as usize;
        let code = launch_code().filter(|code| code.contains(&only));
        for part in [code.map(|code| code.start..only), relocations()] {
            if let Some(pages) = part.and_then(|part| whole_pages(part, page_size())) {
                // SAFETY: these are pages of the program's file that nothing
                // writes to.
                unsafe { take_out(pages) };
            }
        }
    });
}

/// Takes pages of a file out of the app's memory.
///
/// # Safety
///
/// Nothing may have written to them, as they are read from the file again.
unsafe fn take_out(pages: Range<usize>) {
    // SAFETY: the caller sees to it that they hold the same when they return.
    unsafe {
        libc::madvise(
            pages.start as *mut libc::c_void,
            pages.len(),
            libc::MADV_DONTNEED,
        )
    };
}

fn page_size() -> usize {
    // SAFETY: sysconf only reads a constant.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

/// The pages that lie in `part` as a whole, if there are any.
fn whole_pages(part: Range<usize>, size: usize) -> Option<Range<usize>> {
    let start = part.start.checked_next_multiple_of(size)?;
    let end = part.end / size * size;
    (start < end).then_some(start..end)
}

/// The parts of the program that it can't write to: its code, its constants
/// without an address in them, and the loader's tables.
fn unwritten() -> Vec<Range<usize>> {
    unsafe extern "C" fn program(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        found: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: the loader passes what describes a loaded object, whose
        // segments stay mapped, and `found` is what `unwritten` passes.
        let (base, segments, found) = unsafe {
            let info = &*info;
            (
                info.dlpi_addr as usize,
                std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into()),
                &mut *found.cast::<Vec<Range<usize>>>(),
            )
        };
        found.extend(
            segments
                .iter()
                .filter(|part| part.p_type == libc::PT_LOAD && part.p_flags & libc::PF_W == 0)
                .filter_map(|part| {
                    let start = base + part.p_vaddr as usize;
                    whole_pages(start..start + part.p_filesz as usize, page_size())
                }),
        );
        // The program comes first, and its libraries keep theirs.
        1
    }

    let mut found = Vec::new();
    // SAFETY: `program` takes what is passed here, and only during the call.
    unsafe { libc::dl_iterate_phdr(Some(program), (&raw mut found).cast()) };
    found
}

/// The program's table of the places that hold an address, which the loader
/// adjusts to where the program lies, once, before it runs.
fn relocations() -> Option<Range<usize>> {
    /// An entry of the dynamic section (`ElfW(Dyn)`).
    #[repr(C)]
    struct Entry {
        tag: usize,
        value: usize,
    }
    const DT_NULL: usize = 0;
    const DT_RELA: usize = 7;
    const DT_RELASZ: usize = 8;

    unsafe extern "C" fn program(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        found: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: the loader passes what describes a loaded object, whose
        // segments stay mapped, and `found` is what `relocations` passes.
        let (base, segments, found) = unsafe {
            let info = &*info;
            let segments = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum.into());
            (
                info.dlpi_addr as usize,
                segments,
                &mut *found.cast::<Option<Range<usize>>>(),
            )
        };
        let (mut start, mut size) = (None, 0);
        if let Some(segment) = segments.iter().find(|part| part.p_type == libc::PT_DYNAMIC) {
            let mut entry = (base + segment.p_vaddr as usize) as *const Entry;
            // SAFETY: the section ends with an entry of the kind DT_NULL.
            while let Entry { tag, value } = unsafe { &*entry }
                && *tag != DT_NULL
            {
                match *tag {
                    // glibc puts the address in memory in its place.
                    DT_RELA => start = Some(if *value < base { base + value } else { *value }),
                    DT_RELASZ => size = *value,
                    _ => {}
                }
                entry = entry.wrapping_add(1);
            }
        }
        *found = start.map(|start| start..start + size).filter(|table| {
            segments.iter().any(|part| {
                let start = base + part.p_vaddr as usize;
                part.p_type == libc::PT_LOAD
                    && part.p_flags & libc::PF_W == 0
                    && start <= table.start
                    && table.end <= start + part.p_filesz as usize
            })
        });
        // The program comes first, and its libraries keep theirs.
        1
    }

    let mut found: Option<Range<usize>> = None;
    // SAFETY: `program` takes what is passed here, and only during the call.
    unsafe { libc::dl_iterate_phdr(Some(program), (&raw mut found).cast()) };
    found
}

#[cfg(test)]
mod tests {
    use super::{page_size, relocations, take_out, unwritten, whole_pages};
    use std::{fs::File, ops::Range, os::unix::fs::FileExt, sync::Mutex};

    /// The tests that look at which pages are in memory take turns.
    static ALONE: Mutex<()> = Mutex::new(());

    #[test]
    fn only_whole_pages_are_let_go() {
        assert_eq!(whole_pages(1..3 * 4096 + 1, 4096), Some(4096..3 * 4096));
        assert_eq!(whole_pages(4096..8192, 4096), Some(4096..8192));
        assert_eq!(whole_pages(4097..12287, 4096), None);
        assert_eq!(whole_pages(1..4095, 4096), None);
    }

    /// How many of these pages are in the process's memory.
    fn in_memory(pages: &Range<usize>) -> usize {
        let map = File::open("/proc/self/pagemap").unwrap();
        pages
            .clone()
            .step_by(page_size())
            .filter(|page| {
                let mut entry = [0; 8];
                map.read_exact_at(&mut entry, (page / page_size() * 8) as u64)
                    .unwrap();
                u64::from_ne_bytes(entry) >> 63 == 1
            })
            .count()
    }

    #[test]
    fn the_program_leaves_the_memory_and_runs_on() {
        let _alone = ALONE.lock().unwrap_or_else(|error| error.into_inner());
        let parts = unwritten();
        let function = page_size as *const () as usize;
        assert!(parts.iter().any(|part| part.contains(&function)));
        // Not what the loader or the program writes to.
        static WRITTEN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
        let written = WRITTEN.as_ptr() as usize;
        assert!(!parts.iter().any(|part| part.contains(&written)));
        let held = || parts.iter().map(in_memory).sum::<usize>();
        let before = held();
        for part in &parts {
            // SAFETY: nothing writes to them, and what runs is read again.
            unsafe { take_out(part.clone()) };
        }
        // Other tests bring some of it back at once.
        let after = held();
        assert!(after < before, "{after} of {before} pages stayed");
    }

    #[test]
    fn the_loaders_table_leaves_the_memory_and_reads_the_same_again() {
        let _alone = ALONE.lock().unwrap_or_else(|error| error.into_inner());
        let table = relocations().expect("the program has relocations");
        // A page read next to these brings up to 64 KB around it along, and other
        // tests may run at the same time.
        let inner = table.start + 64 * 1024..table.end - 64 * 1024;
        // A distribution may have its linker pack the table to a few pages.
        let Some(pages) = whole_pages(inner, page_size()) else {
            return;
        };
        // SAFETY: the table is mapped for as long as the program runs.
        let bytes =
            unsafe { std::slice::from_raw_parts(pages.start as *const u8, pages.len()) };
        let before = bytes.to_vec();
        assert_eq!(in_memory(&pages), pages.len() / page_size());
        // SAFETY: only the loader uses the table, and it reads it.
        unsafe { take_out(pages.clone()) };
        assert_eq!(in_memory(&pages), 0);
        assert!(before == bytes);
    }
}
