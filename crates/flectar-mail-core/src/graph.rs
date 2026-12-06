//! Minimal Microsoft Graph client: mint a Teams online meeting, write events
//! into the user's Outlook / Microsoft 365 calendar, and pull calendars +
//! events back (calendarView delta) for two-way sync - Microsoft has no
//! CalDAV endpoint, so Graph is the only calendar API for these accounts.
//!
//! Auth is a delegated (per-user) Graph access token obtained separately from
//! the mail token, see `oauth::tokens::TokenProvider::access_token_for_scope`.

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
}

/// When an event takes place, sent in UTC.
pub struct GraphTimes {
    pub start_ms: i64,
    pub end_ms: i64,
    pub all_day: bool,
}

/// Send a JSON request to Graph. `path_or_url` is either a v1.0 path
/// (`/me/events`) or an absolute URL (delta/next links come back absolute).
/// `prefer` is a `Prefer` header, such as [`BODY_AS_TEXT`]. `401`/`403` map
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
    // reqwest is built without the `json` feature here, so set the body/headers
    // by hand rather than `.json()`.
    let mut req = graph_http_client(owner)?
        .request(method, url)
        .bearer_auth(access_token);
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
    if !(200..300).contains(&status) {
        return Err(CoreError::Network(format!(
            "graph {m} request failed ({status}): {}",
            response_excerpt(&text)
        )));
    }
    serde_json::from_str(&text).map_err(|e| CoreError::Other(format!("graph response parse: {e}")))
}

/// A request that never got an answer. Unreachable is offline, as for the
/// other calendar servers, so calendar sync and its queued changes wait for
/// the network instead of failing.
fn send_error(error: reqwest::Error) -> CoreError {
    if error.is_connect() || error.is_timeout() {
        CoreError::Offline
    } else {
        CoreError::Network(format!("graph request failed: {error}"))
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
            serde_json::json!({ "contentType": "text", "content": text }),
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
        let at = |ms| -> Result<serde_json::Value> {
            Ok(serde_json::json!({
                "dateTime": graph_datetime(ms, times.all_day)?,
                "timeZone": "UTC",
            }))
        };
        payload.insert("isAllDay".into(), times.all_day.into());
        payload.insert("start".into(), at(times.start_ms)?);
        payload.insert("end".into(), at(times.end_ms)?);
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
    let created = post(owner, access_token, &path, &event_payload(ev)?).await?;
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
    request_json(
        owner,
        reqwest::Method::PATCH,
        access_token,
        url.as_str(),
        Some(&event_payload(ev)?),
    )
    .await
    .map(|_| ())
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
    const DAY_MS: i64 = 24 * 60 * 60_000;
    let mut url = graph_resource_url(&["me", "events", series_id, "instances"])?;
    url.query_pairs_mut()
        .append_pair("startDateTime", &utc_time(original.min(moved_to) - DAY_MS))
        .append_pair("endDateTime", &utc_time(original.max(moved_to) + DAY_MS))
        .append_pair("$select", "id,originalStart,start")
        .append_pair("$top", "100");
    let page = request_json(
        owner,
        reqwest::Method::GET,
        access_token,
        url.as_str(),
        None,
    )
    .await?;
    Ok(occurrence_in(&page, original, all_day))
}

/// A time as Graph takes it in a range: RFC 3339, in UTC.
fn utc_time(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|time| time.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// The occurrence in a page of `instances` whose original start is
/// `original`. Exchange gives an all-day occurrence's original start as the
/// start of its day where the event was made, up to 14 hours from the UTC
/// day an all-day RECURRENCE-ID names, so the nearest one counts, and on a
/// tie the one still on that day.
fn occurrence_in(page: &serde_json::Value, original: i64, all_day: bool) -> Option<String> {
    let tolerance = if all_day { 14 * 60 * 60_000 } else { 60_000 };
    let day = utc_time(original).get(..10).map(str::to_owned);
    page.get("value")?
        .as_array()?
        .iter()
        .filter_map(|event| {
            let start = event.get("originalStart")?.as_str()?;
            let start = chrono::DateTime::parse_from_rfc3339(start)
                .ok()?
                .timestamp_millis();
            let distance = (start - original).abs();
            let on_the_day = event
                .pointer("/start/dateTime")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|time| Some(time.get(..10).unwrap_or_default()) == day.as_deref());
            let id = event.get("id")?.as_str()?;
            (distance < tolerance).then(|| (distance, !on_the_day, id.to_owned()))
        })
        .min()
        .map(|(_, _, id)| id)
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
    pub etag: Option<String>,
    pub subject: Option<String>,
    /// The whole body as plain text (see [`body_text`]).
    pub body: Option<String>,
    pub body_preview: Option<String>,
    pub location: Option<String>,
    pub organizer_email: Option<String>,
    pub attendees: Vec<DeltaAttendee>,
    pub join_url: Option<String>,
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub all_day: bool,
    pub cancelled: bool,
    /// Minutes before the start that Outlook reminds of it, when it does
    /// (`isReminderOn`, `reminderMinutesBeforeStart`).
    pub reminder_minutes: Option<i64>,
}

/// One attendee of a delta event.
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
        Some(BODY_AS_TEXT),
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

fn parse_delta_event(v: &serde_json::Value) -> Option<DeltaEvent> {
    let id = v.get("id").and_then(|x| x.as_str())?.to_string();
    if v.get("@removed").is_some() {
        return Some(DeltaEvent {
            id,
            removed: true,
            ical_uid: None,
            event_type: None,
            series_master_id: None,
            etag: None,
            subject: None,
            body: None,
            body_preview: None,
            location: None,
            organizer_email: None,
            attendees: Vec::new(),
            join_url: None,
            start_ms: 0,
            end_ms: None,
            all_day: false,
            cancelled: false,
            reminder_minutes: None,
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
    Some(DeltaEvent {
        removed: false,
        ical_uid: s(&["iCalUId"]),
        event_type: s(&["type"]),
        series_master_id: s(&["seriesMasterId"]),
        etag: s(&["@odata.etag"]).or_else(|| s(&["changeKey"])),
        subject: s(&["subject"]),
        body: v.get("body").and_then(body_text),
        body_preview: s(&["bodyPreview"]),
        location: s(&["location", "displayName"]),
        organizer_email: s(&["organizer", "emailAddress", "address"]),
        attendees,
        join_url: s(&["onlineMeeting", "joinUrl"]).or_else(|| s(&["onlineMeetingUrl"])),
        start_ms: parse_graph_time(v.get("start")).unwrap_or(0),
        end_ms: parse_graph_time(v.get("end")),
        all_day,
        cancelled: v
            .get("isCancelled")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        reminder_minutes: v
            .get("isReminderOn")
            .and_then(|x| x.as_bool())
            .filter(|&on| on)
            .and_then(|_| v.get("reminderMinutesBeforeStart")?.as_i64())
            .filter(|&minutes| minutes >= 0),
        id,
    })
}

/// Asks Graph for event bodies as plain text, which Outlook makes of them
/// itself, instead of HTML.
const BODY_AS_TEXT: &str = r#"outlook.body-content-type="text""#;

/// An event's body (an `itemBody`) as plain text. It is HTML when Graph
/// didn't take [`BODY_AS_TEXT`], which it documents for reading single
/// events and lists, and that is read as text here.
fn body_text(body: &serde_json::Value) -> Option<String> {
    let content = body.get("content")?.as_str()?;
    let html = body
        .get("contentType")
        .and_then(|kind| kind.as_str())
        .is_some_and(|kind| kind.eq_ignore_ascii_case("html"));
    let text = if html {
        mail_parser::decoders::html::html_to_text(content)
    } else {
        content.replace("\r\n", "\n")
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Parse a Graph `{ dateTime, timeZone }` pair into epoch ms. Graph returns
/// UTC unless a Prefer header asks otherwise (we don't), so the local-style
/// string is interpreted as UTC.
fn parse_graph_time(v: Option<&serde_json::Value>) -> Option<i64> {
    let dt = v?.get("dateTime")?.as_str()?;
    let fmt = if dt.contains('.') {
        "%Y-%m-%dT%H:%M:%S%.f"
    } else {
        "%Y-%m-%dT%H:%M:%S"
    };
    let naive = chrono::NaiveDateTime::parse_from_str(dt, fmt).ok()?;
    Some(naive.and_utc().timestamp_millis())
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

    #[tokio::test]
    async fn an_unreachable_server_is_offline() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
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
        // All day, made twelve hours ahead of UTC: each day starts at noon
        // UTC the day before, as near the next day's date as its own.
        let days = serde_json::json!({ "value": [
            { "id": "day-1", "originalStart": "2026-11-15T12:00:00Z",
              "start": { "dateTime": "2026-11-16T00:00:00.0000000", "timeZone": "New Zealand Standard Time" } },
            { "id": "day-2", "originalStart": "2026-11-16T12:00:00Z",
              "start": { "dateTime": "2026-11-17T00:00:00.0000000", "timeZone": "New Zealand Standard Time" } }
        ]});
        assert_eq!(
            occurrence_in(&days, ms("2026-11-16T00:00:00Z"), true).as_deref(),
            Some("day-1")
        );
        assert_eq!(utc_time(ms("2026-11-23T09:00:00Z")), "2026-11-23T09:00:00Z");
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
