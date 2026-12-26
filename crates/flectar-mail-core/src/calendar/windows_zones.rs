//! Microsoft Graph's Windows identifiers, from Unicode CLDR windowsZones.
//! See data/README.md for the pinned source, license and regeneration command.
use crate::error::{CoreError, Result};

const DATA: &str = include_str!("data/windows-zones.tsv");

fn rows() -> impl Iterator<Item = (&'static str, &'static str)> {
    DATA.lines().filter_map(|line| line.split_once('\t'))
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
pub(super) fn clock(id: &str) -> Result<jiff::tz::TimeZone> {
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
/// order: one name for each set of clocks that Windows tells apart.
pub(crate) fn representatives() -> impl Iterator<Item = &'static str> {
    rows().filter_map(|(_, names)| names.split_whitespace().next())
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
}
