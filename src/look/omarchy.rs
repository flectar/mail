//! The colors of the Omarchy theme the system shows, for the Omarchy look.
//!
//! Omarchy keeps the theme in use in one directory: `current/theme` under
//! `~/.local/state/omarchy` since 4.0, and under `~/.config/omarchy` from 3.3
//! to 3.8. Its `colors.toml` holds the palette that Omarchy's own templates
//! turn into the settings of each program, and `omarchy-theme-set` puts a new
//! directory in its place when the theme changes.
//!
//! The file is read much as Omarchy's `omarchy-theme-color` reads it: a
//! `key = value` on each line, the short and terminal names older themes
//! use, and the theme's mode from its `mode`, a `light.mode` file beside it,
//! or how light its background is. A value that is no `#rrggbb` color counts
//! as missing, where Omarchy hands it on as it is. Content sits on
//! `background` and the window around it on `dark_background`, as in
//! Omarchy's Qt colors.

use flectar_mail_core::tasks::SpawnTask as _;
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Red, green and blue.
pub(crate) type Rgb = [u8; 3];

/// The file of a theme that holds its colors.
const COLORS: &str = "colors.toml";
/// Marks a light theme that doesn't name its mode, beside its colors.
const LIGHT_MARKER: &str = "light.mode";
/// A palette is a few hundred bytes. Nothing larger is one.
const LARGEST_COLORS_FILE: u64 = 64 * 1024;
/// The primary color of a theme without an accent: Flectar Mail's own.
const DEFAULT_PRIMARY: Rgb = [0x09, 0x69, 0xda];

/// The colors the interface takes from a theme: the five a custom palette
/// has, and whether they make a dark theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Palette {
    pub(crate) dark: bool,
    pub(crate) primary: Rgb,
    pub(crate) page: Rgb,
    pub(crate) surface: Rgb,
    pub(crate) text: Rgb,
    pub(crate) border: Rgb,
}

impl Palette {
    /// The palette `colors` describes, the text of a theme's `colors.toml`.
    /// `light_marker` is whether a `light.mode` file sits beside it. `None`
    /// when it names no background or no text color to draw with.
    pub(crate) fn parse(colors: &str, light_marker: bool) -> Option<Self> {
        let values = values(colors);
        let color = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| values.get(name).and_then(|value| parse_color(value)))
        };
        let surface = color(&["background", "bg", "color0"])?;
        let foreground = color(&["foreground", "fg", "color7"])?;
        let named = ["mode", "theme_type"]
            .iter()
            .find_map(|name| values.get(name).filter(|mode| !mode.is_empty()));
        let dark = match named {
            // Omarchy takes a named mode as it is, and what isn't "light"
            // shows as a dark theme.
            Some(&mode) => mode != "light",
            // And so it tells a light background from a dark one.
            None => {
                !light_marker && surface.iter().map(|&part| u32::from(part)).sum::<u32>() <= 382
            }
        };
        // Themes name their strongest text color apart. Whichever reads
        // better on the background is the one titles take, and softer text
        // is mixed from it.
        let bright = color(&["bright_foreground", "bright_fg", "color15"]).unwrap_or(foreground);
        let text = if contrast(bright, surface) >= contrast(foreground, surface) {
            bright
        } else {
            foreground
        };
        // Omarchy darkens the background by a quarter for a theme that names
        // no darker one. That suits a dark theme. On a light one it turns
        // the window gray, so a light theme takes the step its built-in
        // themes take.
        let page = color(&["dark_background", "dark_bg"])
            .unwrap_or_else(|| mix(surface, [0; 3], if dark { 25 } else { 5 }));
        Some(Self {
            dark,
            primary: color(&["accent", "color4", "blue"]).unwrap_or(DEFAULT_PRIMARY),
            page,
            surface,
            text,
            // A theme's selection color is its accent as often as a quiet
            // gray, so the divider is the text color over the background, as
            // faint as Flectar Mail's own.
            border: mix(surface, text, if dark { 8 } else { 17 }),
        })
    }
}

/// Every `key = value` of `colors`, with the quotes around either removed.
/// A line that is anything else, such as a comment, names no color the
/// palette asks for.
fn values(colors: &str) -> HashMap<&str, &str> {
    colors
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim().trim_matches(['"', '\'']);
            let value = match value.find(['"', '\'']) {
                // What the first pair of quotes holds, which leaves out a
                // comment after it.
                Some(start) => {
                    let quoted = &value[start + 1..];
                    &quoted[..quoted.find(['"', '\'']).unwrap_or(quoted.len())]
                }
                None => value.trim(),
            };
            Some((key, value))
        })
        .collect()
}

/// A color as Omarchy's themes write one: `#rrggbb`.
fn parse_color(value: &str) -> Option<Rgb> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// `color` with `percent` of `other` mixed in, rounded as Omarchy rounds its
/// own shades.
fn mix(color: Rgb, other: Rgb, percent: u32) -> Rgb {
    std::array::from_fn(|channel| {
        let mixed =
            u32::from(color[channel]) * (100 - percent) + u32::from(other[channel]) * percent + 50;
        (mixed / 100) as u8
    })
}

/// The WCAG contrast ratio of two colors.
fn contrast(first: Rgb, second: Rgb) -> f32 {
    fn luminance(color: Rgb) -> f32 {
        let linear = |channel: u8| {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color[0]) + 0.7152 * linear(color[1]) + 0.0722 * linear(color[2])
    }
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// Where this system's Omarchy keeps the theme in use and its notes about
/// it, and that theme's palette. `None` on a system without Omarchy, or with
/// one from before its themes named their colors.
pub(crate) fn current() -> Option<(PathBuf, Palette)> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [".local/state/omarchy/current", ".config/omarchy/current"]
        .into_iter()
        .find_map(|directory| {
            let current = home.join(directory);
            let palette = read(&current)?;
            Some((current, palette))
        })
}

/// The palette of the theme in `current`. `None` while Omarchy is putting
/// another theme in its place, when the one shown stays.
pub(crate) fn read(current: &Path) -> Option<Palette> {
    let theme = current.join("theme");
    let mut colors = String::new();
    std::fs::File::open(theme.join(COLORS))
        .ok()?
        .take(LARGEST_COLORS_FILE)
        .read_to_string(&mut colors)
        .ok()?;
    Palette::parse(&colors, theme.join(LIGHT_MARKER).exists())
}

/// Follows a directory for as long as it lives.
pub(crate) struct Watch(tokio::task::JoinHandle<()>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Call `changed` whenever something new lands in `current`. Omarchy moves a
/// theme it staged beside the current one over it, and then writes its notes
/// about the theme, so both tell that the theme changed. `changed` runs on
/// one of the runtime's threads, and may run more than once for one change.
///
/// The directory is followed where it is now. Should Omarchy move it, as its
/// update to 4.0 does, or make it anew, the theme shown stays, and the next
/// start follows it again.
pub(crate) fn watch(
    current: &Path,
    runtime: &tokio::runtime::Handle,
    changed: impl Fn() + Send + 'static,
) -> Option<Watch> {
    let path = std::ffi::CString::new(current.as_os_str().as_bytes()).ok()?;
    // SAFETY: inotify_init1 takes no pointers. A descriptor it returns is
    // open, and nothing else owns it.
    let inotify = unsafe {
        let descriptor = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if descriptor < 0 {
            return None;
        }
        OwnedFd::from_raw_fd(descriptor)
    };
    // SAFETY: the descriptor is open, and the path is a C string that lives
    // through the call.
    let watching = unsafe {
        libc::inotify_add_watch(
            inotify.as_raw_fd(),
            path.as_ptr(),
            libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_ONLYDIR,
        )
    };
    if watching < 0 {
        return None;
    }
    Some(Watch(runtime.spawn_task(async move {
        // SAFETY: the descriptor stays open and the same for as long as its
        // owner lives, which the registration holds.
        let registered = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(inotify, tokio::io::Interest::READABLE)
        };
        let Ok(inotify) = registered else {
            return;
        };
        // Which entry changed doesn't matter, so the events are only taken
        // off the queue.
        let mut events = [0u8; 4096];
        loop {
            let Ok(mut ready) = inotify.readable().await else {
                return;
            };
            let read = ready.try_io(|inotify| {
                // SAFETY: the buffer is writable for the length passed.
                let read = unsafe {
                    libc::read(
                        inotify.as_raw_fd(),
                        events.as_mut_ptr().cast(),
                        events.len(),
                    )
                };
                if read < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
            match read {
                Ok(Ok(())) => changed(),
                Ok(Err(_)) => return,
                // Nothing to read after all.
                Err(_) => {}
            }
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Omarchy 4.6's Tokyo Night.
    const TOKYO_NIGHT: &str = r##"
mode = "dark"

accent = "#7aa2f7"
selection = "#292e42"
muted = "#414868"

background = "#1a1b26"
dark_background = "#13141c"
lighter_background = "#24283b"

foreground = "#a9b1d6"
bright_foreground = "#c0caf5"
"##;

    /// Omarchy 3.8's Catppuccin Latte, which a `light.mode` file marks light
    /// and whose selection is one of its accents.
    const LATTE_3: &str = r##"
accent = "#1e66f5"
cursor = "#dc8a78"
foreground = "#4c4f69"
background = "#eff1f5"
selection_foreground = "#eff1f5"
selection_background = "#dc8a78"

color0 = "#bcc0cc"
color4 = "#1e66f5"
color7 = "#5c5f77"
color8 = "#acb0be"
color15 = "#5c5f77"
"##;

    #[test]
    fn a_theme_gives_its_accent_its_backgrounds_and_its_strongest_text() {
        assert_eq!(
            Palette::parse(TOKYO_NIGHT, false),
            Some(Palette {
                dark: true,
                primary: [0x7a, 0xa2, 0xf7],
                page: [0x13, 0x14, 0x1c],
                surface: [0x1a, 0x1b, 0x26],
                text: [0xc0, 0xca, 0xf5],
                border: [0x27, 0x29, 0x37],
            })
        );
    }

    #[test]
    fn an_older_theme_reads_by_its_marker_and_derives_what_it_lacks() {
        let palette = Palette::parse(LATTE_3, true).unwrap();
        assert!(!palette.dark);
        assert_eq!(palette.primary, [0x1e, 0x66, 0xf5]);
        assert_eq!(palette.surface, [0xef, 0xf1, 0xf5]);
        // Of the two text colors, the one that reads better on the surface.
        assert_eq!(palette.text, [0x4c, 0x4f, 0x69]);
        // A step darker than the surface, and no gray window.
        assert_eq!(palette.page, [0xe3, 0xe5, 0xe9]);
        // Not the salmon selection.
        assert_eq!(palette.border, [0xd3, 0xd5, 0xdd]);
    }

    #[test]
    fn the_mode_falls_back_to_the_marker_and_then_to_the_background() {
        let light = "background = '#fafafa'\nforeground = '#101010'";
        let dark = "background = '#101010'\nforeground = '#fafafa'";
        assert!(!Palette::parse(light, false).unwrap().dark);
        assert!(Palette::parse(dark, false).unwrap().dark);
        assert!(!Palette::parse(dark, true).unwrap().dark);
        // A named mode wins over both.
        let named = format!("theme_type = \"dark\"\n{light}");
        assert!(Palette::parse(&named, true).unwrap().dark);
    }

    #[test]
    fn a_line_names_a_value_and_only_a_color_counts() {
        let colors = concat!(
            "# a comment = \"#ffffff\"\n",
            "[colors]\n",
            "\"bg\" = \"#101010\" # the short names of older themes\n",
            "fg = #EEEEEE\n",
            "accent = \"not a color\"\n",
            "blue = '#0000ff'\n",
        );
        let palette = Palette::parse(colors, false).unwrap();
        assert_eq!(palette.surface, [0x10; 3]);
        assert_eq!(palette.text, [0xee; 3]);
        // The accent that is no color leaves the theme's blue.
        assert_eq!(palette.primary, [0, 0, 0xff]);
        // A darker window for a dark theme that names none.
        assert_eq!(palette.page, [0x0c; 3]);
    }

    #[test]
    fn a_file_without_a_background_or_text_color_is_no_palette() {
        assert_eq!(Palette::parse("", false), None);
        assert_eq!(Palette::parse("background = \"#101010\"", false), None);
        assert_eq!(
            Palette::parse("background = \"#10101\"\nforeground = \"#eeeeee\"", false),
            None
        );
        assert_eq!(
            Palette::parse("background = \"101010\"\nforeground = \"#eeeeee\"", false),
            None
        );
        // Without an accent the primary color stays Flectar Mail's own.
        let plain = Palette::parse("background = \"#101010\"\nforeground = \"#eeeeee\"", false);
        assert_eq!(plain.unwrap().primary, DEFAULT_PRIMARY);
    }

    #[test]
    fn the_theme_in_use_is_read_from_its_directory() {
        let current = tempfile::tempdir().unwrap();
        assert_eq!(read(current.path()), None);
        let theme = current.path().join("theme");
        std::fs::create_dir(&theme).unwrap();
        assert_eq!(read(current.path()), None);
        // A background that is neither light nor dark at a glance.
        let colors = "background = \"#5c6370\"\nforeground = \"#101010\"";
        std::fs::write(theme.join(COLORS), colors).unwrap();
        assert!(read(current.path()).unwrap().dark);
        std::fs::write(theme.join(LIGHT_MARKER), "").unwrap();
        assert!(!read(current.path()).unwrap().dark);
    }

    #[test]
    fn a_new_theme_in_the_directory_is_told() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let current = tempfile::tempdir().unwrap();
        let (told, mut changes) = tokio::sync::mpsc::unbounded_channel();
        let watch = watch(current.path(), runtime.handle(), move || {
            let _ = told.send(());
        })
        .unwrap();

        // As omarchy-theme-set does: the new theme is staged beside the
        // current one and then moved over it.
        let staged = current.path().join("next-theme");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join(COLORS), TOKYO_NIGHT).unwrap();
        std::fs::rename(&staged, current.path().join("theme")).unwrap();
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), changes.recv())
                .await
                .expect("the move is told")
                .unwrap();
        });
        assert!(read(current.path()).unwrap().dark);

        // Its notes about the theme are written in place.
        while changes.try_recv().is_ok() {}
        std::fs::write(current.path().join("theme.name"), "tokyo-night").unwrap();
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), changes.recv())
                .await
                .expect("the note is told")
                .unwrap();
        });

        drop(watch);
    }
}
