//! The calendars of a mailbox through Outlook on the web, read only.
//!
//! The service gives the properties Exchange Web Services give, as JSON and
//! under a few other names. Its answers are made into the elements those
//! services would have sent, so what an event says is read in one place, in
//! [`crate::exchange::calendar`].

use super::{
    Client, ITEM_CHANGES_LIMIT, id_of, is_last, item_ids, outcome, property, shape, text, typed,
    unusable,
};
use crate::error::{CoreError, Result};
use crate::exchange::calendar::{
    self, CalendarFolder, CalendarItem, Change, ChangePage, ITEMS_LIMIT,
};
use crate::exchange::mail::Outcome;
use crate::exchange::soap::Problem;
use crate::exchange::time_zone::ZoneRules;
use crate::exchange::xml::Element;
use serde_json::{Value, json};

/// The most changes one SyncFolderItems request returns.
const MAX_CHANGES: usize = 512;

/// The members that hold typed objects, which over EWS are elements named by
/// their type, right inside the element around.
const NAMED_BY_TYPE: [&str; 3] = ["Transition", "RecurrencePattern", "RecurrenceRange"];

/// What each member of a list is as an element.
fn member_name(list: &str) -> &'static str {
    match list {
        "RequiredAttendees" | "OptionalAttendees" | "Resources" => "Attendee",
        "ModifiedOccurrences" => "Occurrence",
        "DeletedOccurrences" => "DeletedOccurrence",
        "Categories" => "String",
        "Periods" => "Period",
        "TransitionsGroups" => "TransitionsGroup",
        _ => "",
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn type_of(value: &Value) -> &str {
    let kind = value["__type"].as_str().unwrap_or_default();
    kind.split(':').next().unwrap_or_default()
}

fn plain(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        _ => None,
    }
}

/// `value` as the element `name`. A plain member is there both as an attribute
/// and as a child, as EWS has some as one and some as the other.
fn element(name: &str, value: &Value) -> Element {
    let mut element = Element::named(name);
    let members = match value {
        Value::Object(members) => members,
        Value::Array(values) => {
            for value in values {
                let named = match member_name(name) {
                    "" => type_of(value),
                    member => member,
                };
                element.children.push(self::element(named, value));
            }
            return element;
        }
        value => {
            element.set_text(plain(value).unwrap_or_default());
            return element;
        }
    };
    for (key, value) in members {
        let key = match (name, key.as_str()) {
            (_, "__type") => continue,
            ("CalendarItem", "FreeBusyType") => "LegacyFreeBusyStatus",
            ("CalendarItem", "ResponseType") => "MyResponseType",
            (_, key) => key,
        };
        if NAMED_BY_TYPE.contains(&key) {
            let one = std::slice::from_ref(value);
            let values = value.as_array().map_or(one, Vec::as_slice);
            let named = values
                .iter()
                .map(|value| self::element(type_of(value), value));
            element.children.extend(named);
        } else if key == "ExtendedProperty" {
            let values = value.as_array().into_iter().flatten();
            element
                .children
                .extend(values.map(|value| self::element(key, value)));
        } else if let Some(mut text) = plain(value) {
            // Recurrences name their month, unlike the changes of a clock.
            if key == "Month"
                && name.ends_with("Recurrence")
                && let Some(month) = text.parse::<usize>().ok().filter(|month| *month > 0)
                && let Some(month) = MONTHS.get(month - 1)
            {
                text = (*month).to_owned();
            }
            element.set_attribute(key, &text);
            // Its transitions are counted.
            if name != "TransitionsGroup" {
                let mut child = Element::named(key);
                child.set_text(text);
                element.children.push(child);
            }
        } else if let Some(text) = match key {
            "Body" | "To" => plain(&value["Value"]),
            "Location" => plain(&value["DisplayName"]),
            _ => None,
        } {
            let mut child = Element::named(key);
            child.set_text(text);
            element.children.push(child);
        } else if !value.is_null() {
            element.children.push(self::element(key, value));
        }
    }
    element
}

/// A response message with one item, as EWS answers.
fn message(value: &Value) -> Element {
    let mut message = Element::named("GetItemResponseMessage");
    let class = value["ResponseClass"].as_str().unwrap_or_default();
    message.set_attribute("ResponseClass", class);
    for name in ["ResponseCode", "MessageText"] {
        if let Some(words) = text(&value[name]) {
            let mut child = Element::named(name);
            child.set_text(words.to_owned());
            message.children.push(child);
        }
    }
    let mut items = Element::named("Items");
    let values = value["Items"].as_array().into_iter().flatten();
    items
        .children
        .extend(values.map(|item| element(type_of(item), item)));
    message.children.push(items);
    message
}

fn change_page(message: &Value) -> Result<ChangePage> {
    let state = text(&message["SyncState"]).ok_or_else(|| unusable("a sync state"))?;
    let changes = match &message["Changes"]["Changes"] {
        Value::Null => &[][..],
        Value::Array(changes) => changes,
        _ => return Err(unusable("a list of changes")),
    };
    let changes = changes.iter().map(|change| {
        let item = &change["Item"];
        let id = id_of(&change["ItemId"]).or_else(|| id_of(&item["ItemId"]));
        let id = id.ok_or_else(|| unusable("a changed event's id"))?;
        Ok(match change["ChangeType"].as_str() {
            Some("Delete") => Some(Change::Deleted { id }),
            Some(kind @ ("Create" | "Update")) => Some(Change::Changed {
                id,
                key: text(&item["ItemId"]["ChangeKey"]).map(str::to_owned),
                event: type_of(item) == "CalendarItem",
                new: kind == "Create",
            }),
            // Events aren't read or unread.
            Some("ReadFlagChange") => None,
            _ => return Err(unusable("a kind of change this app knows")),
        })
    });
    Ok(ChangePage {
        state: state.to_owned(),
        last: is_last(message),
        changes: changes
            .filter_map(Result::transpose)
            .collect::<Result<_>>()?,
    })
}

impl Client {
    /// The mailbox's calendars but those in Deleted Items.
    pub(crate) async fn calendar_folders(&self) -> Result<Vec<CalendarFolder>> {
        let tree = self.folders().await?;
        let deleted = tree.known.get("deleteditems");
        let parent = |id: &str| {
            let folder = tree.folders.iter().find(|folder| folder.ews_id == id)?;
            folder.parent_id.as_ref()
        };
        let in_deleted_items = |id: &String| {
            // A way up as long as the folders are many goes in a circle.
            std::iter::successors(parent(id), |id| parent(id))
                .take(tree.folders.len())
                .any(|parent| Some(parent) == deleted)
        };
        let calendars = tree.folders.iter().filter(|folder| {
            tree.calendars.contains(&folder.ews_id)
                && !folder.hidden
                && !in_deleted_items(&folder.ews_id)
        });
        Ok(calendars
            .map(|folder| CalendarFolder {
                default: tree.known.get("calendar") == Some(&folder.ews_id),
                id: folder.ews_id.clone(),
                name: folder.name.clone(),
            })
            .collect())
    }

    pub(crate) async fn calendar_changes(
        &self,
        folder_id: &str,
        state: Option<&str>,
    ) -> Result<Outcome<ChangePage>> {
        let folder = typed("FolderId", json!({ "Id": folder_id }));
        let mut body = json!({
            "ItemShape": shape("ItemResponseShape", Vec::new()),
            "SyncFolderId": typed("TargetFolderId", json!({ "BaseFolderId": folder })),
            "MaxChangesReturned": MAX_CHANGES,
            "SyncScope": "NormalItems",
        });
        if let Some(state) = state {
            body["SyncState"] = state.into();
        }
        let messages = self
            .messages("SyncFolderItems", body, ITEM_CHANGES_LIMIT, 1)
            .await?;
        if let Err(problem) = outcome(&messages[0]) {
            return Ok(Err(problem));
        }
        let page = change_page(&messages[0])?;
        if !page.last && page.changes.is_empty() && state == Some(page.state.as_str()) {
            return Err(unusable("the end of the changes"));
        }
        Ok(Ok(page))
    }

    pub(crate) async fn calendar_items(
        &self,
        ids: &[String],
        described: bool,
    ) -> Result<Vec<Outcome<CalendarItem>>> {
        let names = calendar::PROPERTIES.into_iter();
        let mut wanted: Vec<_> = names
            .filter(|name| described || *name != calendar::DESCRIPTION)
            .map(property)
            .collect();
        wanted.extend(calendar::EXTENDED_PROPERTIES.iter().map(|property| {
            let calendar::Extended(set, id, kind) = property;
            typed(
                "ExtendedPropertyUri",
                json!({ "DistinguishedPropertySetId": set, "PropertyId": id, "PropertyType": kind }),
            )
        }));
        self.each_event(ids, &wanted, calendar::calendar_item).await
    }

    pub(crate) async fn zone_rules(
        &self,
        ids: &[String],
    ) -> Result<Vec<Outcome<Option<ZoneRules>>>> {
        let zone = [property("calendar:StartTimeZone")];
        self.each_event(ids, &zone, calendar::start_zone_rules)
            .await
    }

    /// What `read` makes of each event, in that order. When a request fails
    /// for what it asks for, its halves are asked for on their own, so that
    /// one event the server fails at doesn't keep the others away.
    async fn each_event<T>(
        &self,
        ids: &[String],
        properties: &[Value],
        read: fn(&Element) -> Outcome<T>,
    ) -> Result<Vec<Outcome<T>>> {
        let mut found = Vec::with_capacity(ids.len());
        let mut batches = vec![ids];
        while let Some(batch) = batches.pop() {
            let mut shape = shape("ItemResponseShape", properties.to_vec());
            shape["BodyType"] = "Text".into();
            let body = json!({ "ItemShape": shape, "ItemIds": item_ids(batch) });
            let answer = self
                .messages("GetItem", body, ITEMS_LIMIT, batch.len())
                .await;
            let problem = match answer {
                Ok(messages) => {
                    found.extend(messages.iter().map(|value| read(&message(value))));
                    continue;
                }
                Err(CoreError::ResponseTooLarge { .. }) => Problem::too_large(),
                Err(CoreError::Exchange(error) | CoreError::Network(error)) => {
                    Problem::failed(error)
                }
                Err(error) => return Err(error),
            };
            if batch.len() > 1 {
                let (first, second) = batch.split_at(batch.len() / 2);
                batches.extend([second, first]);
            } else {
                found.push(Err(problem));
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::calendar::{Day, End, ItemType, Pattern, Response, Role};

    fn read(item: Value) -> CalendarItem {
        let answer =
            json!({ "ResponseClass": "Success", "ResponseCode": "NoError", "Items": [item] });
        calendar::calendar_item(&message(&answer)).unwrap()
    }

    /// As the service gives a weekly meeting with a moved and a deleted date.
    #[test]
    fn reads_a_series() {
        let item = read(json!({
            "__type": "CalendarItem:#Exchange", "UID": "uid", "ItemId": { "__type": "ItemId:#Exchange", "ChangeKey": "k", "Id": "id" },
            "ParentFolderId": { "Id": "cal" }, "Start": "2026-01-07T08:00:00Z", "End": "2026-01-07T09:00:00Z", "Subject": "Runde",
            "Sensitivity": "Private", "IsAllDayEvent": false, "Body": { "BodyType": "Text", "Value": "Schöne Grüße" }, "FreeBusyType": "Free",
            "Location": { "DisplayName": "Raum 1", "PostalAddress": { "Type": "Unknown" } }, "Categories": ["Rot", "Blau"],
            "IsMeeting": true, "IsCancelled": false, "CalendarItemType": "RecurringMaster", "ResponseType": "Tentative",
            "Organizer": { "Mailbox": { "Name": "Bob", "EmailAddress": "bob@example.com", "RoutingType": "SMTP" } },
            "RequiredAttendees": [{ "Mailbox": { "Name": "Ana", "EmailAddress": "ana@example.com", "RoutingType": "SMTP" }, "ResponseType": "Accept" }],
            "OptionalAttendees": [{ "Mailbox": { "Name": "Eva", "EmailAddress": "eva@example.com", "RoutingType": "SMTP" }, "ResponseType": "Unknown" }],
            "ReminderIsSet": true, "ReminderMinutesBeforeStart": 30, "AppointmentSequenceNumber": 2,
            "ExtendedProperty": [{ "ExtendedFieldURI": { "DistinguishedPropertySetId": "Meeting", "PropertyId": 35, "PropertyType": "Binary" }, "Value": "AQI=" }],
            "StartTimeZoneId": "W. Europe Standard Time",
            "Recurrence": {
                "RecurrencePattern": { "__type": "WeeklyRecurrence:#Exchange", "Interval": 2, "DaysOfWeek": "Monday Wednesday", "FirstDayOfWeek": "Monday" },
                "RecurrenceRange": { "__type": "EndDateRecurrence:#Exchange", "EndDate": "2026-06-30+01:00", "StartDate": "2026-01-07+01:00" },
            },
            "ModifiedOccurrences": [{ "ItemId": { "Id": "m", "ChangeKey": "k" }, "Start": "2026-01-21T10:00:00Z", "End": "2026-01-21T11:00:00Z", "OriginalStart": "2026-01-21T08:00:00Z" }],
            "DeletedOccurrences": [{ "Start": "2026-02-04T08:00:00Z" }],
        }));
        assert_eq!(
            (
                item.id.as_str(),
                item.key.as_deref(),
                item.folder.as_deref()
            ),
            ("id", Some("k"), Some("cal"))
        );
        assert_eq!(item.kind, ItemType::RecurringMaster);
        assert_eq!(item.body.as_deref(), Some("Schöne Grüße"));
        assert_eq!(item.location.as_deref(), Some("Raum 1"));
        assert_eq!(item.categories, ["Rot", "Blau"]);
        assert!(item.free && item.meeting && !item.all_day && !item.cancelled);
        assert_eq!(item.my_response, Some(Response::Tentative));
        assert_eq!(item.organizer.unwrap().email, "bob@example.com");
        let roles: Vec<_> = item
            .attendees
            .iter()
            .map(|a| (a.role, a.response))
            .collect();
        assert_eq!(
            roles,
            [
                (Role::Required, Some(Response::Accept)),
                (Role::Optional, Some(Response::Unknown))
            ]
        );
        assert_eq!((item.reminder, item.sequence), (Some(30), Some(2)));
        assert_eq!(item.global_object_id, Some(vec![1, 2]));
        assert_eq!(item.time_zone.as_deref(), Some("W. Europe Standard Time"));
        let recurrence = item.recurrence.unwrap();
        assert_eq!(
            recurrence.pattern,
            Pattern::Weekly {
                interval: 2,
                days: vec![Day::Monday, Day::Wednesday],
                first_day: Some(Day::Monday)
            }
        );
        assert_eq!(
            recurrence.end,
            End::On(chrono::NaiveDate::from_ymd_opt(2026, 6, 30).unwrap())
        );
        assert_eq!(
            (item.modified.len(), item.modified[0].id.as_str()),
            (1, "m")
        );
        assert_eq!(item.deleted.len(), 1);
    }

    #[test]
    fn reads_a_yearly_month_by_its_number_or_name() {
        for month in [json!(3), json!("March")] {
            let item = read(json!({
                "__type": "CalendarItem:#Exchange", "ItemId": { "Id": "id" },
                "Recurrence": {
                    "RecurrencePattern": { "__type": "AbsoluteYearlyRecurrence:#Exchange", "DayOfMonth": 8, "Month": month },
                    "RecurrenceRange": { "__type": "NoEndRecurrence:#Exchange", "StartDate": "2026-03-08" },
                },
            }));
            assert_eq!(
                item.recurrence.unwrap().pattern,
                Pattern::AbsoluteYearly { month: 3, day: 8 }
            );
        }
    }

    #[test]
    fn reads_the_rules_of_a_zone() {
        let change = |to: &str, month: u32| json!({ "__type": "RecurringDayTransition:#Exchange", "To": { "Kind": "Period", "Value": to }, "DayOfWeek": "Sunday", "TimeOffset": "PT2H", "Occurrence": -1, "Month": month });
        let zone = json!({
            "Name": "x", "Id": "x", "Periods": [{ "Bias": "-PT1H", "Name": "Standard", "Id": "s" }, { "Bias": "-PT2H", "Name": "Daylight", "Id": "d" }],
            "TransitionsGroups": [{ "Id": "0", "Transition": [change("d", 3), change("s", 10)] }],
            "Transitions": { "Transition": [{ "__type": "Transition:#Exchange", "To": { "Kind": "Group", "Value": "0" } }] },
        });
        let item = json!({ "__type": "CalendarItem:#Exchange", "ItemId": { "Id": "id" }, "StartTimeZone": zone });
        let answer = json!({ "ResponseClass": "Success", "Items": [item] });
        let rules = calendar::start_zone_rules(&message(&answer))
            .unwrap()
            .unwrap();
        // Noon in UTC on 1 July and on 1 January.
        for ms in [1_782_907_200_000, 1_767_268_800_000] {
            assert!(rules.zone(ms).is_some());
        }
    }

    #[test]
    fn a_problem_stays_one() {
        let answer =
            json!({ "ResponseClass": "Error", "ResponseCode": "ErrorItemNotFound", "Items": null });
        assert_eq!(
            calendar::calendar_item(&message(&answer))
                .unwrap_err()
                .code(),
            "ErrorItemNotFound"
        );
    }
}
