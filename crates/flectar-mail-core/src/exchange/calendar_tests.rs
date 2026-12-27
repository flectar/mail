//! The calendar requests against the fake mailbox: the folders they find,
//! the changes they list, and what they read of calendar items, series
//! patterns included.

use super::*;
use crate::exchange::soap::FAILED;
use crate::exchange::test_mailbox::{Item as Mail, Mailbox, ROOT, ago, meeting_id, zone_by_rules};
use crate::exchange::test_server::{CERT, FakeExchange, Setup};
use crate::exchange::{Credentials, Endpoint, TOO_LARGE, xml};
use crate::net::proxy::Owner;

async fn start(mailbox: &Mailbox) -> (FakeExchange, Client) {
    let server = FakeExchange::start(Setup {
        answer: mailbox.answer(),
        ..Setup::ntlm()
    })
    .await;
    let client = Client::new(
        &Endpoint {
            url: server.url(),
            trusted_certificate_pem: CERT.into(),
            owner: Owner::App,
        },
        Credentials {
            user: "EXAMPLE\\ana".into(),
            password: "s3cret".into(),
        },
    )
    .unwrap();
    (server, client)
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// An event of its own, as GetItem answers for it.
fn single(subject: &str) -> String {
    format!(
        concat!(
            "<t:Subject>{subject}</t:Subject>",
            "<t:Start>2026-12-23T09:00:00Z</t:Start><t:End>2026-12-23T10:00:00Z</t:End>",
            "<t:IsAllDayEvent>false</t:IsAllDayEvent>",
            "<t:CalendarItemType>Single</t:CalendarItemType>",
        ),
        subject = subject
    )
}

fn folder(id: &str, name: &str, default: bool) -> CalendarFolder {
    CalendarFolder {
        id: id.into(),
        name: name.into(),
        default,
    }
}

#[tokio::test]
async fn the_calendars_are_the_calendar_folders_the_user_sees() {
    let mailbox = Mailbox::new();
    mailbox.add_folder_as(
        "f-team",
        "f-calendar",
        "Team",
        "CalendarFolder",
        "IPF.Appointment",
    );
    mailbox.add_folder_as(
        "f-trips",
        ROOT,
        "Trips",
        "CalendarFolder",
        "IPF.Appointment",
    );
    mailbox.add_folder_as(
        "f-people",
        ROOT,
        "Contacts",
        "ContactsFolder",
        "IPF.Contact",
    );
    // Deleted into Deleted Items, or into a folder there.
    mailbox.add_folder_as(
        "f-old",
        "f-deleted",
        "Old",
        "CalendarFolder",
        "IPF.Appointment",
    );
    mailbox.add_folder("f-kept", "f-deleted", "Kept");
    mailbox.add_folder_as(
        "f-older",
        "f-kept",
        "Older",
        "CalendarFolder",
        "IPF.Appointment",
    );
    mailbox.add_folder_as(
        "f-hidden",
        ROOT,
        "Hidden",
        "CalendarFolder",
        "IPF.Appointment",
    );
    mailbox.change_folder("f-hidden", |folder| folder.hidden = true);
    let (_server, client) = start(&mailbox).await;

    let mut calendars = client.calendar_folders().await.unwrap();
    calendars.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(
        calendars,
        vec![
            folder("f-calendar", "Calendar", true),
            folder("f-team", "Team", false),
            folder("f-trips", "Trips", false),
        ]
    );
    // The tree is read whole, without a state kept from before.
    let tree = mailbox.requests("SyncFolderHierarchy");
    assert_eq!(tree.len(), 1);
    assert!(!tree[0].contains("SyncState"), "{}", tree[0]);
}

#[tokio::test]
async fn a_calendar_lists_its_events_then_their_changes() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::event("e-1", "f-calendar", &single("Plan")));
    mailbox.add_item(Mail::event("e-2", "f-calendar", &single("Review")));
    let (_server, client) = start(&mailbox).await;

    let page = client
        .calendar_changes("f-calendar", None)
        .await
        .unwrap()
        .unwrap();
    assert!(page.last);
    let listed = |id: &str, event: bool| Change::Changed {
        id: id.into(),
        key: Some("k1".into()),
        event,
        new: true,
    };
    assert_eq!(page.changes, vec![listed("e-1", true), listed("e-2", true)]);
    let request = mailbox.requests("SyncFolderItems").remove(0);
    assert!(
        request.contains(r#"<t:FolderId Id="f-calendar"/>"#),
        "{request}"
    );
    assert!(request.contains("<m:MaxChangesReturned>512</m:MaxChangesReturned>"));
    assert!(request.contains("<t:BaseShape>IdOnly</t:BaseShape>"));

    mailbox.change_item("e-1", |item| item.properties = Some(single("Plan B")));
    mailbox.delete_item("e-2");
    // Something that isn't a calendar item, as a client may leave there.
    mailbox.add_item(Mail::message("m-1", "f-calendar", "Note", &ago(1)));
    let next = client
        .calendar_changes("f-calendar", Some(&page.state))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next.changes,
        vec![
            Change::Changed {
                id: "e-1".into(),
                key: Some("k2".into()),
                event: true,
                new: false,
            },
            Change::Deleted { id: "e-2".into() },
            listed("m-1", false),
        ]
    );

    let gone = client
        .calendar_changes("f-nowhere", None)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(gone.code(), "ErrorSyncFolderNotFound");
}

/// A series of meetings Ana organizes every other Monday and Wednesday, in
/// Berlin's time zone, that the user accepted: one occurrence moved, one
/// deleted.
fn series(global_id: &[u8]) -> String {
    format!(
        concat!(
            "<t:Subject>Weekly sync</t:Subject>",
            "<t:Sensitivity>Private</t:Sensitivity>",
            r#"<t:Body BodyType="Text">Agenda in the doc.&#13;&#10;</t:Body>"#,
            "<t:Categories><t:String>Team</t:String><t:String>Blue category</t:String></t:Categories>",
            "<t:ReminderIsSet>true</t:ReminderIsSet>",
            "<t:ReminderMinutesBeforeStart>15</t:ReminderMinutesBeforeStart>",
            "<t:ExtendedProperty>",
            r#"<t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="35" PropertyType="Binary"/>"#,
            "<t:Value>{global_id}</t:Value></t:ExtendedProperty>",
            "<t:UID>040000008200E00074C5B7101A82E008</t:UID>",
            "<t:Start>2026-12-07T09:00:00Z</t:Start><t:End>2026-12-07T09:30:00Z</t:End>",
            "<t:IsAllDayEvent>false</t:IsAllDayEvent>",
            "<t:LegacyFreeBusyStatus>Free</t:LegacyFreeBusyStatus>",
            "<t:Location>Room 4</t:Location>",
            "<t:IsMeeting>true</t:IsMeeting><t:IsCancelled>false</t:IsCancelled>",
            "<t:CalendarItemType>RecurringMaster</t:CalendarItemType>",
            "<t:MyResponseType>Accept</t:MyResponseType>",
            "<t:Organizer><t:Mailbox><t:Name>Ana Silva</t:Name>",
            "<t:EmailAddress>ana@example.test</t:EmailAddress>",
            "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:Organizer>",
            "<t:RequiredAttendees>",
            "<t:Attendee><t:Mailbox><t:Name>Me</t:Name><t:EmailAddress>me@example.test</t:EmailAddress>",
            "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox><t:ResponseType>Unknown</t:ResponseType></t:Attendee>",
            // Someone who left, whose address is an Exchange one alone.
            "<t:Attendee><t:Mailbox><t:Name>Old</t:Name><t:EmailAddress>/o=Example/cn=old</t:EmailAddress>",
            "<t:RoutingType>EX</t:RoutingType></t:Mailbox></t:Attendee>",
            "</t:RequiredAttendees>",
            "<t:OptionalAttendees>",
            "<t:Attendee><t:Mailbox><t:Name>Bo</t:Name><t:EmailAddress>bo@example.test</t:EmailAddress>",
            "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox><t:ResponseType>Decline</t:ResponseType></t:Attendee>",
            "</t:OptionalAttendees>",
            "<t:Resources>",
            "<t:Attendee><t:Mailbox><t:Name>Room 4</t:Name><t:EmailAddress>room4@example.test</t:EmailAddress>",
            "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox><t:ResponseType>Accept</t:ResponseType></t:Attendee>",
            "</t:Resources>",
            "<t:AppointmentSequenceNumber>2</t:AppointmentSequenceNumber>",
            "<t:Recurrence><t:WeeklyRecurrence><t:Interval>2</t:Interval>",
            "<t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek><t:FirstDayOfWeek>Sunday</t:FirstDayOfWeek>",
            "</t:WeeklyRecurrence><t:EndDateRecurrence><t:StartDate>2026-12-07+01:00</t:StartDate>",
            "<t:EndDate>2027-02-01+01:00</t:EndDate></t:EndDateRecurrence></t:Recurrence>",
            "<t:ModifiedOccurrences><t:Occurrence><t:ItemId Id=\"e-1-x\" ChangeKey=\"x1\"/>",
            "<t:Start>2026-12-09T11:00:00Z</t:Start><t:End>2026-12-09T11:30:00Z</t:End>",
            "<t:OriginalStart>2026-12-09T09:00:00Z</t:OriginalStart></t:Occurrence></t:ModifiedOccurrences>",
            "<t:DeletedOccurrences><t:DeletedOccurrence><t:Start>2026-12-21T09:00:00Z</t:Start>",
            "</t:DeletedOccurrence></t:DeletedOccurrences>",
            "<t:StartTimeZoneId>W. Europe Standard Time</t:StartTimeZoneId>",
        ),
        global_id = BASE64.encode(global_id)
    )
}

fn address(name: &str, email: &str) -> Address {
    Address {
        name: Some(name.into()),
        email: email.into(),
    }
}

#[tokio::test]
async fn events_are_read_with_their_people_and_pattern() {
    let mailbox = Mailbox::new();
    let global_id = meeting_id(None);
    mailbox.add_item(Mail::event("e-1", "f-calendar", &series(&global_id)));
    let (_server, client) = start(&mailbox).await;

    let mut items = client
        .calendar_items(&ids(&["e-1", "gone"]), true)
        .await
        .unwrap()
        .into_iter();
    let item = items.next().unwrap().unwrap();
    assert_eq!(
        items.next().unwrap().unwrap_err().code(),
        "ErrorItemNotFound"
    );

    let request = mailbox.requests("GetItem").remove(0);
    for asked in [
        "<t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType>",
        r#"<t:FieldURI FieldURI="item:ParentFolderId"/>"#,
        r#"<t:FieldURI FieldURI="calendar:ModifiedOccurrences"/>"#,
        r#"<t:FieldURI FieldURI="calendar:StartTimeZoneId"/>"#,
        r#"<t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="35" PropertyType="Binary"/>"#,
        r#"<t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="3" PropertyType="Binary"/>"#,
        r#"<t:ExtendedFieldURI DistinguishedPropertySetId="Appointment" PropertyId="33320" PropertyType="SystemTime"/>"#,
        r#"<t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="14" PropertyType="Integer"/>"#,
    ] {
        assert!(request.contains(asked), "{asked} in {request}");
    }

    let time = |text: &str| crate::exchange::mail::date_ms(text).unwrap();
    assert_eq!(
        item,
        CalendarItem {
            id: "e-1".into(),
            key: Some("k1".into()),
            folder: Some("f-calendar".into()),
            kind: ItemType::RecurringMaster,
            global_object_id: Some(global_id),
            uid: Some("040000008200E00074C5B7101A82E008".into()),
            subject: Some("Weekly sync".into()),
            body: Some("Agenda in the doc.".into()),
            location: Some("Room 4".into()),
            categories: vec!["Team".into(), "Blue category".into()],
            sensitivity: Sensitivity::Private,
            reminder: Some(15),
            start_ms: Some(time("2026-12-07T09:00:00Z")),
            end_ms: Some(time("2026-12-07T09:30:00Z")),
            original_start_ms: None,
            day: None,
            replaced_ms: None,
            series_time: None,
            all_day: false,
            time_zone: Some("W. Europe Standard Time".into()),
            zone_rules: None,
            free: true,
            cancelled: false,
            meeting: true,
            my_response: Some(Response::Accept),
            organizer: Some(address("Ana Silva", "ana@example.test")),
            attendees: vec![
                Attendee {
                    address: address("Me", "me@example.test"),
                    role: Role::Required,
                    response: Some(Response::Unknown),
                },
                Attendee {
                    address: address("Bo", "bo@example.test"),
                    role: Role::Optional,
                    response: Some(Response::Decline),
                },
                Attendee {
                    address: address("Room 4", "room4@example.test"),
                    role: Role::Resource,
                    response: Some(Response::Accept),
                },
            ],
            sequence: Some(2),
            recurrence: Some(Recurrence {
                pattern: Pattern::Weekly {
                    interval: 2,
                    days: vec![Day::Monday, Day::Wednesday],
                    first_day: Some(Day::Sunday),
                },
                end: End::On(NaiveDate::from_ymd_opt(2027, 2, 1).unwrap()),
            }),
            modified: vec![Occurrence {
                id: "e-1-x".into(),
                start_ms: Some(time("2026-12-09T11:00:00Z")),
                end_ms: Some(time("2026-12-09T11:30:00Z")),
                original_start_ms: time("2026-12-09T09:00:00Z"),
            }],
            deleted: vec![time("2026-12-21T09:00:00Z")],
        }
    );
}

#[tokio::test]
async fn an_occurrence_without_its_series_says_which_it_is() {
    let series = meeting_id(None);
    let mut occurrence = series.clone();
    occurrence[16..20].copy_from_slice(&[0x07, 0xEA, 11, 16]);
    let property = |set: &str, id: &str, kind: &str, value: &str| {
        format!(
            concat!(
                r#"<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="{}" "#,
                r#"PropertyId="{}" PropertyType="{}"/><t:Value>{}</t:Value></t:ExtendedProperty>"#,
            ),
            set, id, kind, value
        )
    };
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::event(
        "e-1",
        "f-calendar",
        &[
            single("Weekly, this once"),
            property("Meeting", "35", "Binary", &BASE64.encode(&series)),
            property("Meeting", "3", "Binary", &BASE64.encode(&occurrence)),
            // Answers may give the number in hexadecimal.
            property(
                "Appointment",
                "0x8228",
                "SystemTime",
                "2026-11-16T09:00:00Z",
            ),
            // 10 hours, 30 minutes and 5 seconds.
            property("Meeting", "14", "Integer", "42885"),
        ]
        .concat(),
    ));
    // An event that doesn't repeat has the same id twice.
    mailbox.add_item(Mail::event(
        "e-2",
        "f-calendar",
        &[
            single("Plan"),
            property("Meeting", "35", "Binary", &BASE64.encode(&series)),
            property("Meeting", "3", "Binary", &BASE64.encode(&series)),
            property("Meeting", "14", "Integer", "0"),
        ]
        .concat(),
    ));
    let (_server, client) = start(&mailbox).await;
    let items: Vec<CalendarItem> = client
        .calendar_items(&ids(&["e-1", "e-2"]), true)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.unwrap())
        .collect();
    assert_eq!(items[0].global_object_id.as_deref(), Some(&*series));
    assert_eq!(items[0].day, NaiveDate::from_ymd_opt(2026, 11, 16));
    assert_eq!(
        items[0].replaced_ms,
        crate::exchange::mail::date_ms("2026-11-16T09:00:00Z")
    );
    assert_eq!(items[0].series_time, NaiveTime::from_hms_opt(10, 30, 5));
    assert_eq!(
        (items[1].day, items[1].replaced_ms, items[1].series_time),
        (None, None, None)
    );
}

#[tokio::test]
async fn an_item_without_a_reminder_or_global_id_has_none() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::event(
        "e-1",
        "f-calendar",
        &format!(
            "{}<t:ReminderIsSet>false</t:ReminderIsSet>{}",
            single("Plan"),
            "<t:ReminderMinutesBeforeStart>15</t:ReminderMinutesBeforeStart>",
        ),
    ));
    let (_server, client) = start(&mailbox).await;
    let item = client
        .calendar_items(&ids(&["e-1"]), true)
        .await
        .unwrap()
        .remove(0)
        .unwrap();
    assert_eq!(item.reminder, None);
    assert_eq!(item.global_object_id, None);
    assert_eq!(item.kind, ItemType::Single);
    assert_eq!(item.recurrence, None);
}

#[tokio::test]
async fn the_rules_of_a_zone_are_read_on_their_own() {
    let mailbox = Mailbox::new();
    let phone = format!("{}{}", single("Plan"), zone_by_rules("-PT9H", None));
    mailbox.add_item(Mail::event("e-1", "f-calendar", &phone));
    mailbox.add_item(Mail::event("e-2", "f-calendar", &single("Review")));
    let (_server, client) = start(&mailbox).await;

    let mut answers = client
        .zone_rules(&ids(&["e-1", "e-2", "gone"]))
        .await
        .unwrap()
        .into_iter();
    assert!(answers.next().unwrap().unwrap().is_some());
    assert_eq!(answers.next().unwrap(), Ok(None));
    assert_eq!(
        answers.next().unwrap().unwrap_err().code(),
        "ErrorItemNotFound"
    );
    let request = mailbox.requests("GetItem").remove(0);
    let shape = concat!(
        "<t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType><t:AdditionalProperties>",
        r#"<t:FieldURI FieldURI="calendar:StartTimeZone"/></t:AdditionalProperties>"#,
    );
    assert!(request.contains(shape), "{request}");
}

#[tokio::test]
async fn an_item_that_fails_the_request_fails_alone() {
    let mailbox = Mailbox::new();
    let names: Vec<String> = (0..BATCH).map(|at| format!("e-{at}")).collect();
    for name in &names {
        let subject = match name.as_str() {
            "e-2" => "x".repeat(ITEMS_LIMIT),
            _ => name.clone(),
        };
        mailbox.add_item(Mail::event(name, "f-calendar", &single(&subject)));
    }
    mailbox.damage_item("e-6", None);
    let (_server, client) = start(&mailbox).await;
    let answers = client.calendar_items(&names, true).await.unwrap();
    assert_eq!(answers.len(), names.len());
    for (name, answer) in names.iter().zip(answers) {
        match (name.as_str(), answer) {
            ("e-2", Err(problem)) => assert_eq!(problem.code(), TOO_LARGE),
            ("e-6", Err(problem)) => {
                assert_eq!(problem.code(), FAILED);
                let error = client.error(problem).to_string();
                assert!(error.contains("ErrorInternalServerError"), "{error}");
                assert!(!error.contains(FAILED), "{error}");
            }
            (name, answer) => assert_eq!(answer.unwrap().subject.as_deref(), Some(name)),
        }
    }

    // Each may, as long as the server answers the lightest request.
    for name in &names {
        mailbox.damage_item(name, None);
    }
    for answer in client.calendar_items(&names, true).await.unwrap() {
        assert_eq!(answer.unwrap_err().code(), FAILED);
    }
    let asked = mailbox.requests("GetItem").len();
    mailbox.refuse("GetFolder", "ErrorMailboxStoreUnavailable");
    let error = client.calendar_items(&names, true).await.unwrap_err();
    assert!(
        error.to_string().contains("ErrorMailboxStoreUnavailable"),
        "{error}"
    );
    assert_eq!(mailbox.requests("GetItem").len(), asked + 1);
}

#[tokio::test]
async fn items_an_answer_lacks_are_asked_for_again() {
    let mailbox = Mailbox::new();
    let names: Vec<String> = (0..BATCH).map(|at| format!("e-{at}")).collect();
    for name in &names {
        mailbox.add_item(Mail::event(name, "f-calendar", &single(name)));
    }
    let (_server, client) = start(&mailbox).await;
    let subjects = async || {
        let answers = client.calendar_items(&names, true).await?;
        let subjects = answers.into_iter().map(|answer| match answer {
            Ok(item) => item.subject.unwrap(),
            Err(problem) => problem.code().to_owned(),
        });
        Ok::<Vec<String>, CoreError>(subjects.collect())
    };
    // One cut short.
    mailbox.hang_up_on("GetItem");
    assert_eq!(subjects().await.unwrap(), names);

    // One that stops at an item, as the server does when it takes the next
    // ones to fail as well.
    mailbox.stop_reading_at("e-3", "ErrorInternalServerError");
    mailbox.stop_reading_at("e-9", "ErrorItemCorrupt");
    let mut expected = names.clone();
    expected[3] = "ErrorInternalServerError".into();
    expected[9] = "ErrorItemCorrupt".into();
    let asked = mailbox.requests("GetItem").len();
    assert_eq!(subjects().await.unwrap(), expected);
    assert_eq!(mailbox.requests("GetItem").len(), asked + 2);

    // The server fails at everything.
    mailbox.refuse("GetFolder", "ErrorMailboxStoreUnavailable");
    let error = subjects().await.unwrap_err().to_string();
    assert!(error.contains("ErrorMailboxStoreUnavailable"), "{error}");
}

/// The pattern and range of a `<t:Recurrence>` holding `parts`.
fn pattern(parts: &str) -> Option<Recurrence> {
    let element = xml::parse(&format!("<t:Recurrence>{parts}</t:Recurrence>")).unwrap();
    recurrence(&element)
}

const NO_END: &str = "<t:NoEndRecurrence><t:StartDate>2027-01-31</t:StartDate></t:NoEndRecurrence>";

#[test]
fn every_pattern_and_range_is_read() {
    let read = |pattern_part: &str| pattern(&format!("{pattern_part}{NO_END}")).unwrap().pattern;
    assert_eq!(
        read("<t:DailyRecurrence><t:Interval>3</t:Interval></t:DailyRecurrence>"),
        Pattern::Daily { interval: 3 }
    );
    assert_eq!(
        read(concat!(
            "<t:WeeklyRecurrence><t:Interval>1</t:Interval>",
            "<t:DaysOfWeek>Friday</t:DaysOfWeek></t:WeeklyRecurrence>",
        )),
        Pattern::Weekly {
            interval: 1,
            days: vec![Day::Friday],
            first_day: None,
        }
    );
    assert_eq!(
        read(concat!(
            "<t:AbsoluteMonthlyRecurrence><t:Interval>1</t:Interval>",
            "<t:DayOfMonth>31</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>",
        )),
        Pattern::AbsoluteMonthly {
            interval: 1,
            day: 31
        }
    );
    assert_eq!(
        read(concat!(
            "<t:RelativeMonthlyRecurrence><t:Interval>2</t:Interval>",
            "<t:DaysOfWeek>Weekday</t:DaysOfWeek><t:DayOfWeekIndex>Last</t:DayOfWeekIndex>",
            "</t:RelativeMonthlyRecurrence>",
        )),
        Pattern::RelativeMonthly {
            interval: 2,
            days: Days::Weekday,
            index: Index::Last,
        }
    );
    assert_eq!(
        read(concat!(
            "<t:AbsoluteYearlyRecurrence><t:DayOfMonth>29</t:DayOfMonth>",
            "<t:Month>February</t:Month></t:AbsoluteYearlyRecurrence>",
        )),
        Pattern::AbsoluteYearly { month: 2, day: 29 }
    );
    assert_eq!(
        read(concat!(
            "<t:RelativeYearlyRecurrence><t:DaysOfWeek>Sunday</t:DaysOfWeek>",
            "<t:DayOfWeekIndex>Second</t:DayOfWeekIndex><t:Month>March</t:Month>",
            "</t:RelativeYearlyRecurrence>",
        )),
        Pattern::RelativeYearly {
            month: 3,
            days: Days::One(Day::Sunday),
            index: Index::Second,
        }
    );

    let daily = "<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>";
    let range = |range_part: &str| pattern(&format!("{daily}{range_part}")).unwrap().end;
    assert_eq!(range(NO_END), End::Never);
    assert_eq!(
        range(concat!(
            "<t:EndDateRecurrence><t:StartDate>2027-01-31-08:00</t:StartDate>",
            "<t:EndDate>2027-03-01-08:00</t:EndDate></t:EndDateRecurrence>",
        )),
        End::On(NaiveDate::from_ymd_opt(2027, 3, 1).unwrap())
    );
    assert_eq!(
        range(concat!(
            "<t:NumberedRecurrence><t:StartDate>2027-01-31Z</t:StartDate>",
            "<t:NumberOfOccurrences>10</t:NumberOfOccurrences></t:NumberedRecurrence>",
        )),
        End::After(10)
    );
}

#[test]
fn patterns_this_app_cant_follow_are_none() {
    let daily = "<t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence>";
    for (pattern_part, range_part) in [
        // No pattern, or no range.
        ("", NO_END),
        (daily, ""),
        // A week without days, or with a group of days a week can't take.
        (
            "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek/></t:WeeklyRecurrence>",
            NO_END,
        ),
        (
            "<t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Weekday</t:DaysOfWeek></t:WeeklyRecurrence>",
            NO_END,
        ),
        // A day no month has, a month that isn't one, an index that isn't
        // one.
        (
            "<t:AbsoluteMonthlyRecurrence><t:Interval>1</t:Interval><t:DayOfMonth>0</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>",
            NO_END,
        ),
        (
            "<t:AbsoluteYearlyRecurrence><t:DayOfMonth>1</t:DayOfMonth><t:Month>Smarch</t:Month></t:AbsoluteYearlyRecurrence>",
            NO_END,
        ),
        (
            "<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday</t:DaysOfWeek><t:DayOfWeekIndex>Fifth</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence>",
            NO_END,
        ),
        // No occurrences.
        (
            daily,
            "<t:NumberedRecurrence><t:StartDate>2027-01-31</t:StartDate><t:NumberOfOccurrences>0</t:NumberOfOccurrences></t:NumberedRecurrence>",
        ),
    ] {
        let parts = format!("{pattern_part}{range_part}");
        assert_eq!(pattern(&parts), None, "{parts}");
    }
}
