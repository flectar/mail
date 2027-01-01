//! Formats beside plain text; the Slint text clipboard remains the fallback.
use std::sync::Arc;

#[cfg(desktop)]
thread_local! {
    static CLIPBOARD: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

pub fn set_html(html: &str, text: &str) -> bool {
    #[cfg(desktop)]
    return CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        #[cfg(target_os = "windows")]
        let text: &str = &with_crlf_line_ends(text);
        slot.as_mut()
            .is_some_and(|clipboard| clipboard.set_html(html, Some(text)).is_ok())
    });
    #[cfg(mobile)]
    crate::platform::set_clipboard_html(html, text)
}

/// `text` with CRLF line ends, as Windows apps read the text on the clipboard, and as the
/// Slint clipboard writes it there (`patches/slint-winit`).
#[cfg(any(target_os = "windows", test))]
fn with_crlf_line_ends(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

/// How long a copied secret stays on the clipboard, as password managers
/// clear theirs.
#[cfg(desktop)]
const SECRET_LIFETIME: std::time::Duration = std::time::Duration::from_secs(60);

/// Copy a secret, such as the recovery code, kept out of clipboard history,
/// clipboard managers and cloud clipboards where the system lets an app ask,
/// and take it off the clipboard after a minute unless something else was
/// copied meanwhile. False where only the Slint clipboard copies.
pub fn set_secret(text: &str) -> bool {
    #[cfg(desktop)]
    {
        let copied = CLIPBOARD.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = arboard::Clipboard::new().ok();
            }
            slot.as_mut().is_some_and(|clipboard| {
                let set = clipboard.set();
                #[cfg(target_os = "windows")]
                let set = {
                    use arboard::SetExtWindows;
                    set.exclude_from_monitoring()
                        .exclude_from_cloud()
                        .exclude_from_history()
                };
                #[cfg(target_os = "macos")]
                let set = {
                    use arboard::SetExtApple;
                    set.exclude_from_history()
                };
                #[cfg(linux_desktop)]
                let set = {
                    use arboard::SetExtLinux;
                    set.exclude_from_history()
                };
                set.text(text).is_ok()
            })
        });
        if copied {
            let text = text.to_owned();
            slint::Timer::single_shot(SECRET_LIFETIME, move || clear_secret(&text));
        }
        copied
    }
    #[cfg(mobile)]
    {
        let _ = text;
        false
    }
}

/// Take a secret off the clipboard, if it is still what the clipboard holds.
#[cfg(desktop)]
fn clear_secret(text: &str) {
    CLIPBOARD.with(|slot| {
        if let Some(clipboard) = slot.borrow_mut().as_mut()
            && clipboard.get_text().is_ok_and(|current| current == text)
        {
            let _ = clipboard.clear();
        }
    });
}

/// The HTML on the clipboard, which apps put there with the text they copy.
pub fn html() -> Option<String> {
    #[cfg(desktop)]
    return CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        slot.as_mut()?.get().html().ok()
    });
    #[cfg(mobile)]
    crate::platform::clipboard_html()
}

/// A picture on the clipboard, such as a screenshot, as a PNG file. A phone may
/// have it as a file of another kind that the composer takes.
pub fn picture() -> Option<Arc<[u8]>> {
    #[cfg(desktop)]
    return CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        let picture = slot.as_mut()?.get().image().ok()?;
        let pixels = image::RgbaImage::from_raw(
            u32::try_from(picture.width).ok()?,
            u32::try_from(picture.height).ok()?,
            picture.bytes.into_owned(),
        )?;
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(pixels)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .ok()?;
        Some(Arc::from(png))
    });
    #[cfg(mobile)]
    crate::platform::clipboard_picture()
}

pub fn set_primary(text: &str) {
    #[cfg(linux_desktop)]
    if !text.is_empty() {
        use arboard::SetExtLinux;
        CLIPBOARD.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = arboard::Clipboard::new().ok();
            }
            if let Some(clipboard) = slot.as_mut() {
                let _ = clipboard
                    .set()
                    .clipboard(arboard::LinuxClipboardKind::Primary)
                    .text(text);
            }
        });
    }
    #[cfg(not(linux_desktop))]
    let _ = text;
}

#[cfg(test)]
mod tests {
    #[test]
    fn text_for_windows_ends_its_lines_with_crlf() {
        assert_eq!(
            super::with_crlf_line_ends("one\ntwo\r\n\r\nthree\rfour"),
            "one\r\ntwo\r\n\r\nthree\r\nfour"
        );
    }
}
