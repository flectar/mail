//! Administrator settings are read separately from the person's preferences.
//! Removing a policy must reveal the saved choice, even after a restart.

/// The system's decision for a single setting. An unavailable source must
/// never let a lower priority value take effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Policy<T> {
    #[default]
    UserChoice,
    Forced(T),
    Unavailable,
}

impl Policy<bool> {
    pub fn enabled(self, preference: bool) -> bool {
        match self {
            Self::UserChoice => preference,
            Self::Forced(value) => value,
            Self::Unavailable => false,
        }
    }

    pub fn locked(self) -> bool {
        self != Self::UserChoice
    }
}

/// Read again at the point of use. This also covers a policy that changed
/// while the window was open or the computer was asleep.
pub fn check_for_updates() -> Policy<bool> {
    #[cfg(windows)]
    {
        registry::check_for_updates()
    }
    #[cfg(not(windows))]
    {
        Policy::UserChoice
    }
}

/// Read policy on the writer thread, and only for a change to this
/// preference. A locked switch must not prevent unrelated settings saves.
pub(crate) fn validate_update_preference(
    saved: bool,
    requested: bool,
    read_policy: impl FnOnce() -> Policy<bool>,
) -> crate::error::Result<()> {
    if saved != requested && read_policy().locked() {
        return Err(crate::error::CoreError::Other(
            "update checks are managed by your organization".into(),
        ));
    }
    Ok(())
}

#[test]
fn only_an_unlocked_preference_can_change_on_the_writer_thread() {
    for saved in [true, false] {
        validate_update_preference(saved, saved, || panic!("unrelated change")).unwrap();
        validate_update_preference(saved, !saved, || Policy::UserChoice).unwrap();
        for policy in [
            Policy::Forced(true),
            Policy::Forced(false),
            Policy::Unavailable,
        ] {
            // Even writing the forced value would lose the user's own choice.
            assert!(validate_update_preference(saved, !saved, || policy).is_err());
        }
    }
}

#[cfg(windows)]
pub use registry::diagnostics;

#[cfg(any(windows, test))]
mod registry {
    use super::Policy;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Failure {
        Invalid,
        Unreadable,
    }

    type Read = Result<Option<bool>, Failure>;

    fn boolean(value: u32, bytes: u32) -> Read {
        match (value, bytes) {
            (0, 4) => Ok(Some(false)),
            (1, 4) => Ok(Some(true)),
            _ => Err(Failure::Invalid),
        }
    }

    type Decision = Result<Option<(&'static str, bool)>, (&'static str, Failure)>;

    fn resolve(machine: Read, user: impl FnOnce() -> Read) -> Decision {
        match machine.map_err(|error| ("machine", error))? {
            Some(value) => Ok(Some(("machine", value))),
            None => Ok(user()
                .map_err(|error| ("user", error))?
                .map(|value| ("user", value))),
        }
    }

    fn policy(decision: Decision) -> Policy<bool> {
        match decision {
            Ok(Some((_, value))) => Policy::Forced(value),
            Ok(None) => Policy::UserChoice,
            Err(_) => Policy::Unavailable,
        }
    }

    #[cfg(windows)]
    const KEY: windows_sys::core::PCWSTR = windows_sys::core::w!(r"Software\Policies\Flectar\Mail");

    #[cfg(windows)]
    fn read(root: windows_sys::Win32::System::Registry::HKEY) -> Read {
        use windows_sys::Win32::{
            Foundation::{
                ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
                ERROR_UNSUPPORTED_TYPE,
            },
            System::Registry::{RRF_NOEXPAND, RRF_RT_REG_DWORD, RegGetValueW},
        };
        use windows_sys::core::w;

        let mut value = 0u32;
        let mut bytes = size_of::<u32>() as u32;
        // SAFETY: the two names are terminated literals. Both output pointers
        // live through the call and bytes describes exactly the buffer passed.
        // RRF_RT_REG_DWORD excludes even a four-byte REG_BINARY.
        let status = unsafe {
            RegGetValueW(
                root,
                KEY,
                w!("CheckForUpdates"),
                RRF_RT_REG_DWORD | RRF_NOEXPAND,
                std::ptr::null_mut(),
                (&raw mut value).cast(),
                &raw mut bytes,
            )
        };
        match status {
            ERROR_SUCCESS => boolean(value, bytes),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE => Err(Failure::Invalid),
            _ => Err(Failure::Unreadable),
        }
    }

    #[cfg(windows)]
    pub(super) fn check_for_updates() -> Policy<bool> {
        use std::sync::{Mutex, PoisonError};
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

        // Log a failure once until it changes or clears. Keep registry data
        // and unrecognized names out of the log.
        static LAST_FAILURE: Mutex<Option<(&str, Failure)>> = Mutex::new(None);
        let result = resolve(read(HKEY_LOCAL_MACHINE), || read(HKEY_CURRENT_USER));
        let mut last = LAST_FAILURE.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != result.err() {
            *last = result.err();
            drop(last);
            if let Err((kind, failure)) = result {
                match failure {
                    Failure::Invalid => tracing::warn!(kind, "CheckForUpdates policy is invalid"),
                    Failure::Unreadable => {
                        tracing::warn!(kind, "CheckForUpdates policy could not be read")
                    }
                }
            }
        }
        policy(result)
    }

    fn describe(result: Decision, offered: bool) -> String {
        match result {
            Ok(None) => String::new(),
            Ok(Some((source, enabled))) => {
                let state = if offered {
                    if enabled { "on" } else { "off" }
                } else {
                    "not applicable"
                };
                format!("\nCheckForUpdates ({source}): {state}")
            }
            Err((source, error)) => format!("\nCheckForUpdates ({source}): {error:?}"),
        }
    }

    // Only list plain policy names. Unknown values can contain arbitrary
    // private data, so never read their contents, even for diagnostics.
    fn report_name(report: &mut String, scope: &str, name: &str) -> bool {
        if name.eq_ignore_ascii_case("CheckForUpdates") {
            return true;
        }
        if !(1..=64).contains(&name.len()) || !name.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
        report.push_str(&format!("\nUnknown policy ({scope}): {name}"));
        true
    }

    #[cfg(windows)]
    fn unknown_names(
        report: &mut String,
        scope: &str,
        root: windows_sys::Win32::System::Registry::HKEY,
    ) {
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::{
                ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
                ERROR_SUCCESS,
            },
            System::Registry::{KEY_QUERY_VALUE, RegCloseKey, RegEnumValueW, RegOpenKeyExW},
        };

        let mut key = null_mut();
        // SAFETY: root is a predefined handle, KEY is terminated and the output
        // pointer lives through the call. Only this function owns the handle.
        match unsafe { RegOpenKeyExW(root, KEY, 0, KEY_QUERY_VALUE, &raw mut key) } {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return,
            _ => {
                report.push_str(&format!("\nCannot list policies ({scope})"));
                return;
            }
        }
        let mut hidden = 0;
        // Bound both the work and the amount copied to the clipboard.
        for index in 0..=128 {
            let mut name = [0u16; 65];
            let mut length = name.len() as u32;
            // SAFETY: key remains open. length is the buffer's capacity in
            // UTF-16 units. Neither data nor its length is requested.
            let status = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &raw mut length,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            match status {
                ERROR_NO_MORE_ITEMS => break,
                ERROR_SUCCESS | ERROR_MORE_DATA if index == 128 => {
                    report.push_str(&format!("\nPolicy list truncated ({scope})"));
                    break;
                }
                ERROR_SUCCESS => {
                    let name = String::from_utf16_lossy(&name[..length as usize]);
                    if !report_name(report, scope, &name) {
                        hidden += 1;
                    }
                }
                ERROR_MORE_DATA => hidden += 1,
                _ => {
                    report.push_str(&format!("\nCannot list policies ({scope})"));
                    break;
                }
            }
        }
        // SAFETY: a successful open above gave us this handle, now unused.
        unsafe { RegCloseKey(key) };
        if hidden > 0 {
            report.push_str(&format!("\nOther unknown policies ({scope}): {hidden}"));
        }
    }

    /// The current decision plus possible misspellings, only when someone
    /// asks to copy diagnostics. There is no enumeration on update checks.
    #[cfg(windows)]
    pub fn diagnostics(offered: bool) -> String {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        let decision = resolve(read(HKEY_LOCAL_MACHINE), || read(HKEY_CURRENT_USER));
        let mut report = describe(decision, offered);
        unknown_names(&mut report, "machine", HKEY_LOCAL_MACHINE);
        unknown_names(&mut report, "user", HKEY_CURRENT_USER);
        report
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_missing_setting_defers_to_the_next_source() {
            for forced in [true, false] {
                assert_eq!(
                    resolve(Ok(Some(forced)), || panic!("machine policy wins")),
                    Ok(Some(("machine", forced)))
                );
                let decision = resolve(Ok(None), || Ok(Some(forced)));
                assert_eq!(decision, Ok(Some(("user", forced))));
                let policy = policy(decision);
                assert!(policy.locked());
                assert_eq!(policy.enabled(!forced), forced);
            }
            let missing = policy(resolve(Ok(None), || Ok(None)));
            assert!(!missing.locked());
            assert!(missing.enabled(true));
            assert!(!missing.enabled(false));
        }

        #[test]
        fn diagnostics_name_only_the_effective_scope_and_short_alphanumeric_misspellings() {
            let forced = resolve(Ok(Some(false)), || Ok(Some(true)));
            assert_eq!(describe(forced, true), "\nCheckForUpdates (machine): off");
            assert!(describe(forced, false).contains("not applicable"));
            assert!(describe(Ok(None), true).is_empty());
            let mut report = String::new();
            for name in ["", "a@b", "Policy\nBug", "ä", &"x".repeat(65)] {
                assert!(!report_name(&mut report, "user", name));
            }
            assert!(report_name(&mut report, "user", "checkforupdates"));
            assert!(report.is_empty());
            assert!(report_name(&mut report, "user", "CheckForUpdate"));
            assert_eq!(report, "\nUnknown policy (user): CheckForUpdate");
        }

        #[test]
        fn an_invalid_or_unreadable_value_cannot_enable_checks() {
            assert_eq!(boolean(0, 4), Ok(Some(false)));
            assert_eq!(boolean(1, 4), Ok(Some(true)));
            assert_eq!(boolean(2, 4), Err(Failure::Invalid));
            assert_eq!(boolean(1, 1), Err(Failure::Invalid));
            for error in [Failure::Invalid, Failure::Unreadable] {
                assert_eq!(
                    resolve(Err(error), || Ok(Some(true))),
                    Err(("machine", error))
                );
                assert_eq!(resolve(Ok(None), || Err(error)), Err(("user", error)));
            }
            assert_eq!(
                policy(Err(("machine", Failure::Invalid))),
                Policy::Unavailable
            );
            assert!(Policy::Unavailable.locked());
            assert!(!Policy::Unavailable.enabled(true));
        }
    }
}
