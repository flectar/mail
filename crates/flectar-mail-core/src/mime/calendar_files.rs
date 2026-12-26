//! The calendars a message carries (#260): an invitation's text/calendar
//! part (RFC 6047), and calendar files such as tickets and bookings, which
//! senders often attach with a type that says nothing.

use std::collections::BTreeSet;

/// The largest calendar file, decoded, that is read for its events. The
/// rest of a message's files download only when they're opened; a ticket
/// or a booking takes a few kilobytes, and a year of a club's fixtures a
/// few hundred.
pub(crate) const CALENDAR_FILE_LIMIT: u64 = 1024 * 1024;

/// How a part carries a calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CalendarPart {
    /// text/calendar, the type of invitations, their answers and events
    /// shared by mail (RFC 6047 section 2.4).
    Declared,
    /// A file: application/ics, the type Google attaches a copy of its
    /// invitations with, or a file named as a calendar whose type says
    /// nothing, such as application/octet-stream, which Thunderbird reads by
    /// its name. Its contents must start as a calendar's do.
    File,
}

impl CalendarPart {
    /// Whether a part of `size` bytes, decoded, is read for its events.
    pub(crate) fn reads(self, size: u64) -> bool {
        self == Self::Declared || size <= CALENDAR_FILE_LIMIT
    }
}

/// How the part of type `media_type`, named `filename`, carries a calendar,
/// if it does. A name counts only for a type that says nothing: RFC 6047
/// section 2.6 has a part handled by its type, not by the name it gives.
pub(crate) fn calendar_part(media_type: &str, filename: Option<&str>) -> Option<CalendarPart> {
    let media_type = media_type.trim();
    if media_type.eq_ignore_ascii_case("text/calendar") {
        return Some(CalendarPart::Declared);
    }
    if media_type.eq_ignore_ascii_case("application/ics") {
        return Some(CalendarPart::File);
    }
    // The types Thunderbird gives a part a type by its name for.
    let generic = media_type.is_empty()
        || media_type.eq_ignore_ascii_case("application/octet-stream")
        || media_type.eq_ignore_ascii_case("application/x-unknown-content-type");
    // The names Gecko knows calendars by, but .ifb, which holds free and
    // busy times rather than events.
    let named = filename
        .and_then(|name| name.trim_end().rsplit_once('.'))
        .is_some_and(|(_, extension)| {
            ["ics", "ical", "icalendar"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
    (generic && named).then_some(CalendarPart::File)
}

/// A message's calendars as its parts are read: its text/calendar parts
/// first, then its calendar files, without the copies of one another.
#[derive(Debug, Default)]
pub(crate) struct Calendars {
    declared: Vec<String>,
    files: Vec<String>,
}

impl Calendars {
    /// Add `text`, a part that carries a calendar as `part` says. A file
    /// counts only when it starts as a calendar does.
    pub(crate) fn add(&mut self, part: CalendarPart, text: String) {
        match part {
            CalendarPart::Declared => self.declared.push(text),
            CalendarPart::File if super::decoded_looks_like_calendar(text.as_bytes()) => {
                self.files.push(text);
            }
            CalendarPart::File => {}
        }
    }

    /// The calendars, the copies of one before left out. Google attaches
    /// each invitation again as invite.ics, and other senders a calendar
    /// file beside the part: one about the same events as a calendar
    /// before it is a copy. text/calendar parts come first, so the copy
    /// left out is the file.
    pub(crate) fn into_vec(self) -> Vec<String> {
        let mut all = self.declared;
        all.extend(self.files);
        without_copies(all)
    }
}

/// `calendars` without those about the same events, by UID, as one before
/// them. A calendar without an event read from it stays, as it was.
fn without_copies(calendars: Vec<String>) -> Vec<String> {
    let mut seen: Vec<BTreeSet<String>> = Vec::new();
    calendars
        .into_iter()
        .filter(|calendar| {
            let uids: BTreeSet<String> = crate::calendar::parse_ics(calendar)
                .into_iter()
                .map(|event| event.uid)
                .collect();
            if uids.is_empty() {
                return true;
            }
            if seen.contains(&uids) {
                return false;
            }
            seen.push(uids);
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calendar(method: &str, uids: &[&str]) -> String {
        let mut text = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\n");
        for uid in uids {
            text.push_str(&format!(
                "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20270115T190000Z\r\nSUMMARY:{uid}\r\nEND:VEVENT\r\n"
            ));
        }
        text.push_str("END:VCALENDAR\r\n");
        text
    }

    #[test]
    fn calendars_are_known_by_type_and_files_without_one_by_name() {
        use CalendarPart::{Declared, File};
        let cases = [
            ("text/calendar", None, Some(Declared)),
            ("TEXT/Calendar", Some("invite.ics"), Some(Declared)),
            ("application/ics", Some("invite.ics"), Some(File)),
            ("application/ics", None, Some(File)),
            ("application/octet-stream", Some("Ticket.ICS"), Some(File)),
            (
                "application/octet-stream",
                Some("booking.ical "),
                Some(File),
            ),
            (
                "application/x-unknown-content-type",
                Some("a.icalendar"),
                Some(File),
            ),
            ("", Some("event.ics"), Some(File)),
            // A name doesn't make a part of another type a calendar.
            ("text/plain", Some("event.ics"), None),
            ("application/pdf", Some("ticket.ics"), None),
            ("application/x-msdownload", Some("invite.ics"), None),
            // Free and busy times, a file without the name, and other files.
            ("application/octet-stream", Some("busy.ifb"), None),
            ("application/octet-stream", Some("ics"), None),
            ("application/octet-stream", Some("notes.txt"), None),
            ("application/octet-stream", None, None),
        ];
        for (media_type, filename, expected) in cases {
            assert_eq!(
                calendar_part(media_type, filename),
                expected,
                "{media_type} {filename:?}"
            );
        }
    }

    #[test]
    fn files_past_the_limit_are_left_alone_and_invitations_never() {
        assert!(CalendarPart::File.reads(CALENDAR_FILE_LIMIT));
        assert!(!CalendarPart::File.reads(CALENDAR_FILE_LIMIT + 1));
        assert!(CalendarPart::Declared.reads(u64::MAX));
    }

    #[test]
    fn invitations_come_before_files_and_copies_are_left_out() {
        let invitation = calendar("REQUEST", &["a@example.com"]);
        let tickets = calendar("PUBLISH", &["t1@example.com", "t2@example.com"]);
        let mut calendars = Calendars::default();
        // Google's invite.ics, with lines ending in LF, comes before the
        // invitation it copies.
        calendars.add(CalendarPart::File, invitation.replace("\r\n", "\n"));
        calendars.add(CalendarPart::File, tickets.clone());
        calendars.add(CalendarPart::Declared, invitation.clone());
        // The tickets again, the other way round, and a file that isn't a
        // calendar at all.
        calendars.add(
            CalendarPart::File,
            calendar("PUBLISH", &["t2@example.com", "t1@example.com"]),
        );
        calendars.add(CalendarPart::File, "PK\u{3}\u{4} not a calendar".into());
        assert_eq!(calendars.into_vec(), [invitation, tickets]);
    }

    #[test]
    fn a_file_may_start_with_a_byte_order_mark_and_blank_lines() {
        let mut calendars = Calendars::default();
        let text = format!("\u{feff}\r\n{}", calendar("PUBLISH", &["x@example.com"]));
        calendars.add(CalendarPart::File, text.clone());
        assert_eq!(calendars.into_vec(), [text]);
    }

    #[test]
    fn calendars_without_events_read_from_them_stay() {
        let todo = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        assert_eq!(without_copies(vec![todo.into(), todo.into()]), [todo, todo]);
    }
}
