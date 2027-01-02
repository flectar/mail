//! The times that Microsoft Graph gives as a `dateTimeTimeZone`, a date and
//! time with the name of its zone beside it
//! (https://learn.microsoft.com/graph/api/resources/datetimetimezone).
//! The page shows the time without an offset. Outlook also gives it with a
//! `Z`, next to a name of UTC that the page doesn't list (#2235).

use crate::calendar::windows_zones;
use serde_json::Value;

/// Asks for the times of events in UTC, which is what Outlook gives without
/// it too. A whole day starts at midnight in any zone.
pub(super) const IN_UTC: &str = r#"outlook.timezone="UTC""#;

/// What Outlook also calls UTC.
const MICROSOFT_UTC: &str = "tzone://Microsoft/Utc";

/// Milliseconds since the epoch of `date_time` in `zone`, a name that Windows
/// or the tz database has. An offset in the time itself says more than the
/// name beside it. None for a zone nobody knows, as its time could be any.
pub(crate) fn instant(date_time: &str, zone: &str) -> Option<i64> {
    let (text, zone) = (date_time.trim(), zone.trim());
    if let Ok(at) = text.parse::<jiff::Timestamp>() {
        return Some(at.as_millisecond());
    }
    let time = jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", text).ok()?;
    let clock = if zone.eq_ignore_ascii_case("UTC") || zone.eq_ignore_ascii_case(MICROSOFT_UTC) {
        jiff::tz::TimeZone::UTC
    } else {
        windows_zones::clock(zone).ok()?
    };
    Some(clock.to_timestamp(time).ok()?.as_millisecond())
}

/// The time of an event's `start` or `end`, in UTC when it names no zone, as
/// that is what was asked for (see [`IN_UTC`]).
pub(super) fn parse_graph_time(value: Option<&Value>) -> Option<i64> {
    let (date_time, zone) = parts(value?);
    instant(date_time?, zone.unwrap_or("UTC"))
}

/// The day of a whole-day event's `start` or `end`, as its midnight in UTC.
/// It is the day that is written there, whatever the zone beside it.
pub(super) fn graph_day(value: Option<&Value>) -> Option<i64> {
    let day: jiff::civil::Date = parts(value?).0?.trim().get(..10)?.parse().ok()?;
    let midnight = jiff::tz::TimeZone::UTC.to_timestamp(day.at(0, 0, 0, 0));
    Some(midnight.ok()?.as_millisecond())
}

fn parts(value: &Value) -> (Option<&str>, Option<&str>) {
    let text = |name| value.get(name).and_then(Value::as_str);
    let zone = text("timeZone").filter(|zone| !zone.trim().is_empty());
    (text("dateTime"), zone)
}

/// How a time that can't be read is written, for the log. It says neither the
/// time nor anything else of the event.
pub(super) fn form(value: Option<&Value>) -> String {
    let (date_time, zone) = value.map(parts).unwrap_or_default();
    let Some(date_time) = date_time else {
        return "no time".into();
    };
    let shape: String = date_time
        .chars()
        .take(40)
        .map(|c| match c {
            '0'..='9' => '0',
            'T' | 'Z' | '-' | '+' | ':' | '.' | ' ' => c,
            _ => '?',
        })
        .collect();
    let zone = match zone {
        None => "no zone",
        Some(zone) if windows_zones::clock(zone).is_ok() => "a known zone",
        Some(zone) if zone.eq_ignore_ascii_case(MICROSOFT_UTC) => "a known zone",
        Some(_) => "an unknown zone",
    };
    format!("{shape} in {zone}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ms(text: &str) -> i64 {
        text.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn a_time_is_read_in_every_form_outlook_gives() {
        let at = Some(ms("2030-05-14T09:30:00Z"));
        for (date_time, zone) in [
            // As the page on the type has it.
            ("2030-05-14T09:30:00.0000000", "UTC"),
            ("2030-05-14T09:30:00", "utc"),
            ("2030-05-14T09:30:00", "Etc/UTC"),
            // As Microsoft 365 gives it.
            ("2030-05-14T09:30:00.0000000Z", "tzone://Microsoft/Utc"),
            ("2030-05-14T09:30:00.0000000", "tzone://Microsoft/Utc"),
            ("2030-05-14T09:30:00Z", "UTC"),
            // With an offset, which settles it.
            ("2030-05-14T11:30:00+02:00", "UTC"),
            ("2030-05-14T05:30:00.0000000-04:00", "Eastern Standard Time"),
            ("2030-05-14T09:30:00Z", "tzone://Microsoft/Custom"),
            // In another zone, by either of its names, in summer.
            ("2030-05-14T11:30:00.0000000", "Romance Standard Time"),
            ("2030-05-14T11:30:00", "Europe/Copenhagen"),
            ("2030-05-14T02:30:00", "Pacific Standard Time"),
        ] {
            assert_eq!(instant(date_time, zone), at, "{date_time} {zone}");
        }
        // The same clock is an hour off in winter.
        assert_eq!(
            instant("2030-01-14T10:30:00", "Romance Standard Time"),
            Some(ms("2030-01-14T09:30:00Z"))
        );
    }

    #[test]
    fn a_time_in_an_unknown_zone_is_not_taken_for_utc() {
        for zone in ["tzone://Microsoft/Custom", "Mars/Olympus", ""] {
            assert_eq!(instant("2030-05-14T09:30:00", zone), None, "{zone}");
        }
        for text in ["", "soon", "2030-05-14", "2030-13-14T09:30:00", "09:30:00"] {
            assert_eq!(instant(text, "UTC"), None, "{text}");
        }
    }

    #[test]
    fn a_whole_day_is_the_day_that_is_written() {
        let day = Some(ms("2030-05-14T00:00:00Z"));
        for (date_time, zone) in [
            ("2030-05-14T00:00:00.0000000", "UTC"),
            ("2030-05-14T00:00:00.0000000Z", "tzone://Microsoft/Utc"),
            ("2030-05-14T00:00:00.0000000", "New Zealand Standard Time"),
            ("2030-05-14T00:00:00+02:00", "tzone://Microsoft/Custom"),
        ] {
            let value = json!({ "dateTime": date_time, "timeZone": zone });
            assert_eq!(graph_day(Some(&value)), day, "{date_time} {zone}");
        }
        assert_eq!(graph_day(Some(&json!({ "dateTime": "soon" }))), None);
        assert_eq!(graph_day(None), None);
    }

    #[test]
    fn the_log_tells_how_a_time_is_written_but_not_the_time() {
        let form = |value| form(Some(&value));
        assert_eq!(
            form(json!({ "dateTime": "2030-05-14T09:30", "timeZone": "UTC" })),
            "0000-00-00T00:00 in a known zone"
        );
        assert_eq!(
            form(json!({ "dateTime": "14 May, Ana", "timeZone": "Ana's" })),
            "00 ???? ??? in an unknown zone"
        );
        assert_eq!(form(json!({ "timeZone": "UTC" })), "no time");
        assert_eq!(super::form(None), "no time");
    }
}
