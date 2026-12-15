//! Apple's sandbox for worker processes that handle untrusted data.
//!
//! It is a crate of its own so that testing it doesn't build the app's tests.
#![cfg(target_os = "macos")]

use std::ffi::{CStr, c_char, c_int};

unsafe extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
}

/// Denies the calling process, for the rest of its life, every operation the
/// sandbox mediates, opening files and network connections among them.
/// Descriptors it already holds keep working.
pub fn deny_all() -> std::io::Result<()> {
    // The named pure-computation profile can terminate the process on newer
    // macOS. Supply the deny-by-default profile inline instead.
    const PROFILE: &CStr = c"(version 1) (deny default)";
    let mut error = std::ptr::null_mut();
    // SAFETY: PROFILE is NUL-terminated, `error` is a valid out parameter,
    // and sandbox_free_error deallocates any diagnostic the system returns.
    unsafe {
        if sandbox_init(PROFILE.as_ptr(), 0, &mut error) == 0 {
            return Ok(());
        }
        let message = if error.is_null() {
            "unknown error".to_string()
        } else {
            let message = CStr::from_ptr(error).to_string_lossy().into_owned();
            sandbox_free_error(error);
            message
        };
        Err(std::io::Error::other(message))
    }
}

#[cfg(test)]
mod tests {
    use std::{io::ErrorKind, net::TcpListener, net::TcpStream, process::Command};

    const FILE: &str = "FLECTAR_TEST_SANDBOX_FILE";
    const ADDRESS: &str = "FLECTAR_TEST_SANDBOX_ADDRESS";
    const DENIED: &str = "The sandbox denied file and network access";

    // The sandbox can't be lifted again, so the test runs it in a copy of
    // itself.
    #[test]
    fn denies_files_and_network() {
        if let Some(path) = std::env::var_os(FILE) {
            let address = std::env::var(ADDRESS).unwrap().parse().unwrap();
            let timeout = std::time::Duration::from_secs(2);
            assert!(std::fs::read(&path).is_ok());
            drop(TcpStream::connect_timeout(&address, timeout).unwrap());
            super::deny_all().unwrap();
            assert_eq!(
                std::fs::read(path).unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
            let error = TcpStream::connect_timeout(&address, timeout).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            println!("{DENIED}");
            return;
        }

        let file = tempfile::NamedTempFile::new().unwrap();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::denies_files_and_network", "--nocapture"])
            .env(FILE, file.path())
            .env(ADDRESS, listener.local_addr().unwrap().to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains(DENIED),
            "{}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
