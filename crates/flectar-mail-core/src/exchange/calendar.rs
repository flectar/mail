//! The calendars of a mailbox over Exchange Web Services (#809): its
//! calendar folders, the changes in each, and what its calendar items say.
//!
//! A calendar keeps a series as one item, its recurring master. Exchange
//! makes the occurrences from the master's pattern when asked, and keeps
//! the occurrences changed on their own as attachments of the master
//! ([MS-OXOCAL] 3.1.4.6.2). So a folder's changes name single events and
//! masters, and a master changes with any of its occurrences, which share
//! its change key ("If either the recurring master or any of its
//! occurrences change, the ChangeKey changes", OccurrenceItemId in the EWS
//! reference).
//!
//! Events are read from their properties, not from the iCalendar that
//! Exchange writes of an item when asked for its MIME content. Microsoft
//! advises against that for synchronization ("Do not rely on MIME for
//! large and frequent importing/exporting of items", "Exporting and
//! importing items by using EWS in Exchange"), and its documents disagree
//! on what that iCalendar holds of changed occurrences, all-day events and
//! answers ([MS-OXCICAL] appendix A against [MS-STANXICAL]).

use super::Client;
use super::Problem;
use super::mail::{self, BATCH, Outcome, id_of, item_ids, outcome};
use super::time_zone::ZoneRules;
use super::xml::Element;
use crate::error::{CoreError, Result};
use crate::models::Address;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{NaiveDate, NaiveTime};
use std::collections::{HashMap, HashSet};

/// The most changes one SyncFolderItems request returns, the largest
/// MaxChangesReturned takes.
const MAX_CHANGES: usize = 512;

/// The most an answer of each kind may take. A page of 512 changes with
/// their ids takes about 150 KB, and ten events rarely 1 MB, as their
/// descriptions come as plain text.
const HIERARCHY_LIMIT: usize = 32 * 1024 * 1024;
const CHANGES_LIMIT: usize = 8 * 1024 * 1024;
pub(crate) const ITEMS_LIMIT: usize = if cfg!(test) {
    64 * 1024
} else {
    16 * 1024 * 1024
};

/// How many pages of the folder tree one listing reads at most. Exchange
/// gives the whole tree in one.
const MAX_TREE_PAGES: usize = 64;

/// What Exchange answers for the items of a request that it didn't get to,
/// as it failed at the one before them in a way that is likely to go for
/// them too ("ResponseCode", EWS reference).
const STOPPED: &str = "ErrorBatchProcessingStopped";

/// How many folders up the place of a calendar folder is followed.
const MAX_DEPTH: usize = 32;

/// The properties of a calendar item that a sync reads. Exchange 2013 and
/// later know each, as requests ask for Exchange2013_SP1.
pub(super) const PROPERTIES: [&str; 27] = [
    "item:ParentFolderId",
    "item:Subject",
    DESCRIPTION,
    "item:Categories",
    "item:Sensitivity",
    "item:ReminderIsSet",
    "item:ReminderMinutesBeforeStart",
    "calendar:UID",
    "calendar:Start",
    "calendar:End",
    "calendar:OriginalStart",
    "calendar:IsAllDayEvent",
    "calendar:LegacyFreeBusyStatus",
    "calendar:Location",
    "calendar:IsMeeting",
    "calendar:IsCancelled",
    "calendar:CalendarItemType",
    "calendar:MyResponseType",
    "calendar:Organizer",
    "calendar:RequiredAttendees",
    "calendar:OptionalAttendees",
    "calendar:Resources",
    "calendar:AppointmentSequenceNumber",
    "calendar:Recurrence",
    "calendar:ModifiedOccurrences",
    "calendar:DeletedOccurrences",
    "calendar:StartTimeZoneId",
];

/// The property of an item's description, by far its largest.
pub(super) const DESCRIPTION: &str = "item:Body";

/// A property EWS has no name for ([MS-OXPROPS]): its property set, its
/// number in it and its type.
pub(super) struct Extended(
    pub(super) &'static str,
    pub(super) u32,
    pub(super) &'static str,
);

/// PidLidCleanGlobalObjectId, the id of a meeting that its every copy and
/// occurrence shares ([MS-OXOCAL] 2.2.1.28), in PSETID_Meeting
/// ([MS-OXPROPS] 2.57).
const CLEAN_GLOBAL_OBJECT_ID: Extended = Extended("Meeting", 0x23, "Binary");
/// PidLidGlobalObjectId, the same id with the date of the occurrence that an
/// item is ([MS-OXOCAL] 2.2.1.27, [MS-OXPROPS] 2.142).
const GLOBAL_OBJECT_ID: Extended = Extended("Meeting", 0x03, "Binary");
/// PidLidExceptionReplaceTime, when the series has that occurrence start,
/// which an invitation's RECURRENCE-ID becomes ([MS-OXPROPS] 2.117).
const REPLACED_TIME: Extended = Extended("Appointment", 0x8228, "SystemTime");
/// PidLidStartRecurrenceTime, when in the day the series starts
/// ([MS-OXPROPS] 2.304).
const SERIES_TIME: Extended = Extended("Meeting", 0x0E, "Integer");

pub(super) const EXTENDED_PROPERTIES: [Extended; 4] = [
    CLEAN_GLOBAL_OBJECT_ID,
    GLOBAL_OBJECT_ID,
    REPLACED_TIME,
    SERIES_TIME,
];

impl Extended {
    /// The path a request names it by.
    fn path(&self) -> String {
        let Self(set, id, kind) = self;
        format!(
            r#"<t:ExtendedFieldURI DistinguishedPropertySetId="{set}" PropertyId="{id}" PropertyType="{kind}"/>"#
        )
    }

    /// Its value in what a request answers for `item`.
    fn of<'a>(&self, item: &'a Element) -> Option<&'a str> {
        item.children_named("ExtendedProperty")
            .find_map(|property| {
                let uri = property.child("ExtendedFieldURI")?;
                let named = uri.attribute("DistinguishedPropertySetId") == Some(self.0)
                    && uri.attribute("PropertyId").and_then(property_id) == Some(self.1);
                named.then(|| property.child("Value").map(Element::text))?
            })
            .filter(|value| !value.is_empty())
    }
}

/// A calendar of the mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CalendarFolder {
    pub(crate) id: String,
    pub(crate) name: String,
    /// Whether it's the mailbox's own Calendar, the only one Exchange files
    /// meetings in ("Folders and items in EWS in Exchange", Table 1).
    pub(crate) default: bool,
}

/// A page of changes to the items of a calendar folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangePage {
    pub(crate) state: String,
    /// Whether this page has the last change, so the folder is up to date.
    pub(crate) last: bool,
    pub(crate) changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// An item that the state before this page didn't have, when `new`, or
    /// that changed since, with its change key. `event` is false for an item
    /// that isn't a calendar item.
    Changed {
        id: String,
        key: Option<String>,
        event: bool,
        new: bool,
    },
    Deleted {
        id: String,
    },
}

/// What a calendar item is ([MS-OXWSMTGS] 2.2.5.2). Only masters carry
/// the pattern of their series.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ItemType {
    #[default]
    Single,
    Occurrence,
    Exception,
    RecurringMaster,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Sensitivity {
    #[default]
    Normal,
    Personal,
    Private,
    Confidential,
}

/// An answer to a meeting ([MS-OXWSMTGS] 2.2.5.12). `Unknown` is what the
/// organizer's copy says of a guest who didn't answer, and what a guest's
/// copy says of the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Response {
    Unknown,
    Organizer,
    Tentative,
    Accept,
    Decline,
    NoResponseReceived,
}

/// How a guest takes part, by the list that names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Required,
    Optional,
    /// A room or equipment.
    Resource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attendee {
    pub(crate) address: Address,
    pub(crate) role: Role,
    pub(crate) response: Option<Response>,
}

/// An occurrence of a series changed on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Occurrence {
    pub(crate) id: String,
    pub(crate) start_ms: Option<i64>,
    pub(crate) end_ms: Option<i64>,
    /// When the series' pattern has it start.
    pub(crate) original_start_ms: i64,
}

/// A day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Day {
    Sunday,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
}

impl Day {
    const ALL: [Day; 7] = [
        Day::Sunday,
        Day::Monday,
        Day::Tuesday,
        Day::Wednesday,
        Day::Thursday,
        Day::Friday,
        Day::Saturday,
    ];

    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "Sunday" => Self::Sunday,
            "Monday" => Self::Monday,
            "Tuesday" => Self::Tuesday,
            "Wednesday" => Self::Wednesday,
            "Thursday" => Self::Thursday,
            "Friday" => Self::Friday,
            "Saturday" => Self::Saturday,
            _ => return None,
        })
    }
}

/// The days a relative pattern picks one of: a day of the week, or any
/// day, weekday or weekend day ([MS-OXWSCDATA] 2.2.5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Days {
    One(Day),
    Day,
    Weekday,
    WeekendDay,
}

impl Days {
    pub(crate) fn days(self) -> Vec<Day> {
        match self {
            Self::One(day) => vec![day],
            Self::Day => Day::ALL.to_vec(),
            Self::Weekday => Day::ALL[1..6].to_vec(),
            Self::WeekendDay => vec![Day::Saturday, Day::Sunday],
        }
    }
}

/// Which of the days in the month a relative pattern takes, the fifth
/// being the last ([MS-OXWSCDATA] 2.2.5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Index {
    First,
    Second,
    Third,
    Fourth,
    Last,
}

impl Index {
    pub(crate) fn position(self) -> i64 {
        match self {
            Self::First => 1,
            Self::Second => 2,
            Self::Third => 3,
            Self::Fourth => 4,
            Self::Last => -1,
        }
    }
}

/// The pattern of a series ([MS-OXWSCDATA] 2.2.7.1). A day of the month
/// past the end of a month means its last day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pattern {
    Daily {
        interval: u32,
    },
    Weekly {
        interval: u32,
        days: Vec<Day>,
        first_day: Option<Day>,
    },
    AbsoluteMonthly {
        interval: u32,
        day: u32,
    },
    RelativeMonthly {
        interval: u32,
        days: Days,
        index: Index,
    },
    AbsoluteYearly {
        month: u32,
        day: u32,
    },
    RelativeYearly {
        month: u32,
        days: Days,
        index: Index,
    },
}

/// Where a series ends ([MS-OXWSCDATA] 2.2.7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Never,
    /// On the date of its last occurrence.
    On(NaiveDate),
    After(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recurrence {
    pub(crate) pattern: Pattern,
    pub(crate) end: End,
}

/// What a calendar item says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CalendarItem {
    pub(crate) id: String,
    pub(crate) key: Option<String>,
    /// The id of the folder it is in.
    pub(crate) folder: Option<String>,
    pub(crate) kind: ItemType,
    /// The id of the meeting every copy of it shares, without the date of
    /// an occurrence ([MS-OXOCAL] 2.2.1.28).
    pub(crate) global_object_id: Option<Vec<u8>>,
    /// Its UID, as EWS gives it.
    pub(crate) uid: Option<String>,
    pub(crate) subject: Option<String>,
    /// The description, as plain text.
    pub(crate) body: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) categories: Vec<String>,
    pub(crate) sensitivity: Sensitivity,
    /// How many minutes before the start its reminder goes off, when it
    /// has one.
    pub(crate) reminder: Option<i64>,
    pub(crate) start_ms: Option<i64>,
    pub(crate) end_ms: Option<i64>,
    /// When the series' pattern has an occurrence or exception start.
    pub(crate) original_start_ms: Option<i64>,
    /// The day in its series of an occurrence.
    pub(crate) day: Option<NaiveDate>,
    /// When the series has the occurrence on that day start, and when in
    /// the day it starts, as far as Exchange kept either.
    pub(crate) replaced_ms: Option<i64>,
    pub(crate) series_time: Option<NaiveTime>,
    /// An all-day event runs from midnight to midnight in the time zone it
    /// was made in ("Time zones and EWS in Exchange").
    pub(crate) all_day: bool,
    /// The id of the time zone of its start (Exchange 2013 and later),
    /// which names one or not (see [`super::time_zone`]).
    pub(crate) time_zone: Option<String>,
    /// The rules of that zone, once read by [`Client::zone_rules`].
    pub(crate) zone_rules: Option<ZoneRules>,
    /// Whether it leaves the time free.
    pub(crate) free: bool,
    pub(crate) cancelled: bool,
    pub(crate) meeting: bool,
    /// The mailbox's own answer.
    pub(crate) my_response: Option<Response>,
    pub(crate) organizer: Option<Address>,
    pub(crate) attendees: Vec<Attendee>,
    pub(crate) sequence: Option<u64>,
    pub(crate) recurrence: Option<Recurrence>,
    pub(crate) modified: Vec<Occurrence>,
    /// When the occurrences deleted from the series start.
    pub(crate) deleted: Vec<i64>,
}

impl Client {
    /// The calendars of the mailbox the user sees: its calendar folders
    /// under the root of the folders it shows, unless hidden, or deleted
    /// into Deleted Items.
    pub(crate) async fn calendar_folders(&self) -> Result<Vec<CalendarFolder>> {
        let mut named = self
            .distinguished_folders(&["msgfolderroot", "deleteditems", "calendar"])
            .await?
            .into_iter();
        let root = named
            .next()
            .expect("one answer for each folder")
            .map_err(|problem| self.error(problem))?;
        let deleted = named.next().and_then(|answer| answer.ok());
        let calendar = named.next().and_then(|answer| answer.ok());
        let ids = self.calendar_folder_ids().await?;

        // Each folder's parent, as far as read.
        let mut parents: HashMap<String, Option<String>> = HashMap::new();
        let mut shown = Vec::new();
        for chunk in ids.chunks(BATCH) {
            for found in self.folders(chunk).await? {
                // A folder gone since the tree was read is left out.
                let Ok(found) = found else {
                    continue;
                };
                parents.insert(found.id.clone(), found.parent_id.clone());
                if !found.hidden {
                    shown.push(found);
                }
            }
        }
        let ends = |id: &str| id == root || Some(id) == deleted.as_deref();
        let mut unknown = unread_parents(&parents, &ends);
        for _ in 0..MAX_DEPTH {
            if unknown.is_empty() {
                break;
            }
            for chunk in unknown.chunks(BATCH) {
                for (id, found) in chunk.iter().zip(self.folders(chunk).await?) {
                    // A folder that can't be read ends the way up.
                    parents.insert(id.clone(), found.ok().and_then(|found| found.parent_id));
                }
            }
            unknown = unread_parents(&parents, &ends);
        }
        let in_deleted_items = |id: &str| {
            let Some(deleted) = deleted.as_deref() else {
                return false;
            };
            let mut at = id.to_owned();
            for _ in 0..=MAX_DEPTH {
                match parents.get(&at).cloned().flatten() {
                    Some(parent) if parent == deleted => return true,
                    Some(parent) if parent == root => return false,
                    Some(parent) => at = parent,
                    None => return false,
                }
            }
            false
        };
        Ok(shown
            .into_iter()
            .filter(|folder| !in_deleted_items(&folder.id))
            .map(|folder| CalendarFolder {
                default: Some(&folder.id) == calendar.as_ref(),
                id: folder.id,
                name: folder.name,
            })
            .collect())
    }

    /// The ids of the calendar folders under the root of the folders the
    /// user sees, as a listing of the folder tree without a sync state has
    /// them, which names calendar folders CalendarFolder ([MS-OXWSSYNC]
    /// 3.1.4.1.3.2).
    async fn calendar_folder_ids(&self) -> Result<Vec<String>> {
        let mut state: Option<String> = None;
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        for _ in 0..MAX_TREE_PAGES {
            let operation = format!(
                concat!(
                    "<m:SyncFolderHierarchy>",
                    "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>",
                    r#"<m:SyncFolderId><t:DistinguishedFolderId Id="msgfolderroot"/></m:SyncFolderId>"#,
                    "{state}",
                    "</m:SyncFolderHierarchy>",
                ),
                state = mail::sync_state(state.as_deref())
            );
            let answer = self.call(&operation, HIERARCHY_LIMIT).await?;
            let messages = self.response_messages(&answer, 1)?;
            let message = &messages[0];
            outcome(message).map_err(|problem| self.error(problem))?;
            for change in message
                .child("Changes")
                .into_iter()
                .flat_map(|changes| changes.children.iter())
                .filter(|change| matches!(change.name.as_str(), "Create" | "Update"))
            {
                if let Some(id) = change
                    .children
                    .first()
                    .filter(|folder| folder.name == "CalendarFolder")
                    .and_then(|folder| id_of(folder, "FolderId"))
                    && seen.insert(id.clone())
                {
                    ids.push(id);
                }
            }
            if message
                .text_of("IncludesLastFolderInRange")
                .is_none_or(|last| last == "true")
            {
                return Ok(ids);
            }
            state = Some(
                message
                    .text_of("SyncState")
                    .ok_or_else(|| self.error(Problem::malformed("no sync state")))?
                    .to_owned(),
            );
        }
        Err(CoreError::Exchange(
            "the server kept sending folders".into(),
        ))
    }

    /// The changes to the items of the calendar folder `folder_id` since
    /// `state`, or every item in it without one, newest first.
    pub(crate) async fn calendar_changes(
        &self,
        folder_id: &str,
        state: Option<&str>,
    ) -> Result<Outcome<ChangePage>> {
        let operation = format!(
            concat!(
                "<m:SyncFolderItems>",
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>",
                "<m:SyncFolderId>{folder}</m:SyncFolderId>",
                "{state}",
                "<m:MaxChangesReturned>{max}</m:MaxChangesReturned>",
                "<m:SyncScope>NormalItems</m:SyncScope>",
                "</m:SyncFolderItems>",
            ),
            folder = mail::folder_ids(&[folder_id.to_owned()]),
            state = mail::sync_state(state),
            max = MAX_CHANGES,
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(change_page(&messages[0]))
    }

    /// What the calendar items `ids` say, in that order, with their
    /// descriptions as plain text when `described`.
    pub(crate) async fn calendar_items(
        &self,
        ids: &[String],
        described: bool,
    ) -> Result<Vec<Outcome<CalendarItem>>> {
        let properties: String = PROPERTIES
            .iter()
            .filter(|property| described || **property != DESCRIPTION)
            .map(|property| format!(r#"<t:FieldURI FieldURI="{property}"/>"#))
            .chain(EXTENDED_PROPERTIES.iter().map(Extended::path))
            .collect();
        self.each_item(ids, &properties, calendar_item).await
    }

    /// The rules of the time zones that the calendar items `ids` start in,
    /// in that order. None for an item without a zone, or with one whose
    /// rules can't be followed.
    pub(crate) async fn zone_rules(
        &self,
        ids: &[String],
    ) -> Result<Vec<Outcome<Option<ZoneRules>>>> {
        let zone = r#"<t:FieldURI FieldURI="calendar:StartTimeZone"/>"#;
        self.each_item(ids, zone, start_zone_rules).await
    }

    /// What `read` finds in the answer for each of the calendar items
    /// `ids`, in that order, asked for `properties`. One item can make the
    /// server fail the whole request, or its answer larger than this app
    /// takes. So the request then goes out for each half of the items,
    /// down to the ones it fails for, which are a [`super::soap::FAILED`] or
    /// a [`super::TOO_LARGE`] problem of their own. A server that fails at
    /// the lightest request too isn't failing at an item, and is asked
    /// nothing more.
    async fn each_item<T>(
        &self,
        ids: &[String],
        properties: &str,
        read: fn(&Element) -> Outcome<T>,
    ) -> Result<Vec<Outcome<T>>> {
        let mut found = Vec::with_capacity(ids.len());
        let mut batches = vec![ids];
        while let Some(batch) = batches.pop() {
            let problem = match self.items_at_once(batch, properties, read).await {
                Ok(mut items) => {
                    let stopped = items
                        .iter()
                        .position(|item| matches!(item, Err(problem) if problem.code() == STOPPED));
                    if let Some(at @ 1..) = stopped {
                        self.check_sign_in().await?;
                        items.truncate(at);
                        batches.push(&batch[at..]);
                    }
                    found.extend(items);
                    continue;
                }
                Err(CoreError::ResponseTooLarge { .. }) => Problem::too_large(),
                Err(CoreError::Exchange(error) | CoreError::Network(error)) => {
                    self.check_sign_in().await?;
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

    /// [`Self::each_item`] in one request.
    async fn items_at_once<T>(
        &self,
        ids: &[String],
        properties: &str,
        read: fn(&Element) -> Outcome<T>,
    ) -> Result<Vec<Outcome<T>>> {
        let operation = format!(
            concat!(
                "<m:GetItem>",
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType>",
                "<t:AdditionalProperties>{properties}</t:AdditionalProperties></m:ItemShape>",
                "<m:ItemIds>{ids}</m:ItemIds>",
                "</m:GetItem>",
            ),
            properties = properties,
            ids = item_ids(ids),
        );
        let answer = self.call(&operation, ITEMS_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages.iter().map(read).collect())
    }
}

/// The parents named in `parents` that weren't read yet, short of those
/// where the way up `ends`.
fn unread_parents(
    parents: &HashMap<String, Option<String>>,
    ends: &impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut unread: Vec<String> = parents
        .values()
        .flatten()
        .filter(|parent| !ends(parent.as_str()) && !parents.contains_key(*parent))
        .cloned()
        .collect();
    unread.sort();
    unread.dedup();
    unread
}

fn change_page(message: &Element) -> Outcome<ChangePage> {
    outcome(message)?;
    let state = message
        .text_of("SyncState")
        .ok_or_else(|| Problem::malformed("no sync state"))?
        .to_owned();
    let mut changes = Vec::new();
    for change in message
        .child("Changes")
        .into_iter()
        .flat_map(|changes| changes.children.iter())
    {
        match change.name.as_str() {
            "Create" | "Update" => {
                let Some(item) = change.children.first() else {
                    continue;
                };
                let Some(id) = id_of(item, "ItemId") else {
                    continue;
                };
                changes.push(Change::Changed {
                    id,
                    key: change_key(item),
                    event: item.name == "CalendarItem",
                    new: change.name == "Create",
                });
            }
            "Delete" => {
                if let Some(id) = id_of(change, "ItemId") {
                    changes.push(Change::Deleted { id });
                }
            }
            _ => {}
        }
    }
    Ok(ChangePage {
        state,
        // A page that doesn't say is taken as the last, as the change loop
        // would otherwise ask without end.
        last: message
            .text_of("IncludesLastItemInRange")
            .is_none_or(|last| last == "true"),
        changes,
    })
}

fn change_key(item: &Element) -> Option<String> {
    item.child("ItemId")?
        .attribute("ChangeKey")
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

pub(super) fn calendar_item(message: &Element) -> Outcome<CalendarItem> {
    outcome(message)?;
    let item = message
        .child("Items")
        .and_then(|items| items.children.first())
        .ok_or_else(|| Problem::malformed("no item"))?;
    let id = id_of(item, "ItemId").ok_or_else(|| Problem::malformed("an item without an id"))?;
    let flag = |name: &str| item.text_of(name) == Some("true");
    let time = |name: &str| item.text_of(name).and_then(mail::date_ms);
    let text = |name: &str| item.text_of(name).map(str::to_owned);
    let mut attendees = Vec::new();
    for (list, role) in [
        ("RequiredAttendees", Role::Required),
        ("OptionalAttendees", Role::Optional),
        ("Resources", Role::Resource),
    ] {
        for attendee in item
            .child(list)
            .into_iter()
            .flat_map(|list| list.children_named("Attendee"))
        {
            let Some(address) = attendee.child("Mailbox").and_then(mail::mailbox) else {
                continue;
            };
            attendees.push(Attendee {
                address,
                role,
                response: attendee.text_of("ResponseType").and_then(response),
            });
        }
    }
    Ok(CalendarItem {
        key: change_key(item),
        folder: id_of(item, "ParentFolderId"),
        kind: match item.text_of("CalendarItemType") {
            Some("Occurrence") => ItemType::Occurrence,
            Some("Exception") => ItemType::Exception,
            Some("RecurringMaster") => ItemType::RecurringMaster,
            _ => ItemType::Single,
        },
        global_object_id: CLEAN_GLOBAL_OBJECT_ID
            .of(item)
            .and_then(|value| BASE64.decode(value.trim()).ok())
            .filter(|bytes| !bytes.is_empty()),
        uid: text("UID"),
        subject: text("Subject"),
        body: text("Body"),
        location: text("Location"),
        categories: item
            .child("Categories")
            .into_iter()
            .flat_map(|categories| categories.children_named("String"))
            .map(Element::text)
            .filter(|category| !category.is_empty())
            .map(str::to_owned)
            .collect(),
        sensitivity: match item.text_of("Sensitivity") {
            Some("Personal") => Sensitivity::Personal,
            Some("Private") => Sensitivity::Private,
            Some("Confidential") => Sensitivity::Confidential,
            _ => Sensitivity::Normal,
        },
        reminder: flag("ReminderIsSet")
            .then(|| item.text_of("ReminderMinutesBeforeStart"))
            .flatten()
            .and_then(|minutes| minutes.parse().ok()),
        start_ms: time("Start"),
        end_ms: time("End"),
        original_start_ms: time("OriginalStart"),
        day: GLOBAL_OBJECT_ID
            .of(item)
            .and_then(|value| BASE64.decode(value.trim()).ok())
            .and_then(|bytes| occurrence_day(&bytes)),
        replaced_ms: REPLACED_TIME.of(item).and_then(mail::date_ms),
        series_time: SERIES_TIME
            .of(item)
            .and_then(|value| time_of_day(value.trim().parse().ok()?)),
        all_day: flag("IsAllDayEvent"),
        time_zone: text("StartTimeZoneId"),
        zone_rules: None,
        free: item.text_of("LegacyFreeBusyStatus") == Some("Free"),
        cancelled: flag("IsCancelled"),
        meeting: flag("IsMeeting"),
        my_response: item.text_of("MyResponseType").and_then(response),
        organizer: item
            .child("Organizer")
            .and_then(|organizer| organizer.child("Mailbox"))
            .and_then(mail::mailbox),
        attendees,
        sequence: item
            .text_of("AppointmentSequenceNumber")
            .and_then(|sequence| sequence.parse().ok()),
        recurrence: item.child("Recurrence").and_then(recurrence),
        modified: item
            .child("ModifiedOccurrences")
            .into_iter()
            .flat_map(|occurrences| occurrences.children_named("Occurrence"))
            .filter_map(|occurrence| {
                Some(Occurrence {
                    id: id_of(occurrence, "ItemId")?,
                    start_ms: occurrence.text_of("Start").and_then(mail::date_ms),
                    end_ms: occurrence.text_of("End").and_then(mail::date_ms),
                    original_start_ms: occurrence
                        .text_of("OriginalStart")
                        .and_then(mail::date_ms)?,
                })
            })
            .collect(),
        deleted: item
            .child("DeletedOccurrences")
            .into_iter()
            .flat_map(|occurrences| occurrences.children_named("DeletedOccurrence"))
            .filter_map(|occurrence| occurrence.text_of("Start").and_then(mail::date_ms))
            .collect(),
        id,
    })
}

pub(super) fn start_zone_rules(message: &Element) -> Outcome<Option<ZoneRules>> {
    outcome(message)?;
    Ok(message
        .child("Items")
        .and_then(|items| items.children.first())
        .and_then(|item| item.child("StartTimeZone"))
        .and_then(ZoneRules::of))
}

fn response(text: &str) -> Option<Response> {
    Some(match text {
        "Unknown" => Response::Unknown,
        "Organizer" => Response::Organizer,
        "Tentative" => Response::Tentative,
        "Accept" => Response::Accept,
        "Decline" => Response::Decline,
        "NoResponseReceived" => Response::NoResponseReceived,
        _ => return None,
    })
}

/// The day of the occurrence a global object id is of: its 17th to 20th
/// bytes, the year's higher byte first ([MS-OXOCAL] 2.2.1.27). None for the
/// id of a series or of an event that doesn't repeat, which has zeros there.
fn occurrence_day(id: &[u8]) -> Option<NaiveDate> {
    let [high, low, month, day] = *id.get(16..20)?.first_chunk()?;
    let year = i32::from(u16::from_be_bytes([high, low]));
    NaiveDate::from_ymd_opt(year, month.into(), day.into())
}

/// A time of day as PidLidStartRecurrenceTime has it: the seconds in its
/// lowest six bits, the minutes in the next six, then the hours ([MS-XWDCAL]
/// 2.2.7.67). None for zero, which may be midnight or no time at all.
fn time_of_day(value: u32) -> Option<NaiveTime> {
    if value == 0 {
        return None;
    }
    NaiveTime::from_hms_opt((value >> 12) & 0x1F, (value >> 6) & 0x3F, value & 0x3F)
}

/// A property id as answers give it, in decimal or hexadecimal.
fn property_id(text: &str) -> Option<u32> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// The pattern and range of a recurring master ([MS-OXWSMTGS] 2.2.4.25).
fn recurrence(recurrence: &Element) -> Option<Recurrence> {
    let interval = |pattern: &Element| {
        pattern
            .text_of("Interval")
            .and_then(|interval| interval.parse::<u32>().ok())
            .filter(|interval| *interval > 0)
            .unwrap_or(1)
    };
    let number = |pattern: &Element, name: &str| {
        pattern
            .text_of(name)
            .and_then(|number| number.parse::<u32>().ok())
    };
    let month_of = |pattern: &Element| pattern.text_of("Month").and_then(month);
    let days_of = |pattern: &Element| pattern.text_of("DaysOfWeek").and_then(relative_days);
    let index_of = |pattern: &Element| pattern.text_of("DayOfWeekIndex").and_then(index);
    let mut pattern = None;
    let mut end = None;
    for part in &recurrence.children {
        match part.name.as_str() {
            "DailyRecurrence" => {
                pattern = Some(Pattern::Daily {
                    interval: interval(part),
                });
            }
            "WeeklyRecurrence" => {
                let days: Vec<Day> = part
                    .text_of("DaysOfWeek")?
                    .split_whitespace()
                    .filter_map(Day::of)
                    .collect();
                if days.is_empty() {
                    return None;
                }
                pattern = Some(Pattern::Weekly {
                    interval: interval(part),
                    days,
                    first_day: part.text_of("FirstDayOfWeek").and_then(Day::of),
                });
            }
            "AbsoluteMonthlyRecurrence" => {
                pattern = Some(Pattern::AbsoluteMonthly {
                    interval: interval(part),
                    day: number(part, "DayOfMonth").filter(|day| (1..=31).contains(day))?,
                });
            }
            "RelativeMonthlyRecurrence" => {
                pattern = Some(Pattern::RelativeMonthly {
                    interval: interval(part),
                    days: days_of(part)?,
                    index: index_of(part)?,
                });
            }
            "AbsoluteYearlyRecurrence" => {
                pattern = Some(Pattern::AbsoluteYearly {
                    month: month_of(part)?,
                    day: number(part, "DayOfMonth").filter(|day| (1..=31).contains(day))?,
                });
            }
            "RelativeYearlyRecurrence" => {
                pattern = Some(Pattern::RelativeYearly {
                    month: month_of(part)?,
                    days: days_of(part)?,
                    index: index_of(part)?,
                });
            }
            "NoEndRecurrence" => end = Some(End::Never),
            "EndDateRecurrence" => end = Some(End::On(date(part, "EndDate")?)),
            "NumberedRecurrence" => {
                let count = number(part, "NumberOfOccurrences").filter(|count| *count > 0)?;
                end = Some(End::After(count));
            }
            _ => {}
        }
    }
    Some(Recurrence {
        pattern: pattern?,
        end: end?,
    })
}

/// A date of a recurrence range (xs:date), which may carry a zone, as in
/// `2014-03-08-08:00`: the date is the day itself.
fn date(range: &Element, name: &str) -> Option<NaiveDate> {
    let text = range.text_of(name)?;
    NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()
}

fn month(name: &str) -> Option<u32> {
    let months = [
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
    months
        .iter()
        .position(|month| *month == name)
        .map(|index| index as u32 + 1)
}

fn relative_days(text: &str) -> Option<Days> {
    Some(match text.trim() {
        "Day" => Days::Day,
        "Weekday" => Days::Weekday,
        "WeekendDay" => Days::WeekendDay,
        day => Days::One(Day::of(day)?),
    })
}

fn index(text: &str) -> Option<Index> {
    Some(match text {
        "First" => Index::First,
        "Second" => Index::Second,
        "Third" => Index::Third,
        "Fourth" => Index::Fourth,
        "Last" => Index::Last,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "calendar_tests.rs"]
mod tests;
