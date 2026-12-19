//! The reminders of an event as JMAP for Calendars keeps them for each
//! user (draft-ietf-jmap-calendars section 6): what tells a server that a
//! reminder of an event was dismissed or snoozed here, for the user's
//! other devices.

use serde_json::{Map, Value, json};

use super::time::{self, Clock, Duration};
use super::uuid5;
use crate::jsconvert::patch;

const ALERTS: &str = "alerts";
const OVERRIDES: &str = "recurrenceOverrides";

/// Two recurrence ids name the same occurrence when they are this close,
/// in milliseconds, as the app's own reminders tell them apart.
const SAME_OCCURRENCE_MS: i64 = 60_000;

/// A reminder of an event dismissed or snoozed here (see
/// [`acknowledgement`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Acknowledgement {
    /// The occurrence, by the instant the series starts it at (its
    /// recurrence id), in milliseconds; none for an event that doesn't
    /// repeat.
    pub occurrence: Option<i64>,
    /// When the user dismissed or snoozed it, in milliseconds.
    pub at: i64,
    /// When a snooze brings it back, in milliseconds.
    pub until: Option<i64>,
}

/// The PatchObject that tells the server's event `server` that a reminder
/// of it was dismissed or snoozed here, as section 6 of the draft says:
/// - The alerts of the occurrence's override, when it has alerts of its
///   own, and those of the event otherwise, are dismissed then: each one
///   that shows a reminder is acknowledged at that time, unless it was
///   later (section 6.2). No occurrence gets an override for it.
/// - `in_effect` are the event's alerts as they remind: its calendars'
///   default alerts when it takes those (section 6.1). A default alert
///   dismissed goes into the event's own alerts, which keep when it was.
/// - The alerts that snoozed another go (section 6.3).
/// - A snooze brings the reminder back by an alert at that time, which
///   snoozes the alert that went off last by then (section 6.3), as
///   RFC 9074 section 7 writes it in iCalendar.
///
/// None when that changes nothing, or when a reminder of it was dismissed
/// later, as on another device: that covers this one, and stands.
pub fn acknowledgement(
    server: &Map<String, Value>,
    in_effect: &Map<String, Value>,
    ack: &Acknowledgement,
) -> Option<Map<String, Value>> {
    let clock = clock_of(server);
    let key = ack
        .occurrence
        .and_then(|occurrence| override_key(server, occurrence, clock.as_ref()));
    let span = span(server, key.as_deref(), ack.occurrence, clock.as_ref());
    let mut changed = server.clone();
    match key.filter(|key| overrides_alerts(server, key)) {
        Some(key) => {
            let Some(Value::Object(occurrence)) = changed
                .get_mut(OVERRIDES)
                .and_then(|overrides| overrides.get_mut(&key))
            else {
                return None;
            };
            let mut alerts = overridden(in_effect, occurrence);
            acknowledge(&mut alerts, ack, span)?;
            occurrence.retain(|pointer, _| !of_alerts(pointer));
            occurrence.insert(ALERTS.into(), Value::Object(alerts));
        }
        None => {
            let mut alerts = in_effect.clone();
            let touched = acknowledge(&mut alerts, ack, span)?;
            let own = if takes_defaults(server) {
                let mut own = match server.get(ALERTS) {
                    Some(Value::Object(own)) => own.clone(),
                    _ => Map::new(),
                };
                for id in touched {
                    match alerts.remove(&id) {
                        Some(alert) => own.insert(id, alert),
                        None => own.remove(&id),
                    };
                }
                own
            } else {
                alerts
            };
            if own.is_empty() {
                changed.remove(ALERTS);
            } else {
                changed.insert(ALERTS.into(), Value::Object(own));
            }
        }
    }
    let patch = super::changes::upload_patch(server, &changed);
    (!patch.is_empty()).then_some(patch)
}

/// Whether an event takes the default alerts of its calendars (draft
/// section 6.1) rather than its own.
pub fn takes_defaults(event: &Map<String, Value>) -> bool {
    event.get("useDefaultAlerts").and_then(Value::as_bool) == Some(true)
}

/// Adds to `patch`, a change of the server's event `server` that takes
/// alerts out of it, each occurrence changed apart that the patch leaves
/// alone, as the server has it: Cyrus (3.13) keeps those alerts in such an
/// occurrence otherwise, and refuses the change (invalidProperties). They
/// go as they were, less what they said of the alerts that go, so they mean
/// the same to any server. A cancelled occurrence has no alerts to keep.
pub fn occurrences_along(server: &Map<String, Value>, patch: &mut Map<String, Value>) {
    let gone = taken_out(server, patch);
    if gone.is_empty() {
        return;
    }
    let Some(Value::Object(overrides)) = server.get(OVERRIDES) else {
        return;
    };
    for (key, occurrence) in overrides {
        let Value::Object(occurrence) = occurrence else {
            continue;
        };
        let cancelled = occurrence.get("excluded") == Some(&Value::Bool(true));
        let changed = patch.keys().any(|pointer| {
            let tokens = patch::tokens(pointer);
            tokens.first().is_some_and(|first| first == OVERRIDES)
                && tokens.get(1).is_none_or(|changed| changed == key)
        });
        if cancelled || changed {
            continue;
        }
        let mut same = occurrence.clone();
        same.retain(|pointer, _| {
            let tokens = patch::tokens(pointer);
            !(tokens.first().is_some_and(|first| first == ALERTS)
                && tokens.get(1).is_some_and(|id| gone.contains(id)))
        });
        patch.insert(
            patch::pointer(&[OVERRIDES, key.as_str()]),
            Value::Object(same),
        );
    }
}

/// The ids of the alerts of the server's event `server` that `patch` takes
/// out of it.
fn taken_out(server: &Map<String, Value>, patch: &Map<String, Value>) -> Vec<String> {
    let Some(Value::Object(alerts)) = server.get(ALERTS) else {
        return Vec::new();
    };
    alerts
        .keys()
        .filter(|id| {
            patch
                .iter()
                .any(|(pointer, value)| match patch::tokens(pointer).as_slice() {
                    [first] => first == ALERTS && value.get(id.as_str()).is_none(),
                    [first, alert] => first == ALERTS && alert == *id && value.is_null(),
                    _ => false,
                })
        })
        .cloned()
        .collect()
}

/// Dismisses the alerts that remind at `ack.at`, takes out those that
/// snoozed one, and adds a snooze until `ack.until` (see
/// [`acknowledgement`]). The ids of the alerts that changed, came or
/// went; none when nothing reminds, or a reminder was dismissed later.
fn acknowledge(
    alerts: &mut Map<String, Value>,
    ack: &Acknowledgement,
    span: Option<(i64, i64)>,
) -> Option<Vec<String>> {
    let snoozes: Vec<String> = alerts
        .iter()
        .filter(|(_, alert)| snoozes_one(alert))
        .map(|(id, _)| id.clone())
        .collect();
    let reminding: Vec<String> = alerts
        .iter()
        .filter(|(_, alert)| reminds(alert) && !snoozes_one(alert))
        .map(|(id, _)| id.clone())
        .collect();
    let newest = reminding
        .iter()
        .filter_map(|id| acknowledged(&alerts[id]))
        .max();
    if reminding.is_empty() || newest.is_some_and(|newest| newest > ack.at) {
        return None;
    }
    let at = utc_text(ack.at)?;
    let mut touched = Vec::new();
    for id in &reminding {
        if acknowledged(&alerts[id]).is_some_and(|before| before >= ack.at) {
            continue;
        }
        if let Some(Value::Object(alert)) = alerts.get_mut(id) {
            alert.insert("acknowledged".into(), at.clone().into());
            touched.push(id.clone());
        }
    }
    let mut gone = snoozes;
    if let Some(until) = ack.until {
        let fired = fired(alerts, &reminding, ack.at, span)?;
        let when = utc_text(until)?;
        let same = gone.iter().position(|id| {
            let alert = &alerts[id];
            alert["trigger"]["when"].as_str().and_then(utc_ms) == Some(until)
                && related_snooze(alert).is_some_and(|related| related == fired)
        });
        match same {
            Some(index) => {
                gone.swap_remove(index);
            }
            None => {
                let id = uuid5(&format!("snooze {fired} {when}"));
                let snooze = json!({
                    "@type": "Alert",
                    "action": "display",
                    "trigger": {"@type": "AbsoluteTrigger", "when": when},
                    "relatedTo": {
                        fired: {"@type": "Relation", "relation": {"snooze": true}},
                    },
                });
                alerts.insert(id.clone(), snooze);
                touched.push(id);
            }
        }
    }
    for id in gone {
        alerts.remove(&id);
        touched.push(id);
    }
    (!touched.is_empty()).then_some(touched)
}

/// The alert that went off last by `at` among `reminding`, or the first
/// to go off, for an occurrence from the start to the end of `span`. The
/// first of them when the occurrence's times aren't known.
fn fired(
    alerts: &Map<String, Value>,
    reminding: &[String],
    at: i64,
    span: Option<(i64, i64)>,
) -> Option<String> {
    let times: Vec<(i64, &String)> = reminding
        .iter()
        .filter_map(|id| fires_at(&alerts[id], span).map(move |when| (when, id)))
        .collect();
    times
        .iter()
        .filter(|(when, _)| *when <= at)
        .max_by_key(|(when, _)| *when)
        .or_else(|| times.iter().min_by_key(|(when, _)| *when))
        .map(|(_, id)| (*id).clone())
        .or_else(|| reminding.first().cloned())
}

/// When an alert goes off for an occurrence from the start to the end of
/// `span`, in milliseconds.
fn fires_at(alert: &Value, span: Option<(i64, i64)>) -> Option<i64> {
    let trigger = &alert["trigger"];
    match trigger["@type"].as_str() {
        Some("AbsoluteTrigger") => trigger["when"].as_str().and_then(utc_ms),
        None | Some("OffsetTrigger") => {
            let (start, end) = span?;
            let offset = signed_ms(&Duration::parse(trigger["offset"].as_str()?)?);
            let from = if trigger["relativeTo"] == "end" {
                end
            } else {
                start
            };
            from.checked_add(offset)
        }
        Some(_) => None,
    }
}

/// Whether an alert shows a reminder on the user's devices, rather than
/// mail the server sends (draft section 6).
fn reminds(alert: &Value) -> bool {
    alert["action"]
        .as_str()
        .is_none_or(|action| action == "display")
        && alert.get("trigger").is_some_and(Value::is_object)
}

/// Whether an alert snoozes another (JSCalendar 2.0 section 3.5.1).
fn snoozes_one(alert: &Value) -> bool {
    related_snooze(alert).is_some()
}

/// The id of the alert that `alert` snoozes.
fn related_snooze(alert: &Value) -> Option<&str> {
    alert["relatedTo"]
        .as_object()?
        .iter()
        .find(|(_, relation)| relation["relation"]["snooze"] == true)
        .map(|(id, _)| id.as_str())
}

fn acknowledged(alert: &Value) -> Option<i64> {
    alert["acknowledged"].as_str().and_then(utc_ms)
}

/// Whether a member of an occurrence's patch is about its alerts.
fn of_alerts(pointer: &str) -> bool {
    patch::tokens(pointer)
        .first()
        .is_some_and(|first| first == ALERTS)
}

/// Whether the override `key` of a series gives its occurrence alerts of
/// its own.
fn overrides_alerts(server: &Map<String, Value>, key: &str) -> bool {
    server
        .get(OVERRIDES)
        .and_then(|overrides| overrides.get(key))
        .and_then(Value::as_object)
        .is_some_and(|occurrence| occurrence.keys().any(|pointer| of_alerts(pointer)))
}

/// The alerts of an occurrence: the series' `in_effect`, as its override
/// `occurrence` patches them.
fn overridden(
    in_effect: &Map<String, Value>,
    occurrence: &Map<String, Value>,
) -> Map<String, Value> {
    let mut holder = Map::new();
    holder.insert(ALERTS.into(), Value::Object(in_effect.clone()));
    let patches: Vec<(Vec<String>, Value)> = occurrence
        .iter()
        .filter(|(pointer, _)| of_alerts(pointer))
        .map(|(pointer, value)| (patch::tokens(pointer), value.clone()))
        .collect();
    patch::apply(&mut holder, &patches);
    match holder.remove(ALERTS) {
        Some(Value::Object(alerts)) => alerts,
        _ => Map::new(),
    }
}

/// The key of the override of a series' occurrence that starts at
/// `occurrence` as the series gives it, when it has one.
fn override_key(
    server: &Map<String, Value>,
    occurrence: i64,
    clock: Option<&Clock>,
) -> Option<String> {
    server
        .get(OVERRIDES)?
        .as_object()?
        .keys()
        .find(|key| {
            local_ms(key, clock).is_some_and(|at| (at - occurrence).abs() < SAME_OCCURRENCE_MS)
        })
        .cloned()
}

/// When an occurrence starts and ends, in milliseconds: the one whose
/// override is `key` or that starts at `occurrence`, or the event when it
/// doesn't repeat.
fn span(
    server: &Map<String, Value>,
    key: Option<&str>,
    occurrence: Option<i64>,
    clock: Option<&Clock>,
) -> Option<(i64, i64)> {
    let patch = key
        .and_then(|key| server.get(OVERRIDES)?.get(key))
        .and_then(Value::as_object);
    let member = |name: &str| {
        patch
            .and_then(|patch| patch.get(name))
            .or_else(|| server.get(name))
            .and_then(Value::as_str)
    };
    let clock = match patch.and_then(|patch| patch.get("timeZone")) {
        Some(Value::String(zone)) => time::iana(zone),
        Some(_) => None,
        None => clock.cloned(),
    };
    let start = match (patch.and_then(|patch| patch.get("start")), occurrence) {
        (Some(Value::String(start)), _) => time::parse_local(start)?,
        (_, Some(occurrence)) => {
            let instant = jiff::Timestamp::from_millisecond(occurrence).ok()?;
            match &clock {
                Some(clock) => clock.wall(instant)?,
                None => jiff::tz::TimeZone::UTC.to_datetime(instant),
            }
        }
        _ => time::parse_local(member("start")?)?,
    };
    let duration = member("duration")
        .and_then(Duration::parse)
        .unwrap_or_default();
    let end = time::add(start, clock.as_ref(), &duration)?;
    let ms = |wall| time::instant(wall, clock.as_ref()).map(|at| at.as_millisecond());
    Some((ms(start)?, ms(end)?))
}

/// The clock of an event's times, none for floating ones.
fn clock_of(server: &Map<String, Value>) -> Option<Clock> {
    server
        .get("timeZone")
        .and_then(Value::as_str)
        .and_then(time::iana)
}

/// The instant of a LocalDateTime on `clock`, in milliseconds.
fn local_ms(text: &str, clock: Option<&Clock>) -> Option<i64> {
    let wall = time::parse_local(text)?;
    time::instant(wall, clock).map(|at| at.as_millisecond())
}

/// The instant of a UTCDateTime, in milliseconds.
fn utc_ms(text: &str) -> Option<i64> {
    let wall = time::parse_utc(text)?;
    time::instant(wall, None).map(|at| at.as_millisecond())
}

/// A UTCDateTime of an instant in milliseconds, to the second.
fn utc_text(ms: i64) -> Option<String> {
    let instant = jiff::Timestamp::from_second(ms.div_euclid(1_000)).ok()?;
    Some(time::utc_text(jiff::tz::TimeZone::UTC.to_datetime(instant)))
}

/// A SignedDuration in milliseconds, its days as 24 hours each, as an
/// alert's offset counts them.
fn signed_ms(duration: &Duration) -> i64 {
    let days = duration.nominal_days();
    let ms = (days * 86_400 + duration.exact_seconds()) * 1_000;
    if duration.negative { -ms } else { ms }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn ms(text: &str) -> i64 {
        utc_ms(text).unwrap()
    }

    /// A meeting on 2027-05-03 from 10:00 to 11:00 in Madrid (08:00 UTC),
    /// reminding 15 minutes before.
    fn meeting() -> Map<String, Value> {
        object(json!({
            "@type": "Event", "id": "e1", "uid": "meeting@example.com",
            "title": "Planning", "start": "2027-05-03T10:00:00",
            "timeZone": "Europe/Madrid", "duration": "PT1H",
            "useDefaultAlerts": false,
            "alerts": {
                "a1": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"}},
            },
        }))
    }

    fn alerts_of(event: &Map<String, Value>) -> Map<String, Value> {
        event
            .get(ALERTS)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    fn dismissed(at: &str) -> Acknowledgement {
        Acknowledgement {
            occurrence: None,
            at: ms(at),
            until: None,
        }
    }

    #[test]
    fn a_dismissal_acknowledges_the_events_alerts() {
        let event = meeting();
        let patch = acknowledgement(
            &event,
            &alerts_of(&event),
            &dismissed("2027-05-03T07:46:00Z"),
        );
        assert_eq!(
            patch,
            Some(object(
                json!({"alerts/a1/acknowledged": "2027-05-03T07:46:00Z"})
            ))
        );
    }

    #[test]
    fn a_later_dismissal_elsewhere_stands() {
        let mut event = meeting();
        event[ALERTS]["a1"]["acknowledged"] = json!("2027-05-03T07:50:00Z");
        let in_effect = alerts_of(&event);
        assert_eq!(
            acknowledgement(&event, &in_effect, &dismissed("2027-05-03T07:46:00Z")),
            None
        );
        // An earlier one gives way.
        assert_eq!(
            acknowledgement(&event, &in_effect, &dismissed("2027-05-03T07:55:00Z")),
            Some(object(
                json!({"alerts/a1/acknowledged": "2027-05-03T07:55:00Z"})
            ))
        );
    }

    #[test]
    fn mail_the_server_sends_isnt_dismissed() {
        let mut event = meeting();
        event[ALERTS]["a1"]["action"] = json!("email");
        assert_eq!(
            acknowledgement(
                &event,
                &alerts_of(&event),
                &dismissed("2027-05-03T07:46:00Z")
            ),
            None
        );
    }

    #[test]
    fn a_snooze_adds_an_alert_that_snoozes_the_one_that_went_off() {
        let mut event = meeting();
        event[ALERTS]["a2"] =
            json!({"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-PT1H"}});
        let ack = Acknowledgement {
            occurrence: None,
            at: ms("2027-05-03T07:46:00Z"),
            until: Some(ms("2027-05-03T07:51:00Z")),
        };
        let patch = acknowledgement(&event, &alerts_of(&event), &ack).unwrap();
        assert_eq!(patch["alerts/a1/acknowledged"], "2027-05-03T07:46:00Z");
        assert_eq!(patch["alerts/a2/acknowledged"], "2027-05-03T07:46:00Z");
        let snoozes: Vec<&Value> = patch
            .iter()
            .filter(|(pointer, _)| !pointer.ends_with("acknowledged"))
            .map(|(_, value)| value)
            .collect();
        assert_eq!(snoozes.len(), 1, "{patch:#?}");
        // a1 went off at 07:45, after a2 at 07:00.
        assert_eq!(
            snoozes[0]["relatedTo"],
            json!({"a1": {"@type": "Relation", "relation": {"snooze": true}}})
        );
        assert_eq!(
            snoozes[0]["trigger"],
            json!({"@type": "AbsoluteTrigger", "when": "2027-05-03T07:51:00Z"})
        );

        // Snoozed again, the old snooze goes; the same snooze again
        // changes nothing.
        let mut snoozed = event.clone();
        assert!(patch::apply(
            &mut snoozed,
            &patch
                .iter()
                .map(|(pointer, value)| (patch::tokens(pointer), value.clone()))
                .collect::<Vec<_>>(),
        ));
        assert_eq!(acknowledgement(&snoozed, &alerts_of(&snoozed), &ack), None);
        let later = Acknowledgement {
            at: ms("2027-05-03T07:51:30Z"),
            until: Some(ms("2027-05-03T07:56:30Z")),
            ..ack
        };
        let again = acknowledgement(&snoozed, &alerts_of(&snoozed), &later).unwrap();
        let old = patch
            .keys()
            .find(|pointer| !pointer.ends_with("acknowledged"))
            .unwrap();
        assert_eq!(again[old.as_str()], Value::Null);
        assert_eq!(
            again
                .values()
                .filter(|value| value["trigger"]["when"] == "2027-05-03T07:56:30Z")
                .count(),
            1,
            "{again:#?}"
        );

        // Dismissed at last, the snooze goes too.
        let done = acknowledgement(
            &snoozed,
            &alerts_of(&snoozed),
            &dismissed("2027-05-03T07:52:00Z"),
        )
        .unwrap();
        assert_eq!(done[old.as_str()], Value::Null);
        assert_eq!(done["alerts/a1/acknowledged"], "2027-05-03T07:52:00Z");
    }

    #[test]
    fn a_default_alert_dismissed_goes_into_the_events_own() {
        // As Cyrus sends an event that takes its calendar's defaults.
        let mut event = meeting();
        event.remove(ALERTS);
        event["useDefaultAlerts"] = json!(true);
        let defaults = object(json!({
            "d1": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-PT10M"}},
            "d2": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-P1D"}},
        }));
        let patch = acknowledgement(&event, &defaults, &dismissed("2027-05-03T07:52:00Z")).unwrap();
        assert_eq!(
            patch,
            object(json!({"alerts": {
                "d1": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-PT10M"},
                       "acknowledged": "2027-05-03T07:52:00Z"},
                "d2": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-P1D"},
                       "acknowledged": "2027-05-03T07:52:00Z"},
            }}))
        );

        // As Stalwart sends it, with the defaults in its alerts: they are
        // acknowledged where they are.
        event.insert(ALERTS.into(), Value::Object(defaults.clone()));
        let patch = acknowledgement(&event, &defaults, &dismissed("2027-05-03T07:52:00Z")).unwrap();
        assert_eq!(
            patch,
            object(json!({
                "alerts/d1/acknowledged": "2027-05-03T07:52:00Z",
                "alerts/d2/acknowledged": "2027-05-03T07:52:00Z",
            }))
        );
    }

    /// A daily series of the meeting, five times.
    fn series() -> Map<String, Value> {
        let mut event = meeting();
        event.insert(
            "recurrenceRule".into(),
            json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 5}),
        );
        event
    }

    #[test]
    fn an_occurrence_dismissed_acknowledges_the_series_alerts() {
        let mut event = series();
        // The third one moved, with the series' alerts.
        event.insert(
            OVERRIDES.into(),
            json!({"2027-05-05T10:00:00": {"start": "2027-05-05T12:00:00"}}),
        );
        let ack = Acknowledgement {
            occurrence: Some(ms("2027-05-05T08:00:00Z")),
            at: ms("2027-05-05T09:46:00Z"),
            until: Some(ms("2027-05-05T09:51:00Z")),
        };
        let patch = acknowledgement(&event, &alerts_of(&event), &ack).unwrap();
        assert_eq!(patch["alerts/a1/acknowledged"], "2027-05-05T09:46:00Z");
        assert!(
            patch.keys().all(|pointer| pointer.starts_with("alerts/")),
            "{patch:#?}"
        );
        assert_eq!(patch.len(), 2, "{patch:#?}");
    }

    #[test]
    fn an_occurrence_with_alerts_of_its_own_keeps_them_apart() {
        let mut event = series();
        event.insert(
            OVERRIDES.into(),
            json!({"2027-05-05T10:00:00": {"alerts/a1/acknowledged": "2027-05-04T07:46:00Z"}}),
        );
        let ack = Acknowledgement {
            occurrence: Some(ms("2027-05-05T08:00:00Z")),
            at: ms("2027-05-05T07:46:00Z"),
            until: None,
        };
        let patch = acknowledgement(&event, &alerts_of(&event), &ack).unwrap();
        assert_eq!(
            patch,
            object(json!({"recurrenceOverrides/2027-05-05T10:00:00": {
                "alerts": {"a1": {
                    "@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
                    "acknowledged": "2027-05-05T07:46:00Z",
                }},
            }}))
        );
    }

    #[test]
    fn occurrences_go_along_when_alerts_of_the_series_go() {
        let mut event = series();
        event.insert(
            OVERRIDES.into(),
            json!({
                "2027-05-04T10:00:00": {"start": "2027-05-04T12:00:00"},
                "2027-05-05T10:00:00": {
                    "title": "Review", "alerts/a1/acknowledged": "2027-05-05T07:46:00Z",
                },
                "2027-05-06T10:00:00": {"excluded": true},
                "2027-05-07T10:00:00": {"start": "2027-05-07T09:00:00"},
            }),
        );
        let new = json!({"trigger": {"offset": "-PT30M"}});
        // Alerts added or changed in place need nothing more.
        let mut patch = object(json!({
            "alerts/a2": new, "alerts/a1/acknowledged": "2027-05-03T07:46:00Z",
        }));
        let before = patch.clone();
        occurrences_along(&event, &mut patch);
        assert_eq!(patch, before);

        // Taken out, the occurrences go along as the server has them, but
        // one the patch changes itself, and a cancelled one.
        let along = object(json!({
            "recurrenceOverrides/2027-05-04T10:00:00": {"start": "2027-05-04T12:00:00"},
            "recurrenceOverrides/2027-05-05T10:00:00": {"title": "Review"},
        }));
        let moved = json!({"start": "2027-05-07T08:00:00"});
        let mut patch = object(json!({
            "alerts/a1": null, "alerts/a2": new,
            "recurrenceOverrides/2027-05-07T10:00:00": moved,
        }));
        let mut expected = patch.clone();
        expected.extend(along.clone());
        occurrences_along(&event, &mut patch);
        assert_eq!(patch, expected);

        // The same when the series' alerts are set whole, or go all.
        for alerts in [json!({"a2": new}), Value::Null] {
            let mut patch = Map::new();
            patch.insert(ALERTS.into(), alerts.clone());
            occurrences_along(&event, &mut patch);
            let mut expected = along.clone();
            expected.insert(ALERTS.into(), alerts);
            expected.insert(
                "recurrenceOverrides/2027-05-07T10:00:00".into(),
                json!({"start": "2027-05-07T09:00:00"}),
            );
            assert_eq!(patch, expected);
        }
        // Not when they keep the series' alert.
        let mut patch = object(json!({"alerts": {"a1": event[ALERTS]["a1"], "a2": new}}));
        let before = patch.clone();
        occurrences_along(&event, &mut patch);
        assert_eq!(patch, before);
    }
}
