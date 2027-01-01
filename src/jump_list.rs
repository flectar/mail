//! "New email" in the jump list of the app on Windows, the menu of its
//! taskbar button and its Start entry. Microsoft has programs offer there what
//! people do with them most, and names writing a message for a mail program
//! (<https://learn.microsoft.com/windows/win32/shell/taskbar-extensions#tasks>).
//! The launcher's entry offers it on Linux (resources/com.flectar.mail.desktop)
//! and the Dock's menu on a Mac.
//!
//! The entry starts the executable with a mail link that names nobody. The app
//! opens a new message for it, whether it runs already (src/single_instance.rs)
//! or starts with it (src/mailto_links.rs).
//!
//! Windows keeps the list and shows it while the app isn't running. The app
//! writes it only when something in it changed, such as the app's language or
//! the place of a portable copy, since that loads parts of Windows a start
//! doesn't need otherwise. An installed or portable copy's entry names the
//! executable by its path, and uninstalling removes the list
//! (platform/windows/installer.iss). The Store package's entry names the app, as
//! Microsoft has packages do
//! (<https://learn.microsoft.com/windows/apps/develop/windows-integration/jump-list>),
//! since each version of a package has a folder of its own.

use crate::app_icon::{NEW_EMAIL_ICON, set_string};
use crate::mailto_links::MAILTO_OPTION;
use std::path::Path;
use std::time::Duration;
use windows::Foundation::Uri;
use windows::UI::StartScreen::{JumpList, JumpListItem, JumpListSystemGroupKind};
use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};
use windows::core::{HSTRING, Interface};
use windows_registry::{CURRENT_USER, Key};

/// The icon of the Store package's entry, from the package.
const PACKAGED_ICON: &str = "ms-appx:///Assets/NewEmail.png";

/// The Store package's key in the registry, which Windows keeps private to the
/// package and removes with it.
const PACKAGED_KEY: &str = r"Software\Flectar Mail";

/// The value with what the list was last written for.
const WRITTEN: &str = "JumpList";

/// How long the list waits after a start, whose own work comes first.
const WAIT: Duration = Duration::from_secs(3);

thread_local! {
    static WRITING: slint::Timer = slint::Timer::default();
}

/// Offer a new email as `title`, in the language the app has now.
pub(crate) fn offer_new_email(title: slint::SharedString) {
    WRITING.with(|writing| {
        writing.start(slint::TimerMode::SingleShot, WAIT, move || {
            let title = flectar_mail_core::mime::without_bidi_controls(&title).into_owned();
            // Off the UI thread, since the list is a file and Explorer
            // answers in its own time.
            let started = std::thread::Builder::new()
                .name("flectar-jump-list".into())
                .spawn(move || {
                    if let Err(error) = write(&title) {
                        tracing::debug!(%error, "jump list: could not offer a new email");
                    }
                });
            if let Err(error) = started {
                tracing::debug!(%error, "jump list: could not start its thread");
            }
        });
    });
}

fn write(title: &str) -> windows::core::Result<()> {
    let executable = std::env::current_exe()?;
    let copy = crate::notifications::unpackaged();
    let key = CURRENT_USER.create(match &copy {
        Some(copy) => copy.registration(),
        None => PACKAGED_KEY.to_owned(),
    })?;
    write_if_changed(&key, &contents(&executable, title), || {
        let Some(copy) = &copy else {
            return write_packaged(title);
        };
        // SAFETY: this thread's own apartment, which ends once everything made
        // in it is gone.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let written = write_unpackaged(copy.app_id, &executable, title);
            CoUninitialize();
            written
        }
    })
}

/// What the list says. A new version writes it anew, with what that version
/// puts in it, and brings back one that Windows lost.
fn contents(executable: &Path, title: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!("{version}|{}|{title}", executable.display())
}

/// Call `write` unless the list was last written for the same `contents`, which
/// `key` keeps.
fn write_if_changed(
    key: &Key,
    contents: &str,
    write: impl FnOnce() -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    match key.get_string(WRITTEN) {
        Ok(written) if written == contents => return Ok(()),
        // Forgotten until the list is written, so the next start makes up for
        // one that fails or is cut short.
        Ok(_) => key.remove_value(WRITTEN)?,
        Err(_) => {}
    }
    write()?;
    key.set_string(WRITTEN, contents)
}

/// What the entry starts the app with.
fn arguments() -> HSTRING {
    HSTRING::from(format!("{MAILTO_OPTION} mailto:"))
}

fn write_packaged(title: &str) -> windows::core::Result<()> {
    let task = JumpListItem::CreateWithArguments(&arguments(), &HSTRING::from(title))?;
    task.SetLogo(&Uri::CreateUri(&HSTRING::from(PACKAGED_ICON))?)?;
    let list = JumpList::LoadCurrentAsync()?.join()?;
    // No files that Windows would add on its own.
    list.SetSystemGroupKind(JumpListSystemGroupKind::None)?;
    let items = list.Items()?;
    items.Clear()?;
    items.Append(&task)?;
    list.SaveAsync()?.join()
}

/// # Safety
///
/// COM must be initialized on the calling thread.
unsafe fn write_unpackaged(
    app_id: &str,
    executable: &Path,
    title: &str,
) -> windows::core::Result<()> {
    // SAFETY: COM is initialized, as the caller ensures, and the strings end
    // in NUL and outlive their calls.
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        list.SetAppID(&HSTRING::from(app_id))?;
        let mut fits = 0;
        // What the user took off the list, which nobody can do with a task.
        let _: IObjectArray = list.BeginList(&mut fits)?;
        let tasks: IObjectCollection =
            CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;
        tasks.AddObject(&new_email(executable, title)?)?;
        list.AddUserTasks(&tasks)?;
        list.CommitList()
    }
}

/// The task as the list takes it, a shortcut with its title as a property.
///
/// # Safety
///
/// COM must be initialized on the calling thread.
unsafe fn new_email(executable: &Path, title: &str) -> windows::core::Result<IShellLinkW> {
    let executable = HSTRING::from(executable.as_os_str());
    // SAFETY: as above.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&executable)?;
        link.SetArguments(&arguments())?;
        // A negative index stands for the id of an icon.
        link.SetIconLocation(&executable, -i32::from(NEW_EMAIL_ICON))?;
        let properties: IPropertyStore = link.cast()?;
        set_string(&properties, &PKEY_Title, Some(title))?;
        properties.Commit()?;
        Ok(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_starts_the_app_with_a_new_message() {
        let program = Path::new(r"C:\Programs\Flectar Mail\flectar-mail.exe");
        // SAFETY: this thread's own apartment, and buffers with their lengths.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let task = new_email(program, "Neue E-Mail").unwrap();
            let mut text = [0_u16; 260];
            task.GetPath(&mut text, std::ptr::null_mut(), 0).unwrap();
            assert_eq!(read(&text), program.to_str().unwrap());
            task.GetArguments(&mut text).unwrap();
            let arguments = read(&text);
            let links = crate::mailto_links::launch_links(arguments.split(' ').map(Into::into));
            assert_eq!(links, Some(vec!["mailto:".to_owned()]));
            let mut icon = 0;
            task.GetIconLocation(&mut text, &mut icon).unwrap();
            assert_eq!(
                (read(&text).as_str(), icon),
                (program.to_str().unwrap(), -i32::from(NEW_EMAIL_ICON))
            );
            let title = task.cast::<IPropertyStore>().unwrap();
            let title = title.GetValue(&PKEY_Title).unwrap();
            assert_eq!(title.to_string(), "Neue E-Mail");
        }
    }

    #[test]
    fn the_list_is_written_only_when_it_changed() {
        // Never committed, so the user's registry stays as it is.
        let transaction = windows_registry::Transaction::new().unwrap();
        let key = CURRENT_USER
            .options()
            .read()
            .write()
            .create()
            .transaction(&transaction)
            .open(r"Software\Flectar Mail test")
            .unwrap();
        let writes = |contents: &str, works: bool| {
            let mut wrote = false;
            let done = write_if_changed(&key, contents, || {
                wrote = true;
                match works {
                    true => Ok(()),
                    false => Err(windows::Win32::Foundation::E_FAIL.into()),
                }
            });
            assert_eq!(done.is_ok(), works || !wrote);
            wrote
        };
        let program = Path::new(r"C:\Programs\Flectar Mail\flectar-mail.exe");
        let english = contents(program, "New email");
        assert!(writes(&english, true));
        assert!(!writes(&english, true));
        // Another language, and a portable copy that moved.
        let german = contents(program, "Neue E-Mail");
        assert!(writes(&german, true));
        assert!(!writes(&german, true));
        let moved = contents(Path::new(r"D:\Mail\flectar-mail.exe"), "Neue E-Mail");
        assert!(writes(&moved, true));
        // What failed is written at the next start, whatever that asks for.
        assert!(writes(&german, false));
        assert!(writes(&moved, true));
        assert!(!writes(&moved, true));
    }

    fn read(text: &[u16]) -> String {
        let end = text.iter().position(|&unit| unit == 0).unwrap();
        String::from_utf16(&text[..end]).unwrap()
    }
}
