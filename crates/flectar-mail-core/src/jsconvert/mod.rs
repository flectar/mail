//! What converting JSContact cards from and to vCard (RFC 9555) and
//! JSCalendar objects from and to iCalendar (draft-ietf-calext-jscalendar-
//! icalendar) share: content lines, and JSON pointers as PatchObject keys
//! and as the paths of JSPROP lines.

pub(crate) mod line;
pub(crate) mod patch;

/// Whether `value` is an Id of JSContact (RFC 9553 section 1.4.1) and
/// JSCalendar (version 2.0, section 1.5.1), which is also the syntax of a
/// vCard PROP-ID (RFC 9554 section 4.7): 1 to 255 characters of the
/// base64url alphabet.
pub(crate) fn is_id(value: &str) -> bool {
    (1..=255).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
