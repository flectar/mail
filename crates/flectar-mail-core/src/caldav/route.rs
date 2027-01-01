//! Which connection pushes each pending local change. An account may sync
//! several servers, so every change is routed once, from one snapshot, to
//! the connection owning its calendar; two connections can never both
//! create the same new event.

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use crate::calendar::alarms::Alarm;
use crate::db::repo;
use crate::db::repo::calendar::SyncRow;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::models::{Calendar, CalendarConnectionKind};

/// How many new events and deletions that nobody made one by one go to a
/// connection in a cycle.
const AT_ONCE: usize = 100;

/// A pending change and the calendar it goes to.
#[derive(Debug, Clone)]
pub struct PendingPush {
    pub row: SyncRow,
    /// The calendar the event lives in, or the one a new event goes to.
    pub calendar: Calendar,
    /// The reminders a new copy of the event goes up with, in minutes before
    /// it starts: the ones chosen for it, or the default reminders when it
    /// was made here or answered from mail and has a time, as other
    /// calendars give theirs to the events they make or accept. Empty for a
    /// copy the server has: its reminders change apart (see
    /// [`super::task::REMINDERS_KIND`]).
    pub reminders: Vec<i64>,
    /// The answers to the meeting heard here that go up with it, each a
    /// guest's address and answer (see
    /// [`crate::event_edit::answers_to_send_up`]).
    pub answers: Vec<(String, String)>,
}

impl PendingPush {
    /// The reminders chosen for the event that its new copy takes along.
    /// Once the copy is up they are its server's, so the choice no longer
    /// waits ([`crate::db::repo::event_reminders::chosen_reached_server`]).
    pub fn carried_choice(&self) -> Option<&[i64]> {
        self.row
            .chosen_reminders
            .as_deref()
            .filter(|chosen| self.row.caldav_href.is_none() && *chosen == self.reminders)
    }
}

/// The account's pending changes, sorted by destination.
#[derive(Debug, Default)]
pub struct Routes {
    /// Changes per connection id.
    pub pushes: HashMap<i64, Vec<PendingPush>>,
    /// Deleted events that never reached a server: nothing to tell anyone.
    pub discard: Vec<i64>,
    /// The events with a change made on its own still in the queue, where an
    /// import from a file and its undo queue one for all their events.
    made_alone: HashSet<i64>,
}

impl Routes {
    /// Leaves of the new events and deletions that go to the connection
    /// `connection_id` those for one cycle, so that a large import or its
    /// undo doesn't hold up everything else. Changes made on their own all
    /// go, before the others. `sent` has those of the cycles before and
    /// takes these. True when more are left for the next. A JMAP server
    /// gets them all, as it takes many in one request.
    pub fn hold_back(&mut self, connection_id: i64, sent: &mut HashSet<(i64, bool)>) -> bool {
        let Some(pushes) = self.pushes.get_mut(&connection_id) else {
            return false;
        };
        if pushes
            .iter()
            .any(|push| push.calendar.kind == CalendarConnectionKind::Jmap)
        {
            return false;
        }
        let (mut many, first): (Vec<_>, Vec<_>) =
            std::mem::take(pushes).into_iter().partition(|push| {
                (push.row.caldav_href.is_none() || push.row.deleted)
                    && !self.made_alone.contains(&push.row.event.id)
            });
        *pushes = first;
        // One brought back after its deletion went has to go again.
        let change = |push: &PendingPush| (push.row.event.id, push.row.deleted);
        many.retain(|push| !sent.contains(&change(push)));
        // The newest go first: older ones may be what the server refuses.
        many.sort_unstable_by_key(|push| std::cmp::Reverse(push.row.event.id));
        let more = many.len() > AT_ONCE;
        many.truncate(AT_ONCE);
        sent.extend(many.iter().map(change));
        many.sort_by_key(|push| push.calendar.id);
        pushes.append(&mut many);
        more
    }
}

/// Where one pending row goes. An event already on a server stays with its
/// calendar, and so does one made in someone else's (see
/// [`Calendar::owner`]), which is theirs and has no place among the user's
/// own. A new one goes to the calendar chosen for it when that still syncs
/// and is writable, else to the account's default. None leaves the row
/// pending: the account has no writable calendar yet.
pub fn destination<'a>(
    row: &SyncRow,
    calendars: &'a [Calendar],
    default: Option<&'a Calendar>,
) -> Option<&'a Calendar> {
    let current = row
        .event
        .calendar_id
        .and_then(|id| calendars.iter().find(|calendar| calendar.id == id));
    if row.caldav_href.is_some() || current.is_some_and(|calendar| calendar.owner.is_some()) {
        return current;
    }
    current
        .filter(|calendar| calendar.enabled && !calendar.read_only)
        .or(default)
}

/// Snapshot and route the account's pending changes. `defaults` are the
/// default reminders (see [`PendingPush::reminders`]) and `own` the
/// account's addresses (see [`PendingPush::answers`]).
pub fn pending(
    conn: &Connection,
    account_id: i64,
    defaults: &[i64],
    own: &OwnAddresses,
) -> Result<Routes> {
    let rows = repo::calendar::dirty_rows(conn, account_id)?;
    if rows.is_empty() {
        return Ok(Routes::default());
    }
    let calendars = repo::caldav::list_calendars(conn, Some(account_id))?;
    let default = repo::caldav::default_calendar(conn, account_id)?;
    let mut routes = Routes {
        made_alone: repo::actions::queued_calendar_events(conn, account_id)?,
        ..Routes::default()
    };
    for row in rows {
        if row.deleted && (row.event.calendar_id.is_none() || row.caldav_href.is_none()) {
            routes.discard.push(row.event.id);
            continue;
        }
        if let Some(calendar) = destination(&row, &calendars, default.as_ref()) {
            // A new copy of an invitation goes to a CalDAV server as it is.
            // Created in Google or Exchange it would be a new meeting that the
            // user organizes, and Exchange would invite everyone to it.
            if !row.event.is_local
                && row.caldav_href.is_none()
                && calendar.kind != CalendarConnectionKind::Generic
            {
                continue;
            }
            // A series Outlook can't hold as it is stays on this device.
            if calendar.kind == CalendarConnectionKind::Microsoft
                && row.caldav_href.is_none()
                && row.event.calendar_id.is_none()
                && !crate::graphcal::takes(&row)
            {
                continue;
            }
            let scheduling = repo::caldav::scheduling(conn, calendar.connection_id)?
                .map(|(scheduling, _)| scheduling);
            routes
                .pushes
                .entry(calendar.connection_id)
                .or_default()
                .push(PendingPush {
                    calendar: calendar.clone(),
                    reminders: first_reminders(&row, defaults, calendar.kind),
                    answers: crate::event_edit::answers_to_send_up(
                        &row,
                        calendar,
                        scheduling.as_ref(),
                        own,
                    ),
                    row,
                });
        }
    }
    Ok(routes)
}

/// The reminders a new copy of `row`'s event goes up with (see
/// [`PendingPush::reminders`]).
fn first_reminders(row: &SyncRow, defaults: &[i64], kind: CalendarConnectionKind) -> Vec<i64> {
    if row.caldav_href.is_some() || row.deleted {
        return Vec::new();
    }
    row.chosen_reminders.clone().unwrap_or_else(|| {
        // An event from a calendar file has its own in its copy, which only
        // Outlook doesn't take.
        let own = row
            .ical_raw
            .as_deref()
            .and_then(|raw| crate::calendar::alarms::parse(raw).series);
        if let Some(own) = own {
            return if kind == CalendarConnectionKind::Microsoft {
                own.iter().filter_map(Alarm::lead_minutes).collect()
            } else {
                Vec::new()
            };
        }
        if crate::event_reminders::kept_here(&row.event) && !row.event.all_day {
            defaults.to_vec()
        } else {
            Vec::new()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repo::caldav::tests::{add_connection, connection};
    use crate::db::testutil;
    use crate::models::CalendarConnectionKind;
    use rusqlite::params;

    fn insert(
        c: &Connection,
        uid: &str,
        calendar_id: Option<i64>,
        href: Option<&str>,
        dirty: i64,
        deleted: i64,
    ) {
        c.execute(
            "INSERT INTO calendar_events
                (account_id, ical_uid, starts_at, calendar_id, caldav_href, dirty, deleted)
             VALUES (1, ?1, 1000, ?2, ?3, ?4, ?5)",
            params![uid, calendar_id, href, dirty, deleted],
        )
        .unwrap();
    }

    fn routed(routes: &Routes, connection_id: i64) -> Vec<(String, i64)> {
        let mut out: Vec<(String, i64)> = routes
            .pushes
            .get(&connection_id)
            .into_iter()
            .flatten()
            .map(|push| (push.row.ical_uid.clone(), push.calendar.id))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_new_invitation_copy_goes_only_to_a_caldav_server() {
        let c = testutil::calendar_conn();
        let google = add_connection(&c, 1, CalendarConnectionKind::Google);
        let exchange = add_connection(&c, 1, CalendarConnectionKind::Microsoft);
        let caldav = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let primary =
            repo::caldav::upsert_calendar(&c, &google, "https://g/primary/", None, None, false)
                .unwrap();
        let outlook =
            repo::caldav::upsert_calendar(&c, &exchange, "ms-calendar-1", None, None, false)
                .unwrap();
        let work = repo::caldav::upsert_calendar(&c, &caldav, "https://d/work/", None, None, false)
            .unwrap();
        repo::caldav::set_default_calendar(&c, 1, primary).unwrap();
        // Invitations from mail: not created here, not on a server yet.
        insert(&c, "invite-default", None, None, 1, 0);
        insert(&c, "invite-outlook", Some(outlook), None, 1, 0);
        insert(&c, "invite-work", Some(work), None, 1, 0);
        // An event the user made, and an invitation already on Google.
        insert(&c, "mine", None, None, 1, 0);
        c.execute(
            "UPDATE calendar_events SET is_local = 1 WHERE ical_uid = 'mine'",
            [],
        )
        .unwrap();
        insert(&c, "on-google", Some(primary), Some("/primary/g.ics"), 1, 0);

        let routes = pending(&c, 1, &[], &OwnAddresses::default()).unwrap();
        assert_eq!(
            routed(&routes, google.id),
            vec![("mine".into(), primary), ("on-google".into(), primary)]
        );
        assert!(routed(&routes, exchange.id).is_empty());
        assert_eq!(
            routed(&routes, caldav.id),
            vec![("invite-work".into(), work)]
        );
    }

    #[test]
    fn every_pending_change_goes_to_exactly_one_connection() {
        let c = testutil::calendar_conn();
        let own = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let shared = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let mine =
            repo::caldav::upsert_calendar(&c, &own, "https://a/me/", None, None, false).unwrap();
        let team = repo::caldav::upsert_calendar(&c, &shared, "https://b/team/", None, None, false)
            .unwrap();
        let holidays =
            repo::caldav::upsert_calendar(&c, &shared, "https://b/holidays/", None, None, true)
                .unwrap();
        repo::caldav::set_default_calendar(&c, 1, mine).unwrap();

        insert(&c, "edit-team", Some(team), Some("/team/e.ics"), 1, 0);
        insert(&c, "delete-team", Some(team), Some("/team/d.ics"), 0, 1);
        insert(&c, "new-in-team", Some(team), None, 1, 0);
        insert(&c, "new-unplaced", None, None, 1, 0);
        // A read-only choice falls back to the default calendar.
        insert(&c, "new-in-holidays", Some(holidays), None, 1, 0);
        insert(&c, "never-synced", Some(team), None, 0, 1);
        insert(&c, "clean", Some(mine), Some("/me/c.ics"), 0, 0);

        let routes = pending(&c, 1, &[], &OwnAddresses::default()).unwrap();
        assert_eq!(
            routed(&routes, own.id),
            vec![
                ("new-in-holidays".into(), mine),
                ("new-unplaced".into(), mine)
            ]
        );
        assert_eq!(
            routed(&routes, shared.id),
            vec![
                ("delete-team".into(), team),
                ("edit-team".into(), team),
                ("new-in-team".into(), team),
            ]
        );
        assert_eq!(routes.discard.len(), 1);

        // Without a writable calendar a new event simply stays pending.
        repo::caldav::set_calendar_enabled(&c, mine, false).unwrap();
        repo::caldav::set_calendar_enabled(&c, team, false).unwrap();
        let routes = pending(&c, 1, &[], &OwnAddresses::default()).unwrap();
        assert!(routed(&routes, own.id).is_empty());
        assert_eq!(
            routed(&routes, shared.id),
            vec![("delete-team".into(), team), ("edit-team".into(), team)]
        );
    }

    /// An event made in someone else's calendar is theirs, and never one of
    /// the user's own, whatever becomes of the calendar.
    #[test]
    fn an_event_made_in_someone_elses_calendar_stays_there() {
        let c = testutil::calendar_conn();
        let own = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let mine =
            repo::caldav::upsert_calendar(&c, &own, "https://a/me/", None, None, false).unwrap();
        repo::caldav::set_default_calendar(&c, 1, mine).unwrap();
        c.execute_batch(
            "INSERT INTO calendar_connections
                 (id, account_id, kind, base_url, remote_account_id, owner_name)
             VALUES (90, 1, 'jmap', 'https://a/', 'c', 'Alice');
             INSERT INTO calendars (id, account_id, connection_id, url, shared_in)
             VALUES (91, 1, 90, 'b', 1);",
        )
        .unwrap();
        insert(&c, "at-alices", Some(91), None, 1, 0);
        insert(&c, "mine", None, None, 1, 0);
        c.execute("UPDATE calendar_events SET is_local = 1", [])
            .unwrap();
        for change in [
            "SELECT 1",
            "UPDATE calendars SET read_only = 1 WHERE id = 91",
            "UPDATE calendars SET enabled = 0 WHERE id = 91",
        ] {
            c.execute_batch(change).unwrap();
            let routes = pending(&c, 1, &[], &OwnAddresses::default()).unwrap();
            assert_eq!(routed(&routes, own.id), vec![("mine".into(), mine)]);
            assert_eq!(routed(&routes, 90), vec![("at-alices".into(), 91)]);
        }
    }

    #[test]
    fn only_a_new_copy_takes_the_choice_along() {
        let c = testutil::calendar_conn();
        let own = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let mine =
            repo::caldav::upsert_calendar(&c, &own, "https://a/me/", None, None, false).unwrap();
        repo::caldav::set_default_calendar(&c, 1, mine).unwrap();
        insert(&c, "new", None, None, 1, 0);
        insert(&c, "on-server", Some(mine), Some("/me/s.ics"), 1, 0);
        c.execute(
            "UPDATE calendar_events SET is_local = 1, chosen_reminders = '[10,60]'",
            [],
        )
        .unwrap();

        let routes = pending(&c, 1, &[15], &OwnAddresses::default()).unwrap();
        let carried = |uid: &str| {
            let push = routes.pushes[&own.id]
                .iter()
                .find(|push| push.row.ical_uid == uid)
                .unwrap();
            push.carried_choice().map(<[i64]>::to_vec)
        };
        assert_eq!(carried("new"), Some(vec![10, 60]));
        // The server's copy gets the choice apart.
        assert_eq!(carried("on-server"), None);
    }

    #[test]
    fn many_at_once_go_in_parts_after_those_made_alone() {
        for kind in [
            CalendarConnectionKind::Generic,
            CalendarConnectionKind::Google,
            CalendarConnectionKind::Microsoft,
            CalendarConnectionKind::Jmap,
        ] {
            let c = testutil::calendar_conn();
            let own = if kind == CalendarConnectionKind::Jmap {
                repo::jmap_calendars::offer(&c, 1, "https://a/", "a").unwrap();
                let mut own = connection(1, kind);
                own.id = c.last_insert_rowid();
                own
            } else {
                add_connection(&c, 1, kind)
            };
            let calendar =
                |url| repo::caldav::upsert_calendar(&c, &own, url, None, None, false).unwrap();
            let (one, two) = (calendar("https://a/one/"), calendar("https://a/two/"));
            for n in 0..160 {
                let removed = format!("/{n}.ics");
                let (href, deleted) = if n < 80 {
                    (Some(&*removed), 1)
                } else {
                    (None, 0)
                };
                let calendar = if n % 2 == 0 { one } else { two };
                insert(&c, &format!("{n}"), Some(calendar), href, 1, deleted);
            }
            insert(&c, "edited", Some(two), Some("/edited.ics"), 1, 0);
            c.execute("UPDATE calendar_events SET is_local = 1", [])
                .unwrap();
            // The oldest, a deletion, was made alone, and so was a new one.
            for event in ["0", "100"] {
                c.execute(
                    "INSERT INTO pending_actions (account_id, kind, payload, created_at)
                     SELECT 1, 'cal_put', json_object('eventId', id), 0
                     FROM calendar_events WHERE ical_uid = ?1",
                    [event],
                )
                .unwrap();
            }

            let mut sent = HashSet::new();
            let mut part = || {
                let mut routes = pending(&c, 1, &[], &OwnAddresses::default()).unwrap();
                let more = routes.hold_back(own.id, &mut sent);
                let pushes = routes.pushes.remove(&own.id).unwrap();
                let uids: Vec<String> = pushes
                    .iter()
                    .map(|push| push.row.ical_uid.clone())
                    .collect();
                let calendars: Vec<i64> = pushes.iter().map(|push| push.calendar.id).collect();
                (more, uids, calendars)
            };
            let (more, uids, calendars) = part();
            if kind == CalendarConnectionKind::Jmap {
                assert_eq!((more, uids.len()), (false, 161));
                continue;
            }
            assert!(more);
            assert_eq!(uids.len(), 103);
            let mut first = uids[..3].to_vec();
            first.sort();
            assert_eq!(first, ["0", "100", "edited"]);
            assert!(calendars[3..].is_sorted());
            // The newest, those with the numbers from 59 without 100.
            let lowest = uids[3..]
                .iter()
                .map(|uid| uid.parse::<i64>().unwrap())
                .min();
            assert_eq!(lowest, Some(59));

            // None of them reached the server, and the rest go all the same.
            let (more, later, _) = part();
            assert!(!more);
            assert_eq!(later.len(), 3 + 58);
            assert!(later[3..].iter().all(|uid| !uids.contains(uid)));
        }
    }
}
