//! The folders that the Flatpak shares with the rest of the computer. A
//! folder that it doesn't share exists only in the sandbox, as the home folder
//! does without a share, or is a folder of the app under another path, as
//! `/tmp` and `/var/data` are. The user never sees a file there.

use super::shell_word;
use std::path::Path;

/// Tells if the Flatpak shares `place` with the rest of the computer, at the
/// same path. `place` has its links resolved. Outside the Flatpak, each
/// place is shared.
pub(super) fn shares(place: &Path) -> bool {
    #[cfg(linux_desktop)]
    if let Some(shared) = Shared::read() {
        return shared.contains(place);
    }
    let _ = place;
    true
}

/// The command that shares `folder` with the Flatpak with the app id
/// `app_id`, for the user to run. Flatpak reads a colon in the folder as the
/// start of a suffix such as `:ro`, so a colon gets a backslash.
pub(super) fn share_command(app_id: &str, folder: &Path, read_only: bool) -> String {
    let folder = folder
        .to_string_lossy()
        .replace('\\', r"\\")
        .replace(':', r"\:");
    let suffix = if read_only { ":ro" } else { "" };
    format!(
        "flatpak override --user --filesystem={}{suffix} {app_id}",
        shell_word(&folder)
    )
}

/// What the Flatpak shares, from the `[Context]` group of `/.flatpak-info`.
#[cfg(linux_desktop)]
struct Shared {
    /// The folders of the host's root, as `host` shares them.
    host: bool,
    /// The other shared folders, with their links resolved.
    folders: Vec<std::path::PathBuf>,
}

#[cfg(linux_desktop)]
impl Shared {
    /// What this Flatpak shares, or `None` outside the Flatpak.
    fn read() -> Option<Self> {
        let info = std::fs::read_to_string("/.flatpak-info").ok()?;
        let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
        // Flatpak writes this file for the sandbox, with the folders such as
        // Downloads that it shares.
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let user_dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
        Some(Self::new(&grants(&info), &home, &user_dirs, |folder| {
            std::fs::canonicalize(folder).ok()
        }))
    }

    /// What the `grants` of `filesystems` share. `resolve` resolves the
    /// links in a folder, and gives `None` for a folder that isn't there.
    fn new(
        grants: &[String],
        home: &Path,
        user_dirs: &str,
        resolve: impl Fn(&Path) -> Option<std::path::PathBuf>,
    ) -> Self {
        let mut host = false;
        let mut folders = Vec::new();
        for grant in grants {
            let folder = if grant == "host" {
                host = true;
                Some(home.to_owned())
            } else if grant == "home" {
                Some(home.to_owned())
            } else if let Some(folder) = grant.strip_prefix("~/") {
                Some(home.join(folder))
            } else if grant.starts_with('/') {
                Some(grant.into())
            } else {
                user_dir(grant, home, user_dirs)
            };
            folders.extend(folder.and_then(|folder| resolve(&folder)));
        }
        Self { host, folders }
    }

    fn contains(&self, place: &Path) -> bool {
        (self.host && host_shares(place))
            || self.folders.iter().any(|folder| place.starts_with(folder))
    }
}

/// The names in the host's root that `host` doesn't share, because the
/// sandbox has its own: `dont_mount_in_root` of Flatpak.
#[cfg(linux_desktop)]
const NOT_FROM_HOST: &[&str] = &[
    "app", "bin", "boot", "dev", "efi", "etc", "lib", "lib32", "lib64", "proc", "root", "run",
    "sbin", "sys", "tmp", "usr", "var",
];

/// Tells if `host` shares `place`: the folders of the host's root other
/// than those of the sandbox, and the drives in `/run/media`.
#[cfg(linux_desktop)]
fn host_shares(place: &Path) -> bool {
    let Some(first) = place
        .strip_prefix("/")
        .ok()
        .and_then(|rest| rest.iter().next())
    else {
        return false;
    };
    !NOT_FROM_HOST.iter().any(|name| first == *name) || place.starts_with("/run/media")
}

/// The places of the `filesystems` key in `info`, as Flatpak writes them:
/// `host`, `home`, `~/Bills`, `/mnt/data`, `xdg-download` and the like.
#[cfg(linux_desktop)]
fn grants(info: &str) -> Vec<String> {
    let mut group = "";
    for line in info.lines().map(str::trim) {
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            group = name;
        } else if group == "Context"
            && let Some((key, value)) = line.split_once('=')
            && key.trim_end() == "filesystems"
        {
            return list(value.trim_start())
                .iter()
                .filter_map(|grant| place(grant))
                .collect();
        }
    }
    Vec::new()
}

/// The items of a list in a key file, with its escapes read.
#[cfg(linux_desktop)]
fn list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut item = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('s') => item.push(' '),
                Some('n') => item.push('\n'),
                Some('t') => item.push('\t'),
                Some('r') => item.push('\r'),
                Some(c) => item.push(c),
                None => {}
            },
            ';' => items.push(std::mem::take(&mut item)),
            c => item.push(c),
        }
    }
    if !item.is_empty() {
        items.push(item);
    }
    items
}

/// The place of a grant such as `~/Bills:ro`. A colon with no backslash
/// before it starts the suffix. A grant with `!` keeps a place out, and the
/// file has none of these.
#[cfg(linux_desktop)]
fn place(grant: &str) -> Option<String> {
    if grant.starts_with('!') {
        return None;
    }
    let mut place = String::new();
    let mut chars = grant.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => place.extend(chars.next()),
            ':' => break,
            c => place.push(c),
        }
    }
    Some(place)
}

/// The folder of a grant such as `xdg-download` or `xdg-documents/Bills`,
/// from `user-dirs.dirs`, read as GLib reads it. The folders that
/// `xdg-config`, `xdg-data` and `xdg-cache` share are hidden, thus closed to
/// agents anyway, and `xdg-run` has the sockets of the session.
#[cfg(linux_desktop)]
fn user_dir(grant: &str, home: &Path, user_dirs: &str) -> Option<std::path::PathBuf> {
    let (name, rest) = grant.split_once('/').unwrap_or((grant, ""));
    let key = match name {
        "xdg-desktop" => "XDG_DESKTOP_DIR",
        "xdg-documents" => "XDG_DOCUMENTS_DIR",
        "xdg-download" => "XDG_DOWNLOAD_DIR",
        "xdg-music" => "XDG_MUSIC_DIR",
        "xdg-pictures" => "XDG_PICTURES_DIR",
        "xdg-public-share" => "XDG_PUBLICSHARE_DIR",
        "xdg-templates" => "XDG_TEMPLATES_DIR",
        "xdg-videos" => "XDG_VIDEOS_DIR",
        _ => return None,
    };
    let blank = [' ', '\t'];
    // The last line for the key counts.
    let folder = user_dirs.lines().rev().find_map(|line| {
        let value = line
            .trim_start_matches(blank)
            .strip_prefix(key)?
            .trim_start_matches(blank)
            .strip_prefix('=')?
            .trim_start_matches(blank)
            .strip_prefix('"')?;
        let (value, _) = value.rsplit_once('"')?;
        match value.strip_prefix("$HOME") {
            Some(relative) => Some(home.join(relative.trim_start_matches('/'))),
            None if value.starts_with('/') => Some(value.into()),
            None => None,
        }
    })?;
    // A user turns a folder off with the home folder, and Flatpak then
    // shares nothing for it.
    (folder != home).then(|| folder.join(rest.trim_start_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder is one word for the shell and one place for Flatpak.
    #[test]
    fn the_command_shares_the_folder_as_it_is() {
        let folder = Path::new("/home/alex/Bills");
        assert_eq!(
            share_command("com.flectar.mail", folder, false),
            "flatpak override --user --filesystem=/home/alex/Bills com.flectar.mail"
        );
        assert_eq!(
            share_command("com.flectar.mail", folder, true),
            "flatpak override --user --filesystem=/home/alex/Bills:ro com.flectar.mail"
        );
        if !cfg!(windows) {
            assert_eq!(
                share_command("com.flectar.mail", Path::new("/home/alex/Q3: Alex's"), true),
                r"flatpak override --user --filesystem='/home/alex/Q3\: Alex'\''s':ro com.flectar.mail"
            );
        }
    }

    #[cfg(linux_desktop)]
    const INFO: &str = "[Application]
name=com.flectar.mail
runtime=runtime/org.gnome.Platform/x86_64/49

[Instance]
instance-path=/home/alex/.var/app/com.flectar.mail

[Context]
shared=network;ipc;
sockets=wayland;fallback-x11;
filesystems=xdg-download;~/Bills:ro;/mnt/Q3\\\\: plans:create;xdg-documents/Taxes;xdg-run/pipewire-0;xdg-config/fontconfig:ro;!~/Private;

[Session Bus Policy]
org.freedesktop.secrets=talk
";

    #[cfg(linux_desktop)]
    #[test]
    fn the_places_come_from_the_context_group() {
        assert_eq!(
            grants(INFO),
            [
                "xdg-download",
                "~/Bills",
                "/mnt/Q3: plans",
                "xdg-documents/Taxes",
                "xdg-run/pipewire-0",
                "xdg-config/fontconfig",
            ]
        );
        assert!(grants("[Context]\nshared=network;\n").is_empty());
        assert!(grants("[Environment]\nfilesystems=home;\n").is_empty());
    }

    /// The links in a shared folder are resolved, and a missing folder isn't
    /// shared.
    #[cfg(linux_desktop)]
    #[test]
    fn only_the_folders_the_user_shares_take_files() {
        let home = Path::new("/home/alex");
        let user_dirs = "# Written by xdg-user-dirs-update
XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"
XDG_DOCUMENTS_DIR=\"/data/Documents/\"
XDG_DOCUMENTS_DIR=\"$HOME/Documents\"
XDG_MUSIC_DIR=\"$HOME\"
";
        let resolve = |folder: &Path| -> Option<std::path::PathBuf> {
            let folder = folder.to_string_lossy();
            match folder.as_ref() {
                "/home/alex/Bills" => Some("/data/Bills".into()),
                "/mnt/missing" => None,
                _ => Some(folder.trim_end_matches('/').into()),
            }
        };
        let owned = |grants: &[&str]| {
            grants
                .iter()
                .map(|grant| (*grant).to_owned())
                .collect::<Vec<_>>()
        };
        let shared = Shared::new(
            &owned(&[
                "xdg-download",
                "~/Bills",
                "xdg-documents/Taxes",
                "xdg-music",
                "/mnt/missing",
                "xdg-run/pipewire-0",
            ]),
            home,
            user_dirs,
            resolve,
        );
        for place in [
            "/home/alex/Downloads",
            "/home/alex/Downloads/Invoices/plan.pdf",
            "/data/Bills",
            "/home/alex/Documents/Taxes",
        ] {
            assert!(shared.contains(Path::new(place)), "{place}");
        }
        for place in [
            "/home/alex",
            "/home/alex/Documents",
            "/home/alex/Bills",
            "/home/alex/DownloadsOld",
            "/mnt/missing",
            "/tmp",
            "/var/data/flectar-mail",
            "/run/user/1000/pipewire-0",
            "/",
        ] {
            assert!(!shared.contains(Path::new(place)), "{place}");
        }

        let shared = Shared::new(&owned(&["home"]), home, "", resolve);
        assert!(shared.contains(Path::new("/home/alex")));
        assert!(!shared.contains(Path::new("/mnt/data")));
        assert!(
            !Shared::new(&[], home, user_dirs, resolve).contains(Path::new("/home/alex/Downloads"))
        );
    }

    /// `host` shares the host's root and home, but not the folders that the
    /// sandbox has of its own.
    #[cfg(linux_desktop)]
    #[test]
    fn the_host_share_leaves_out_the_folders_of_the_sandbox() {
        let home = Path::new("/var/home/alex");
        let shared = Shared::new(&["host".to_owned()], home, "", |folder| Some(folder.into()));
        for place in [
            "/var/home/alex/Documents",
            "/home/sam",
            "/mnt/data",
            "/media/usb",
            "/opt/tools",
            "/run/media/alex/USB",
        ] {
            assert!(shared.contains(Path::new(place)), "{place}");
        }
        for place in [
            "/tmp",
            "/var/tmp",
            "/var/data",
            "/run/user/1000",
            "/usr/share",
            "/etc",
            "/",
        ] {
            assert!(!shared.contains(Path::new(place)), "{place}");
        }
    }
}
