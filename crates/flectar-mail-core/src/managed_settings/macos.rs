//! Only a preference imposed by a configuration profile is policy. A value
//! saved by the user in the same defaults domain must have no effect.
use super::source::{self, Decision, Failure, Read};

#[cfg(target_os = "macos")]
pub const MACOS_DOMAIN: &str = "com.flectar.mail";
pub const UPDATE_KEY: &str = "CheckForUpdates";
const SOURCE: &str = "macOS profile";

fn read(
    mut synchronize: impl FnMut() -> bool,
    mut forced: impl FnMut() -> bool,
    mut value: impl FnMut() -> Result<bool, Failure>,
) -> Read {
    // The flags and value are separate calls. If the profile was added or
    // removed between them, discard the value and try once from the start.
    for _ in 0..2 {
        // Synchronizing also writes pending app preferences. A failed
        // write tells us nothing about whether this key is managed.
        let _ = synchronize();
        let managed = forced();
        let setting = managed.then(&mut value);
        if forced() == managed {
            return setting.transpose();
        }
    }
    Err(Failure::Unreadable)
}

fn decision(result: Read) -> Decision {
    result
        .map(|value| value.map(|on| (SOURCE, on)))
        .map_err(|error| (SOURCE, error))
}

#[cfg(target_os = "macos")]
fn boolean(value: Option<&objc2_core_foundation::CFType>) -> Result<bool, Failure> {
    use objc2_core_foundation::CFBoolean;

    // The Boolean preference accessor also accepts numbers and strings.
    value
        .ok_or(Failure::Unreadable)?
        .downcast_ref::<CFBoolean>()
        .map(CFBoolean::as_bool)
        .ok_or(Failure::Invalid)
}

#[cfg(target_os = "macos")]
pub(super) fn check_for_updates() -> super::Policy<bool> {
    let app = objc2_core_foundation::CFString::from_str(MACOS_DOMAIN);
    source::apply(decision(read_domain(&app)))
}

#[cfg(target_os = "macos")]
fn read_domain(app: &objc2_core_foundation::CFString) -> Read {
    use objc2_core_foundation::{
        CFPreferencesAppSynchronize, CFPreferencesAppValueIsForced, CFPreferencesCopyAppValue,
        CFString,
    };

    let key = CFString::from_str(UPDATE_KEY);
    read(
        || CFPreferencesAppSynchronize(app),
        || CFPreferencesAppValueIsForced(&key, app),
        || boolean(CFPreferencesCopyAppValue(&key, app).as_deref()),
    )
}

/// The window supplies only the names imposed in this application domain.
/// Ordinary defaults and the contents of other keys stay out of the report.
#[cfg(target_os = "macos")]
pub fn diagnostics(offered: bool, names: impl Iterator<Item = String>) -> String {
    report(source::latest(), offered, names)
}

fn report(last: Option<Decision>, offered: bool, names: impl Iterator<Item = String>) -> String {
    let mut report = match last {
        Some(result) => source::describe(result, offered),
        None if offered => format!("\n{UPDATE_KEY} ({SOURCE}): not read yet"),
        None => String::new(),
    };
    let mut hidden = 0;
    for (index, name) in names.enumerate() {
        if index == 128 {
            report.push_str(&format!("\nPolicy list truncated ({SOURCE})"));
            break;
        }
        // Unlike registry value names, preference keys are case-sensitive.
        if name == UPDATE_KEY {
            // Builds without an updater never start the worker.
            if !offered && last.is_none() {
                report.push_str(&format!("\n{UPDATE_KEY} ({SOURCE}): not applicable"));
            }
        } else if !source::report_unknown(&mut report, SOURCE, &name) {
            hidden += 1;
        }
    }
    if hidden > 0 {
        report.push_str(&format!("\nOther unknown policies ({SOURCE}): {hidden}"));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed_settings::Policy;

    #[test]
    fn only_a_forced_value_overrides_the_saved_choice_even_if_sync_fails() {
        for synced in [true, false] {
            let local = read(|| synced, || false, || panic!("ordinary default"));
            assert_eq!(source::policy(decision(local)), Policy::UserChoice);
            for on in [false, true] {
                let forced = read(|| synced, || true, || Ok(on));
                assert_eq!(source::policy(decision(forced)), Policy::Forced(on));
            }
        }
    }

    #[test]
    fn a_missing_or_invalid_forced_value_stops_checks() {
        for synced in [true, false] {
            for error in [Failure::Unreadable, Failure::Invalid] {
                let failed = read(|| synced, || true, || Err(error));
                assert_eq!(failed, Err(error));
                let policy = source::policy(decision(failed));
                assert_eq!(policy, Policy::Unavailable);
                assert!(policy.locked());
                assert!(!policy.enabled(true));
            }
        }
    }

    #[test]
    fn a_profile_transition_discards_the_value_and_retries_only_once() {
        for (flags, expected) in [
            ([true, false, false, false], Ok(None)),
            ([false, true, true, true], Ok(Some(false))),
            ([true, false, true, false], Err(Failure::Unreadable)),
        ] {
            let mut flags = flags.into_iter();
            let mut reads = 0;
            let result = read(
                || {
                    reads += 1;
                    true
                },
                || flags.next().unwrap(),
                || Ok(false),
            );
            assert_eq!(result, expected);
            assert_eq!(reads, 2);
        }
    }

    #[test]
    fn diagnostics_distinguish_misspellings_from_the_effective_setting() {
        for (offered, expected) in [(true, "not read yet"), (false, "not applicable")] {
            let text = report(None, offered, std::iter::once(UPDATE_KEY.into()));
            assert_eq!(
                text,
                format!("\nCheckForUpdates (macOS profile): {expected}")
            );
        }
        let names = [
            UPDATE_KEY,
            "checkforupdates",
            "Bad\nKey",
            "a@b",
            &"x".repeat(65),
        ];
        let text = report(
            Some(decision(Ok(Some(false)))),
            true,
            names.into_iter().map(str::to_owned),
        );
        assert_eq!(
            text,
            "\nCheckForUpdates (macOS profile): off\nUnknown policy (macOS profile): checkforupdates\nOther unknown policies (macOS profile): 3"
        );
        let text = report(
            Some(decision(Err(Failure::Invalid))),
            true,
            (0..).map(|i| format!("Name{i}")),
        );
        assert!(text.contains("Invalid"));
        assert!(text.ends_with("Policy list truncated (macOS profile)"));
        assert!(!text.contains("Name128"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_local_boolean_in_the_preferences_domain_is_ignored() {
        use objc2_core_foundation::{
            CFBoolean, CFPreferencesAppSynchronize, CFPreferencesCopyAppValue,
            CFPreferencesSetAppValue, CFString,
        };

        let app = CFString::from_str(&format!(
            "{MACOS_DOMAIN}.policy-test-{}",
            std::process::id()
        ));
        let key = CFString::from_str(UPDATE_KEY);
        // SAFETY: a Boolean is a property list value. None removes the test value.
        unsafe { CFPreferencesSetAppValue(&key, Some(CFBoolean::new(true)), &app) };
        let result = read_domain(&app);
        let value = CFPreferencesCopyAppValue(&key, &app);
        // SAFETY: removing the same preference in the isolated test domain.
        unsafe { CFPreferencesSetAppValue(&key, None, &app) };
        assert!(CFPreferencesAppSynchronize(&app));
        assert_eq!(boolean(value.as_deref()), Ok(true));
        assert_eq!(result, Ok(None));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_plist_boolean_is_valid() {
        use objc2_core_foundation::{CFBoolean, CFNumber, CFString};

        for on in [true, false] {
            assert_eq!(boolean(Some(CFBoolean::new(on))), Ok(on));
            let number = CFNumber::new_i32(i32::from(on));
            assert_eq!(boolean(Some(&number)), Err(Failure::Invalid));
        }
        let text = CFString::from_str("true");
        assert_eq!(boolean(Some(&text)), Err(Failure::Invalid));
        assert_eq!(boolean(None), Err(Failure::Unreadable));
    }
}
