//! The name people see next to a new account's address in mail from it, which
//! starts as the full name of the computer's user (#1483).
use super::*;
use flectar_mail_core::sender_identities::{MAX_DISPLAY_NAME_CHARS, sender_name_fits};
use flectar_mail_core::tasks::SpawnTask as _;
use slint::SharedString;

/// Fills in the name of the computer's user as a form for a new account opens.
pub(super) fn install(app: &AppWindow, runtime: &tokio::runtime::Handle) {
    let window = app.as_weak();
    let runtime = runtime.clone();
    app.global::<NewSenderName>().on_look_up(move || {
        let window = window.clone();
        // A company's directory may have to answer.
        runtime.spawn_blocking_task(move || {
            let Some(name) = full_name() else { return };
            let _ = window.upgrade_in_event_loop(move |app| offer(&app, &name));
        });
    });
}

/// Fills in `name`, unless the person was faster.
fn offer(app: &AppWindow, name: &str) {
    let form = app.global::<NewSenderName>();
    if !form.get_edited() {
        form.set_name(name.into());
    }
}

/// The name in the form for a new account, or `None` when it is too long,
/// which the form says at its field then.
pub(super) fn chosen(app: &AppWindow) -> Option<String> {
    let form = app.global::<NewSenderName>();
    let name = form.get_name();
    let error = error(app, &name);
    if error.is_empty() {
        return Some(name.into());
    }
    form.set_error(error);
    form.set_refusals(form.get_refusals().wrapping_add(1));
    None
}

/// What is wrong with a sender name as typed, or nothing (#1520).
pub(super) fn error(app: &AppWindow, name: &str) -> SharedString {
    if sender_name_fits(name) {
        return SharedString::new();
    }
    ui_message::translated(
        app,
        &UiMessage::detail(
            "This name is too long. Use up to {} characters.",
            MAX_DISPLAY_NAME_CHARS,
        ),
    )
}

/// The full name of the computer's user, where the system knows one.
fn full_name() -> Option<String> {
    let (name, login) = system::names()?;
    usable(&name, &login)
}

/// The full name, unless it only stands in for one: the name the user signs
/// in with, or GLib's word for none, which a Flatpak sandbox passes on.
fn usable(name: &str, login: &str) -> Option<String> {
    let name = name.trim();
    let stands_in =
        name.is_empty() || name == "Unknown" || name.to_lowercase() == login.trim().to_lowercase();
    (!stands_in && sender_name_fits(name)).then(|| name.to_owned())
}

#[cfg(linux_desktop)]
mod system {
    use std::ffi::CStr;

    /// The user's full name and the one they sign in with, from the user
    /// database.
    pub(super) fn names() -> Option<(String, String)> {
        let mut buffer = vec![0; 1024];
        loop {
            let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut found = std::ptr::null_mut();
            // SAFETY: the pointers are to live values, and the length is that
            // of the buffer.
            let status = unsafe {
                libc::getpwuid_r(
                    libc::getuid(),
                    entry.as_mut_ptr(),
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut found,
                )
            };
            if status == libc::ERANGE && buffer.len() < 1 << 20 {
                buffer.resize(buffer.len() * 2, 0);
                continue;
            }
            if status != 0 || found.is_null() {
                return None;
            }
            // SAFETY: the entry was found, so it is filled in, and its texts
            // are in the buffer, which outlives them here.
            let (comment, login) = unsafe {
                let entry = entry.assume_init();
                if entry.pw_gecos.is_null() || entry.pw_name.is_null() {
                    return None;
                }
                (
                    CStr::from_ptr(entry.pw_gecos),
                    CStr::from_ptr(entry.pw_name),
                )
            };
            let login = login.to_string_lossy().into_owned();
            return Some((name_in(comment.to_str().ok()?, &login), login));
        }
    }

    /// The full name in passwd(5)'s comment: the first of the fields that
    /// commas divide. An `&` stands for the login name with a capital first
    /// letter, as GLib reads it.
    pub(super) fn name_in(comment: &str, login: &str) -> String {
        let name = comment.split(',').next().unwrap_or_default();
        let mut capital = login.to_owned();
        if let Some(first) = capital.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        name.replace('&', &capital)
    }
}

#[cfg(target_os = "macos")]
mod system {
    /// The user's full name and the one they sign in with.
    pub(super) fn names() -> Option<(String, String)> {
        let name = objc2_foundation::NSFullUserName();
        let login = objc2_foundation::NSUserName();
        Some((name.to_string(), login.to_string()))
    }
}

#[cfg(target_os = "windows")]
mod system {
    use windows_sys::Win32::Foundation::{ERROR_NONE_MAPPED, GetLastError};
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NERR_Success, NetApiBufferFree, NetUserGetInfo, USER_INFO_10,
    };
    use windows_sys::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay};
    use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;

    /// The user's full name and the one they sign in with. Windows has the
    /// display name of a domain's user, and that of one the computer itself
    /// knows only among its own accounts.
    pub(super) fn names() -> Option<(String, String)> {
        let mut login = [0u16; 512];
        let mut length = login.len() as u32;
        // SAFETY: the length is that of the buffer.
        if unsafe { GetUserNameW(login.as_mut_ptr(), &mut length) } == 0 {
            return None;
        }
        let mut name = [0u16; 512];
        let mut length = name.len() as u32;
        // SAFETY: as above, and the error is read right after the call.
        let (known, error) = unsafe {
            let known = GetUserNameExW(NameDisplay, name.as_mut_ptr(), &mut length);
            (known, GetLastError())
        };
        let name = if known {
            text(&name)
        } else if error == ERROR_NONE_MAPPED {
            local_name(&login)?
        } else {
            return None;
        };
        Some((name, text(&login)))
    }

    /// The full name of the computer's own account `login`, which ends in 0.
    fn local_name(login: &[u16]) -> Option<String> {
        let mut found = std::ptr::null_mut();
        // SAFETY: `login` ends in 0. When the call succeeds, `found` is a
        // USER_INFO_10 whose name, if any, ends in 0, until it is freed.
        unsafe {
            let status = NetUserGetInfo(std::ptr::null(), login.as_ptr(), 10, &mut found);
            if status != NERR_Success || found.is_null() {
                return None;
            }
            let name = (*found.cast::<USER_INFO_10>()).usri10_full_name;
            let name = (!name.is_null()).then(|| {
                let length = (0..).take_while(|&at| *name.add(at) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(name, length))
            });
            NetApiBufferFree(found.cast());
            name
        }
    }

    /// The text up to the 0 it ends in.
    fn text(buffer: &[u16]) -> String {
        let length = buffer.iter().position(|&unit| unit == 0);
        String::from_utf16_lossy(&buffer[..length.unwrap_or(buffer.len())])
    }
}

/// Phones and tablets don't tell an app whose they are.
#[cfg(not(any(linux_desktop, target_os = "macos", target_os = "windows")))]
mod system {
    pub(super) fn names() -> Option<(String, String)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_only_stands_in_for_one_is_left_out() {
        assert_eq!(
            usable("Alex Rivera", "alex").as_deref(),
            Some("Alex Rivera")
        );
        assert_eq!(usable(" Zoë ", "zoe").as_deref(), Some("Zoë"));
        for (name, login) in [
            ("", "alex"),
            ("  ", "alex"),
            ("Unknown", "alex"),
            ("Alex", "alex"),
            ("ÉLODIE", "élodie"),
            ("x".repeat(MAX_DISPLAY_NAME_CHARS + 1).as_str(), "alex"),
        ] {
            assert_eq!(usable(name, login), None, "{name:?} of {login:?}");
        }
    }

    /// Whatever this system answers, the form gets a name it can save, or none.
    #[test]
    fn the_system_gives_a_name_that_fits_or_none() {
        if let Some(name) = full_name() {
            assert!(!name.is_empty() && name == name.trim() && sender_name_fits(&name));
        }
    }

    #[cfg(linux_desktop)]
    #[test]
    fn the_user_database_names_the_user_before_the_first_comma() {
        use system::name_in;
        assert_eq!(name_in("Alex Rivera,Room 1,,", "alex"), "Alex Rivera");
        assert_eq!(name_in("& Rivera", "alex"), "Alex Rivera");
        assert_eq!(name_in("", "alex"), "");
        assert_eq!(usable(&name_in("&", "alex"), "alex"), None);
    }

    /// The name of the computer's user is there to change, and doesn't replace
    /// what the person has typed. One that is too long stays in the form.
    #[test]
    fn the_form_offers_a_name_and_keeps_what_is_typed() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = crate::mail_window_tests::Headless(window);
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let app = AppWindow::new().unwrap();
        let form = app.global::<NewSenderName>();
        assert_eq!(chosen(&app).as_deref(), Some(""));
        offer(&app, "Alex Rivera");
        assert_eq!(chosen(&app).as_deref(), Some("Alex Rivera"));

        form.set_name("".into());
        form.set_edited(true);
        offer(&app, "Alex Rivera");
        assert_eq!(chosen(&app).as_deref(), Some(""));
        assert_eq!((form.get_error().as_str(), form.get_refusals()), ("", 0));

        form.set_name("x".repeat(MAX_DISPLAY_NAME_CHARS + 1).into());
        assert_eq!(chosen(&app), None);
        assert!(form.get_error().contains("256"), "{}", form.get_error());
        assert_eq!(form.get_refusals(), 1);
    }
}
