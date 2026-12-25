//! Following the calendars a CalDAV server has. A check lists the account's
//! home set (RFC 4791 §6.2.1), which says of every calendar at once what
//! each would say on its own: whether it changed, and what the user may do
//! with it. Calendars that are new in the list are added. One the server no
//! longer has goes only after two checks some time apart found so, both in a
//! whole list and at the calendar's own address: a server may lose calendars
//! for a moment, and with a calendar go its color and whether it is shown.
//! Changes to one that isn't found at its own address wait from the first
//! time on, whatever the list says.
//! A list that failed is asked for again at the next check, then less and
//! less often, down to once an hour for a server that can't list its
//! calendars, and not before the time a server named.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::db::Db;
use crate::db::repo;
use crate::db::repo::caldav::ConnectionConfig;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::models::Calendar;
use crate::sync::pacing::{NAMED_MOST, doubled};

use super::discovery::{self, DiscoveredCalendar, Listing};
use super::{Transport, collection_identity, xml};

/// How long a calendar has to be missing before it goes.
const GONE_AFTER_MS: i64 = 10 * 60_000;
/// How often a list is read that costs more than it saves.
const COSTLY_LIST_EVERY_MS: i64 = 60 * 60_000;
/// How long after a list failed twice in a row it is asked for again. The
/// wait doubles with each failure, up to [`COSTLY_LIST_EVERY_MS`].
const FAILED_LIST_AGAIN: Duration = Duration::from_secs(60);
/// The largest list, in bytes, that every check reads.
const LARGE_LIST: usize = 100_000;

/// Milliseconds on a clock that nobody sets.
fn clock() -> i64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as i64
}

/// What the checks of one connection remember of its calendars.
#[derive(Debug, Default)]
pub struct Known {
    last: Option<LastList>,
    /// Calendars found missing, and when that was first, by [`clock`].
    missing: HashMap<i64, i64>,
    /// Calendars not found at their own address, on the list or not.
    away: HashSet<i64>,
    /// What each calendar says when asked itself, as [`given`] tells it.
    says: HashMap<i64, [bool; 4]>,
    /// Hidden calendars that are there but not in the list, such as those of
    /// a further home set.
    unlisted: HashSet<i64>,
}

impl Known {
    /// The calendars not found at their own address when last asked.
    pub(super) fn away(&self) -> impl Iterator<Item = i64> {
        self.away.iter().copied()
    }

    fn is_there(&mut self, calendar: &Calendar) {
        self.missing.remove(&calendar.id);
        self.away.remove(&calendar.id);
    }
}

#[derive(Debug, Clone, Copy)]
struct LastList {
    at: i64,
    size: usize,
    whole: bool,
    /// When it failed, how long it isn't asked for.
    failed: Option<i64>,
    /// How many failed in a row.
    failures: u32,
    /// How many requests of its check it made needless.
    replaced: usize,
}

impl LastList {
    /// One that failed after `before`, and the wait the server `named`.
    fn failed(at: i64, before: Option<Self>, named: Option<Duration>) -> Self {
        let failures = before.map_or(0, |last| last.failures);
        // One failure may be over by the next check.
        let wait = failures.checked_sub(1).map_or(Duration::ZERO, |times| {
            let most = Duration::from_millis(COSTLY_LIST_EVERY_MS as u64);
            doubled(FAILED_LIST_AGAIN, most, times)
        });
        let wait = wait.max(named.unwrap_or_default().min(NAMED_MOST));
        Self {
            at,
            size: 0,
            whole: false,
            failed: Some(wait.as_millis() as i64),
            failures: failures.saturating_add(1),
            replaced: 0,
        }
    }
}

/// How a check treats the list.
pub struct ListCheck<'a> {
    pub known: &'a mut Known,
    /// The connection costs by the byte.
    pub metered: bool,
    /// Also look for calendars in further home sets.
    pub further: bool,
}

/// What a check learned of a calendar.
pub(super) enum Said {
    /// The server's properties of it, when it gave them.
    Here(Option<Box<xml::DavItem>>),
    /// It is missing, and may go (see the module).
    Missing,
}

/// One check of a connection's calendars.
pub(super) struct Calendars<'a> {
    db: &'a Db,
    bus: &'a EventBus,
    t: &'a dyn Transport,
    connection: ConnectionConfig,
    /// The principal and its home set. None when there is no home set to
    /// list, as for the address of one calendar.
    home: Option<(String, String)>,
    check: ListCheck<'a>,
    now: i64,
    listing: Option<Listing>,
    tried: bool,
    /// The list didn't come. Whether that is the list's fault shows once the
    /// calendars answered.
    timed_out: bool,
    replaced: usize,
    /// The calendars this check found missing.
    found: HashSet<i64>,
    /// The calendars that aren't in the list but answered this check.
    here: HashSet<i64>,
}

/// Ask a calendar for its state (see [`xml::propfind_ctag`]): the status,
/// and the properties of a 207.
pub(super) async fn ask(t: &dyn Transport, url: &str) -> Result<(u16, Option<xml::DavItem>)> {
    let resp = t
        .request("PROPFIND", url, Some("0"), &[], Some(xml::propfind_ctag()))
        .await?;
    if resp.status != 207 {
        return Ok((resp.status, None));
    }
    let item = xml::parse_multistatus(&resp.body)?.items.into_iter().next();
    Ok((resp.status, item))
}

/// Which of the properties a check goes by `item` has: the CTag, the sync
/// token, the user's privileges and the owner.
fn given(item: &xml::DavItem) -> [bool; 4] {
    [
        item.ctag.is_some(),
        item.sync_token.is_some(),
        item.privileges.is_some(),
        item.owner.is_some(),
    ]
}

impl<'a> Calendars<'a> {
    /// Start a check of `connection`.
    pub(super) fn of(
        db: &'a Db,
        bus: &'a EventBus,
        t: &'a dyn Transport,
        connection: ConnectionConfig,
        check: ListCheck<'a>,
    ) -> Self {
        let home = connection
            .principal_url
            .clone()
            .zip(connection.home_set_url.clone());
        Self {
            db,
            bus,
            t,
            connection,
            home,
            check,
            now: clock(),
            listing: None,
            tried: false,
            timed_out: false,
            replaced: 0,
            found: HashSet::new(),
            here: HashSet::new(),
        }
    }

    /// Read the list when it is time to.
    pub(super) async fn open(&mut self) -> Result<()> {
        if self.check.further {
            self.check.known.says.clear();
            self.check.known.unlisted.clear();
            match self.further().await {
                Ok(()) => {}
                Err(CoreError::NeedsReauth) => return Err(CoreError::NeedsReauth),
                Err(error) => tracing::debug!(
                    connection_id = self.connection.id,
                    %error,
                    "calendar connection has no further home sets"
                ),
            }
        }
        if self.due() {
            self.read().await?;
        }
        Ok(())
    }

    fn due(&self) -> bool {
        let Some(last) = self.check.known.last else {
            return true;
        };
        if let Some(wait) = last.failed {
            return self.now - last.at >= wait;
        }
        self.now - last.at >= COSTLY_LIST_EVERY_MS
            || (last.size <= LARGE_LIST && (!self.check.metered || last.replaced > 1))
    }

    /// Add the calendars of the principal's home sets besides the one the
    /// connection keeps. When that is no longer one of them the calendars
    /// moved, which only a new discovery follows: nothing changes here.
    async fn further(&mut self) -> Result<()> {
        let Some((principal, home)) = &self.home else {
            return Ok(());
        };
        let homes = discovery::home_sets(self.t, principal).await?;
        let kept = collection_identity(home);
        if !homes.iter().any(|home| collection_identity(home) == kept) {
            tracing::info!(
                connection_id = self.connection.id,
                "the home set of a calendar connection moved"
            );
            return Ok(());
        }
        for home in homes {
            if collection_identity(&home) != kept {
                let listing = discovery::list_home_set(self.t, &home, principal).await?;
                self.add(listing.calendars).await?;
            }
        }
        Ok(())
    }

    /// Read the list and add what is new in it. One that can't be read leaves
    /// each calendar to be asked itself.
    async fn read(&mut self) -> Result<()> {
        self.tried = true;
        let Some((principal, home)) = &self.home else {
            return Ok(());
        };
        let before = self.check.known.last;
        let last = match discovery::list_home_set(self.t, home, principal).await {
            Ok(mut listing) => {
                let last = LastList {
                    at: self.now,
                    size: listing.size,
                    whole: listing.whole,
                    failed: None,
                    failures: 0,
                    replaced: 0,
                };
                self.add(std::mem::take(&mut listing.calendars)).await?;
                self.listing = Some(listing);
                last
            }
            Err(CoreError::NeedsReauth) => return Err(CoreError::NeedsReauth),
            Err(CoreError::Offline) => {
                self.timed_out = true;
                return Ok(());
            }
            Err(error) => {
                tracing::warn!(
                    connection_id = self.connection.id,
                    %error,
                    "calendar connection did not list its calendars"
                );
                LastList::failed(self.now, before, self.t.named_wait())
            }
        };
        self.check.known.last = Some(last);
        Ok(())
    }

    async fn add(&self, listed: Vec<DiscoveredCalendar>) -> Result<()> {
        let connection = self.connection.clone();
        let changed = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let changed = repo::caldav::take_up_listed(&tx, &connection, &listed)?;
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        if changed {
            self.tell();
        }
        Ok(())
    }

    /// The windows hear of it at once, whatever becomes of the check.
    fn tell(&self) {
        self.bus.emit(CoreEvent::CalendarUpdated {
            account_id: self.connection.account_id,
        });
    }

    /// Whether the server doesn't find `calendar` now, before changes to its
    /// events go up: the event wouldn't be found either, and a deletion would
    /// be taken as done.
    pub(super) async fn lacks(&mut self, calendar: &Calendar) -> Result<bool> {
        if self.found.contains(&calendar.id) {
            return Ok(true);
        }
        if self.here.contains(&calendar.id)
            || self
                .listing
                .as_ref()
                .is_some_and(|listing| listing.item(&calendar.url).is_some())
        {
            return Ok(false);
        }
        match ask(self.t, &calendar.url).await {
            Ok((status, _)) => {
                self.is_missing(calendar, status).await?;
            }
            Err(error @ (CoreError::NeedsReauth | CoreError::Offline)) => return Err(error),
            Err(_) => return Ok(false),
        }
        let away = self.check.known.away.contains(&calendar.id);
        if !away {
            self.here.insert(calendar.id);
        }
        Ok(away)
    }

    /// What the server says of `calendar`: from the list, unless that has
    /// less to say than the calendar itself, or this check `changed` the
    /// calendar after the list was read.
    pub(super) async fn says(&mut self, calendar: &Calendar, changed: bool) -> Result<Said> {
        if self.found.contains(&calendar.id) {
            return Ok(Said::Missing);
        }
        let listed = self
            .listing
            .as_ref()
            .and_then(|listing| listing.item(&calendar.url))
            .filter(|_| !changed);
        if let Some(item) = listed {
            let given = given(item);
            let enough = match self.check.known.says.get(&calendar.id) {
                Some(itself) => itself
                    .iter()
                    .zip(given)
                    .all(|(itself, given)| !itself || given),
                None => given == [true; 4],
            };
            if enough {
                self.replaced += 1;
                self.check.known.is_there(calendar);
                return Ok(Said::Here(Some(Box::new(item.clone()))));
            }
        }
        let (status, item) = ask(self.t, &calendar.url).await?;
        if self.is_missing(calendar, status).await? {
            return Ok(Said::Missing);
        }
        if let Some(item) = &item {
            self.check.known.says.insert(calendar.id, given(item));
        }
        Ok(Said::Here(item.map(Box::new)))
    }

    /// Whether `calendar`, which answered `status` itself, is missing: it
    /// isn't found, and a whole list doesn't have it either. The list is read
    /// for that when it wasn't yet, unless the last was no help and the next
    /// isn't due.
    async fn is_missing(&mut self, calendar: &Calendar, status: u16) -> Result<bool> {
        if !matches!(status, 404 | 410) {
            self.check.known.is_there(calendar);
            return Ok(false);
        }
        self.check.known.away.insert(calendar.id);
        let missing = {
            let helps = self
                .check
                .known
                .last
                .is_none_or(|last| last.whole || self.due());
            if !self.tried && helps {
                self.read().await?;
            }
            self.listing
                .as_ref()
                .is_some_and(|listing| listing.whole && !listing.names(&calendar.url))
        };
        if missing {
            self.found.insert(calendar.id);
            self.check
                .known
                .missing
                .entry(calendar.id)
                .or_insert(self.now);
        } else {
            self.check.known.missing.remove(&calendar.id);
        }
        Ok(missing)
    }

    /// Finish the check: look for the hidden calendars among `calendars` the
    /// list doesn't have, and forget the calendars missing for long enough.
    pub(super) async fn close(mut self, calendars: &[Calendar]) -> Result<bool> {
        for calendar in calendars.iter().filter(|calendar| !calendar.enabled) {
            let Some(listing) = self.listing.as_ref().filter(|listing| listing.whole) else {
                break;
            };
            if listing.names(&calendar.url) {
                self.check.known.is_there(calendar);
                continue;
            }
            if self.check.known.unlisted.contains(&calendar.id) {
                continue;
            }
            // Nobody waits for a calendar that isn't shown: what went wrong
            // with it is no error of the check.
            match self.lacks(calendar).await {
                Ok(true) => {}
                Err(CoreError::Offline) => break,
                Ok(false) | Err(_) => {
                    self.check.known.unlisted.insert(calendar.id);
                }
            }
        }
        if self.timed_out {
            self.check.known.last = Some(LastList::failed(self.now, self.check.known.last, None));
        }
        if self.listing.is_some()
            && let Some(last) = &mut self.check.known.last
        {
            last.replaced = self.replaced;
        }
        let gone: Vec<i64> = self
            .found
            .iter()
            .copied()
            .filter(|id| {
                self.check
                    .known
                    .missing
                    .get(id)
                    .is_some_and(|&since| self.now - since >= GONE_AFTER_MS)
            })
            .collect();
        if gone.is_empty() {
            return Ok(false);
        }
        for id in &gone {
            tracing::info!(
                connection_id = self.connection.id,
                calendar_id = id,
                "a calendar is gone from the server"
            );
            self.check.known.missing.remove(id);
            self.check.known.away.remove(id);
        }
        let connection = self.connection.clone();
        let changed = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let changed = repo::caldav::forget_gone_calendars(&tx, &connection, &gone)?;
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        if changed {
            self.tell();
        }
        Ok(changed)
    }
}

#[cfg(test)]
#[path = "listing_tests.rs"]
pub(crate) mod tests;
