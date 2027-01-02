//! Microsoft Graph transport, Outlook mail and calendar, and Teams meetings.
//! Mail uses a delegated token for the account's mailbox protocol. Optional
//! features obtain their own scoped tokens through the same token provider.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use self::time::parse_graph_time;
use crate::calendar::windows_zones::older_zone;
use crate::error::{CoreError, Result};
use crate::http_body;
use crate::net::proxy::{Owner, SharedClient};

pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
const MAX_GRAPH_RESPONSE_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_GRAPH_PAGINATION_URL_BYTES: usize = 16 * 1024;
const MAX_GRAPH_CALENDAR_PAGES: usize = 100;
const MAX_GRAPH_CALENDARS: usize = 10_000;

fn graph_http_client(owner: Owner) -> Result<reqwest::Client> {
    static HTTP: SharedClient = SharedClient::new(|builder| {
        builder
            .user_agent("flectar-mail-graph/0.1")
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
    });
    HTTP.get(owner)
        .map_err(|error| CoreError::Network(format!("graph HTTP client: {error}")))
}

pub(crate) mod contacts;
pub mod directory;
pub(crate) mod mail;
pub(crate) mod time;

/// Requests always validate the destination before a test can substitute
/// its loopback server. Production never follows HTTP redirects.
fn transport(owner: Owner, url: url::Url, _token: &str) -> Result<(url::Url, reqwest::Client)> {
    #[cfg(test)]
    let (url, client) = match test_server::endpoint(_token) {
        Some(origin) => {
            let mut local = url::Url::parse(&origin).expect("mock origin");
            local.set_path(url.path());
            local.set_query(url.query());
            (
                local,
                crate::net::tls::client_builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap(),
            )
        }
        None => (url, graph_http_client(owner)?),
    };
    #[cfg(not(test))]
    let client = graph_http_client(owner)?;
    Ok((url, client))
}

/// A created Teams online meeting (only the fields we surface today).
pub struct OnlineMeeting {
    pub join_url: String,
}

/// One attendee for a Graph calendar event.
pub struct GraphAttendee {
    pub email: String,
    pub name: Option<String>,
    /// "required", "optional" or "resource", a room or equipment.
    pub kind: &'static str,
}

/// A calendar event to create in the user's Microsoft 365 calendar, or the
/// fields of one to change there. A field left `None` keeps what Outlook
/// has, so an update sends only what changed (`PATCH` leaves the rest).
#[derive(Default)]
pub struct GraphEvent<'a> {
    pub subject: Option<&'a str>,
    /// Plain text, which Outlook turns into its own formatted body. Empty
    /// takes the body away.
    pub body: Option<String>,
    /// `Some(None)` takes the location away.
    pub location: Option<Option<&'a str>>,
    pub times: Option<GraphTimes>,
    pub attendees: Option<Vec<GraphAttendee>>,
    /// The one reminder Outlook keeps for it, in minutes before it starts:
    /// `Some(None)` for none.
    pub reminder: Option<Option<i64>>,
    pub html: bool,
    pub categories: Option<Vec<String>>,
    /// Omitted keeps the existing pattern; JSON null removes it.
    pub recurrence: Option<serde_json::Value>,
    pub time_zone: Option<String>,
    /// The zone of its end, when that is another one.
    pub end_time_zone: Option<String>,
    /// Outlook's own name for that zone, when the event is in it there and
    /// stays in it.
    pub zone_there: Option<String>,
    /// What tells a new event from every other one made here, the same each
    /// time it is sent. Outlook then makes it once, also when its answer got
    /// lost.
    pub made: Option<String>,
}

/// When an event takes place, sent in UTC.
pub struct GraphTimes {
    pub start_ms: i64,
    pub end_ms: i64,
    pub all_day: bool,
}

/// Send a JSON request to Graph. `path_or_url` is either a v1.0 path
/// (`/me/events`) or an absolute URL (delta/next links come back absolute).
/// `prefer` is a `Prefer` header for the body representation. `401`/`403` map
/// to `NeedsReauth` so callers can trigger consent. Returns the HTTP status
/// and raw body so callers can react to e.g. `410 Gone`.
async fn request_raw(
    owner: Owner,
    method: reqwest::Method,
    access_token: &str,
    path_or_url: &str,
    body: Option<&serde_json::Value>,
    prefer: Option<&str>,
) -> Result<(u16, String)> {
    let url = validated_graph_url(path_or_url)?;
    let (url, client) = transport(owner, url, access_token)?;
    let mut req = client.request(method, url).bearer_auth(access_token);
    if let Some(prefer) = prefer {
        req = req.header("Prefer", prefer);
    }
    if let Some(body) = body {
        req = req
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let resp = req.send().await.map_err(send_error)?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(CoreError::NeedsReauth);
    }
    let named_wait = crate::net::retry_after::of(resp.headers());
    let text = http_body::text(
        resp,
        MAX_GRAPH_RESPONSE_BODY_BYTES,
        "Microsoft Graph response",
    )
    .await?;
    if let Some(limit) = throttled(status.as_u16(), named_wait, &text) {
        return Err(limit);
    }
    Ok((status.as_u16(), text))
}

#[cfg(test)]
pub(crate) mod test_server;

/// Microsoft Graph throttles with 429, and sometimes 503 or 509, naming the
/// wait in Retry-After. A 503 without a wait is any other server error.
fn throttled(
    status: u16,
    retry_after: Option<std::time::Duration>,
    body: &str,
) -> Option<CoreError> {
    let kind = match (status, retry_after) {
        (429 | 509, _) => crate::error::LimitKind::Requests,
        (503, Some(_)) => crate::error::LimitKind::Busy,
        _ => return None,
    };
    Some(CoreError::RateLimited {
        service: "Microsoft 365".into(),
        kind,
        retry_after,
        detail: format!("HTTP {status}: {}", response_excerpt(body)),
    })
}

/// Like `request_raw`, but any non-2xx is an error and the body is parsed.
async fn request_json(
    owner: Owner,
    method: reqwest::Method,
    access_token: &str,
    path_or_url: &str,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value> {
    let m = method.clone();
    let (status, text) = request_raw(owner, method, access_token, path_or_url, body, None).await?;
    parsed(&m, status, &text)
}

/// The body of the answer to a `m` request, or the error it is.
fn parsed(m: &reqwest::Method, status: u16, text: &str) -> Result<serde_json::Value> {
    if !(200..300).contains(&status) {
        return Err(CoreError::Network(format!(
            "graph {m} request failed ({status}): {}",
            response_excerpt(text)
        )));
    }
    serde_json::from_str(text).map_err(|e| CoreError::Other(format!("graph response parse: {e}")))
}

/// The accounts whose server turned down one of the zones new in Windows,
/// until the app is closed.
static ON_OLDER_ZONES: LazyLock<Mutex<HashSet<Owner>>> = LazyLock::new(Mutex::default);

/// Send an event, whose `payload` names its zone as Windows does now. When
/// the server doesn't know that zone yet, the event goes once more in an
/// older one on the same clock. `made` tells a new event apart.
async fn send_event(
    owner: Owner,
    method: reqwest::Method,
    access_token: &str,
    path_or_url: &str,
    mut payload: serde_json::Value,
    made: Option<&str>,
) -> Result<serde_json::Value> {
    let mut older = payload.clone();
    let has_older = use_older_zones(&mut older);
    if let Some(made) = made {
        // Both tries make the same event, whichever of them arrives.
        let id = transaction_id(&[path_or_url, made, &older.to_string()]);
        payload["transactionId"] = id.as_str().into();
        older["transactionId"] = id.into();
    }
    let known = ON_OLDER_ZONES.lock().unwrap().contains(&owner);
    let first = if known { &older } else { &payload };
    let (status, text) = request_raw(
        owner,
        method.clone(),
        access_token,
        path_or_url,
        Some(first),
        None,
    )
    .await?;
    if has_older && !known && refuses_zone(status, &text) {
        let (status, text) = request_raw(
            owner,
            method.clone(),
            access_token,
            path_or_url,
            Some(&older),
            None,
        )
        .await?;
        // Refused as well, the first answer is the one about the event's
        // own zone.
        if !refuses_zone(status, &text) {
            ON_OLDER_ZONES.lock().unwrap().insert(owner);
            return parsed(&method, status, &text);
        }
    }
    parsed(&method, status, &text)
}

/// Whether the server turned an event down for its time zone. That is for
/// its code to say, as the message can change at any time
/// (https://learn.microsoft.com/graph/errors).
fn refuses_zone(status: u16, body: &str) -> bool {
    status == 400
        && serde_json::from_str::<serde_json::Value>(body)
            .is_ok_and(|body| body["error"]["code"] == "TimeZoneNotSupportedException")
}

/// Puts an event in a zone new in Windows on the older one with the same
/// clock. False when it is in none of these.
fn use_older_zones(payload: &mut serde_json::Value) -> bool {
    rename_zones(payload, |zone| older_zone(zone).map(str::to_owned))
}

/// Gives the zones of an event the names `renamed` has for them, and says
/// whether it had any.
fn rename_zones(payload: &mut serde_json::Value, renamed: impl Fn(&str) -> Option<String>) -> bool {
    let mut changed = false;
    for at in [
        "/start/timeZone",
        "/end/timeZone",
        "/recurrence/range/recurrenceTimeZone",
    ] {
        if let Some(zone) = payload.pointer_mut(at)
            && let Some(name) = zone.as_str().and_then(&renamed)
        {
            *zone = name.into();
            changed = true;
        }
    }
    changed
}

/// A request that never got an answer. Unreachable is offline, as for the
/// other calendar servers, so calendar sync and its queued changes wait for
/// the network instead of failing.
/// URLs may contain delta tokens or pre-authorized upload credentials.
fn send_error(error: reqwest::Error) -> CoreError {
    if error.is_connect() || error.is_timeout() {
        CoreError::Offline
    } else {
        CoreError::Network(format!(
            "Microsoft Graph request failed: {}",
            error.without_url()
        ))
    }
}

fn validated_graph_url(path_or_url: &str) -> Result<url::Url> {
    if path_or_url.len() > MAX_GRAPH_PAGINATION_URL_BYTES {
        return Err(CoreError::Network(
            "Microsoft Graph returned an oversized pagination URL".into(),
        ));
    }
    let url = if path_or_url.starts_with('/') && !path_or_url.starts_with("//") {
        url::Url::parse(&format!("{GRAPH_BASE}{path_or_url}"))
    } else {
        url::Url::parse(path_or_url)
    }
    .map_err(|_| CoreError::Network("Microsoft Graph returned an invalid pagination URL".into()))?;

    let trusted = url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("graph.microsoft.com"))
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.path() == "/v1.0" || url.path().starts_with("/v1.0/"));
    if !trusted {
        return Err(CoreError::Network(
            "refusing an untrusted Microsoft Graph pagination URL".into(),
        ));
    }
    Ok(url)
}

fn graph_resource_url(segments: &[&str]) -> Result<url::Url> {
    let mut url = url::Url::parse(GRAPH_BASE)
        .map_err(|error| CoreError::Other(format!("invalid built-in Graph URL: {error}")))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| CoreError::Other("built-in Graph URL cannot hold path segments".into()))?;
        for segment in segments {
            path.push(segment);
        }
    }
    Ok(url)
}

/// Graph can express a resource key as /collection/id or /collection('id').
/// Split before decoding so encoded slashes stay part of the key.
fn resource_key<'a>(path: &'a [&str], collection: &str) -> Option<(String, &'a [&'a str])> {
    use percent_encoding::percent_decode_str;
    let (segment, rest) = path.split_first()?;
    let segment = percent_decode_str(segment).decode_utf8().ok()?;
    if segment.eq_ignore_ascii_case(collection) {
        let (key, rest) = rest.split_first()?;
        return Some((
            percent_decode_str(key).decode_utf8().ok()?.into_owned(),
            rest,
        ));
    }
    let (name, key) = segment.split_once("('")?;
    if !name.eq_ignore_ascii_case(collection) {
        return None;
    }
    Some((key.strip_suffix("')")?.replace("''", "'"), rest))
}

fn response_excerpt(body: &str) -> String {
    http_body::single_line_excerpt(body, 512)
}

async fn post(
    owner: Owner,
    access_token: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    request_json(owner, reqwest::Method::POST, access_token, path, Some(body)).await
}

/// Create an ad-hoc Teams meeting via `POST /me/onlineMeetings`.
///
/// `start_ms`/`end_ms` are epoch milliseconds; Graph wants RFC 3339. The window
/// is advisory for an online meeting (the join URL stays valid regardless), but
/// a sensible start/end keeps it tidy in the organizer's Teams calendar.
pub async fn create_online_meeting(
    owner: Owner,
    access_token: &str,
    subject: &str,
    start_ms: i64,
    end_ms: i64,
) -> Result<OnlineMeeting> {
    let payload = serde_json::json!({
        "subject": subject,
        "startDateTime": rfc3339(start_ms)?,
        "endDateTime": rfc3339(end_ms)?,
    });
    let parsed = post(owner, access_token, "/me/onlineMeetings", &payload).await?;
    // v1.0 returns `joinWebUrl`; older payloads used `joinUrl`. Accept either.
    let join_url = parsed
        .get("joinWebUrl")
        .or_else(|| parsed.get("joinUrl"))
        .and_then(|v| v.as_str())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| CoreError::Other("graph meeting had no join URL".into()))?
        .to_string();
    Ok(OnlineMeeting { join_url })
}

fn event_payload(ev: &GraphEvent<'_>) -> Result<serde_json::Value> {
    let mut payload = serde_json::Map::new();
    if let Some(subject) = ev.subject {
        payload.insert("subject".into(), subject.into());
    }
    if let Some(text) = &ev.body {
        payload.insert(
            "body".into(),
            serde_json::json!({ "contentType": if ev.html { "html" } else { "text" }, "content": text }),
        );
    }
    if let Some(location) = ev.location {
        let location = match location {
            Some(name) => serde_json::json!({ "displayName": name }),
            None => serde_json::Value::Null,
        };
        payload.insert("location".into(), location);
    }
    if let Some(times) = &ev.times {
        let named = |id: &Option<String>| {
            id.as_deref()
                .filter(|_| !times.all_day)
                .map(|id| {
                    let windows = crate::calendar::editor::graph_time_zone(id)?;
                    let zone = crate::calendar::windows_zones::clock(id)?;
                    Ok::<_, CoreError>((windows, zone))
                })
                .transpose()
        };
        let start_zone = named(&ev.time_zone)?;
        let end_zone = named(&ev.end_time_zone)?.or_else(|| start_zone.clone());
        let at = |ms, zone: &Option<(String, jiff::tz::TimeZone)>| -> Result<serde_json::Value> {
            let time = match zone {
                Some((_, zone)) => crate::calendar::iana_wall(zone, ms)
                    .ok_or_else(|| CoreError::Other("invalid event time".into()))?
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
                None => graph_datetime(ms, times.all_day)?,
            };
            Ok(serde_json::json!({
                "dateTime": time,
                "timeZone": zone.as_ref().map_or("UTC", |(id, _)| id.as_str()),
            }))
        };
        payload.insert("isAllDay".into(), times.all_day.into());
        payload.insert("start".into(), at(times.start_ms, &start_zone)?);
        payload.insert("end".into(), at(times.end_ms, &end_zone)?);
    }
    if let Some(attendees) = &ev.attendees {
        let attendees = attendees
            .iter()
            .map(|a| {
                serde_json::json!({
                    "emailAddress": { "address": a.email, "name": a.name },
                    "type": a.kind,
                })
            })
            .collect();
        payload.insert("attendees".into(), serde_json::Value::Array(attendees));
    }
    if let Some(minutes) = ev.reminder
        && let serde_json::Value::Object(reminder) = reminder_payload(minutes)
    {
        payload.extend(reminder);
    }
    if let Some(categories) = &ev.categories {
        payload.insert("categories".into(), serde_json::json!(categories));
    }
    if let Some(recurrence) = &ev.recurrence {
        payload.insert("recurrence".into(), recurrence.clone());
    }
    Ok(serde_json::Value::Object(payload))
}

/// The fields of an event that hold its one reminder: `minutes` before it
/// starts, or none.
fn reminder_payload(minutes: Option<i64>) -> serde_json::Value {
    match minutes {
        Some(minutes) => serde_json::json!({
            "isReminderOn": true,
            "reminderMinutesBeforeStart": minutes,
        }),
        None => serde_json::json!({ "isReminderOn": false }),
    }
}

/// Set the one reminder Outlook keeps for an event (`PATCH
/// /me/events/{id}`): `minutes` before it starts, or none. A meeting the user
/// was invited to has its own reminder in their calendar, and changing it
/// tells nobody.
pub async fn set_event_reminder(
    owner: Owner,
    access_token: &str,
    event_id: &str,
    minutes: Option<i64>,
) -> Result<()> {
    let url = graph_resource_url(&["me", "events", event_id])?;
    request_json(
        owner,
        reqwest::Method::PATCH,
        access_token,
        url.as_str(),
        Some(&reminder_payload(minutes)),
    )
    .await
    .map(|_| ())
}

/// What Outlook keeps of an event's reminder (MS-OXORMDR 2.2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderSignal {
    /// None is set, or one that went off was dismissed: Exchange turns the
    /// reminder of an event that doesn't repeat off then.
    Off,
    /// When it goes off next (PidLidReminderSignalTime), which a snooze on
    /// any device moves, and a dismissal of a series' reminder too: to its
    /// next occurrence's, or to 4501-01-01 when none is left. A series
    /// keeps one, on its master.
    At(i64),
    /// Graph didn't say.
    Unknown,
}

/// The MAPI property Outlook keeps a reminder's next time in, by the name
/// Graph gives extended properties: PidLidReminderSignalTime (MS-OXPROPS
/// 2.223).
const REMINDER_SIGNAL_TIME: &str = "SystemTime {00062008-0000-0000-C000-000000000046} Id 0x8560";

/// Read what Outlook keeps of the reminder of event `event_id`: `GET
/// /me/events/{id}` with the signal time as an extended property, the only
/// way Graph gives it.
pub async fn reminder_signal(
    owner: Owner,
    access_token: &str,
    event_id: &str,
) -> Result<ReminderSignal> {
    let mut url = graph_resource_url(&["me", "events", event_id])?;
    url.query_pairs_mut()
        .append_pair("$select", "id,isReminderOn")
        .append_pair(
            "$expand",
            &format!("singleValueExtendedProperties($filter=id eq '{REMINDER_SIGNAL_TIME}')"),
        );
    let event = request_json(
        owner,
        reqwest::Method::GET,
        access_token,
        url.as_str(),
        None,
    )
    .await?;
    Ok(reminder_signal_of(&event))
}

/// What an event, as Graph gives it from [`reminder_signal`], says of its
/// reminder.
fn reminder_signal_of(event: &serde_json::Value) -> ReminderSignal {
    match event
        .get("isReminderOn")
        .and_then(serde_json::Value::as_bool)
    {
        Some(false) => return ReminderSignal::Off,
        Some(true) => {}
        None => return ReminderSignal::Unknown,
    }
    event
        .get("singleValueExtendedProperties")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find(|property| {
            property
                .get("id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(REMINDER_SIGNAL_TIME))
        })
        .and_then(|property| property.get("value")?.as_str())
        .and_then(signal_time)
        .map_or(ReminderSignal::Unknown, ReminderSignal::At)
}

/// A time as Exchange gives an extended property's: ISO 8601, with or
/// without a fraction of a second, in UTC when it names no offset.
fn signal_time(value: &str) -> Option<i64> {
    let value = value.trim();
    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(time.timestamp_millis());
    }
    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|time| time.and_utc().timestamp_millis())
}

/// Dismiss the reminder Outlook shows for an event, on every device of the
/// user's (`POST /me/events/{id}/dismissReminder`). For a series it moves
/// on to the next occurrence (MS-OXORMDR 3.1.4.6.2). Exchange keeps it in
/// the user's own copy and tells no one else. False when Outlook doesn't
/// have the event any more, or turns it down.
pub async fn dismiss_reminder(owner: Owner, access_token: &str, event_id: &str) -> Result<bool> {
    reminder_action(owner, access_token, event_id, "dismissReminder", None).await
}

/// Snooze the reminder Outlook shows for an event until `until`, on every
/// device of the user's (`POST /me/events/{id}/snoozeReminder`). A series'
/// snooze is to go no later than its next occurrence's reminder
/// (MS-OXORMDR 3.1.4.7.2), which the caller sees to. False as for
/// [`dismiss_reminder`].
pub async fn snooze_reminder(
    owner: Owner,
    access_token: &str,
    event_id: &str,
    until: i64,
) -> Result<bool> {
    let body = serde_json::json!({
        "newReminderTime": { "dateTime": graph_datetime(until, false)?, "timeZone": "UTC" },
    });
    reminder_action(owner, access_token, event_id, "snoozeReminder", Some(&body)).await
}

async fn reminder_action(
    owner: Owner,
    access_token: &str,
    event_id: &str,
    action: &str,
    body: Option<&serde_json::Value>,
) -> Result<bool> {
    let url = graph_resource_url(&["me", "events", event_id, action])?;
    let (status, text) = request_raw(
        owner,
        reqwest::Method::POST,
        access_token,
        url.as_str(),
        body,
        None,
    )
    .await?;
    match status {
        200..=299 => Ok(true),
        400..=499 => {
            tracing::info!(
                operation = action,
                status,
                reply = %response_excerpt(&text),
                "graph turned a change down"
            );
            Ok(false)
        }
        _ => Err(CoreError::Network(format!(
            "graph {action} failed ({status}): {}",
            response_excerpt(&text)
        ))),
    }
}

/// Whether calendar `calendar_id` is the user's own (`GET
/// /me/calendars/{id}`): their default calendar, or one they may share
/// whose owner is the default calendar's. A calendar someone shares with
/// the user names that person as its owner, the user can't share it on,
/// and its reminders are that person's.
pub async fn owns_calendar(owner: Owner, access_token: &str, calendar_id: &str) -> Result<bool> {
    let mut url = graph_resource_url(&["me", "calendars", calendar_id])?;
    url.query_pairs_mut()
        .append_pair("$select", "id,isDefaultCalendar,canShare,owner");
    let calendar = request_json(
        owner,
        reqwest::Method::GET,
        access_token,
        url.as_str(),
        None,
    )
    .await?;
    if owned_calendar(&calendar, None) {
        return Ok(true);
    }
    if calendar
        .get("canShare")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return Ok(false);
    }
    let default = request_json(
        owner,
        reqwest::Method::GET,
        access_token,
        "/me/calendar?$select=id,owner",
        None,
    )
    .await?;
    Ok(owned_calendar(&calendar, Some(&default)))
}

/// Whether `calendar`, as Graph gives it, is the user's own, by the user's
/// default calendar `default` when it isn't that one (see
/// [`owns_calendar`]).
fn owned_calendar(calendar: &serde_json::Value, default: Option<&serde_json::Value>) -> bool {
    if calendar
        .get("isDefaultCalendar")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let owner = |calendar: &serde_json::Value| {
        calendar
            .pointer("/owner/address")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|address| !address.is_empty())
            .map(str::to_ascii_lowercase)
    };
    calendar
        .get("canShare")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && owner(calendar).is_some_and(|address| default.and_then(owner) == Some(address))
}

/// An id for a request made of `parts`, in the form of a GUID as Microsoft's
/// examples have it. The content belongs in it: Outlook refuses another event
/// under an id it knows.
fn transaction_id(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part);
        digest.update("\n");
    }
    let hex = format!("{:x}", digest.finalize());
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32],
    ]
    .join("-")
}

/// Create an event in a Microsoft 365 calendar (the default one when
/// `calendar_id` is None). Times are sent in UTC (`timeZone: "UTC"`);
/// Outlook/Teams render them in the viewer's own timezone. Returns the Graph
/// event id so sync can track the resource.
pub async fn create_calendar_event(
    owner: Owner,
    access_token: &str,
    calendar_id: Option<&str>,
    ev: &GraphEvent<'_>,
) -> Result<String> {
    let path = match calendar_id {
        Some(id) => graph_resource_url(&["me", "calendars", id, "events"])?.to_string(),
        None => "/me/events".to_string(),
    };
    let created = send_event(
        owner,
        reqwest::Method::POST,
        access_token,
        &path,
        event_payload(ev)?,
        ev.made.as_deref(),
    )
    .await?;
    Ok(created
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string())
}

/// Change the fields `ev` has of an existing event (`PATCH
/// /me/events/{id}`). Outlook keeps the others as they are.
pub async fn update_calendar_event(
    owner: Owner,
    access_token: &str,
    event_id: &str,
    ev: &GraphEvent<'_>,
) -> Result<()> {
    let url = graph_resource_url(&["me", "events", event_id])?;
    let mut payload = event_payload(ev)?;
    let method = reqwest::Method::PATCH;
    if let Some(there) = &ev.zone_there {
        rename_zones(&mut payload, |zone| older_zone(zone).map(|_| there.clone()));
        request_json(owner, method, access_token, url.as_str(), Some(&payload)).await?;
    } else {
        send_event(owner, method, access_token, url.as_str(), payload, None).await?;
    }
    Ok(())
}

/// The name of the time zone Outlook repeats the series `event_id` in, if it
/// gives one.
pub(crate) async fn series_time_zone(
    owner: Owner,
    access_token: &str,
    event_id: &str,
) -> Result<Option<String>> {
    let mut url = graph_resource_url(&["me", "events", event_id])?;
    url.query_pairs_mut().append_pair("$select", "recurrence");
    let method = reqwest::Method::GET;
    let event = request_json(owner, method, access_token, url.as_str(), None).await?;
    Ok(event
        .pointer("/recurrence/range/recurrenceTimeZone")
        .and_then(|zone| zone.as_str())
        .map(str::to_owned))
}

/// Delete an event via `DELETE /me/events/{id}`. A 404 counts as success
/// (already gone remotely).
pub async fn delete_calendar_event(owner: Owner, access_token: &str, event_id: &str) -> Result<()> {
    let url = graph_resource_url(&["me", "events", event_id])?;
    let (status, text) = request_raw(
        owner,
        reqwest::Method::DELETE,
        access_token,
        url.as_str(),
        None,
        None,
    )
    .await?;
    if (200..300).contains(&status) || status == 404 {
        Ok(())
    } else {
        Err(CoreError::Network(format!(
            "graph DELETE event failed ({status}): {}",
            response_excerpt(&text)
        )))
    }
}

/// The Graph action that answers a meeting with an iCalendar participation
/// status.
fn answer_action(partstat: &str) -> Result<&'static str> {
    match partstat {
        "ACCEPTED" => Ok("accept"),
        "TENTATIVE" => Ok("tentativelyAccept"),
        "DECLINED" => Ok("decline"),
        other => Err(CoreError::Other(format!("no meeting answer is {other}"))),
    }
}

/// The body of an answer: whether Exchange tells the organizer, and the
/// note that goes with it.
fn answer_body(comment: Option<&str>, send_response: bool) -> serde_json::Value {
    let mut body = serde_json::json!({ "sendResponse": send_response });
    if let Some(comment) = comment.map(str::trim).filter(|comment| !comment.is_empty()) {
        body["comment"] = comment.into();
    }
    body
}

/// Answer a meeting the user is invited to: `POST /me/events/{id}/accept`,
/// `tentativelyAccept` or `decline`. With `send_response` Exchange sends the
/// organizer the answer and its comment.
pub async fn answer_event(
    owner: Owner,
    access_token: &str,
    event_id: &str,
    partstat: &str,
    comment: Option<&str>,
    send_response: bool,
) -> Result<()> {
    let action = answer_action(partstat)?;
    let url = graph_resource_url(&["me", "events", event_id, action])?;
    let body = answer_body(comment, send_response);
    let (status, text) = request_raw(
        owner,
        reqwest::Method::POST,
        access_token,
        url.as_str(),
        Some(&body),
        None,
    )
    .await?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(CoreError::Network(format!(
            "graph {action} failed ({status}): {}",
            response_excerpt(&text)
        )))
    }
}

const DAY_MS: i64 = 24 * 60 * 60_000;

/// The id of one occurrence of the meeting series `series_id` in the user's
/// calendar: the one whose original start is `original`, its RECURRENCE-ID.
/// Exchange lists occurrences by when they take place, so the range asked
/// for covers both the original start and `moved_to`, where an occurrence
/// changed on its own takes place now.
pub async fn occurrence_id(
    owner: Owner,
    access_token: &str,
    series_id: &str,
    original: i64,
    moved_to: i64,
    all_day: bool,
) -> Result<Option<String>> {
    let mut url = graph_resource_url(&["me", "events", series_id, "instances"])?;
    url.query_pairs_mut()
        .append_pair("startDateTime", &utc_time(original.min(moved_to) - DAY_MS))
        .append_pair("endDateTime", &utc_time(original.max(moved_to) + DAY_MS))
        .append_pair(
            "$select",
            "id,type,originalStart,originalStartTimeZone,start",
        )
        .append_pair("$top", "100");
    let mut next = url.to_string();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..MAX_GRAPH_CALENDAR_PAGES {
        if !seen.insert(next.clone()) {
            return Err(CoreError::Network(
                "Graph repeated an instances page link".into(),
            ));
        }
        let (status, text) = request_raw(
            owner,
            reqwest::Method::GET,
            access_token,
            &next,
            None,
            Some(time::IN_UTC),
        )
        .await?;
        // A newly created series may not have materialized instances yet.
        // Leave the occurrence action waiting instead of spending its retries.
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(CoreError::Network(format!(
                "graph instances request failed ({status}): {}",
                response_excerpt(&text)
            )));
        }
        let page = serde_json::from_str(&text)
            .map_err(|error| CoreError::Other(format!("graph response parse: {error}")))?;
        if let Some(id) = occurrence_in(&page, original, all_day) {
            return Ok(Some(id));
        }
        match page
            .get("@odata.nextLink")
            .and_then(serde_json::Value::as_str)
        {
            Some(link) => next = link.to_owned(),
            None => return Ok(None),
        }
    }
    Err(CoreError::Network(
        "Graph exceeded the instances page safety limit".into(),
    ))
}

/// The id of the occurrence `original` of the series `series_id` in the
/// calendar `calendar_id` when it was changed on its own, wherever it takes
/// place now, or none when Outlook no longer has it. [`occurrence_id`] looks
/// only around where it was last known to be. An error when the answer leaves
/// that open.
pub async fn changed_occurrence_id(
    owner: Owner,
    access_token: &str,
    calendar_id: &str,
    series_id: &str,
    original: i64,
    all_day: bool,
) -> Result<Option<String>> {
    // An event in a calendar that someone shared is documented at the address
    // of its calendar alone.
    let own = ["me", "events", series_id];
    let in_calendar = ["me", "calendars", calendar_id, "events", series_id];
    let mut answer = (404, String::new());
    let mut missing = false;
    for address in [&own[..], &in_calendar] {
        let mut url = graph_resource_url(address)?;
        // What is selected is what the occurrences come with, too.
        url.query_pairs_mut()
            .append_pair(
                "$select",
                "id,type,originalStart,originalStartTimeZone,start,recurrence,\
                 exceptionOccurrences,cancelledOccurrences",
            )
            .append_pair("$expand", "exceptionOccurrences");
        let get = reqwest::Method::GET;
        answer = request_raw(
            owner,
            get,
            access_token,
            url.as_str(),
            None,
            Some(time::IN_UTC),
        )
        .await?;
        if answer.0 != 404 {
            break;
        }
        missing = true;
    }
    let (status, text) = answer;
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(CoreError::Network(format!(
            "graph series request failed ({status}): {}",
            response_excerpt(&text)
        )));
    }
    let series: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| CoreError::Other(format!("graph response parse: {error}")))?;
    let changed = serde_json::json!({ "value": series["exceptionOccurrences"] });
    if let Some(id) = occurrence_in(&changed, original, all_day) {
        if missing {
            // Its deletion goes to the address that doesn't have it, and would
            // count as done there.
            return Err(CoreError::Network(
                "graph has the occurrence only at its calendar's address".into(),
            ));
        }
        return Ok(Some(id));
    }
    // An occurrence that isn't at its place and that no changed one can be is
    // gone.
    let all_told = series.get("exceptionOccurrences@odata.nextLink").is_none()
        && changed["value"].as_array().is_some_and(|changed| {
            (changed.iter()).all(|event| original_start(event, all_day).is_some())
        });
    if all_told || names_cancelled(&series, original, all_day) {
        return Ok(None);
    }
    Err(CoreError::Other(
        "Graph didn't say which dates of the series were changed".into(),
    ))
}

/// Whether the `cancelledOccurrences` of a series name the occurrence
/// `original`. Each is an `occurrenceId`, which ends in the date that the
/// occurrence has in the zone of the series' recurrence.
fn names_cancelled(series: &serde_json::Value, original: i64, all_day: bool) -> bool {
    let zone = series
        .pointer("/recurrence/range/recurrenceTimeZone")
        .and_then(serde_json::Value::as_str)
        .and_then(crate::exchange::time_zone::named);
    let wall = match zone {
        _ if all_day => Some(original),
        Some((_, zone)) => jiff::Timestamp::from_millisecond(original)
            .ok()
            .map(|at| original + i64::from(zone.to_offset(at).seconds()) * 1_000),
        None => None,
    };
    let Some(wall) = wall else {
        return false;
    };
    let day = utc_time(wall);
    series["cancelledOccurrences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .any(|id| {
            id.rsplit_once('.')
                .is_some_and(|(_, date)| day.get(..10) == Some(date))
        })
}

/// A time as Graph takes it in a range: RFC 3339, in UTC.
fn utc_time(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|time| time.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// The occurrence in a page of `instances` whose original start is
/// `original`. One whose own can't be told isn't taken for another. A date
/// that became a whole day on its own still has the time of its series as its
/// name, so the start as it is counts first.
fn occurrence_in(page: &serde_json::Value, original: i64, all_day: bool) -> Option<String> {
    page.get("value")?
        .as_array()?
        .iter()
        .find(|event| {
            [false, all_day].into_iter().any(|all_day| {
                original_start(event, all_day)
                    .is_some_and(|start| (start - original).abs() < 60_000)
            })
        })?
        .get("id")?
        .as_str()
        .map(str::to_owned)
}

/// The original start of an occurrence as Graph gives it, or its day for one
/// of an all-day series (see [`whole_day`]). None when that can't be told.
fn original_start(event: &serde_json::Value, all_day: bool) -> Option<i64> {
    let text = |name| event.get(name).and_then(serde_json::Value::as_str);
    let start = signal_time(text("originalStart")?)?;
    if !all_day {
        return Some(start);
    }
    whole_day(
        text("type"),
        time::graph_day(event.get("start")),
        start,
        text("originalStartTimeZone"),
    )
}

/// The day that an occurrence of an all-day series has in the series, as its
/// midnight in UTC, which is how an all-day RECURRENCE-ID names it. None when
/// that can't be told.
///
/// Graph gives an all-day event's start as midnight on its day, whatever the
/// zone, so one that wasn't changed on its own (`kind`) starts on that day.
/// Of a changed one only `originalStart` tells. That is an instant, the start
/// of the day on the clock of `zone`, its `originalStartTimeZone`, and up to
/// 14 hours before or 12 after that day's midnight in UTC.
pub(crate) fn whole_day(
    kind: Option<&str>,
    start: Option<i64>,
    original_start: i64,
    zone: Option<&str>,
) -> Option<i64> {
    const HOUR_MS: i64 = 60 * 60_000;
    let midnight = |ms: &i64| ms.rem_euclid(DAY_MS) == 0;
    if kind == Some("occurrence")
        && let Some(start) = start.filter(midnight)
    {
        return Some(start);
    }
    if midnight(&original_start) {
        return Some(original_start);
    }
    // A day starts an hour late where the clocks change at midnight.
    let on_the_clock = zone
        .and_then(crate::exchange::time_zone::named)
        .and_then(|(_, zone)| {
            let at = jiff::Timestamp::from_millisecond(original_start).ok()?;
            let wall = original_start + i64::from(zone.to_offset(at).seconds()) * 1_000;
            (wall.rem_euclid(DAY_MS) <= HOUR_MS).then(|| wall.div_euclid(DAY_MS) * DAY_MS)
        });
    if on_the_clock.is_some() {
        return on_the_clock;
    }
    // Without the zone, a day that starts from ten on and before twelve in
    // UTC can be the same one, west of UTC, or the next, east of it.
    let day = original_start.div_euclid(DAY_MS) * DAY_MS;
    let into_it = original_start - day;
    if into_it < 10 * HOUR_MS {
        Some(day)
    } else if into_it >= 12 * HOUR_MS {
        Some(day + DAY_MS)
    } else {
        None
    }
}

/// One calendar from `GET /me/calendars`.
pub struct GraphCalendar {
    pub id: String,
    pub name: Option<String>,
    /// CSS-style color ("lightBlue" presets map poorly; hexColor when present).
    pub hex_color: Option<String>,
    pub is_default: bool,
    pub can_edit: bool,
}

/// List the account's calendars.
pub async fn list_calendars(owner: Owner, access_token: &str) -> Result<Vec<GraphCalendar>> {
    let mut out = Vec::new();
    let mut url =
        "/me/calendars?$select=id,name,hexColor,isDefaultCalendar,canEdit&$top=100".to_string();
    let mut seen_links = std::collections::HashSet::new();
    for _ in 0..MAX_GRAPH_CALENDAR_PAGES {
        let page = request_json(owner, reqwest::Method::GET, access_token, &url, None).await?;
        for c in page
            .get("value")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if out.len() == MAX_GRAPH_CALENDARS {
                return Err(CoreError::Network(format!(
                    "Microsoft Graph returned more than {MAX_GRAPH_CALENDARS} calendars"
                )));
            }
            let Some(id) = c.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            out.push(GraphCalendar {
                id: id.to_string(),
                name: c
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                hex_color: c
                    .get("hexColor")
                    .and_then(|v| v.as_str())
                    .filter(|s| s.starts_with('#'))
                    .map(|s| s.to_string()),
                is_default: c
                    .get("isDefaultCalendar")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                can_edit: c.get("canEdit").and_then(|v| v.as_bool()).unwrap_or(true),
            });
        }
        match page.get("@odata.nextLink").and_then(|v| v.as_str()) {
            Some(next) => {
                validated_graph_url(next)?;
                if !seen_links.insert(next.to_string()) {
                    return Err(CoreError::Network(
                        "Microsoft Graph repeated a calendar page link".into(),
                    ));
                }
                url = next.to_string();
            }
            None => return Ok(out),
        }
    }
    Err(CoreError::Network(format!(
        "Microsoft Graph exceeded the {MAX_GRAPH_CALENDAR_PAGES}-page calendar safety limit"
    )))
}

/// One event from a calendarView delta page, reduced to the fields sync
/// stores. `removed` items carry only the id.
#[derive(Clone, Default)]
pub struct DeltaEvent {
    pub id: String,
    pub removed: bool,
    pub ical_uid: Option<String>,
    /// "singleInstance" | "occurrence" | "exception" | "seriesMaster"
    pub event_type: Option<String>,
    /// Set on occurrence/exception instances; identifies the (unstored)
    /// series master so its own `@removed` delta item can cascade-delete
    /// every materialized occurrence of that series.
    pub series_master_id: Option<String>,
    /// Stable identity of an occurrence, even when an exception moved.
    pub original_start_ms: Option<i64>,
    /// The zone it was made in, as Microsoft names it.
    pub original_start_zone: Option<String>,
    pub etag: Option<String>,
    pub subject: Option<String>,
    /// The whole body as plain text (see [`body_text`]).
    pub body: Option<String>,
    pub body_preview: Option<String>,
    pub location: Option<String>,
    pub organizer_email: Option<String>,
    pub attendees: Vec<DeltaAttendee>,
    pub join_url: Option<String>,
    /// 0 when it can't be read (see `unread_start`).
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    /// How a start that can't be read is written, for the log.
    pub unread_start: Option<String>,
    pub all_day: bool,
    pub cancelled: bool,
    /// Minutes before the start that Outlook reminds of it, when it does
    /// (`isReminderOn`, `reminderMinutesBeforeStart`).
    pub reminder_minutes: Option<i64>,
    pub(crate) provided: DeltaFields,
    pub editor: crate::calendar::editor::EventEditorDetails,
}

/// Keep property presence before normalizing empty strings, nulls and
/// arrays. An exception can clear any of these fields for just one date.
#[derive(Clone, Default)]
pub(crate) struct DeltaFields {
    pub subject: bool,
    pub body: bool,
    pub location: bool,
    pub organizer: bool,
    pub attendees: bool,
    pub meeting: bool,
    pub reminder: bool,
    pub categories: bool,
    pub zones: bool,
}

/// One attendee of a delta event.
#[derive(Clone)]
pub struct DeltaAttendee {
    pub email: String,
    pub name: Option<String>,
    /// Their answer as iCalendar has it: NEEDS-ACTION, ACCEPTED, TENTATIVE
    /// or DECLINED.
    pub partstat: Option<String>,
    /// "required", "optional" or "resource".
    pub kind: Option<String>,
}

pub struct DeltaPage {
    pub events: Vec<DeltaEvent>,
    pub next_link: Option<String>,
    pub delta_link: Option<String>,
}

/// Build the initial calendarView delta URL for a calendar and time window.
/// Timestamps use the `Z` suffix: an RFC 3339 `+00:00` offset would put a
/// literal `+` in the query string, which decodes to a space server-side.
pub fn delta_url(calendar_id: &str, start_ms: i64, end_ms: i64) -> Result<String> {
    let utc_z = |ms: i64| -> Result<String> {
        chrono::DateTime::from_timestamp_millis(ms)
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .ok_or_else(|| CoreError::Other("invalid timestamp".into()))
    };
    let mut url = graph_resource_url(&["me", "calendars", calendar_id, "calendarView", "delta"])?;
    url.query_pairs_mut()
        .append_pair("startDateTime", &utc_z(start_ms)?)
        .append_pair("endDateTime", &utc_z(end_ms)?);
    Ok(url.to_string())
}

/// Fetch one delta page (initial URL, nextLink or deltaLink). `Ok(None)`
/// means the delta token expired (`410 Gone`): the caller restarts from a
/// fresh `delta_url`.
pub async fn delta_page(owner: Owner, access_token: &str, url: &str) -> Result<Option<DeltaPage>> {
    let (status, text) = request_raw(
        owner,
        reqwest::Method::GET,
        access_token,
        url,
        None,
        Some(&format!(
            r#"{}, outlook.body-content-type="html", odata.maxpagesize=50"#,
            time::IN_UTC
        )),
    )
    .await?;
    if status == 410 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(CoreError::Network(format!(
            "graph delta failed ({status}): {}",
            response_excerpt(&text)
        )));
    }
    let page: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CoreError::Other(format!("graph delta parse: {e}")))?;
    let events = page
        .get("value")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(parse_delta_event)
        .collect();
    Ok(Some(DeltaPage {
        events,
        next_link: page
            .get("@odata.nextLink")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        delta_link: page
            .get("@odata.deltaLink")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    }))
}

/// Fetch one calendar event (`GET /me/events/{id}`), e.g. a `seriesMaster`
/// omitted from an incremental `calendarView/delta` page. A 404 returns
/// `Ok(None)` when the master no longer exists remotely.
pub async fn get_event(
    owner: Owner,
    access_token: &str,
    event_id: &str,
) -> Result<Option<DeltaEvent>> {
    let url = graph_resource_url(&["me", "events", event_id])?;
    let (status, text) = request_raw(
        owner,
        reqwest::Method::GET,
        access_token,
        url.as_str(),
        None,
        Some(&format!(
            r#"{}, outlook.body-content-type="html""#,
            time::IN_UTC
        )),
    )
    .await?;
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(CoreError::Network(format!(
            "graph event fetch failed ({status}): {}",
            response_excerpt(&text)
        )));
    }
    let event: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CoreError::Other(format!("graph event parse: {e}")))?;
    Ok(parse_delta_event(&event).filter(|ev| !ev.removed))
}

fn parse_delta_event(v: &serde_json::Value) -> Option<DeltaEvent> {
    let id = v.get("id").and_then(|x| x.as_str())?.to_string();
    if v.get("@removed").is_some() {
        return Some(DeltaEvent {
            id,
            removed: true,
            ..Default::default()
        });
    }
    let s = |path: &[&str]| -> Option<String> {
        let mut cur = v;
        for k in path {
            cur = cur.get(k)?;
        }
        cur.as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    };
    let all_day = v.get("isAllDay").and_then(|x| x.as_bool()).unwrap_or(false);
    let time = if all_day {
        time::graph_day
    } else {
        parse_graph_time
    };
    let start_ms = time(v.get("start"));
    let attendees = v
        .get("attendees")
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let email = a
                .get("emailAddress")
                .and_then(|e| e.get("address"))
                .and_then(|x| x.as_str())?
                .to_string();
            let name = a
                .get("emailAddress")
                .and_then(|e| e.get("name"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let partstat = a
                .get("status")
                .and_then(|st| st.get("response"))
                .and_then(|x| x.as_str())
                .map(|r| match r {
                    "accepted" | "organizer" => "ACCEPTED".to_string(),
                    "declined" => "DECLINED".to_string(),
                    "tentativelyAccepted" => "TENTATIVE".to_string(),
                    _ => "NEEDS-ACTION".to_string(),
                });
            let kind = a.get("type").and_then(|x| x.as_str()).map(str::to_owned);
            Some(DeltaAttendee {
                email,
                name,
                partstat,
                kind,
            })
        })
        .collect();
    let body = v.get("body").and_then(body_text);
    let location = s(&["location", "displayName"]);
    // Links in a location or body belong to that property. Discover them
    // after inheritance, since an exception can replace either one.
    let join_url = s(&["onlineMeeting", "joinUrl"]).or_else(|| s(&["onlineMeetingUrl"]));
    let reminder_on = v.get("isReminderOn").and_then(|x| x.as_bool());
    let has = |property: &str| v.get(property).is_some();
    Some(DeltaEvent {
        removed: false,
        ical_uid: s(&["iCalUId"]),
        event_type: s(&["type"]),
        series_master_id: s(&["seriesMasterId"]),
        original_start_ms: s(&["originalStart"]).as_deref().and_then(signal_time),
        original_start_zone: s(&["originalStartTimeZone"]),
        etag: s(&["@odata.etag"]).or_else(|| s(&["changeKey"])),
        subject: s(&["subject"]),
        body,
        body_preview: s(&["bodyPreview"]),
        editor: crate::calendar::editor::EventEditorDetails {
            categories: v
                .get("categories")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            html: v
                .get("body")
                .filter(|body| {
                    body.get("contentType")
                        .and_then(|v| v.as_str())
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("html"))
                })
                .and_then(|body| body.get("content"))
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            rrule: None,
            zones: crate::calendar::event_zones::of_outlook(
                s(&["originalStartTimeZone"]).as_deref(),
                s(&["originalEndTimeZone"]).as_deref(),
            ),
            ..Default::default()
        },
        location,
        organizer_email: s(&["organizer", "emailAddress", "address"]),
        attendees,
        join_url,
        start_ms: start_ms.unwrap_or(0),
        end_ms: time(v.get("end")),
        unread_start: start_ms.is_none().then(|| time::form(v.get("start"))),
        all_day,
        cancelled: v
            .get("isCancelled")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        reminder_minutes: reminder_on
            .filter(|&on| on)
            .and_then(|_| v.get("reminderMinutesBeforeStart")?.as_i64())
            .filter(|&minutes| minutes >= 0),
        provided: DeltaFields {
            subject: has("subject"),
            body: has("body") || has("bodyPreview"),
            location: has("location"),
            organizer: has("organizer"),
            attendees: has("attendees"),
            meeting: has("onlineMeeting")
                || has("onlineMeetingUrl")
                || v.get("isOnlineMeeting").and_then(|v| v.as_bool()) == Some(false),
            reminder: has("isReminderOn"),
            categories: has("categories"),
            zones: has("originalStartTimeZone"),
        },
        id,
    })
}

/// An event's body (an `itemBody`) as plain text. It is HTML when Graph
/// returns an HTML body; its original markup is kept separately for editing.
fn body_text(body: &serde_json::Value) -> Option<String> {
    let content = body.get("content")?.as_str()?;
    let html = body
        .get("contentType")
        .and_then(|kind| kind.as_str())
        .is_some_and(|kind| kind.eq_ignore_ascii_case("html"));
    let text = if html {
        crate::calendar::editor::html_plain_text(content)
    } else {
        content.replace("\r\n", "\n")
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Read anchor destinations independently of their visible labels. This
/// tokenizes HTML only; it never loads a link, image or other remote resource.
pub(crate) fn html_meeting_link(html: &str) -> Option<String> {
    use html5ever::tokenizer::{
        BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer,
    };
    use std::cell::RefCell;

    struct Links(RefCell<Option<String>>);
    impl TokenSink for Links {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            let empty = self.0.borrow().is_none();
            if empty
                && let Token::TagToken(tag) = token
                && tag.kind == TagKind::StartTag
                && &*tag.name == "a"
                && let Some(href) = tag.attrs.iter().find(|attr| &*attr.name.local == "href")
                && crate::calendar::is_meeting_link(&href.value)
            {
                *self.0.borrow_mut() = Some(href.value.to_string());
            }
            TokenSinkResult::Continue
        }
    }
    let tokenizer = Tokenizer::new(Links(RefCell::default()), Default::default());
    let input = BufferQueue::default();
    // Drop scripts, unsafe schemes and misleading markup before interpreting
    // anchor attributes. Neither the sanitizer nor tokenizer performs I/O.
    input.push_back(ammonia::clean(html).as_str().into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.0.into_inner()
}

fn rfc3339(ms: i64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339())
        .ok_or_else(|| CoreError::Other("invalid timestamp".into()))
}

/// Graph's `dateTime` field is a local-style ISO string paired with `timeZone`.
/// We pass UTC, so format the instant as `YYYY-MM-DDTHH:MM:SS`; all-day events
/// must sit on a midnight boundary.
fn graph_datetime(ms: i64, all_day: bool) -> Result<String> {
    let dt = chrono::DateTime::from_timestamp_millis(ms)
        .ok_or_else(|| CoreError::Other("invalid timestamp".into()))?;
    let fmt = if all_day {
        "%Y-%m-%dT00:00:00"
    } else {
        "%Y-%m-%dT%H:%M:%S"
    };
    Ok(dt.format(fmt).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_outlook_keeps_of_a_reminder() {
        use chrono::TimeZone;
        let event = |on: serde_json::Value, properties: serde_json::Value| {
            serde_json::json!({
                "id": "AAMk",
                "isReminderOn": on,
                "singleValueExtendedProperties": properties,
            })
        };
        let signal = |value: &str| {
            serde_json::json!([{
                "id": "SystemTime {00062008-0000-0000-c000-000000000046} Id 0x8560",
                "value": value,
            }])
        };
        let at = chrono::Utc
            .with_ymd_and_hms(2026, 12, 7, 8, 45, 0)
            .unwrap()
            .timestamp_millis();
        for value in [
            "2026-12-07T08:45:00Z",
            "2026-12-07T08:45:00.0000000Z",
            "2026-12-07T08:45:00",
            "2026-12-07T09:45:00+01:00",
        ] {
            assert_eq!(
                reminder_signal_of(&event(true.into(), signal(value))),
                ReminderSignal::At(at),
                "{value}"
            );
        }
        // Nothing left to remind of in a series.
        let none_left = chrono::Utc
            .with_ymd_and_hms(4501, 1, 1, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            reminder_signal_of(&event(true.into(), signal("4501-01-01T00:00:00Z"))),
            ReminderSignal::At(none_left)
        );
        assert_eq!(
            reminder_signal_of(&event(false.into(), signal("2026-12-07T08:45:00Z"))),
            ReminderSignal::Off
        );
        for unsaid in [
            event(true.into(), serde_json::Value::Null),
            event(true.into(), signal("soon")),
            event(serde_json::Value::Null, signal("2026-12-07T08:45:00Z")),
        ] {
            assert_eq!(reminder_signal_of(&unsaid), ReminderSignal::Unknown);
        }
    }

    #[test]
    fn a_calendar_is_the_users_own_by_its_owner_and_sharing() {
        let calendar = |default: bool, can_share: bool, owner: &str| {
            serde_json::json!({
                "isDefaultCalendar": default,
                "canShare": can_share,
                "owner": { "name": "Owner", "address": owner },
            })
        };
        let default = calendar(true, true, "Me@Example.com");
        assert!(owned_calendar(&default, None));
        assert!(owned_calendar(
            &calendar(false, true, "me@example.com "),
            Some(&default)
        ));
        // Another's, shared with the user, or a calendar of a group's.
        assert!(!owned_calendar(
            &calendar(false, false, "me@example.com"),
            Some(&default)
        ));
        assert!(!owned_calendar(
            &calendar(false, true, "boss@example.com"),
            Some(&default)
        ));
        assert!(!owned_calendar(&calendar(false, true, ""), Some(&default)));
        assert!(!owned_calendar(
            &calendar(false, true, "me@example.com"),
            None
        ));
    }

    #[tokio::test]
    async fn an_unreachable_server_is_offline() {
        let (port, _port_in_use) = crate::net::closed_loopback_port();
        let error = crate::net::tls::client_builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(matches!(send_error(error), CoreError::Offline));
    }

    fn ms(time: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(time)
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn one_occurrence_is_found_by_its_original_start() {
        let page = serde_json::json!({ "value": [
            { "id": "occ-1", "originalStart": "2026-11-16T09:00:00Z",
              "start": { "dateTime": "2026-11-16T10:00:00.0000000", "timeZone": "Romance Standard Time" } },
            { "id": "occ-2", "originalStart": "2026-11-23T09:00:00Z",
              "start": { "dateTime": "2026-11-24T10:00:00.0000000", "timeZone": "Romance Standard Time" } }
        ]});
        assert_eq!(
            occurrence_in(&page, ms("2026-11-23T09:00:00Z"), false).as_deref(),
            Some("occ-2")
        );
        assert_eq!(
            occurrence_in(&page, ms("2026-11-23T09:30:00Z"), false),
            None
        );
        assert_eq!(utc_time(ms("2026-11-23T09:00:00Z")), "2026-11-23T09:00:00Z");
    }

    /// A date that its organizer made a whole day is still named by the time
    /// of its series.
    #[test]
    fn a_date_that_became_a_whole_day_is_found_by_its_time() {
        for (zone, time) in [
            ("UTC", "10:00"),
            ("Romance Standard Time", "09:00"),
            ("New Zealand Standard Time", "21:00"),
            ("Hawaiian Standard Time", "20:00"),
        ] {
            let at = |day: &str| format!("2026-11-{day}T{time}:00Z");
            let page = serde_json::json!({ "value": [
                { "id": "before", "type": "occurrence", "originalStart": at("16"),
                  "originalStartTimeZone": zone,
                  "start": { "dateTime": format!("2026-11-16T{time}:00"), "timeZone": "UTC" } },
                { "id": "whole-day", "type": "exception", "originalStart": at("23"),
                  "originalStartTimeZone": zone,
                  "start": { "dateTime": "2026-11-23T00:00:00", "timeZone": "UTC" } },
            ]});
            let found = |day| occurrence_in(&page, ms(&at(day)), true);
            assert_eq!(found("23").as_deref(), Some("whole-day"), "{zone}");
            assert_eq!(found("24"), None, "{zone}");
        }
    }

    /// The days of an all-day series start at another hour in UTC in each
    /// zone, in some on the day before. Dates as they were, one moved on its
    /// own and one taken out are all told apart.
    #[test]
    fn a_whole_day_is_found_by_its_day_in_every_zone() {
        for (zone, starts, before) in [
            ("UTC", "00:00", false),
            ("Romance Standard Time", "23:00", true),
            ("AUS Eastern Standard Time", "13:00", true),
            ("Fiji Standard Time", "12:00", true),
            ("New Zealand Standard Time", "11:00", true),
            ("Chatham Islands Standard Time", "10:15", true),
            ("Line Islands Standard Time", "10:00", true),
            ("Hawaiian Standard Time", "10:00", false),
            ("UTC-11", "11:00", false),
        ] {
            let day = |day: i64| ms("2026-11-16T00:00:00Z") + day * DAY_MS;
            let text = |ms| utc_time(ms).trim_end_matches('Z').to_owned();
            let starts = ms(&format!("2026-11-16T{starts}:00Z")) - i64::from(before) * DAY_MS;
            let event = |nth: i64, kind: &str, moved: i64| {
                serde_json::json!({
                    "id": format!("day-{nth}"), "type": kind,
                    "originalStart": utc_time(starts + nth * DAY_MS),
                    "originalStartTimeZone": zone,
                    "start": { "dateTime": text(day(nth + moved)), "timeZone": "UTC" },
                })
            };
            let page = serde_json::json!({ "value": [
                event(0, "occurrence", 0),
                event(1, "occurrence", 0),
                event(2, "exception", 3),
                event(4, "occurrence", 0),
            ]});
            for (nth, found) in [
                (0, Some("day-0")),
                (1, Some("day-1")),
                (2, Some("day-2")),
                // Taken out, so neither the day before nor the one after.
                (3, None),
                (4, Some("day-4")),
                (5, None),
            ] {
                let id = occurrence_in(&page, day(nth), true);
                assert_eq!(id.as_deref(), found, "{zone}, day {nth}");
            }
        }
    }

    /// A whole day is the day that is written, whatever the zone beside it. Its
    /// original start alone couldn't say here which of two days it is.
    #[test]
    fn a_whole_day_written_in_another_zone_is_found_by_its_day() {
        let page = serde_json::json!({ "value": [
            { "id": "day", "type": "occurrence", "originalStart": "2026-11-15T11:00:00Z",
              "originalStartTimeZone": "tzone://Microsoft/Custom",
              "start": { "dateTime": "2026-11-16T00:00:00.0000000",
                         "timeZone": "New Zealand Standard Time" } },
        ]});
        let found = |day| occurrence_in(&page, ms(day), true);
        assert_eq!(found("2026-11-16T00:00:00Z").as_deref(), Some("day"));
        assert_eq!(found("2026-11-15T00:00:00Z"), None);
    }

    /// Like every other request that reads a start (#2235).
    #[tokio::test]
    async fn the_changed_dates_of_a_series_are_asked_for_in_utc() {
        use super::test_server::{MockGraph, Response};
        let changed = serde_json::json!({ "exceptionOccurrences": [
            { "id": "moved", "type": "exception", "originalStart": "2026-11-16T09:00:00Z",
              "start": { "dateTime": "2026-11-16T11:00:00Z", "timeZone": "tzone://Microsoft/Utc" } },
        ]});
        let mut mock = MockGraph::start(vec![Response::json(changed)]).await;
        let original = ms("2026-11-16T09:00:00Z");
        let owner = Owner::Account(1);
        let id = changed_occurrence_id(owner, &mock.token, "calendar", "series", original, false)
            .await
            .unwrap();
        assert_eq!(id.as_deref(), Some("moved"));
        let requests = mock.finish().await;
        assert_eq!(requests.len(), 1);
        assert!(requests[0].headers.contains(time::IN_UTC));
    }

    /// The dates that a series names as cancelled are days in its own zone.
    #[test]
    fn a_cancelled_date_is_known_by_its_day_in_the_series_zone() {
        let series = |zone: &str| {
            serde_json::json!({
                "recurrence": { "range": { "recurrenceTimeZone": zone } },
                "cancelledOccurrences": ["OID.AAMk.AD=.2026-11-17"],
            })
        };
        let sydney = series("AUS Eastern Standard Time");
        // Eight in the morning there, on the day before in UTC.
        assert!(names_cancelled(&sydney, ms("2026-11-16T21:00:00Z"), false));
        assert!(!names_cancelled(&sydney, ms("2026-11-17T21:00:00Z"), false));
        assert!(names_cancelled(&sydney, ms("2026-11-17T00:00:00Z"), true));
        let custom = series("tzone://Microsoft/Custom");
        assert!(!names_cancelled(&custom, ms("2026-11-17T09:00:00Z"), false));
    }

    /// A changed date in a zone that only Outlook knows is told by when its
    /// day starts, and isn't guessed at where that leaves two days.
    #[test]
    fn a_changed_whole_day_in_an_unknown_zone_is_not_guessed() {
        let custom = Some("tzone://Microsoft/Custom");
        let day = |start: &str, zone| whole_day(Some("exception"), None, ms(start), zone);
        let own = Some(ms("2026-11-16T00:00:00Z"));
        assert_eq!(day("2026-11-15T22:00:00Z", custom), own);
        assert_eq!(day("2026-11-15T12:00:00Z", None), own);
        assert_eq!(day("2026-11-16T08:00:00Z", custom), own);
        assert_eq!(day("2026-11-16T11:00:00Z", custom), None);
        // In Beirut the clocks go on at midnight, so that day starts at one.
        assert_eq!(
            day("2026-03-28T22:00:00Z", Some("Middle East Standard Time")),
            Some(ms("2026-03-29T00:00:00Z"))
        );
    }

    #[test]
    fn a_meeting_is_answered_with_its_own_graph_action() {
        assert_eq!(answer_action("ACCEPTED").unwrap(), "accept");
        assert_eq!(answer_action("TENTATIVE").unwrap(), "tentativelyAccept");
        assert_eq!(answer_action("DECLINED").unwrap(), "decline");
        assert!(answer_action("NEEDS-ACTION").is_err());
        assert_eq!(
            answer_body(Some(" Running late "), true),
            serde_json::json!({ "sendResponse": true, "comment": "Running late" })
        );
        assert_eq!(
            answer_body(Some("  "), false),
            serde_json::json!({ "sendResponse": false })
        );
        assert_eq!(
            graph_resource_url(&["me", "events", "AAMk/AD1=", "accept"])
                .unwrap()
                .as_str(),
            "https://graph.microsoft.com/v1.0/me/events/AAMk%2FAD1=/accept"
        );
    }

    #[test]
    fn parses_delta_event_fields() {
        let v = serde_json::json!({
            "id": "AAMkAD1",
            "@odata.etag": "W/\"abc\"",
            "iCalUId": "040000008200E0",
            "type": "singleInstance",
            "subject": "Standup",
            "bodyPreview": "daily",
            "isAllDay": false,
            "isCancelled": false,
            "location": { "displayName": "Room 1" },
            "organizer": { "emailAddress": { "address": "boss@x.com", "name": "Boss" } },
            "attendees": [
                { "emailAddress": { "address": "a@x.com", "name": "A" },
                  "type": "optional",
                  "status": { "response": "tentativelyAccepted" } }
            ],
            "onlineMeeting": { "joinUrl": "https://teams.microsoft.com/l/x" },
            "start": { "dateTime": "2026-08-01T09:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-08-01T10:00:00.0000000", "timeZone": "UTC" }
        });
        let ev = parse_delta_event(&v).unwrap();
        assert!(!ev.removed);
        assert_eq!(ev.subject.as_deref(), Some("Standup"));
        assert_eq!(ev.ical_uid.as_deref(), Some("040000008200E0"));
        assert_eq!(ev.location.as_deref(), Some("Room 1"));
        assert_eq!(ev.organizer_email.as_deref(), Some("boss@x.com"));
        assert_eq!(ev.attendees[0].partstat.as_deref(), Some("TENTATIVE"));
        assert_eq!(ev.attendees[0].kind.as_deref(), Some("optional"));
        assert_eq!(
            ev.join_url.as_deref(),
            Some("https://teams.microsoft.com/l/x")
        );
        assert_eq!(ev.start_ms, 1_785_574_800_000);
        assert_eq!(ev.end_ms, Some(1_785_578_400_000));
    }

    #[test]
    fn parses_series_master_id_on_occurrence() {
        let v = serde_json::json!({
            "id": "AAMkAD1-occ1",
            "type": "occurrence",
            "seriesMasterId": "AAMkAD1-master",
            "start": { "dateTime": "2026-08-01T09:00:00.0000000", "timeZone": "UTC" },
            "end": { "dateTime": "2026-08-01T10:00:00.0000000", "timeZone": "UTC" }
        });
        let ev = parse_delta_event(&v).unwrap();
        assert_eq!(ev.series_master_id.as_deref(), Some("AAMkAD1-master"));
    }

    #[test]
    fn a_new_event_takes_its_reminder_along() {
        let event = |reminder| GraphEvent {
            subject: Some("Review"),
            reminder,
            ..GraphEvent::default()
        };
        let fields = |reminder| {
            let payload = event_payload(&event(reminder)).unwrap();
            (
                payload.get("isReminderOn").cloned(),
                payload.get("reminderMinutesBeforeStart").cloned(),
            )
        };
        assert_eq!(fields(Some(Some(10))), (Some(true.into()), Some(10.into())));
        assert_eq!(fields(Some(None)), (Some(false.into()), None));
        assert_eq!(fields(None), (None, None), "Outlook's own stays");
        assert_eq!(
            reminder_payload(Some(0)),
            serde_json::json!({"isReminderOn": true, "reminderMinutesBeforeStart": 0})
        );
    }

    #[test]
    fn editor_metadata_payloads_preserve_absent_fields_and_clear_explicitly() {
        let payload = event_payload(&GraphEvent {
            body: Some("<p><b>Agenda</b></p>".into()),
            html: true,
            categories: Some(vec!["Work".into()]),
            recurrence: Some(serde_json::Value::Null),
            time_zone: Some("Europe/Copenhagen".into()),
            times: Some(GraphTimes {
                start_ms: 1_796_000_000_000,
                end_ms: 1_796_003_600_000,
                all_day: false,
            }),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(payload["body"]["contentType"], "html");
        assert_eq!(payload["categories"], serde_json::json!(["Work"]));
        assert!(payload["recurrence"].is_null());
        assert_eq!(payload["start"]["timeZone"], "Romance Standard Time");
        assert_eq!(payload["start"]["dateTime"], "2026-11-30T01:53:20");
        assert!(!payload.as_object().unwrap().contains_key("subject"));
        let pulled = parse_delta_event(&serde_json::json!({
            "id":"a","categories":["Work"],"body":{"contentType":"html","content":"<p><b>Agenda</b></p>"},
            "start":{"dateTime":"2026-11-30T00:53:20","timeZone":"UTC"}
        })).unwrap();
        assert_eq!(pulled.editor.categories, vec!["Work"]);
        assert_eq!(pulled.editor.html.as_deref(), Some("<p><b>Agenda</b></p>"));
    }

    #[test]
    fn an_update_sends_only_the_fields_it_has() {
        let payload = event_payload(&GraphEvent {
            location: Some(None),
            times: Some(GraphTimes {
                start_ms: 1_796_000_000_000,
                end_ms: 1_796_003_600_000,
                all_day: false,
            }),
            ..GraphEvent::default()
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "location": null,
                "isAllDay": false,
                "start": { "dateTime": "2026-11-30T00:53:20", "timeZone": "UTC" },
                "end": { "dateTime": "2026-11-30T01:53:20", "timeZone": "UTC" },
            })
        );

        let payload = event_payload(&GraphEvent {
            subject: Some("Review"),
            body: Some("Agenda <b>first</b>".into()),
            attendees: Some(vec![GraphAttendee {
                email: "ana@example.com".into(),
                name: Some("Ana".into()),
                kind: "optional",
            }]),
            ..GraphEvent::default()
        })
        .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "subject": "Review",
                "body": { "contentType": "text", "content": "Agenda <b>first</b>" },
                "attendees": [{
                    "emailAddress": { "address": "ana@example.com", "name": "Ana" },
                    "type": "optional",
                }],
            })
        );
        assert_eq!(
            event_payload(&GraphEvent::default()).unwrap(),
            serde_json::json!({})
        );
    }

    #[test]
    fn reads_the_whole_body_as_text() {
        let body = |body: serde_json::Value| {
            let v = serde_json::json!({
                "id": "AAMkAD1",
                "bodyPreview": "Agenda",
                "body": body,
                "start": { "dateTime": "2026-08-01T09:00:00.0000000", "timeZone": "UTC" },
            });
            parse_delta_event(&v).unwrap().body
        };
        assert_eq!(
            body(serde_json::json!({
                "contentType": "text",
                "content": "Agenda\r\n\r\nhttps://meet.example/j/1\r\n",
            }))
            .as_deref(),
            Some("Agenda\n\nhttps://meet.example/j/1")
        );
        // HTML when Graph doesn't give text.
        assert_eq!(
            body(serde_json::json!({
                "contentType": "html",
                "content": "<html><head><style>p { margin: 0 }</style></head>\
                            <body>Agenda<br>Q&amp;A</body></html>",
            }))
            .as_deref(),
            Some("Agenda\nQ&A")
        );
        assert_eq!(
            body(serde_json::json!({ "contentType": "text", "content": " \r\n" })),
            None
        );
    }

    #[test]
    fn anchor_destinations_use_meeting_service_rules_without_executing_html() {
        let link = "https://meet.google.com/abc-defg-hij?one=1&two=2";
        assert_eq!(
            html_meeting_link("<p><a href='https://meet.google.com/abc-defg-hij?one=1&amp;two=2'>Join meeting</a></p>").as_deref(),
            Some(link),
        );
        for html in [
            "<a href='javascript:alert(1)'>Join meeting</a>",
            "<a href='https://example.com/arbitrary-page'>Join meeting</a>",
            "<script>const text = \"<a href='https://meet.google.com/hidden'>Join</a>\";</script>",
            "<img src='https://meet.google.com/not-an-anchor'>",
        ] {
            assert_eq!(html_meeting_link(html), None, "{html}");
        }
    }

    #[tokio::test]
    async fn a_new_event_has_the_id_of_what_it_says() {
        let start_ms = ms("2027-01-05T17:00:00Z");
        for (zone, older) in [
            (None, None),
            (Some("America/Los_Angeles"), None),
            (Some("America/Regina"), None),
            (Some("Europe/Berlin"), None),
            (Some("America/Vancouver"), Some("Yukon Standard Time")),
        ] {
            let mut mock = test_server::MockGraph::start(vec![test_server::Response::json(
                serde_json::json!({ "id": "new" }),
            )])
            .await;
            let event = GraphEvent {
                subject: Some("Plan"),
                times: Some(GraphTimes {
                    start_ms,
                    end_ms: start_ms + 3_600_000,
                    all_day: false,
                }),
                time_zone: zone.map(str::to_owned),
                made: Some("made".into()),
                ..Default::default()
            };
            create_calendar_event(Owner::Account(1), &mock.token, None, &event)
                .await
                .unwrap();
            let mut sent = mock.finish().await.remove(0).body;
            let id = sent.as_object_mut().unwrap().remove("transactionId");
            if let Some(older) = older {
                sent["start"]["timeZone"] = older.into();
                sent["end"]["timeZone"] = older.into();
            }
            let expected = transaction_id(&["/me/events", "made", &sent.to_string()]);
            assert_eq!(id, Some(expected.into()), "{zone:?}");
        }
    }

    #[test]
    fn zoned_payloads_use_windows_ids_and_the_original_iana_wall_clock() {
        let copenhagen = ("Europe/Copenhagen", "Romance Standard Time");
        let pacific = ("Pacific Standard Time", "Pacific Standard Time");
        for ((zone, windows), start, expected) in [
            (copenhagen, "2026-01-05T09:00:00Z", "2026-01-05T10:00:00"),
            (copenhagen, "2026-07-06T08:00:00Z", "2026-07-06T10:00:00"),
            (pacific, "2026-01-05T18:00:00Z", "2026-01-05T10:00:00"),
            (pacific, "2026-07-06T17:00:00Z", "2026-07-06T10:00:00"),
        ] {
            let payload = event_payload(&GraphEvent {
                time_zone: Some(zone.into()),
                times: Some(GraphTimes {
                    start_ms: ms(start),
                    end_ms: ms(start) + 3_600_000,
                    all_day: false,
                }),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(payload["start"]["timeZone"], windows);
            assert_eq!(payload["end"]["timeZone"], windows);
            assert_eq!(payload["start"]["dateTime"], expected);
        }
        // A flight ends in another zone.
        let payload = event_payload(&GraphEvent {
            time_zone: Some("Europe/Copenhagen".into()),
            end_time_zone: Some("America/New_York".into()),
            times: Some(GraphTimes {
                start_ms: ms("2026-01-05T09:00:00Z"),
                end_ms: ms("2026-01-05T18:00:00Z"),
                all_day: false,
            }),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(payload["start"]["dateTime"], "2026-01-05T10:00:00");
        assert_eq!(payload["end"]["dateTime"], "2026-01-05T13:00:00");
        assert_eq!(payload["end"]["timeZone"], "Eastern Standard Time");
        let error = event_payload(&GraphEvent {
            time_zone: Some("Mars/Olympus".into()),
            times: Some(GraphTimes {
                start_ms: 0,
                end_ms: 3_600_000,
                all_day: false,
            }),
            ..Default::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("time zone"));
    }

    #[test]
    fn reads_the_reminder_outlook_gives() {
        let event = |reminder: serde_json::Value| {
            let mut v = serde_json::json!({
                "id": "AAMkAD1",
                "start": { "dateTime": "2026-08-01T09:00:00.0000000", "timeZone": "UTC" },
                "end": { "dateTime": "2026-08-01T10:00:00.0000000", "timeZone": "UTC" }
            });
            v.as_object_mut()
                .unwrap()
                .extend(reminder.as_object().unwrap().clone());
            parse_delta_event(&v).unwrap().reminder_minutes
        };
        assert_eq!(
            event(serde_json::json!({"isReminderOn": true, "reminderMinutesBeforeStart": 15})),
            Some(15)
        );
        assert_eq!(
            event(serde_json::json!({"isReminderOn": false, "reminderMinutesBeforeStart": 15})),
            None
        );
        assert_eq!(event(serde_json::json!({})), None);
    }

    #[test]
    fn parses_removed_delta_item() {
        let v = serde_json::json!({
            "id": "gone1",
            "@removed": { "reason": "deleted" }
        });
        let ev = parse_delta_event(&v).unwrap();
        assert!(ev.removed);
        assert_eq!(ev.id, "gone1");
    }

    #[test]
    fn throttling_names_its_wait() {
        let body = r#"{"error":{"code":"TooManyRequests","message":"Please retry again later."}}"#;
        match throttled(429, Some(std::time::Duration::from_secs(10)), body) {
            Some(CoreError::RateLimited {
                kind: crate::error::LimitKind::Requests,
                retry_after,
                ..
            }) => assert_eq!(retry_after, Some(std::time::Duration::from_secs(10))),
            other => panic!("{other:?}"),
        }
        assert!(throttled(509, None, body).is_some());
        assert!(throttled(503, Some(std::time::Duration::from_secs(5)), body).is_some());
        assert!(throttled(503, None, body).is_none());
        assert!(throttled(500, Some(std::time::Duration::from_secs(5)), body).is_none());
        assert!(throttled(200, None, "{}").is_none());
    }

    #[test]
    fn delta_url_uses_z_suffix() {
        let url = delta_url("CAL1", 1_785_574_800_000, 1_785_578_400_000).unwrap();
        assert_eq!(
            url,
            "https://graph.microsoft.com/v1.0/me/calendars/CAL1/calendarView/delta\
             ?startDateTime=2026-08-01T09%3A00%3A00Z&endDateTime=2026-08-01T10%3A00%3A00Z"
        );
    }

    #[test]
    fn bearer_auth_is_restricted_to_the_graph_v1_origin() {
        assert!(validated_graph_url("/me/events?$top=10").is_ok());
        assert!(
            validated_graph_url("https://graph.microsoft.com/v1.0/me/events?$skiptoken=x").is_ok()
        );
        for untrusted in [
            "https://example.test/v1.0/me/events",
            "http://graph.microsoft.com/v1.0/me/events",
            "https://user@graph.microsoft.com/v1.0/me/events",
            "https://graph.microsoft.com:444/v1.0/me/events",
            "https://graph.microsoft.com/beta/me/events",
            "//example.test/v1.0/me/events",
        ] {
            assert!(validated_graph_url(untrusted).is_err(), "{untrusted}");
        }
    }

    #[test]
    fn provider_ids_are_encoded_as_single_graph_path_segments() {
        let url = graph_resource_url(&["me", "calendars", "../calendar/with?#", "events"]).unwrap();
        assert_eq!(url.host_str(), Some("graph.microsoft.com"));
        assert!(url.path().starts_with("/v1.0/me/calendars/"));
        assert!(url.path().ends_with("/events"));
        assert!(!url.path().contains("/calendar/with"));
        assert!(url.query().is_none());
        assert!(url.fragment().is_none());
    }

    #[test]
    fn parses_time_without_fraction() {
        let v = serde_json::json!({ "dateTime": "2026-08-01T09:00:00", "timeZone": "UTC" });
        assert_eq!(parse_graph_time(Some(&v)), Some(1_785_574_800_000));
    }
}
