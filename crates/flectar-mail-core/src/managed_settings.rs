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

    fn resolve(
        machine: Read,
        user: impl FnOnce() -> Read,
    ) -> Result<Policy<bool>, (&'static str, Failure)> {
        match machine.map_err(|error| ("machine", error))? {
            Some(value) => Ok(Policy::Forced(value)),
            None => Ok(user()
                .map_err(|error| ("user", error))?
                .map_or(Policy::UserChoice, Policy::Forced)),
        }
    }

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
                w!(r"Software\Policies\Flectar\Mail"),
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

        // Log a failure once until it changes or clears. No registry contents
        // or unrecognized names belong in diagnostics.
        static LAST_FAILURE: Mutex<Option<(&str, Failure)>> = Mutex::new(None);
        let result = resolve(read(HKEY_LOCAL_MACHINE), || read(HKEY_CURRENT_USER));
        let mut last = LAST_FAILURE.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != result.err() {
            *last = result.err();
            if let Err((kind, failure)) = result {
                match failure {
                    Failure::Invalid => tracing::warn!(kind, "CheckForUpdates policy is invalid"),
                    Failure::Unreadable => {
                        tracing::warn!(kind, "CheckForUpdates policy could not be read")
                    }
                }
            }
        }
        result.unwrap_or(Policy::Unavailable)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_missing_setting_defers_to_the_next_source() {
            for forced in [true, false] {
                assert_eq!(
                    resolve(Ok(Some(forced)), || panic!("machine policy wins")),
                    Ok(Policy::Forced(forced))
                );
                let policy = resolve(Ok(None), || Ok(Some(forced))).unwrap();
                assert!(policy.locked());
                assert_eq!(policy.enabled(!forced), forced);
            }
            let missing = resolve(Ok(None), || Ok(None)).unwrap();
            assert!(!missing.locked());
            assert!(missing.enabled(true));
            assert!(!missing.enabled(false));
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
            assert!(Policy::Unavailable.locked());
            assert!(!Policy::Unavailable.enabled(true));
        }
    }
}
