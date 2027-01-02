//! Microsoft Graph's Windows identifiers, from Unicode CLDR windowsZones.
//! See data/README.md for the pinned source, license and regeneration command.
use crate::error::{CoreError, Result};

const DATA: &str = include_str!("data/windows-zones.tsv");

fn rows() -> impl Iterator<Item = (&'static str, &'static str)> {
    DATA.lines().filter_map(|line| line.split_once('\t'))
}

/// Zones that Windows has since its updates of September and October 2026,
/// each with an older one whose clock is the same from November 2026 on, for
/// a server without that update. Winter dates before that are an hour off in
/// the older one.
const NEW_ZONES: [(&str, &str); 3] = [
    ("Alberta Standard Time", "Canada Central Standard Time"),
    ("British Columbia Standard Time", "Yukon Standard Time"),
    ("Manitoba Standard Time", "SA Pacific Standard Time"),
];

/// The older zone on the clock of `windows`, when that is a new one.
pub(crate) fn older_zone(windows: &str) -> Option<&'static str> {
    NEW_ZONES
        .into_iter()
        .find_map(|(new, older)| new.eq_ignore_ascii_case(windows).then_some(older))
}

fn unsupported(id: &str) -> CoreError {
    CoreError::Other(format!(
        "Outlook does not support the time zone {id:?}; choose a supported time zone"
    ))
}

pub(crate) fn graph_time_zone(id: &str) -> Result<String> {
    // Preserve known Windows identifiers, including UTC, exactly as Graph
    // expects them. Do not pass an arbitrary IANA name through optimistically.
    if let Some((windows, _)) = rows().find(|(windows, _)| windows.eq_ignore_ascii_case(id)) {
        return Ok(windows.into());
    }
    if let Some((windows, _)) = rows().find(|(_, names)| {
        names
            .split_whitespace()
            .any(|name| name.eq_ignore_ascii_case(id))
    }) {
        return Ok(windows.into());
    }
    // Resolve tzdb links such as US/Eastern and Asia/Kolkata. Exact CLDR
    // names above win: CLDR deliberately distinguishes e.g. Copenhagen from
    // Berlin, even when a tzdb distribution links their equivalent clocks.
    let zone = jiff::tz::db().get(id).map_err(|_| unsupported(id))?;
    let primary = zone.primary_iana_name().ok_or_else(|| unsupported(id))?;
    rows()
        .find_map(|(windows, names)| {
            names
                .split_whitespace()
                .any(|name| {
                    jiff::tz::db()
                        .get(name)
                        .ok()
                        .is_some_and(|zone| zone.primary_iana_name() == Some(primary))
                })
                .then(|| windows.to_owned())
        })
        .ok_or_else(|| unsupported(id))
}

/// Keep recurrence calculations in the actual IANA clock, not the Windows
/// mapping's representative city. A Windows input uses CLDR's territory 001
/// representative (the first name on its checked-in row).
pub(crate) fn clock(id: &str) -> Result<jiff::tz::TimeZone> {
    if let Ok(zone) = jiff::tz::db().get(id) {
        return Ok(zone);
    }
    let name = rows()
        .find(|(windows, _)| windows.eq_ignore_ascii_case(id))
        .and_then(|(_, names)| names.split_whitespace().next())
        .ok_or_else(|| unsupported(id))?;
    jiff::tz::db().get(name).map_err(|_| unsupported(id))
}

/// The IANA name that CLDR gives a Windows time zone identifier: the
/// representative of territory 001, the first name on its row.
pub(crate) fn iana_name(windows: &str) -> Option<&'static str> {
    rows()
        .find(|(name, _)| name.eq_ignore_ascii_case(windows))
        .and_then(|(_, names)| names.split_whitespace().next())
}

/// The representative IANA name of every Windows time zone, in CLDR's
/// order: one name for each set of clocks that Windows tells apart. The new
/// zones come last, as each now shares its clock with an older one.
pub(crate) fn representatives() -> impl Iterator<Item = &'static str> {
    let of = |new: bool| {
        rows()
            .filter(move |(windows, _)| older_zone(windows).is_some() == new)
            .filter_map(|(_, names)| names.split_whitespace().next())
    };
    of(false).chain(of(true))
}

/// The IANA name of this device's zone, which the system calls `windows` and
/// gives as `named`: that name when it is one of the zone's, and otherwise
/// the zone's own, as the system's IANA names can be older than its zones.
#[cfg(any(windows, test))]
pub(super) fn device_zone(named: Option<String>, windows: Option<&str>) -> Option<String> {
    let Some((windows, own)) = windows.and_then(|windows| Some((windows, iana_name(windows)?)))
    else {
        return named;
    };
    let fits =
        |name: &String| graph_time_zone(name).is_ok_and(|zone| zone.eq_ignore_ascii_case(windows));
    named.filter(fits).or_else(|| Some(own.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cldr_maps_named_clocks_aliases_and_windows_ids() {
        for (input, expected) in [
            ("Europe/Copenhagen", "Romance Standard Time"),
            ("Europe/Berlin", "W. Europe Standard Time"),
            ("US/Eastern", "Eastern Standard Time"),
            ("Asia/Kolkata", "India Standard Time"),
            ("Asia/Katmandu", "Nepal Standard Time"),
            ("UTC", "UTC"),
            ("Etc/UTC", "UTC"),
            ("GMT", "UTC"),
            ("Zulu", "UTC"),
            ("Romance Standard Time", "Romance Standard Time"),
        ] {
            assert_eq!(graph_time_zone(input).unwrap(), expected, "{input}");
            assert!(clock(input).is_ok(), "{input}");
        }
        assert!(graph_time_zone("Mars/Olympus").is_err());
        assert!(clock("Mars/Olympus").is_err());
    }

    /// The time of ten o'clock on 5 January and 6 July 2027 in a zone, as a
    /// UTC hour.
    fn ten_in_utc(zone: &str) -> [i8; 2] {
        let zone = jiff::tz::db().get(zone).unwrap();
        ["2027-01-05T10:00:00", "2027-07-06T10:00:00"].map(|wall| {
            let at = zone.to_ambiguous_timestamp(wall.parse().unwrap());
            let at = at.compatible().unwrap();
            jiff::tz::TimeZone::UTC.to_datetime(at).hour()
        })
    }

    #[test]
    fn a_zone_has_the_clock_of_its_cities() {
        for (city, windows, hours) in [
            (
                "America/Vancouver",
                "British Columbia Standard Time",
                [17, 17],
            ),
            ("America/Edmonton", "Alberta Standard Time", [16, 16]),
            ("America/Inuvik", "Alberta Standard Time", [16, 16]),
            ("America/Yellowknife", "Alberta Standard Time", [16, 16]),
            ("America/Winnipeg", "Manitoba Standard Time", [15, 15]),
            ("America/Rainy_River", "Manitoba Standard Time", [15, 15]),
            ("America/Los_Angeles", "Pacific Standard Time", [18, 17]),
            ("America/Denver", "Mountain Standard Time", [17, 16]),
            ("America/Chicago", "Central Standard Time", [16, 15]),
        ] {
            assert_eq!(graph_time_zone(city).unwrap(), windows, "{city}");
            assert_eq!(ten_in_utc(city), hours, "{city}");
            assert_eq!(ten_in_utc(iana_name(windows).unwrap()), hours, "{windows}");
            if let Some(older) = older_zone(windows) {
                assert_eq!(ten_in_utc(iana_name(older).unwrap()), hours, "{older}");
                assert_eq!(older_zone(older), None, "{older}");
            }
        }
        for (new, _) in NEW_ZONES {
            assert!(rows().any(|(windows, _)| windows == new), "{new}");
        }
    }

    #[test]
    fn new_zones_stand_for_a_clock_only_after_the_older_ones() {
        let names: Vec<_> = representatives().collect();
        assert_eq!(names.len(), rows().count());
        assert_eq!(
            names[names.len() - 3..],
            ["America/Edmonton", "America/Vancouver", "America/Winnipeg"]
        );
    }

    #[test]
    fn this_devices_zone_is_the_one_set_in_windows() {
        for (named, windows, expected) in [
            // The system's own name, while it is one of the zone's.
            (
                Some("Europe/Copenhagen"),
                Some("Romance Standard Time"),
                Some("Europe/Copenhagen"),
            ),
            (
                Some("Asia/Calcutta"),
                Some("India Standard Time"),
                Some("Asia/Calcutta"),
            ),
            (
                Some("America/Inuvik"),
                Some("Alberta Standard Time"),
                Some("America/Inuvik"),
            ),
            (
                Some("America/Los_Angeles"),
                Some("Pacific Standard Time"),
                Some("America/Los_Angeles"),
            ),
            // None, or one of another zone's.
            (
                None,
                Some("British Columbia Standard Time"),
                Some("America/Vancouver"),
            ),
            (
                Some("America/Los_Angeles"),
                Some("British Columbia Standard Time"),
                Some("America/Vancouver"),
            ),
            (
                Some("Etc/Unknown"),
                Some("Manitoba Standard Time"),
                Some("America/Winnipeg"),
            ),
            (
                Some("America/Vancouver"),
                Some("Pacific Standard Time"),
                Some("America/Los_Angeles"),
            ),
            // A zone the table doesn't have, or none.
            (
                Some("Europe/Madrid"),
                Some("Atlantis Standard Time"),
                Some("Europe/Madrid"),
            ),
            (Some("Europe/Madrid"), None, Some("Europe/Madrid")),
            (None, None, None),
        ] {
            assert_eq!(
                device_zone(named.map(str::to_owned), windows).as_deref(),
                expected,
                "{named:?} in {windows:?}"
            );
        }
    }
}
