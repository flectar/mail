//! Google Calendar REST metadata discovery.
//!
//! CalDAV sync operates on one calendar collection URL at a time and does not
//! provide Google Calendar's account-level calendar list. Use Calendar API
//! `calendarList.list` to enumerate every calendar shown to the user, then
//! hand each calendar id to the existing CalDAV sync engine.

use std::collections::HashSet;

use crate::error::{CoreError, Result};
use crate::http_body;
use crate::net::proxy::{Owner, SharedClient};
use crate::{caldav, calendar_colors, carddav, db::repo, models::Calendar};

const CALENDAR_LIST_URL: &str = "https://www.googleapis.com/calendar/v3/users/me/calendarList";
const MAX_CALENDAR_LIST_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_CALENDAR_LIST_PAGES: usize = 100;
const MAX_CALENDARS: usize = 10_000;
const MAX_PAGE_TOKEN_BYTES: usize = 16 * 1024;

fn calendar_http_client(owner: Owner) -> Result<reqwest::Client> {
    static HTTP: SharedClient = SharedClient::new(|builder| {
        builder
            .user_agent("flectar-mail-google-calendar/0.1")
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
    });
    HTTP.get(owner)
        .map_err(|error| CoreError::Network(format!("Google Calendar HTTP client: {error}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleCalendar {
    pub id: String,
    pub name: Option<String>,
    pub color: Option<String>,
    pub primary: bool,
    pub read_only: bool,
    /// Someone else's: the user's role there isn't owner, which Google also
    /// gives those who manage a calendar, even if they may change its events.
    pub shared_in: bool,
    /// Mirrors whether Google Calendar currently displays this calendar.
    pub selected: bool,
}

/// List all calendars in the signed-in user's Google Calendar sidebar.
pub async fn list_calendars(owner: Owner, access_token: &str) -> Result<Vec<GoogleCalendar>> {
    let client = calendar_http_client(owner)?;
    let mut page_token: Option<String> = None;
    let mut calendars = Vec::new();
    let mut seen_page_tokens = std::collections::HashSet::new();
    let base_url = url::Url::parse(CALENDAR_LIST_URL).map_err(|error| {
        CoreError::Other(format!(
            "invalid built-in Google Calendar list URL: {error}"
        ))
    })?;
    #[cfg(test)]
    let base_url = match crate::graph::test_server::endpoint(access_token) {
        Some(origin) => url::Url::parse(&origin)
            .and_then(|origin| origin.join(base_url.path()))
            .expect("mock origin"),
        None => base_url,
    };

    for _ in 0..MAX_CALENDAR_LIST_PAGES {
        let mut url = base_url.clone();
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("maxResults", "250");
            query.append_pair("showDeleted", "false");
            query.append_pair("showHidden", "true");
            if let Some(token) = page_token.as_deref() {
                query.append_pair("pageToken", token);
            }
        }
        let response = client
            .get(url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        let body = http_body::text(
            response,
            MAX_CALENDAR_LIST_BODY_BYTES,
            "Google Calendar list response",
        )
        .await?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(CoreError::NeedsReauth);
        }
        if !status.is_success() {
            return Err(calendar_api_error(status.as_u16(), &body));
        }
        let (mut page, next) = parse_calendar_list(&body)?;
        if page.len() > MAX_CALENDARS.saturating_sub(calendars.len()) {
            return Err(CoreError::CalDav(format!(
                "Google Calendar returned more than {MAX_CALENDARS} calendars"
            )));
        }
        calendars.append(&mut page);
        match next {
            Some(token) if !token.is_empty() => {
                if token.len() > MAX_PAGE_TOKEN_BYTES {
                    return Err(CoreError::CalDav(
                        "Google Calendar returned an oversized page token".into(),
                    ));
                }
                if !seen_page_tokens.insert(token.clone()) {
                    return Err(CoreError::CalDav(
                        "Google Calendar repeated a page token".into(),
                    ));
                }
                page_token = Some(token);
            }
            _ => {
                page_token = None;
                break;
            }
        }
    }
    if page_token.is_some() {
        return Err(CoreError::CalDav(format!(
            "Google Calendar exceeded the {MAX_CALENDAR_LIST_PAGES}-page safety limit"
        )));
    }

    // Stable, human-friendly order: primary first, then the provider's names.
    calendars.sort_by(|left, right| {
        right
            .primary
            .cmp(&left.primary)
            .then_with(|| name_for_sort(left).cmp(&name_for_sort(right)))
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(calendars)
}

/// Reconcile the Google calendar list into `connection`'s collections. The
/// provider's selected state is used only for new rows; local visibility
/// always survives later refreshes. Calendars that left the list are
/// forgotten. One that another connection of the account already syncs,
/// such as a shared calendar added over CalDAV, stays with that connection.
pub fn reconcile_calendars(
    conn: &rusqlite::Connection,
    connection: &repo::caldav::ConnectionConfig,
    calendars: &[GoogleCalendar],
) -> Result<Vec<Calendar>> {
    let taken: HashSet<String> = repo::caldav::list_calendars(conn, Some(connection.account_id))?
        .into_iter()
        .filter(|calendar| calendar.connection_id != connection.id)
        .map(|calendar| caldav::collection_identity(&calendar.url))
        .collect();
    let mut listed = HashSet::new();
    let mut primary_id = None;
    for calendar in calendars {
        let url = caldav::google_calendar_url(&calendar.id)?;
        if taken.contains(&caldav::collection_identity(&url)) {
            continue;
        }
        let id = repo::caldav::upsert_calendar_with_initial_enabled(
            conn,
            connection,
            &url,
            calendar.name.as_deref(),
            calendar.color.as_deref(),
            calendar.read_only,
            calendar.selected,
        )?;
        repo::caldav::set_calendar_rights(
            conn,
            id,
            caldav::discovery::Rights {
                shared_in: Some(calendar.shared_in),
                ..Default::default()
            },
        )?;
        if calendar.primary {
            primary_id.get_or_insert(id);
        }
        listed.insert(url);
    }
    repo::caldav::retain_calendars(conn, connection.id, &listed)?;
    repo::caldav::ensure_default_calendar(conn, connection.account_id, primary_id)?;
    repo::caldav::connection_calendars(conn, connection.id)
}

const CALENDARS_URL: &str = "https://www.googleapis.com/calendar/v3/calendars";
const MAX_EVENT_BODY_BYTES: usize = 4 * 1024 * 1024;

/// The user's copy of a meeting in one of their Google calendars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingCopy {
    /// The Calendar API's id for it.
    pub event_id: String,
    /// The attendee entry Google marks as the calendar's owner (`self`).
    pub self_email: Option<String>,
}

/// `calendars/{calendar_id}/events[/{event_id}]`, each id one path segment:
/// calendar ids hold characters such as `#` and `@`.
fn events_url(calendar_id: &str, event_id: Option<&str>) -> Result<url::Url> {
    let mut url = url::Url::parse(CALENDARS_URL).map_err(|error| {
        CoreError::Other(format!("invalid built-in Google Calendar URL: {error}"))
    })?;
    {
        let mut path = url.path_segments_mut().map_err(|_| {
            CoreError::Other("built-in Google Calendar URL cannot hold path segments".into())
        })?;
        path.push(calendar_id).push("events");
        if let Some(event_id) = event_id {
            path.push(event_id);
        }
    }
    Ok(url)
}

/// Find the user's copy of the meeting with iCalendar UID `ical_uid` in the
/// Google calendar `calendar_id` (`events.list` with `iCalUID`). For a series
/// the copy is the series, not one of its changed occurrences.
pub async fn find_meeting(
    owner: Owner,
    access_token: &str,
    calendar_id: &str,
    ical_uid: &str,
) -> Result<Option<MeetingCopy>> {
    let mut url = events_url(calendar_id, None)?;
    url.query_pairs_mut()
        .append_pair("iCalUID", ical_uid)
        .append_pair("showDeleted", "false")
        .append_pair("maxResults", "50");
    let response = calendar_http_client(owner)?
        .get(url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let body = http_body::text(
        response,
        MAX_EVENT_BODY_BYTES,
        "Google Calendar events response",
    )
    .await?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(CoreError::NeedsReauth);
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(answer_error(status.as_u16(), &body));
    }
    parse_meeting_copy(&body)
}

fn parse_meeting_copy(body: &str) -> Result<Option<MeetingCopy>> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| CoreError::CalDav(format!("Google Calendar events response: {error}")))?;
    let Some(items) = value.get("items").and_then(serde_json::Value::as_array) else {
        return Ok(None);
    };
    let item = items
        .iter()
        .find(|item| item.get("recurringEventId").is_none())
        .or_else(|| items.first());
    let Some((item, event_id)) = item.and_then(|item| Some((item, item.get("id")?.as_str()?)))
    else {
        return Ok(None);
    };
    let self_email = item
        .get("attendees")
        .and_then(serde_json::Value::as_array)
        .and_then(|attendees| {
            attendees.iter().find(|attendee| {
                attendee.get("self").and_then(serde_json::Value::as_bool) == Some(true)
            })
        })
        .and_then(|attendee| attendee.get("email")?.as_str())
        .map(str::to_owned);
    Ok(Some(MeetingCopy {
        event_id: event_id.to_owned(),
        self_email,
    }))
}

/// The user's copy of one occurrence of the recurring meeting `series`: the
/// instance whose original start is `original`, its RECURRENCE-ID
/// (`events.instances` with `originalStart`).
pub async fn find_occurrence(
    owner: Owner,
    access_token: &str,
    calendar_id: &str,
    series: &MeetingCopy,
    original: i64,
    all_day: bool,
) -> Result<Option<MeetingCopy>> {
    let mut url = events_url(calendar_id, Some(&series.event_id))?;
    url.path_segments_mut()
        .map_err(|_| {
            CoreError::Other("built-in Google Calendar URL cannot hold path segments".into())
        })?
        .push("instances");
    url.query_pairs_mut()
        .append_pair("originalStart", &original_start(original, all_day))
        .append_pair("showDeleted", "false")
        .append_pair("maxResults", "10");
    let response = calendar_http_client(owner)?
        .get(url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let body = http_body::text(
        response,
        MAX_EVENT_BODY_BYTES,
        "Google Calendar instances response",
    )
    .await?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(CoreError::NeedsReauth);
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(answer_error(status.as_u16(), &body));
    }
    parse_occurrence(&body, series, original, all_day)
}

/// An occurrence's original start as `events.instances` takes it: a date for
/// an all-day event, else RFC 3339.
fn original_start(original: i64, all_day: bool) -> String {
    let time = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(original);
    let format = if all_day {
        "%Y-%m-%d"
    } else {
        "%Y-%m-%dT%H:%M:%SZ"
    };
    time.map(|time| time.format(format).to_string())
        .unwrap_or_default()
}

fn parse_occurrence(
    body: &str,
    series: &MeetingCopy,
    original: i64,
    all_day: bool,
) -> Result<Option<MeetingCopy>> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|error| {
        CoreError::CalDav(format!("Google Calendar instances response: {error}"))
    })?;
    let Some(items) = value.get("items").and_then(serde_json::Value::as_array) else {
        return Ok(None);
    };
    let starts_at = |item: &serde_json::Value| -> Option<i64> {
        let start = item.get("originalStartTime")?;
        if let Some(time) = start.get("dateTime").and_then(serde_json::Value::as_str) {
            return Some(
                chrono::DateTime::parse_from_rfc3339(time)
                    .ok()?
                    .timestamp_millis(),
            );
        }
        let date = start.get("date")?.as_str()?;
        let date = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
        Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
    };
    let tolerance = if all_day { 1 } else { 60_000 };
    let Some(item) = items
        .iter()
        .find(|item| starts_at(item).is_some_and(|start| (start - original).abs() < tolerance))
    else {
        return Ok(None);
    };
    let Some(event_id) = item.get("id").and_then(serde_json::Value::as_str) else {
        return Ok(None);
    };
    let self_email = item
        .get("attendees")
        .and_then(serde_json::Value::as_array)
        .and_then(|attendees| {
            attendees.iter().find(|attendee| {
                attendee.get("self").and_then(serde_json::Value::as_bool) == Some(true)
            })
        })
        .and_then(|attendee| attendee.get("email")?.as_str())
        .map(str::to_owned)
        .or_else(|| series.self_email.clone());
    Ok(Some(MeetingCopy {
        event_id: event_id.to_owned(),
        self_email,
    }))
}

/// The `events.patch` body that answers a meeting: the user's own attendee
/// entry alone, with `attendeesOmitted` so the other attendees stay as they
/// are.
fn answer_patch(email: &str, partstat: &str, comment: Option<&str>) -> Result<serde_json::Value> {
    let response = match partstat {
        "ACCEPTED" => "accepted",
        "TENTATIVE" => "tentative",
        "DECLINED" => "declined",
        other => return Err(CoreError::Other(format!("no meeting answer is {other}"))),
    };
    let mut attendee = serde_json::json!({ "email": email, "responseStatus": response });
    if let Some(comment) = comment.map(str::trim).filter(|comment| !comment.is_empty()) {
        attendee["comment"] = comment.into();
    }
    Ok(serde_json::json!({ "attendeesOmitted": true, "attendees": [attendee] }))
}

/// Answer a meeting on the user's copy of it (`events.patch`). With
/// `notify` Google sends the change on (`sendUpdates=all`), which is how the
/// organizer hears of it.
#[allow(clippy::too_many_arguments)]
pub async fn answer_meeting(
    owner: Owner,
    access_token: &str,
    calendar_id: &str,
    copy: &MeetingCopy,
    attendee: &str,
    partstat: &str,
    comment: Option<&str>,
    notify: bool,
) -> Result<()> {
    let email = copy.self_email.as_deref().unwrap_or(attendee);
    let body = answer_patch(email, partstat, comment)?;
    let mut url = events_url(calendar_id, Some(&copy.event_id))?;
    url.query_pairs_mut()
        .append_pair("sendUpdates", if notify { "all" } else { "none" });
    let response = calendar_http_client(owner)?
        .patch(url)
        .bearer_auth(access_token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let text = http_body::text(
        response,
        MAX_EVENT_BODY_BYTES,
        "Google Calendar answer response",
    )
    .await?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(CoreError::NeedsReauth);
    }
    if !status.is_success() {
        return Err(answer_error(status.as_u16(), &text));
    }
    Ok(())
}

/// The reminders of an event as the Calendar API sets them: its own, as
/// pop-ups `minutes` before it starts, or none, rather than the calendar's
/// defaults.
fn reminders_patch(minutes: &[i64]) -> serde_json::Value {
    let overrides: Vec<serde_json::Value> = minutes
        .iter()
        .map(|minutes| serde_json::json!({ "method": "popup", "minutes": minutes }))
        .collect();
    serde_json::json!({ "reminders": { "useDefault": false, "overrides": overrides } })
}

/// Set the user's reminders for their copy of an event (`events.patch`).
/// Reminders are the user's own, even on a meeting someone else organizes,
/// and changing them tells nobody (`sendUpdates=none`).
pub async fn set_reminders(
    owner: Owner,
    access_token: &str,
    calendar_id: &str,
    copy: &MeetingCopy,
    minutes: &[i64],
) -> Result<()> {
    let mut url = events_url(calendar_id, Some(&copy.event_id))?;
    url.query_pairs_mut().append_pair("sendUpdates", "none");
    let response = calendar_http_client(owner)?
        .patch(url)
        .bearer_auth(access_token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(reminders_patch(minutes).to_string())
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let text = http_body::text(
        response,
        MAX_EVENT_BODY_BYTES,
        "Google Calendar reminders response",
    )
    .await?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(CoreError::NeedsReauth);
    }
    if !status.is_success() {
        return Err(CoreError::CalDav(format!(
            "Google Calendar couldn't change the reminders (HTTP {}).{}",
            status.as_u16(),
            response_excerpt(&text)
        )));
    }
    Ok(())
}

/// Give a calendar of the user's list the color `color` (`calendarList.patch`
/// with `colorId`). Colors are the user's own, also for a calendar they may
/// only read. Whether Google has it then.
pub async fn set_color(
    owner: Owner,
    access_token: &str,
    calendar_id: &str,
    color: &str,
) -> Result<bool> {
    let Some(color_id) = calendar_colors::google_id(color) else {
        return Ok(false);
    };
    let mut url = url::Url::parse(CALENDAR_LIST_URL).map_err(|error| {
        CoreError::Other(format!("invalid built-in Google Calendar URL: {error}"))
    })?;
    url.path_segments_mut()
        .map_err(|_| {
            CoreError::Other("built-in Google Calendar URL cannot hold path segments".into())
        })?
        .push(calendar_id);
    let response = calendar_http_client(owner)?
        .patch(url)
        .bearer_auth(access_token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "colorId": color_id.to_string() }).to_string())
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status().as_u16();
    let text = http_body::text(
        response,
        MAX_EVENT_BODY_BYTES,
        "Google Calendar color response",
    )
    .await?;
    has_color(status, &text, color)
}

/// Whether Google's answer to a change of a calendar's color, which is the
/// calendar as it is then, has `color`. It doesn't when Google refused the
/// change. A limit or a fault, which may pass, is an error.
fn has_color(status: u16, body: &str, color: &str) -> Result<bool> {
    let limited = status == 429 || carddav::google::over_calendar_limit(body);
    if status == 401 {
        return Err(CoreError::NeedsReauth);
    }
    if limited || status >= 500 {
        return Err(CoreError::CalDav(format!(
            "Google Calendar couldn't change the color (HTTP {status}).{}",
            response_excerpt(body)
        )));
    }
    // A 404 too, unlike a CalDAV server's: the next list drops a calendar that
    // is gone at Google, and its color with it.
    if !(200..300).contains(&status) {
        tracing::warn!(status, "Google Calendar refused the color of a calendar");
        return Ok(false);
    }
    let answer: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| CoreError::CalDav(format!("Google Calendar color parse: {error}")))?;
    let calendar = parse_calendar(&answer);
    Ok(calendar.and_then(|calendar| calendar.color).as_deref() == Some(color))
}

fn answer_error(status: u16, body: &str) -> CoreError {
    CoreError::CalDav(format!(
        "Google Calendar couldn't answer the meeting (HTTP {status}).{}",
        response_excerpt(body)
    ))
}

fn name_for_sort(calendar: &GoogleCalendar) -> String {
    calendar
        .name
        .as_deref()
        .unwrap_or(&calendar.id)
        .to_lowercase()
}

/// The address stays out of the error: it holds the calendar's id, which is
/// often an email address, and sync tokens.
fn network_error(error: reqwest::Error) -> CoreError {
    if error.is_connect() || error.is_timeout() {
        CoreError::Offline
    } else {
        CoreError::Network(format!(
            "Google Calendar request failed: {}",
            error.without_url()
        ))
    }
}

const LIST_REFUSED: &str = "Google Calendar API rejected calendar discovery (HTTP 403).";

/// Whether `error` of [`list_calendars`] says that Google refuses the list,
/// which someone has to change in the Google project or the sign-in.
pub(crate) fn refuses_list(error: &CoreError) -> bool {
    matches!(error, CoreError::CalDav(said) if said.starts_with(LIST_REFUSED))
}

fn calendar_api_error(status: u16, body: &str) -> CoreError {
    let detail = response_excerpt(body);
    // Google says with either that these were too many requests.
    let limited = status == 429 || (status == 403 && carddav::google::over_calendar_limit(body));
    match status {
        _ if limited => CoreError::CalDav(format!(
            "Google Calendar is temporarily rate-limiting calendar discovery (HTTP {status}). Retry shortly.{detail}"
        )),
        403 => CoreError::CalDav(format!(
            "{LIST_REFUSED} Enable calendar-json.googleapis.com and confirm the Calendar OAuth scope.{detail}"
        )),
        500..=599 => CoreError::CalDav(format!(
            "Google Calendar is temporarily unavailable (HTTP {status}).{detail}"
        )),
        _ => CoreError::CalDav(format!(
            "Google Calendar list failed (HTTP {status}).{detail}"
        )),
    }
}

fn response_excerpt(body: &str) -> String {
    let excerpt = http_body::single_line_excerpt(body, 240);
    if excerpt.is_empty() {
        return String::new();
    }
    format!(" Google response: {excerpt}")
}

fn parse_calendar_list(body: &str) -> Result<(Vec<GoogleCalendar>, Option<String>)> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| CoreError::CalDav(format!("Google Calendar list parse: {error}")))?;
    let calendars = value
        .get("items")
        .and_then(|items| items.as_array())
        .into_iter()
        .flatten()
        .filter_map(parse_calendar)
        .collect();
    let next = value
        .get("nextPageToken")
        .and_then(|token| token.as_str())
        .map(str::to_owned);
    Ok((calendars, next))
}

fn parse_calendar(value: &serde_json::Value) -> Option<GoogleCalendar> {
    if value.get("deleted").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let id = value.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let primary = value
        .get("primary")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let selected = value
        .get("selected")
        .and_then(|v| v.as_bool())
        .unwrap_or(primary)
        && !value
            .get("hidden")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let access_role = value
        .get("accessRole")
        .and_then(|v| v.as_str())
        .unwrap_or("reader");
    Some(GoogleCalendar {
        id: id.to_owned(),
        name: value
            .get("summaryOverride")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("summary").and_then(|v| v.as_str()))
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned),
        color: value
            .get("backgroundColor")
            .and_then(|v| v.as_str())
            .filter(|color| color.starts_with('#'))
            .map(|color| calendar_colors::google_drawn(color).to_owned()),
        primary,
        read_only: !matches!(access_role, "owner" | "writer"),
        shared_in: !primary && access_role != "owner",
        selected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_request_keeps_its_address_out_of_the_error() {
        let request = "calendar/v3/calendars/me@example.com/events?syncToken=hidden";
        let error = network_error(crate::net::unanswered_request(request).await).to_string();
        assert_eq!(
            error,
            "network error: Google Calendar request failed: error sending request"
        );
    }

    #[test]
    fn one_occurrence_is_the_instance_with_its_original_start() {
        let ms = |time: &str| {
            chrono::DateTime::parse_from_rfc3339(time)
                .unwrap()
                .timestamp_millis()
        };
        let series = MeetingCopy {
            event_id: "abc".into(),
            self_email: Some("me@example.com".into()),
        };
        let listed = r#"{"items": [
            {"id": "abc_20261123T090000Z",
             "originalStartTime": {"dateTime": "2026-11-23T10:00:00+01:00", "timeZone": "Europe/Madrid"},
             "attendees": [{"email": "Me@Example.com", "self": true}]}
        ]}"#;
        assert_eq!(
            parse_occurrence(listed, &series, ms("2026-11-23T09:00:00Z"), false).unwrap(),
            Some(MeetingCopy {
                event_id: "abc_20261123T090000Z".into(),
                self_email: Some("Me@Example.com".into()),
            })
        );
        assert_eq!(
            parse_occurrence(listed, &series, ms("2026-11-30T09:00:00Z"), false).unwrap(),
            None
        );
        let days =
            r#"{"items": [{"id": "abc_20261117", "originalStartTime": {"date": "2026-11-17"}}]}"#;
        assert_eq!(
            parse_occurrence(days, &series, ms("2026-11-17T00:00:00Z"), true).unwrap(),
            Some(MeetingCopy {
                event_id: "abc_20261117".into(),
                self_email: Some("me@example.com".into()),
            })
        );
        assert_eq!(
            original_start(ms("2026-11-23T09:00:00Z"), false),
            "2026-11-23T09:00:00Z"
        );
        assert_eq!(
            original_start(ms("2026-11-17T00:00:00Z"), true),
            "2026-11-17"
        );
    }

    #[test]
    fn a_meeting_is_answered_on_the_users_own_copy() {
        assert_eq!(
            events_url("team#holidays@group.v.calendar.google.com", Some("abc_1"))
                .unwrap()
                .as_str(),
            "https://www.googleapis.com/calendar/v3/calendars/team%23holidays@group.v.calendar.google.com/events/abc_1"
        );
        // The series, not its changed occurrence, and the owner's entry.
        let listed = r#"{"items": [
            {"id": "abc_20261116", "recurringEventId": "abc",
             "attendees": [{"email": "me@example.com", "self": true}]},
            {"id": "abc", "attendees": [
                {"email": "alice@example.com", "organizer": true},
                {"email": "Me@Example.com", "self": true, "responseStatus": "needsAction"}]}
        ]}"#;
        assert_eq!(
            parse_meeting_copy(listed).unwrap(),
            Some(MeetingCopy {
                event_id: "abc".into(),
                self_email: Some("Me@Example.com".into()),
            })
        );
        assert_eq!(parse_meeting_copy(r#"{"items": []}"#).unwrap(), None);
        assert_eq!(
            answer_patch("Me@Example.com", "TENTATIVE", Some(" Maybe late ")).unwrap(),
            serde_json::json!({
                "attendeesOmitted": true,
                "attendees": [{
                    "email": "Me@Example.com",
                    "responseStatus": "tentative",
                    "comment": "Maybe late"
                }]
            })
        );
        assert!(answer_patch("me@example.com", "NEEDS-ACTION", None).is_err());
    }

    #[test]
    fn chosen_reminders_replace_the_calendars_defaults() {
        assert_eq!(
            reminders_patch(&[10, 1440]),
            serde_json::json!({"reminders": {"useDefault": false, "overrides": [
                {"method": "popup", "minutes": 10},
                {"method": "popup", "minutes": 1440}
            ]}})
        );
        // No reminders is none, not the calendar's.
        assert_eq!(
            reminders_patch(&[]),
            serde_json::json!({"reminders": {"useDefault": false, "overrides": []}})
        );
    }

    #[test]
    fn parses_primary_birthdays_and_hidden_calendars() {
        let body = r##"{
          "nextPageToken": "page-2",
          "items": [
            {"id":"me@example.com","summary":"Me","backgroundColor":"#4285f4","primary":true,"selected":true,"accessRole":"owner"},
            {"id":"#contacts@group.v.calendar.google.com","summary":"Birthdays","backgroundColor":"#33b679","selected":true,"accessRole":"reader"},
            {"id":"hidden@example.com","summaryOverride":"Private alias","selected":true,"hidden":true,"accessRole":"writer"},
            {"id":"gone@example.com","deleted":true}
          ]
        }"##;
        let (items, next) = parse_calendar_list(body).unwrap();
        assert_eq!(next.as_deref(), Some("page-2"));
        assert_eq!(items.len(), 3);
        assert!(items[0].primary);
        assert!(!items[0].read_only);
        assert_eq!(items[1].name.as_deref(), Some("Birthdays"));
        assert!(items[1].read_only);
        assert!(items[1].selected);
        assert_eq!(items[2].name.as_deref(), Some("Private alias"));
        assert!(!items[2].selected);
    }

    #[test]
    fn primary_defaults_to_selected_when_google_omits_the_flag() {
        let (items, _) = parse_calendar_list(r#"{"items":[{"id":"me","primary":true}]}"#).unwrap();
        assert!(items[0].selected);
    }

    #[test]
    fn reconciliation_uses_primary_as_default_and_encodes_special_ids() {
        let conn = crate::db::testutil::calendar_conn();
        let google = repo::caldav::tests::add_connection(
            &conn,
            1,
            crate::models::CalendarConnectionKind::Google,
        );
        let calendars = vec![
            GoogleCalendar {
                id: "#contacts@group.v.calendar.google.com".into(),
                name: Some("Birthdays".into()),
                color: Some("#f6bf26".into()),
                primary: false,
                read_only: true,
                shared_in: true,
                selected: true,
            },
            GoogleCalendar {
                id: "me@example.com".into(),
                name: Some("Me".into()),
                color: Some("#4285f4".into()),
                primary: true,
                read_only: false,
                shared_in: false,
                selected: true,
            },
        ];
        let stored = reconcile_calendars(&conn, &google, &calendars).unwrap();
        assert_eq!(stored.len(), 2);
        let primary = stored.iter().find(|calendar| calendar.is_default).unwrap();
        assert_eq!(primary.display_name.as_deref(), Some("Me"));
        let birthdays = stored
            .iter()
            .find(|calendar| calendar.display_name.as_deref() == Some("Birthdays"))
            .unwrap();
        assert!(birthdays.read_only);
        assert!(
            birthdays
                .url
                .contains("%23contacts@group.v.calendar.google.com")
        );

        // A calendar that left the list is forgotten.
        let stored = reconcile_calendars(&conn, &google, &calendars[1..]).unwrap();
        assert_eq!(stored.len(), 1);
        assert!(stored[0].is_default);
    }

    #[test]
    fn a_shared_calendar_already_added_over_caldav_stays_there() {
        let conn = crate::db::testutil::calendar_conn();
        let shared = repo::caldav::tests::add_connection(
            &conn,
            1,
            crate::models::CalendarConnectionKind::Generic,
        );
        let legacy = "https://www.google.com/calendar/dav/shared@example.com/events/";
        let shared_calendar =
            repo::caldav::upsert_calendar(&conn, &shared, legacy, Some("Shared"), None, false)
                .unwrap();
        let google = repo::caldav::tests::add_connection(
            &conn,
            1,
            crate::models::CalendarConnectionKind::Google,
        );
        let listed = [
            GoogleCalendar {
                id: "me@example.com".into(),
                name: Some("Me".into()),
                color: None,
                primary: true,
                read_only: false,
                shared_in: false,
                selected: true,
            },
            GoogleCalendar {
                id: "shared@example.com".into(),
                name: Some("Shared".into()),
                color: None,
                primary: false,
                read_only: false,
                shared_in: false,
                selected: true,
            },
        ];
        let stored = reconcile_calendars(&conn, &google, &listed).unwrap();
        assert_eq!(
            stored
                .iter()
                .map(|calendar| calendar.display_name.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("Me")]
        );
        let kept = repo::caldav::get_calendar(&conn, shared_calendar)
            .unwrap()
            .unwrap();
        assert_eq!(kept.connection_id, shared.id);
    }

    /// A calendar stored before the app kept whose it is learns that from the
    /// next list, and follows when the user's role changes.
    #[test]
    fn a_calendar_is_the_users_own_only_as_its_owner() {
        let conn = crate::db::testutil::calendar_conn();
        let connection = repo::caldav::tests::add_connection(
            &conn,
            1,
            crate::models::CalendarConnectionKind::Google,
        );
        let listed = |role: Option<&str>| {
            let mut calendar = serde_json::json!({"id": "team@example.com"});
            if let Some(role) = role {
                calendar["accessRole"] = role.into();
            }
            let calendar = parse_calendar(&calendar).unwrap();
            let stored = reconcile_calendars(&conn, &connection, &[calendar]).unwrap();
            (stored[0].shared_in, stored[0].read_only)
        };
        assert_eq!(listed(Some("owner")), (false, false));
        assert_eq!(listed(Some("writer")), (true, false));
        assert_eq!(listed(Some("owner")), (false, false));
        assert_eq!(listed(Some("reader")), (true, true));
        assert_eq!(listed(Some("freeBusyReader")), (true, true));
        assert_eq!(listed(None), (true, true));
        // The primary calendar is the user's own, whatever the list says.
        let primary = serde_json::json!({"id": "me@example.com", "primary": true});
        assert!(!parse_calendar(&primary).unwrap().shared_in);
    }

    /// Google's pages draw other colors than its API says, and a calendar
    /// here looks as it does there. A change there comes here, unless this
    /// device alone has the calendar's color.
    #[test]
    fn a_calendar_has_the_color_google_draws() {
        let conn = crate::db::testutil::calendar_conn();
        let connection = repo::caldav::tests::add_connection(
            &conn,
            1,
            crate::models::CalendarConnectionKind::Google,
        );
        let listed = |color: &str| {
            let calendar = parse_calendar(&serde_json::json!({
                "id": "me@example.com", "primary": true, "backgroundColor": color,
            }));
            let stored = reconcile_calendars(&conn, &connection, &[calendar.unwrap()]).unwrap();
            (stored[0].id, stored[0].color.clone().unwrap())
        };
        let (id, color) = listed("#9fc6e7");
        assert_eq!(color, "#4285f4");
        assert_eq!(listed("#F83A22").1, "#d50000");
        // One the user mixed at Google.
        assert_eq!(listed("#123456").1, "#123456");
        repo::caldav::set_calendar_color(&conn, id, "#0b8043", true).unwrap();
        assert_eq!(listed("#f83a22").1, "#0b8043");
    }

    #[test]
    fn a_limit_is_no_refusal_of_the_list() {
        let because =
            |reason: &str| format!(r#"{{"error": {{"errors": [{{"reason": "{reason}"}}]}}}}"#);
        for (status, body, refused) in [
            (403, because("accessNotConfigured"), true),
            (403, String::new(), true),
            (403, because("rateLimitExceeded"), false),
            (403, because("userRateLimitExceeded"), false),
            (429, String::new(), false),
            (500, String::new(), false),
        ] {
            let error = calendar_api_error(status, &body);
            assert_eq!(refuses_list(&error), refused, "{error}");
            let said = error.to_string();
            assert!(said.contains(&format!("(HTTP {status})")), "{said}");
            let limited = !refused && status != 500;
            assert_eq!(said.contains("Retry shortly."), limited, "{said}");
        }
    }

    #[test]
    fn google_says_whether_it_keeps_a_color() {
        let saved = r##"{"id": "me@example.com", "colorId": "3", "backgroundColor": "#f83a22"}"##;
        assert!(has_color(200, saved, "#d50000").unwrap());
        assert!(!has_color(200, saved, "#4285f4").unwrap());
        let refused = |reason: &str| {
            format!(r#"{{"error": {{"code": 403, "errors": [{{"reason": "{reason}"}}]}}}}"#)
        };
        assert!(!has_color(403, &refused("forbidden"), "#d50000").unwrap());
        assert!(!has_color(404, "", "#d50000").unwrap());
        // These may pass, so the user is told to try again.
        for reason in [
            "rateLimitExceeded",
            "userRateLimitExceeded",
            "quotaExceeded",
            "RATE_LIMIT_EXCEEDED",
        ] {
            assert!(has_color(403, &refused(reason), "#d50000").is_err());
        }
        assert!(has_color(429, "", "#d50000").is_err());
        assert!(has_color(503, "", "#d50000").is_err());
        assert!(matches!(
            has_color(401, "", "#d50000"),
            Err(CoreError::NeedsReauth)
        ));
    }
}
