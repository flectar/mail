//! What the clipboard holds beside the plain text that Slint copies and pastes.
//!
//! iOS asks people before an app reads what another one copied, but not while
//! Paste in the system's own menu, or its key, is at work. So read it only then.
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, ns_string};
use objc2_ui_kit::UIPasteboard;
use std::sync::Arc;

/// The HTML on the clipboard. Apps leave it there as UTF-8 or as a string.
pub(crate) fn clipboard_html() -> Option<String> {
    let html =
        UIPasteboard::generalPasteboard().valueForPasteboardType(ns_string!("public.html"))?;
    match html.downcast::<NSData>() {
        Ok(data) => String::from_utf8(data.to_vec()).ok(),
        Err(html) => html
            .downcast::<NSString>()
            .ok()
            .map(|html| html.to_string()),
    }
}

/// A picture on the clipboard, as the file it was copied from when that is one
/// the composer takes. Any other, such as a photo in HEIC, becomes a JPEG.
pub(crate) fn clipboard_picture() -> Option<Arc<[u8]>> {
    let clipboard = UIPasteboard::generalPasteboard();
    let files = [
        ns_string!("public.png"),
        ns_string!("public.jpeg"),
        ns_string!("com.compuserve.gif"),
        ns_string!("org.webmproject.webp"),
    ];
    let file = files
        .into_iter()
        .find_map(|kind| clipboard.dataForPasteboardType(kind));
    // SAFETY: only reads, on the main thread like everything else here.
    let file = file.or_else(|| unsafe { clipboard.image() }?.jpeg_representation(0.9));
    file.map(|file| Arc::from(file.to_vec()))
}

/// Copies text together with its formatting, for each app to take what it can.
pub(crate) fn set_clipboard_html(html: &str, text: &str) -> bool {
    // Apps that load it take it for Latin-1 unless it says so, as WebKit's own
    // copies do.
    let html = format!(r#"<meta charset="UTF-8">{html}"#);
    let html = NSData::with_bytes(html.as_bytes());
    let text = NSString::from_str(text);
    let values: [&AnyObject; 2] = [&html, &text];
    let item: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(
        &[
            ns_string!("public.html"),
            ns_string!("public.utf8-plain-text"),
        ],
        &values,
    );
    // SAFETY: the values are of the classes that UIKit has for these types.
    unsafe { UIPasteboard::generalPasteboard().setItems(&NSArray::from_retained_slice(&[item])) };
    true
}
