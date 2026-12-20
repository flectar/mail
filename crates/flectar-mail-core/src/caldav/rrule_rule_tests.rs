//! The recurrence examples of RFC 5545 section 3.8.5.3, each with the dates
//! the RFC lists for it, in America/New_York at 09:00 unless a time is given.
//! The hourly example uses the UNTIL of RFC erratum 3883.

use chrono::{Duration, NaiveDate};

use super::expand;

const DAY: i64 = 86_400_000;

fn zone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::get("America/New_York").unwrap()
}

/// The instant New York reads `wall` ("YYYYMMDDTHHMM").
fn ny(wall: &str) -> i64 {
    let civil = jiff::civil::DateTime::strptime("%Y%m%dT%H%M", wall).unwrap();
    zone()
        .to_ambiguous_timestamp(civil)
        .compatible()
        .unwrap()
        .as_millisecond()
}

/// Every `step` days from `from` to `to` ("YYYYMMDD"), both included, at 09:00.
fn days(from: &str, to: &str, step: i64) -> Vec<String> {
    let mut day = NaiveDate::parse_from_str(from, "%Y%m%d").unwrap();
    let to = NaiveDate::parse_from_str(to, "%Y%m%d").unwrap();
    let mut out = Vec::new();
    while day <= to {
        out.push(day.format("%Y%m%dT0900").to_string());
        day += Duration::days(step);
    }
    out
}

/// The days of `month` ("YYYYMM") listed in `list`, at 09:00.
fn on(month: &str, list: &[u32]) -> Vec<String> {
    list.iter().map(|d| format!("{month}{d:02}T0900")).collect()
}

/// The times `list` ("HHMM") on `date` ("YYYYMMDD").
fn at(date: &str, list: &[&str]) -> Vec<String> {
    list.iter().map(|t| format!("{date}T{t}")).collect()
}

fn cat(parts: Vec<Vec<String>>) -> Vec<String> {
    parts.concat()
}

struct Vector {
    name: &'static str,
    dtstart: &'static str,
    rule: &'static str,
    exdate: Option<&'static str>,
    expected: Vec<String>,
    /// The RFC lists every occurrence; otherwise only the first ones.
    complete: bool,
}

fn v(
    name: &'static str,
    dtstart: &'static str,
    rule: &'static str,
    expected: Vec<String>,
    complete: bool,
) -> Vector {
    Vector {
        name,
        dtstart,
        rule,
        exdate: None,
        expected,
        complete,
    }
}

fn vectors() -> Vec<Vector> {
    let every_20_minutes = || {
        let times: Vec<String> = (9..=16)
            .flat_map(|h| [0, 20, 40].map(|m| format!("{h:02}{m:02}")))
            .collect();
        let times: Vec<&str> = times.iter().map(String::as_str).collect();
        cat(vec![at("19970902", &times), at("19970903", &times)])
    };
    let in_january = || {
        cat(vec![
            days("19980101", "19980131", 1),
            days("19990101", "19990131", 1),
            days("20000101", "20000131", 1),
        ])
    };
    let tue_thu_five_weeks = || {
        cat(vec![
            on("199709", &[2, 4, 9, 11, 16, 18, 23, 25, 30]),
            on("199710", &[2]),
        ])
    };
    vec![
        v(
            "daily for 10 occurrences",
            "19970902T0900",
            "FREQ=DAILY;COUNT=10",
            days("19970902", "19970911", 1),
            true,
        ),
        v(
            "daily until December 24",
            "19970902T0900",
            "FREQ=DAILY;UNTIL=19971224T000000Z",
            days("19970902", "19971223", 1),
            true,
        ),
        v(
            "every other day",
            "19970902T0900",
            "FREQ=DAILY;INTERVAL=2",
            days("19970902", "19971203", 2),
            false,
        ),
        v(
            "every 10 days, 5 occurrences",
            "19970902T0900",
            "FREQ=DAILY;INTERVAL=10;COUNT=5",
            cat(vec![on("199709", &[2, 12, 22]), on("199710", &[2, 12])]),
            true,
        ),
        v(
            "every day in January, yearly",
            "19980101T0900",
            "FREQ=YEARLY;UNTIL=20000131T140000Z;BYMONTH=1;BYDAY=SU,MO,TU,WE,TH,FR,SA",
            in_january(),
            true,
        ),
        v(
            "every day in January, daily",
            "19980101T0900",
            "FREQ=DAILY;UNTIL=20000131T140000Z;BYMONTH=1",
            in_january(),
            true,
        ),
        v(
            "weekly for 10 occurrences",
            "19970902T0900",
            "FREQ=WEEKLY;COUNT=10",
            days("19970902", "19971104", 7),
            true,
        ),
        v(
            "weekly until December 24",
            "19970902T0900",
            "FREQ=WEEKLY;UNTIL=19971224T000000Z",
            days("19970902", "19971223", 7),
            true,
        ),
        v(
            "every other week",
            "19970902T0900",
            "FREQ=WEEKLY;INTERVAL=2;WKST=SU",
            days("19970902", "19980217", 14),
            false,
        ),
        v(
            "Tuesday and Thursday for five weeks, until",
            "19970902T0900",
            "FREQ=WEEKLY;UNTIL=19971007T000000Z;WKST=SU;BYDAY=TU,TH",
            tue_thu_five_weeks(),
            true,
        ),
        v(
            "Tuesday and Thursday for five weeks, count",
            "19970902T0900",
            "FREQ=WEEKLY;COUNT=10;WKST=SU;BYDAY=TU,TH",
            tue_thu_five_weeks(),
            true,
        ),
        v(
            "every other week on Monday, Wednesday and Friday",
            "19970901T0900",
            "FREQ=WEEKLY;INTERVAL=2;UNTIL=19971224T000000Z;WKST=SU;BYDAY=MO,WE,FR",
            cat(vec![
                on("199709", &[1, 3, 5, 15, 17, 19, 29]),
                on("199710", &[1, 3, 13, 15, 17, 27, 29, 31]),
                on("199711", &[10, 12, 14, 24, 26, 28]),
                on("199712", &[8, 10, 12, 22]),
            ]),
            true,
        ),
        v(
            "every other week on Tuesday and Thursday, 8 occurrences",
            "19970902T0900",
            "FREQ=WEEKLY;INTERVAL=2;COUNT=8;WKST=SU;BYDAY=TU,TH",
            cat(vec![
                on("199709", &[2, 4, 16, 18, 30]),
                on("199710", &[2, 14, 16]),
            ]),
            true,
        ),
        v(
            "monthly on the first Friday, 10 occurrences",
            "19970905T0900",
            "FREQ=MONTHLY;COUNT=10;BYDAY=1FR",
            cat(vec![
                on("199709", &[5]),
                on("199710", &[3]),
                on("199711", &[7]),
                on("199712", &[5]),
                on("199801", &[2]),
                on("199802", &[6]),
                on("199803", &[6]),
                on("199804", &[3]),
                on("199805", &[1]),
                on("199806", &[5]),
            ]),
            true,
        ),
        v(
            "monthly on the first Friday until December 24",
            "19970905T0900",
            "FREQ=MONTHLY;UNTIL=19971224T000000Z;BYDAY=1FR",
            cat(vec![
                on("199709", &[5]),
                on("199710", &[3]),
                on("199711", &[7]),
                on("199712", &[5]),
            ]),
            true,
        ),
        v(
            "every other month on the first and last Sunday",
            "19970907T0900",
            "FREQ=MONTHLY;INTERVAL=2;COUNT=10;BYDAY=1SU,-1SU",
            cat(vec![
                on("199709", &[7, 28]),
                on("199711", &[2, 30]),
                on("199801", &[4, 25]),
                on("199803", &[1, 29]),
                on("199805", &[3, 31]),
            ]),
            true,
        ),
        v(
            "monthly on the second-to-last Monday",
            "19970922T0900",
            "FREQ=MONTHLY;COUNT=6;BYDAY=-2MO",
            cat(vec![
                on("199709", &[22]),
                on("199710", &[20]),
                on("199711", &[17]),
                on("199712", &[22]),
                on("199801", &[19]),
                on("199802", &[16]),
            ]),
            true,
        ),
        v(
            "monthly on the third-to-last day",
            "19970928T0900",
            "FREQ=MONTHLY;BYMONTHDAY=-3",
            cat(vec![
                on("199709", &[28]),
                on("199710", &[29]),
                on("199711", &[28]),
                on("199712", &[29]),
                on("199801", &[29]),
                on("199802", &[26]),
            ]),
            false,
        ),
        v(
            "monthly on the 2nd and 15th",
            "19970902T0900",
            "FREQ=MONTHLY;COUNT=10;BYMONTHDAY=2,15",
            cat(vec![
                on("199709", &[2, 15]),
                on("199710", &[2, 15]),
                on("199711", &[2, 15]),
                on("199712", &[2, 15]),
                on("199801", &[2, 15]),
            ]),
            true,
        ),
        v(
            "monthly on the first and last day",
            "19970930T0900",
            "FREQ=MONTHLY;COUNT=10;BYMONTHDAY=1,-1",
            cat(vec![
                on("199709", &[30]),
                on("199710", &[1, 31]),
                on("199711", &[1, 30]),
                on("199712", &[1, 31]),
                on("199801", &[1, 31]),
                on("199802", &[1]),
            ]),
            true,
        ),
        v(
            "every 18 months on the 10th to 15th",
            "19970910T0900",
            "FREQ=MONTHLY;INTERVAL=18;COUNT=10;BYMONTHDAY=10,11,12,13,14,15",
            cat(vec![
                on("199709", &[10, 11, 12, 13, 14, 15]),
                on("199903", &[10, 11, 12, 13]),
            ]),
            true,
        ),
        v(
            "every Tuesday, every other month",
            "19970902T0900",
            "FREQ=MONTHLY;INTERVAL=2;BYDAY=TU",
            cat(vec![
                on("199709", &[2, 9, 16, 23, 30]),
                on("199711", &[4, 11, 18, 25]),
                on("199801", &[6, 13, 20, 27]),
                on("199803", &[3, 10, 17, 24, 31]),
            ]),
            false,
        ),
        v(
            "yearly in June and July",
            "19970610T0900",
            "FREQ=YEARLY;COUNT=10;BYMONTH=6,7",
            (1997..=2001)
                .flat_map(|y| [format!("{y}0610T0900"), format!("{y}0710T0900")])
                .collect(),
            true,
        ),
        v(
            "every other year in January, February and March",
            "19970310T0900",
            "FREQ=YEARLY;INTERVAL=2;COUNT=10;BYMONTH=1,2,3",
            std::iter::once("19970310T0900".to_owned())
                .chain(
                    [1999, 2001, 2003]
                        .into_iter()
                        .flat_map(|y| [1, 2, 3].map(|m| format!("{y}{m:02}10T0900"))),
                )
                .collect(),
            true,
        ),
        v(
            "every third year on the 1st, 100th and 200th day",
            "19970101T0900",
            "FREQ=YEARLY;INTERVAL=3;COUNT=10;BYYEARDAY=1,100,200",
            cat(vec![
                on("199701", &[1]),
                on("199704", &[10]),
                on("199707", &[19]),
                on("200001", &[1]),
                on("200004", &[9]),
                on("200007", &[18]),
                on("200301", &[1]),
                on("200304", &[10]),
                on("200307", &[19]),
                on("200601", &[1]),
            ]),
            true,
        ),
        v(
            "every 20th Monday of the year",
            "19970519T0900",
            "FREQ=YEARLY;BYDAY=20MO",
            cat(vec![
                on("199705", &[19]),
                on("199805", &[18]),
                on("199905", &[17]),
            ]),
            false,
        ),
        v(
            "Monday of week number 20",
            "19970512T0900",
            "FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO",
            cat(vec![
                on("199705", &[12]),
                on("199805", &[11]),
                on("199905", &[17]),
            ]),
            false,
        ),
        v(
            "every Thursday in March",
            "19970313T0900",
            "FREQ=YEARLY;BYMONTH=3;BYDAY=TH",
            cat(vec![
                on("199703", &[13, 20, 27]),
                on("199803", &[5, 12, 19, 26]),
                on("199903", &[4, 11, 18, 25]),
            ]),
            false,
        ),
        v(
            "every Thursday in June, July and August",
            "19970605T0900",
            "FREQ=YEARLY;BYDAY=TH;BYMONTH=6,7,8",
            cat(vec![
                on("199706", &[5, 12, 19, 26]),
                on("199707", &[3, 10, 17, 24, 31]),
                on("199708", &[7, 14, 21, 28]),
                on("199806", &[4, 11, 18, 25]),
                on("199807", &[2, 9, 16, 23, 30]),
                on("199808", &[6, 13, 20, 27]),
                on("199906", &[3, 10, 17, 24]),
                on("199907", &[1, 8, 15, 22, 29]),
                on("199908", &[5, 12, 19, 26]),
            ]),
            false,
        ),
        Vector {
            exdate: Some("19970902T090000"),
            ..v(
                "every Friday the 13th",
                "19970902T0900",
                "FREQ=MONTHLY;BYDAY=FR;BYMONTHDAY=13",
                cat(vec![
                    on("199802", &[13]),
                    on("199803", &[13]),
                    on("199811", &[13]),
                    on("199908", &[13]),
                    on("200010", &[13]),
                ]),
                false,
            )
        },
        v(
            "the first Saturday after the first Sunday",
            "19970913T0900",
            "FREQ=MONTHLY;BYDAY=SA;BYMONTHDAY=7,8,9,10,11,12,13",
            cat(vec![
                on("199709", &[13]),
                on("199710", &[11]),
                on("199711", &[8]),
                on("199712", &[13]),
                on("199801", &[10]),
                on("199802", &[7]),
                on("199803", &[7]),
                on("199804", &[11]),
                on("199805", &[9]),
                on("199806", &[13]),
            ]),
            false,
        ),
        v(
            "election day every 4 years",
            "19961105T0900",
            "FREQ=YEARLY;INTERVAL=4;BYMONTH=11;BYDAY=TU;BYMONTHDAY=2,3,4,5,6,7,8",
            cat(vec![
                on("199611", &[5]),
                on("200011", &[7]),
                on("200411", &[2]),
            ]),
            false,
        ),
        v(
            "the third Tuesday, Wednesday or Thursday",
            "19970904T0900",
            "FREQ=MONTHLY;COUNT=3;BYDAY=TU,WE,TH;BYSETPOS=3",
            cat(vec![
                on("199709", &[4]),
                on("199710", &[7]),
                on("199711", &[6]),
            ]),
            true,
        ),
        v(
            "the second-to-last weekday",
            "19970929T0900",
            "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-2",
            cat(vec![
                on("199709", &[29]),
                on("199710", &[30]),
                on("199711", &[27]),
                on("199712", &[30]),
                on("199801", &[29]),
                on("199802", &[26]),
                on("199803", &[30]),
            ]),
            false,
        ),
        v(
            "every 3 hours on one day",
            "19970902T0900",
            "FREQ=HOURLY;INTERVAL=3;UNTIL=19970902T210000Z",
            at("19970902", &["0900", "1200", "1500"]),
            true,
        ),
        v(
            "every 15 minutes, 6 occurrences",
            "19970902T0900",
            "FREQ=MINUTELY;INTERVAL=15;COUNT=6",
            at(
                "19970902",
                &["0900", "0915", "0930", "0945", "1000", "1015"],
            ),
            true,
        ),
        v(
            "every hour and a half, 4 occurrences",
            "19970902T0900",
            "FREQ=MINUTELY;INTERVAL=90;COUNT=4",
            at("19970902", &["0900", "1030", "1200", "1330"]),
            true,
        ),
        v(
            "every 20 minutes from 9:00 to 16:40, daily",
            "19970902T0900",
            "FREQ=DAILY;BYHOUR=9,10,11,12,13,14,15,16;BYMINUTE=0,20,40",
            every_20_minutes(),
            false,
        ),
        v(
            "every 20 minutes from 9:00 to 16:40, minutely",
            "19970902T0900",
            "FREQ=MINUTELY;INTERVAL=20;BYHOUR=9,10,11,12,13,14,15,16",
            every_20_minutes(),
            false,
        ),
        v(
            "weeks starting on Monday",
            "19970805T0900",
            "FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=MO",
            on("199708", &[5, 10, 19, 24]),
            true,
        ),
        v(
            "weeks starting on Sunday",
            "19970805T0900",
            "FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=SU",
            on("199708", &[5, 17, 19, 31]),
            true,
        ),
        v(
            "February 30 is left out",
            "20070115T0900",
            "FREQ=MONTHLY;BYMONTHDAY=15,30;COUNT=5",
            cat(vec![
                on("200701", &[15, 30]),
                on("200702", &[15]),
                on("200703", &[15, 30]),
            ]),
            true,
        ),
    ]
}

/// A calendar holding one New York series that starts at `dtstart`
/// ("YYYYMMDDTHHMM") and repeats by `rule`, with the lines `extra`.
fn calendar(dtstart: &str, rule: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:rule@test\r\nDTSTART;TZID=America/New_York:{dtstart}00\r\n{extra}RRULE:{rule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// The occurrences (start, end) of `raw`'s series starting at `dtstart` in
/// [from, to), asked a year at a time as the calendar asks.
fn occurrences(
    dtstart: &str,
    rule: &str,
    raw: &str,
    from: i64,
    to: i64,
) -> Option<Vec<(i64, i64)>> {
    let start = ny(dtstart);
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let next = (at + 365 * DAY).min(to);
        out.extend(
            expand(rule, start, HOUR, false, Some(raw), at, next)?
                .into_iter()
                .filter(|occurrence| (at..next).contains(&occurrence.start))
                .map(|occurrence| (occurrence.start, occurrence.end)),
        );
        at = next;
    }
    Some(out)
}

/// The New York wall times ("YYYYMMDDTHHMM") of the instants `starts`.
fn walls(starts: impl IntoIterator<Item = i64>) -> Vec<String> {
    starts
        .into_iter()
        .map(|ms| {
            zone()
                .to_datetime(jiff::Timestamp::from_millisecond(ms).unwrap())
                .strftime("%Y%m%dT%H%M")
                .to_string()
        })
        .collect()
}

/// The New York starts of the series `rule` from `dtstart` up to `to`.
fn starts(dtstart: &str, rule: &str, extra: &str, to: &str) -> Vec<String> {
    let raw = calendar(dtstart, rule, extra);
    let found = occurrences(dtstart, rule, &raw, ny(dtstart), ny(to)).expect(rule);
    walls(found.into_iter().map(|(start, _)| start))
}

const HOUR: i64 = 3_600_000;

/// What the expander makes of `vector`, from its start to a year past the
/// last date it expects.
fn expanded(vector: &Vector) -> Option<Vec<i64>> {
    let start = ny(vector.dtstart);
    let last = ny(vector.expected.last().unwrap());
    let end = if vector.complete {
        last + 400 * DAY
    } else {
        last + 60_000
    };
    let exdate = vector
        .exdate
        .map(|date| format!("EXDATE;TZID=America/New_York:{date}\r\n"))
        .unwrap_or_default();
    let raw = calendar(vector.dtstart, vector.rule, &exdate);
    let found = occurrences(vector.dtstart, vector.rule, &raw, start, end)?;
    Some(found.into_iter().map(|(start, _)| start).collect())
}

#[test]
fn rfc_5545_examples() {
    let mut failed = Vec::new();
    let all = vectors();
    for vector in &all {
        let expected: Vec<i64> = vector.expected.iter().map(|wall| ny(wall)).collect();
        match expanded(vector) {
            Some(got) if got == expected => {}
            Some(got) => failed.push(format!(
                "{}: {} of {} dates match, {} given",
                vector.name,
                got.iter().filter(|start| expected.contains(start)).count(),
                expected.len(),
                got.len()
            )),
            None => failed.push(format!("{}: not expanded", vector.name)),
        }
    }
    eprintln!(
        "RFC 5545 examples: {} of {} pass",
        all.len() - failed.len(),
        all.len()
    );
    for failure in &failed {
        eprintln!("  {failure}");
    }
    assert!(failed.is_empty());
}

fn list(walls: &[&str]) -> Vec<String> {
    walls.iter().map(|wall| (*wall).to_owned()).collect()
}

#[test]
fn the_third_sunday_of_march_every_year() {
    assert_eq!(
        starts(
            "20260315T1000",
            "FREQ=YEARLY;BYMONTH=3;BYDAY=3SU",
            "",
            "20290101T0000"
        ),
        list(&["20260315T1000", "20270321T1000", "20280319T1000"])
    );
}

#[test]
fn the_last_weekday_of_every_month() {
    assert_eq!(
        starts(
            "20260130T0900",
            "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1",
            "",
            "20260601T0000"
        ),
        list(&[
            "20260130T0900",
            "20260227T0900",
            "20260331T0900",
            "20260430T0900",
            "20260529T0900",
        ])
    );
}

#[test]
fn leap_days_and_days_of_the_year() {
    let to = "20330101T0000";
    assert_eq!(
        starts("20240229T0900", "FREQ=YEARLY;COUNT=3", "", to),
        list(&["20240229T0900", "20280229T0900", "20320229T0900"])
    );
    assert_eq!(
        starts("20241231T0900", "FREQ=YEARLY;BYYEARDAY=-1;COUNT=3", "", to),
        list(&["20241231T0900", "20251231T0900", "20261231T0900"])
    );
    assert_eq!(
        starts("20240229T0900", "FREQ=YEARLY;BYYEARDAY=60;COUNT=3", "", to),
        list(&["20240229T0900", "20250301T0900", "20260301T0900"])
    );
    assert_eq!(
        starts(
            "20240229T0900",
            "FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=4",
            "",
            to
        ),
        list(&[
            "20240229T0900",
            "20240331T0900",
            "20240430T0900",
            "20240531T0900"
        ])
    );
}

#[test]
fn week_numbers_cross_the_turn_of_the_year() {
    let to = "20280101T0000";
    // Only years whose first day is a Thursday, or a leap year's a
    // Wednesday, have a week 53.
    assert_eq!(
        starts("20201231T0900", "FREQ=YEARLY;BYWEEKNO=53;BYDAY=TH", "", to),
        list(&["20201231T0900", "20261231T0900"])
    );
    // Week 1 may start in the year before.
    assert_eq!(
        starts(
            "20191230T0900",
            "FREQ=YEARLY;BYWEEKNO=1;BYDAY=MO;COUNT=3",
            "",
            to
        ),
        list(&["20191230T0900", "20210104T0900", "20220103T0900"])
    );
    assert_eq!(
        starts(
            "20201228T0900",
            "FREQ=YEARLY;BYWEEKNO=-1;BYDAY=MO;COUNT=2",
            "",
            to
        ),
        list(&["20201228T0900", "20211227T0900"])
    );
    // Weeks that start on Sunday number differently.
    assert_eq!(
        starts(
            "20210103T0900",
            "FREQ=YEARLY;BYWEEKNO=1;BYDAY=SU;WKST=SU;COUNT=2",
            "",
            to
        ),
        list(&["20210103T0900", "20220102T0900"])
    );
}

#[test]
fn negative_positions_count_from_the_end() {
    let to = "20270101T0000";
    assert_eq!(
        starts("20260125T0900", "FREQ=MONTHLY;BYDAY=-1SU;COUNT=3", "", to),
        list(&["20260125T0900", "20260222T0900", "20260329T0900"])
    );
    assert_eq!(
        starts(
            "20261231T0900",
            "FREQ=YEARLY;BYDAY=-1TH;COUNT=2",
            "",
            "20280101T0000"
        ),
        list(&["20261231T0900", "20271230T0900"])
    );
    assert_eq!(
        starts(
            "20260102T0900",
            "FREQ=MONTHLY;BYDAY=FR;BYSETPOS=1,-1;COUNT=4",
            "",
            to
        ),
        list(&[
            "20260102T0900",
            "20260130T0900",
            "20260206T0900",
            "20260227T0900"
        ])
    );
    // A plain weekday and a numbered one in one list each match.
    assert_eq!(
        starts(
            "20260101T0900",
            "FREQ=MONTHLY;BYDAY=TH,-2SA;BYMONTHDAY=30;COUNT=3",
            "",
            to
        ),
        list(&["20260101T0900", "20260430T0900", "20260730T0900"])
    );
}

#[test]
fn the_start_is_the_first_occurrence_and_counts() {
    // A Wednesday start of a rule for Mondays.
    assert_eq!(
        starts(
            "20261202T0900",
            "FREQ=WEEKLY;BYDAY=MO;COUNT=2",
            "",
            "20270101T0000"
        ),
        list(&["20261202T0900", "20261207T0900"])
    );
    let wednesday = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    for (rule, made) in [
        ("FREQ=WEEKLY;BYDAY=MO", Some(false)),
        ("FREQ=WEEKLY;BYDAY=WE", Some(true)),
        ("FREQ=WEEKLY;BYDAY=WE;BYHOUR=9", Some(true)),
        ("FREQ=HOURLY;BYDAY=WE;BYHOUR=9", Some(true)),
        ("FREQ=HOURLY;BYDAY=TH", Some(false)),
        ("FREQ=YEARLY;RSCALE=HEBREW", None),
    ] {
        assert_eq!(super::makes_date(rule, wednesday), made, "{rule}");
    }
    // A week-numbered year starts or ends in the calendar year next to it.
    for (rule, date) in [
        ("FREQ=YEARLY;BYWEEKNO=1;BYDAY=MO", (2025, 12, 29)),
        ("FREQ=YEARLY;BYWEEKNO=53;BYDAY=FR", (2027, 1, 1)),
    ] {
        let date = NaiveDate::from_ymd_opt(date.0, date.1, date.2).unwrap();
        assert_eq!(super::makes_date(rule, date), Some(true), "{rule}");
    }
    assert_eq!(
        super::makes_date(
            "FREQ=YEARLY;BYWEEKNO=1;BYDAY=MO",
            NaiveDate::from_ymd_opt(2025, 12, 22).unwrap()
        ),
        Some(false)
    );
}

#[test]
fn an_until_without_a_zone_is_read_on_the_series_clock() {
    let to = "20261201T0000";
    for until in ["20261103T090000", "20261103"] {
        assert_eq!(
            starts(
                "20261101T0900",
                &format!("FREQ=DAILY;UNTIL={until}"),
                "",
                to
            ),
            list(&["20261101T0900", "20261102T0900", "20261103T0900"]),
            "{until}"
        );
    }
    // 14:00 UTC is 09:00 in New York that day.
    assert_eq!(
        starts("20261101T0900", "FREQ=DAILY;UNTIL=20261102T140000Z", "", to),
        list(&["20261101T0900", "20261102T0900"])
    );
}

#[test]
fn dates_added_left_out_and_moved() {
    let dtstart = "20261201T0900";
    let rule = "FREQ=DAILY;COUNT=2";
    let raw = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:rule@test\r\n\
         DTSTART;TZID=America/New_York:20261201T090000\r\n\
         DTEND;TZID=America/New_York:20261201T100000\r\n\
         RRULE:{rule}\r\n\
         RDATE;TZID=America/New_York:20261210T090000\r\n\
         RDATE:20261211T150000Z,20261214T090000\r\n\
         RDATE;VALUE=PERIOD:20261212T140000Z/PT2H\r\n\
         RDATE;VALUE=DATE:20261213\r\n\
         EXDATE;TZID=America/New_York:20261211T100000\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:rule@test\r\n\
         RECURRENCE-ID;TZID=America/New_York:20261210T090000\r\n\
         DTSTART;TZID=America/New_York:20261210T110000\r\n\
         DTEND;TZID=America/New_York:20261210T113000\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let found = occurrences(dtstart, rule, &raw, ny(dtstart), ny("20270101T0000")).unwrap();
    assert_eq!(
        walls(found.iter().map(|(start, _)| *start)),
        list(&[
            "20261201T0900",
            "20261202T0900",
            "20261210T1100",
            "20261212T0900",
            "20261213T0900",
            "20261214T0900",
        ])
    );
    assert_eq!(
        walls(found.iter().map(|(_, end)| *end)),
        list(&[
            "20261201T1000",
            "20261202T1000",
            "20261210T1130",
            "20261212T1100",
            "20261213T1000",
            "20261214T1000",
        ])
    );
}

#[test]
fn hours_and_minutes_keep_their_wall_clock_across_dst() {
    // Clocks go forward from 02:00 to 03:00 on March 8, 2026, so 02:00 is
    // read as 03:00 and the two make one occurrence, and 02:30 as 03:30.
    assert_eq!(
        starts("20260308T0000", "FREQ=HOURLY;COUNT=5", "", "20260309T0000"),
        list(&[
            "20260308T0000",
            "20260308T0100",
            "20260308T0300",
            "20260308T0400"
        ])
    );
    assert_eq!(
        starts(
            "20260308T0100",
            "FREQ=MINUTELY;INTERVAL=45;COUNT=4",
            "",
            "20260309T0000"
        ),
        list(&[
            "20260308T0100",
            "20260308T0145",
            "20260308T0315",
            "20260308T0330"
        ])
    );
    // Back from 02:00 to 01:00 on November 1, 2026: 01:00 is read as the
    // first of the two.
    let found = occurrences(
        "20261101T0000",
        "FREQ=HOURLY;COUNT=4",
        &calendar("20261101T0000", "FREQ=HOURLY;COUNT=4", ""),
        ny("20261101T0000"),
        ny("20261102T0000"),
    )
    .unwrap();
    let hours: Vec<i64> = found
        .windows(2)
        .map(|pair| (pair[1].0 - pair[0].0) / HOUR)
        .collect();
    assert_eq!(hours, [1, 2, 1]);
    assert_eq!(
        starts(
            "20261101T0900",
            "FREQ=SECONDLY;INTERVAL=1800;BYHOUR=9,10;COUNT=5",
            "",
            "20261103T0000"
        ),
        list(&[
            "20261101T0900",
            "20261101T0930",
            "20261101T1000",
            "20261101T1030",
            "20261102T0900"
        ])
    );
}

#[test]
fn rules_that_never_match_stop() {
    let start = ny("20260115T0900");
    for rule in [
        "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30",
        "FREQ=MONTHLY;BYMONTHDAY=31;BYMONTH=4;COUNT=5",
        "FREQ=DAILY;BYMONTH=2;BYMONTHDAY=30",
        "FREQ=HOURLY;BYMONTH=2;BYMONTHDAY=30",
        "FREQ=SECONDLY;BYMONTH=2;BYMONTHDAY=30",
        "FREQ=YEARLY;BYWEEKNO=53;BYMONTH=6",
        "FREQ=MONTHLY;BYDAY=MO;BYSETPOS=6",
    ] {
        let raw = calendar("20260115T0900", rule, "");
        let found = expand(rule, start, HOUR, false, Some(&raw), start, i64::MAX / 2).unwrap();
        assert_eq!(
            found.iter().map(|o| o.start).collect::<Vec<_>>(),
            [start],
            "{rule}"
        );
    }
}

#[test]
fn rules_within_a_day_fill_the_view_at_most_to_the_cap() {
    let start = ny("20200101T0000");
    let raw = calendar("20200101T0000", "FREQ=MINUTELY;INTERVAL=15", "");
    // An old series still reaches today's window, a day of it whole.
    let day = expand(
        "FREQ=MINUTELY;INTERVAL=15",
        start,
        15 * 60_000,
        false,
        Some(&raw),
        ny("20261215T0000"),
        ny("20261216T0000"),
    )
    .unwrap();
    assert_eq!(day.len(), 96);
    assert_eq!(
        walls([day[0].start, day[95].start]),
        list(&["20261215T0000", "20261215T2345"])
    );
    // A month of it stops at the cap, from the window's start.
    let month = expand(
        "FREQ=SECONDLY",
        start,
        1_000,
        false,
        Some(&calendar("20200101T0000", "FREQ=SECONDLY", "")),
        ny("20261201T0000"),
        ny("20270101T0000"),
    )
    .unwrap();
    assert_eq!(month.len(), super::MAX_OCCURRENCES);
    assert_eq!(month[0].start, ny("20261201T0000"));
}

#[test]
fn rules_with_many_starts_a_day_stay_bounded() {
    let all = |n: u32| (0..n).map(|v| v.to_string()).collect::<Vec<_>>().join(",");
    let (hours, minutes) = (all(24), all(60));
    for rule in [
        format!("FREQ=DAILY;BYHOUR={hours};BYMINUTE={minutes};BYSECOND={minutes};COUNT=4000000000"),
        format!(
            "FREQ=YEARLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR={hours};BYMINUTE={minutes};BYSECOND={minutes}"
        ),
        format!("FREQ=DAILY;BYHOUR={hours};BYMINUTE={minutes}"),
    ] {
        let raw = calendar("20000101T0000", &rule, "");
        let found = expand(
            &rule,
            ny("20000101T0000"),
            1_000,
            false,
            Some(&raw),
            ny("20261201T0000"),
            ny("20261208T0000"),
        )
        .unwrap();
        assert!(found.len() <= super::MAX_OCCURRENCES, "{rule}");
        // A day of 86,400 starts is more than one period may make.
        if !rule.contains("COUNT") && !rule.contains("YEARLY") {
            continue;
        }
        assert!(found.is_empty(), "{rule}");
    }
}

#[test]
fn rules_that_keep_few_of_many_starts_stop() {
    let all = |n: u32| (0..n).map(|v| v.to_string()).collect::<Vec<_>>().join(",");
    let (hours, minutes) = (all(24), all(60));
    // BYSETPOS keeps one start of each day's 86,400, so the walk from 1900
    // would build about 4 * 10^9 of them before the window.
    let rule = format!(
        "FREQ=DAILY;BYHOUR={hours};BYMINUTE={minutes};BYSECOND={minutes};BYSETPOS=1;COUNT=4000000000"
    );
    let raw = calendar("19000101T0000", &rule, "");
    let began = std::time::Instant::now();
    let found = expand(
        &rule,
        ny("19000101T0000"),
        1_000,
        false,
        Some(&raw),
        ny("20261201T0000"),
        ny("20261208T0000"),
    )
    .unwrap();
    eprintln!("BYSETPOS=1 from 1900: {:?}", began.elapsed());
    // The cap on starts built ends the walk long before the window.
    assert!(found.is_empty());
}

#[test]
fn dates_within_a_minute_name_one_occurrence() {
    // 59 s from a start is the same occurrence, 60 s is another. The
    // window starts at DTSTART, so the RDATE edges sit on either side of it.
    let extra = "EXDATE;TZID=America/New_York:20261202T085901,20261203T090100\r\n\
                 RDATE;TZID=America/New_York:20261201T090059,20261201T090100,20261203T085901\r\n";
    assert_eq!(
        starts(
            "20261201T0900",
            "FREQ=DAILY;COUNT=3",
            extra,
            "20270101T0000"
        ),
        list(&["20261201T0900", "20261201T0901", "20261203T0900"])
    );
}

/// The UTC midnights of the all-day dates `dates` ("YYYYMMDD").
fn utc_dates(dates: &[&str]) -> Vec<i64> {
    dates
        .iter()
        .map(|date| {
            NaiveDate::parse_from_str(date, "%Y%m%d")
                .unwrap()
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
                .timestamp_millis()
        })
        .collect()
}

#[test]
fn an_all_day_series_adds_dates_once() {
    let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:days@test\r\n\
               DTSTART;VALUE=DATE:20261201\r\nRRULE:FREQ=WEEKLY;COUNT=2\r\n\
               RDATE;VALUE=DATE:20261205,20261208\r\n\
               END:VEVENT\r\nEND:VCALENDAR\r\n";
    let start = utc_dates(&["20261201"])[0];
    let found = expand(
        "FREQ=WEEKLY;COUNT=2",
        start,
        DAY,
        true,
        Some(raw),
        start,
        start + 60 * DAY,
    )
    .unwrap();
    assert_eq!(
        found.iter().map(|o| o.start).collect::<Vec<_>>(),
        utc_dates(&["20261201", "20261205", "20261208"])
    );
    assert!(found.iter().all(|o| o.end - o.start == DAY));
}

#[test]
fn a_date_added_twice_shows_once_and_one_past_until_shows() {
    assert_eq!(
        starts(
            "20261201T0900",
            "FREQ=DAILY;COUNT=3",
            "RDATE;TZID=America/New_York:20261202T090000\r\n",
            "20270101T0000"
        ),
        list(&["20261201T0900", "20261202T0900", "20261203T0900"])
    );
    // RDATE doesn't answer to the rule's UNTIL.
    assert_eq!(
        starts(
            "20261201T0900",
            "FREQ=DAILY;UNTIL=20261202T235959Z",
            "RDATE;TZID=America/New_York:20261210T090000\r\n",
            "20270101T0000"
        ),
        list(&["20261201T0900", "20261202T0900", "20261210T0900"])
    );
}

#[test]
fn a_week_number_without_days_is_the_whole_week() {
    assert_eq!(
        starts(
            "19970512T0900",
            "FREQ=YEARLY;BYWEEKNO=20;COUNT=10",
            "",
            "19990101T0000"
        ),
        cat(vec![
            on("199705", &[12, 13, 14, 15, 16, 17, 18]),
            on("199805", &[11, 12, 13]),
        ])
    );
}

#[test]
fn a_numbered_weekday_in_a_yearly_rule_counts_within_its_month() {
    let to = "20290101T0000";
    assert_eq!(
        starts(
            "20260525T0900",
            "FREQ=YEARLY;BYMONTH=5;BYDAY=-1MO;COUNT=3",
            "",
            to
        ),
        list(&["20260525T0900", "20270531T0900", "20280529T0900"])
    );
    assert_eq!(
        starts(
            "20260510T0900",
            "FREQ=YEARLY;BYMONTH=5;BYDAY=2SU;COUNT=2",
            "",
            to
        ),
        list(&["20260510T0900", "20270509T0900"])
    );
}
