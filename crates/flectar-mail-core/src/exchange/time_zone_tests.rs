//! The zones that ids name and that rules stand for, and when those rules
//! have a clock change.

use super::*;
use crate::calendar::test_zone;
use crate::exchange::test_mailbox::zone_by_rules;
use crate::exchange::xml;

fn rules(definition: &str) -> Option<ZoneRules> {
    ZoneRules::of(&xml::parse(definition).unwrap())
}

/// The rules of Berlin's clock.
fn berlin() -> String {
    zone_by_rules(
        "-PT1H",
        Some(("-PT2H", [(3, -1, "PT2H"), (10, -1, "PT3H")])),
    )
}

/// Alaska's rules, as [MS-OXWSGTZ] section 4 has them: one set up to 2006,
/// and one since.
const ALASKA: &str = concat!(
    r#"<t:StartTimeZone Id="Alaska"><t:Periods>"#,
    r#"<t:Period Bias="PT9H" Name="Standard" Id="2006-Standard"/>"#,
    r#"<t:Period Bias="PT8H" Name="Daylight" Id="2006-Daylight"/>"#,
    r#"<t:Period Bias="PT9H" Name="Standard" Id="2007-Standard"/>"#,
    r#"<t:Period Bias="PT8H" Name="Daylight" Id="2007-Daylight"/>"#,
    r#"</t:Periods><t:TransitionsGroups><t:TransitionsGroup Id="0">"#,
    r#"<t:RecurringDayTransition><t:To Kind="Period">2006-Daylight</t:To>"#,
    "<t:TimeOffset>PT2H</t:TimeOffset><t:Month>4</t:Month>",
    "<t:DayOfWeek>Sunday</t:DayOfWeek><t:Occurrence>1</t:Occurrence></t:RecurringDayTransition>",
    r#"<t:RecurringDayTransition><t:To Kind="Period">2006-Standard</t:To>"#,
    "<t:TimeOffset>PT2H</t:TimeOffset><t:Month>10</t:Month>",
    "<t:DayOfWeek>Sunday</t:DayOfWeek><t:Occurrence>-1</t:Occurrence></t:RecurringDayTransition>",
    r#"</t:TransitionsGroup><t:TransitionsGroup Id="1">"#,
    r#"<t:RecurringDayTransition><t:To Kind="Period">2007-Daylight</t:To>"#,
    "<t:TimeOffset>PT2H</t:TimeOffset><t:Month>3</t:Month>",
    "<t:DayOfWeek>Sunday</t:DayOfWeek><t:Occurrence>2</t:Occurrence></t:RecurringDayTransition>",
    r#"<t:RecurringDayTransition><t:To Kind="Period">2007-Standard</t:To>"#,
    "<t:TimeOffset>PT2H</t:TimeOffset><t:Month>11</t:Month>",
    "<t:DayOfWeek>Sunday</t:DayOfWeek><t:Occurrence>1</t:Occurrence></t:RecurringDayTransition>",
    "</t:TransitionsGroup></t:TransitionsGroups>",
    r#"<t:Transitions><t:Transition><t:To Kind="Group">0</t:To></t:Transition>"#,
    r#"<t:AbsoluteDateTransition><t:To Kind="Group">1</t:To>"#,
    "<t:DateTime>2007-01-01T00:00:00</t:DateTime></t:AbsoluteDateTransition>",
    "</t:Transitions></t:StartTimeZone>",
);

fn utc(text: &str) -> NaiveDateTime {
    text.parse().unwrap()
}

/// Has the clock of `definition` be this many hours from UTC at each time.
fn assert_hours(definition: &str, hours: &[(&str, i64)]) {
    let rules = rules(definition).unwrap();
    for (at, hours) in hours {
        assert_eq!(rules.offset_at(utc(at)), Some(hours * 3_600), "{at}");
    }
}

/// The name of the zone of an event that starts at `start` in the zone of
/// `definition`, on a device in the zone `device`.
fn zone_of(definition: &str, start: &str, device: &str) -> Option<String> {
    let _device = test_zone::set(device);
    let start = utc(start).and_utc().timestamp_millis();
    rules(definition)?.zone(start).map(|(name, _)| name)
}

#[test]
fn an_id_names_a_windows_zone_or_an_iana_one() {
    for (id, zone) in [
        ("W. Europe Standard Time", Some("Europe/Berlin")),
        ("America/New_York", Some("America/New_York")),
        ("UTC", Some("Etc/UTC")),
        ("tzone://Microsoft/Utc", Some("Etc/UTC")),
        // Zones that Exchange knows by their rules.
        ("tzone://Microsoft/Custom", None),
        ("Customized Time Zone", None),
    ] {
        let name = named(id).map(|(name, _)| name);
        assert_eq!(name.as_deref(), zone, "{id}");
    }
}

#[test]
fn a_clock_changes_when_its_rules_say() {
    assert_hours(
        &berlin(),
        &[
            ("2016-03-27T00:59:59", 1),
            ("2016-03-27T01:00:00", 2),
            ("2016-10-30T00:59:59", 2),
            ("2016-10-30T01:00:00", 1),
        ],
    );
    // New Zealand's, whose summer runs over the new year.
    assert_hours(
        &zone_by_rules(
            "-PT12H",
            Some(("-PT13H", [(9, -1, "PT2H"), (4, 1, "PT3H")])),
        ),
        &[
            ("2026-01-01T00:00:00", 13),
            ("2026-04-04T13:59:59", 13),
            ("2026-04-04T14:00:00", 12),
            ("2026-09-26T13:59:59", 12),
            ("2026-09-26T14:00:00", 13),
        ],
    );
    assert_hours(
        &zone_by_rules("-PT9H", None),
        &[("2026-01-01T00:00:00", 9), ("2026-07-01T00:00:00", 9)],
    );
}

#[test]
fn rules_hold_from_their_date_on() {
    assert_hours(
        ALASKA,
        &[
            ("2006-03-20T12:00:00", -9),
            ("2006-04-20T12:00:00", -8),
            ("2006-11-02T12:00:00", -9),
            ("2007-03-20T12:00:00", -8),
            ("2007-11-02T12:00:00", -8),
            ("2007-11-05T12:00:00", -9),
        ],
    );
    assert_eq!(
        zone_of(ALASKA, "2006-06-01T17:00:00", "Europe/Madrid").as_deref(),
        Some("America/Anchorage")
    );
}

#[test]
fn a_change_may_come_on_a_day_of_the_month() {
    let definition = berlin()
        .replace("RecurringDayTransition", "RecurringDateTransition")
        .replace(
            "<t:DayOfWeek>Sunday</t:DayOfWeek><t:Occurrence>-1</t:Occurrence>",
            "<t:Day>15</t:Day>",
        );
    assert_hours(
        &definition,
        &[
            ("2026-03-15T00:59:59", 1),
            ("2026-03-15T01:00:00", 2),
            ("2026-10-15T01:00:00", 1),
        ],
    );
}

#[test]
fn a_definition_without_rules_to_follow_has_none() {
    let berlin = berlin();
    for (definition, why) in [
        (
            r#"<t:StartTimeZone Id="Customized Time Zone"/>"#.to_owned(),
            "an id alone",
        ),
        (
            berlin.replace(r#"1-Daylight"/>"#, r#"1-Summer"/>"#),
            "a change to an offset it doesn't give",
        ),
        (
            berlin.replace(r#"<t:To Kind="Group">0"#, r#"<t:To Kind="Group">1"#),
            "changes it doesn't give",
        ),
        (
            berlin.replace(
                "</t:TransitionsGroup>",
                r#"<t:Transition><t:To Kind="Period">0</t:To></t:Transition></t:TransitionsGroup>"#,
            ),
            "three changes a year",
        ),
    ] {
        assert_eq!(rules(&definition), None, "{why}");
    }
}

#[test]
fn the_zone_is_one_whose_clock_keeps_the_rules() {
    let start = "2026-12-07T09:00:00";
    // This device's, when it does.
    assert_eq!(
        zone_of(&berlin(), start, "Europe/Madrid").as_deref(),
        Some("Europe/Madrid")
    );
    // Otherwise the first that CLDR lists, as for a device without one.
    for device in ["Europe/London", "Nowhere/Unknown"] {
        assert_eq!(
            zone_of(&berlin(), start, device).as_deref(),
            Some("Europe/Budapest")
        );
    }
    // The clock of a device that agrees for now alone isn't it.
    assert_eq!(
        zone_of(&berlin(), start, "Africa/Lagos").as_deref(),
        Some("Europe/Budapest")
    );
    // Nor is there one twenty minutes from UTC.
    assert_eq!(
        zone_of(&zone_by_rules("-PT20M", None), start, "Europe/Madrid"),
        None
    );
}

#[test]
fn rules_no_zone_keeps_give_the_closest() {
    // Mexico's until 2022, when it gave up daylight saving time. Chicago's
    // clock is an hour off them for four weeks a year, Mexico City's for
    // the summer of 2023.
    let mexico = zone_by_rules("PT6H", Some(("PT5H", [(4, 1, "PT2H"), (10, -1, "PT2H")])));
    assert_eq!(
        zone_of(&mexico, "2022-01-10T15:00:00", "Europe/Madrid").as_deref(),
        Some("America/Chicago")
    );
    // Those of an event from before are Mexico City's.
    assert_eq!(
        zone_of(&mexico, "2018-01-10T15:00:00", "Europe/Madrid").as_deref(),
        Some("America/Mexico_City")
    );
}

#[test]
fn durations_are_read_as_servers_write_them() {
    for (duration, read) in [
        ("PT0S", Some(0)),
        ("-PT1H", Some(-3_600)),
        ("-PT5H45M", Some(-20_700)),
        ("P0DT8H0M0.0S", Some(28_800)),
        // The end of a day, as some phones write it.
        ("PT23H59M59.999S", Some(86_399)),
        ("PT", None),
        ("", None),
    ] {
        assert_eq!(seconds(duration), read, "{duration}");
    }
}
