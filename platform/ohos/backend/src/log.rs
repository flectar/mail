//! `hilog` logging plus a stderr mirror.
//!
//! Application `.so` output does not reliably reach `hilog`, so every message
//! goes through `OH_LOG_Print` (tag `slint-ohos`). The app's own messages are
//! also written to stderr for hosts that capture it.

use core::ffi::c_char;

use crate::ffi;

/// OHOS hilog service domain. Must be within 0x0000..=0xFFFF (hilog silently
/// drops calls with an out-of-range domain — 0xD000D is invalid).
pub const DOMAIN: u32 = 0xD00D;
const TAG: &[u8] = b"slint-ohos\0";
const FORMAT: &[u8] = b"%{public}s\0";
/// For text the app doesn't write itself. hilog shows it as `<private>` in a
/// release build and in full in a debug build.
const PRIVATE_FORMAT: &[u8] = b"%{private}s\0";

/// `LogType::LOG_APP`
const LOG_APP: i32 = 0;
/// `LogLevel::LOG_INFO` / `LOG_ERROR`
const LOG_INFO: i32 = 4;
const LOG_ERROR: i32 = 6;

fn write(level: i32, format: &[u8], message: &str) {
    let mut buffer = String::with_capacity(message.len() + 1);
    buffer.push_str(&message.replace('\0', "\u{FFFD}"));
    buffer.push('\0');
    // SAFETY: the format string is a static NUL-terminated literal and the
    // variadic argument is the matching `%{public}s` or `%{private}s` C
    // string.
    unsafe {
        ffi::OH_LOG_Print(
            LOG_APP,
            level,
            DOMAIN,
            TAG.as_ptr().cast::<c_char>(),
            format.as_ptr().cast::<c_char>(),
            buffer.as_ptr().cast::<c_char>(),
        );
    }
}

/// Log at info level to hilog (and stderr).
pub fn info(message: &str) {
    write(LOG_INFO, FORMAT, message);
    eprintln!("[slint-ohos] {message}");
}

/// Log at error level to hilog (and stderr).
pub fn error(message: &str) {
    write(LOG_ERROR, FORMAT, message);
    eprintln!("[slint-ohos] ERROR: {message}");
}

/// Log text the app doesn't control at info level to hilog only. It may name
/// the user's files or accounts, so a release build shows it as `<private>`.
pub fn info_private(message: &str) {
    write(LOG_INFO, PRIVATE_FORMAT, message);
}

/// `info!`-style macro using the crate's hilog logger.
#[macro_export]
macro_rules! ohos_info {
    ($($arg:tt)*) => { $crate::log::info(&format!($($arg)*)) };
}

/// `error!`-style macro using the crate's hilog logger.
#[macro_export]
macro_rules! ohos_error {
    ($($arg:tt)*) => { $crate::log::error(&format!($($arg)*)) };
}
