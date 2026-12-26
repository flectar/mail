//! A second start that hands glibc its allocator settings on 64-bit Arm.
//!
//! glibc 2.43 and later grow and trim the heap in steps of 2 MiB on 64-bit
//! Arm, and where the system leaves huge pages to programs they ask for them
//! on the heap. After a trim up to 2 MiB of freed memory stays with the app,
//! and a huge page keeps 2 MiB however little of it is used. Only the
//! `glibc.malloc.hugetlb` tunable turns that off, and glibc reads it from the
//! environment once, as a program starts. So the app starts itself again with
//! it set, before anything else runs, and the second start puts the
//! environment back, so that what the app launches starts with the user's own
//! settings.

/// The setting, as `GLIBC_TUNABLES` spells it.
const SMALL_HEAP_STEPS: &str = "glibc.malloc.hugetlb=0";

/// Holds the user's own `GLIBC_TUNABLES`, empty for none, across the restart.
#[cfg(all(glibc, target_arch = "aarch64"))]
const RESTARTED: &str = "FLECTAR_MAIL_GLIBC_TUNABLES";

/// Start the app again with [`SMALL_HEAP_STEPS`] where glibc needs it, or put
/// the environment back after that restart. Call first thing in `main`, while
/// no other thread exists. Returns when no restart is needed or it failed.
#[cfg(all(glibc, target_arch = "aarch64"))]
pub fn restart_with_small_heap_steps() {
    use std::os::unix::process::CommandExt;
    if let Some(own) = std::env::var_os(RESTARTED) {
        // SAFETY: called first in main, before any other thread exists.
        unsafe {
            std::env::remove_var(RESTARTED);
            if own.is_empty() {
                std::env::remove_var("GLIBC_TUNABLES");
            } else {
                std::env::set_var("GLIBC_TUNABLES", own);
            }
        }
        return;
    }
    // SAFETY: gnu_get_libc_version returns a static, NUL-terminated string.
    let version = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) };
    if !version.to_str().is_ok_and(steps_in_huge_pages) {
        return;
    }
    let own = match std::env::var("GLIBC_TUNABLES") {
        Ok(own) => own,
        Err(std::env::VarError::NotPresent) => String::new(),
        Err(std::env::VarError::NotUnicode(_)) => return,
    };
    let Some(tunables) = with_small_heap_steps(&own) else {
        return;
    };
    let mut arguments = std::env::args_os();
    let Some(name) = arguments.next() else {
        return;
    };
    // /proc/self/exe is this same file, even if an update has replaced it on
    // disk since. Only returns if the start failed: the app then carries on
    // as it is.
    let _ = std::process::Command::new("/proc/self/exe")
        .arg0(name)
        .args(arguments)
        .env("GLIBC_TUNABLES", tunables)
        .env(RESTARTED, own)
        .exec();
}

/// Whether this glibc version grows the heap in huge-page steps on 64-bit
/// Arm: 2.43 and later.
fn steps_in_huge_pages(version: &str) -> bool {
    let mut parts = version.split('.').map(str::parse::<u32>);
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor) >= (2, 43),
        _ => false,
    }
}

/// `tunables` with [`SMALL_HEAP_STEPS`] added, or `None` when the user's own
/// settings already decide it.
fn with_small_heap_steps(tunables: &str) -> Option<String> {
    let name = SMALL_HEAP_STEPS.split('=').next();
    if tunables.split(':').any(|own| own.split('=').next() == name) {
        return None;
    }
    Some(if tunables.is_empty() {
        SMALL_HEAP_STEPS.to_owned()
    } else {
        format!("{tunables}:{SMALL_HEAP_STEPS}")
    })
}

#[cfg(test)]
mod tests {
    use super::{steps_in_huge_pages, with_small_heap_steps};

    #[test]
    fn glibc_versions_from_2_43_step_in_huge_pages() {
        assert!(!steps_in_huge_pages("2.42"));
        assert!(steps_in_huge_pages("2.43"));
        assert!(steps_in_huge_pages("2.44"));
        assert!(steps_in_huge_pages("2.100"));
        assert!(steps_in_huge_pages("3.0"));
        assert!(!steps_in_huge_pages("2.35"));
        assert!(!steps_in_huge_pages("unknown"));
        assert!(!steps_in_huge_pages(""));
    }

    #[test]
    fn the_setting_joins_the_users_own() {
        assert_eq!(
            with_small_heap_steps("").as_deref(),
            Some("glibc.malloc.hugetlb=0")
        );
        assert_eq!(
            with_small_heap_steps("glibc.malloc.arena_max=2").as_deref(),
            Some("glibc.malloc.arena_max=2:glibc.malloc.hugetlb=0")
        );
    }

    #[test]
    fn the_users_own_choice_wins() {
        assert_eq!(with_small_heap_steps("glibc.malloc.hugetlb=1"), None);
        assert_eq!(
            with_small_heap_steps("glibc.malloc.tcache_count=4:glibc.malloc.hugetlb=0"),
            None
        );
    }
}
