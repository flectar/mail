//! Gives back and fills the pages of the files that hold a window's pictures.

use std::thread;

/// How much is asked for and then written at a time. Pages that were just made are still in the
/// processor's cache when the picture is copied into them.
const STEP: usize = 256 * 1024;

/// From this size on, a second thread halves the time a copy takes. Below it, starting one costs
/// more than it saves.
const TWO_THREADS: usize = 10 * 1024 * 1024;

/// All the second thread needs. The C library keeps the stacks of ended threads for new ones.
const STACK: usize = 64 * 1024;

/// Gives the pages from `offset` to the end of `file`, `size` bytes long, back to the system. The
/// file keeps its size, so whoever still has it mapped reads zeros there and gets no error.
#[cfg(target_os = "linux")]
pub fn release(file: &std::fs::File, offset: usize, size: usize) {
    use rustix::fs::{FallocateFlags, fallocate};

    if offset < size {
        let _ = fallocate(
            file,
            FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE,
            offset as u64,
            (size - offset) as u64,
        );
    }
}

/// Copies `from` into `to`, the start of a mapping that may have no pages yet.
pub fn copy(to: &mut [u8], from: &[u8]) {
    if to.len() < TWO_THREADS {
        copy_in_steps(to, from);
        return;
    }
    let half = to.len() / 2 / STEP * STEP;
    let (to, to_rest) = to.split_at_mut(half);
    let (from, from_rest) = from.split_at(half);
    let shared = thread::scope(|scope| {
        let shared = thread::Builder::new()
            .name("copy a frame".into())
            .stack_size(STACK)
            .spawn_scoped(scope, || copy_in_steps(to_rest, from_rest))
            .is_ok();
        copy_in_steps(to, from);
        shared
    });
    if !shared {
        copy_in_steps(to_rest, from_rest);
    }
}

fn copy_in_steps(to: &mut [u8], from: &[u8]) {
    let mut ask = true;
    for (to, from) in to.chunks_mut(STEP).zip(from.chunks(STEP)) {
        // Asking for the pages of a step at once takes half the time of a fault for each. Before
        // Linux 5.14 there is no such request, and writing makes them.
        ask = ask && populate(to);
        to.copy_from_slice(from);
    }
}

#[cfg(target_os = "linux")]
fn populate(pages: &mut [u8]) -> bool {
    use rustix::mm::{Advice, madvise};

    // SAFETY: it makes the pages that writing the slice would, and changes nothing in them.
    unsafe {
        madvise(
            pages.as_mut_ptr().cast(),
            pages.len(),
            Advice::LinuxPopulateWrite,
        )
    }
    .is_ok()
}

#[cfg(not(target_os = "linux"))]
fn populate(_: &mut [u8]) -> bool {
    false
}
