//! Following the calendars a CalDAV server has. A check lists the account's
//! home sets (RFC 4791 §6.2.1), which say of every calendar at once what
//! each would say on its own: whether it changed, and what the user may do
//! with it. There may be several, as for the calendars each other person
//! shares, and together they are one list, whole once every one was read.
//! Each check reads the user's own and those with a calendar that is shown,
//! the first after a start and one every few hours the others too, as does
//! one that misses a calendar.
//! Calendars that are new in the list are added. One the server no longer
//! has goes only after two checks some time apart found so, both in a whole
//! list and at the calendar's own address: a server may lose calendars for a
//! moment, and with a calendar go its color and whether it is shown. The
//! same holds for a calendar that is no longer shared, which refuses the
//! user instead: it goes when the principal no longer names its home set
//! either. If the server was wrong, the calendar comes back with the next
//! list, in the server's color and shown.
//! Changes to one that isn't found at its own address wait from the first
//! time on, whatever the list says.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Instant;

use crate::db::Db;
use crate::db::repo;
use crate::db::repo::caldav::ConnectionConfig;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::models::Calendar;

use super::discovery::{self, DiscoveredCalendar, Listing};
use super::{Transport, collection_identity, lies_in, xml};

/// How long a calendar has to be missing before it goes.
const GONE_AFTER_MS: i64 = 10 * 60_000;
/// How often a list is read that costs more than it saves.
const COSTLY_LIST_EVERY_MS: i64 = 60 * 60_000;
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
    /// The home sets the principal named last, the one the connection keeps
    /// first. Empty until it was asked, when only that one is known.
    homes: Vec<String>,
    last: Option<LastList>,
    /// When every home set was last read, and whether that was a whole list.
    last_of_all: Option<(i64, bool)>,
    /// Calendars found missing, and when that was first, by [`clock`].
    missing: HashMap<i64, i64>,
    /// Calendars not found at their own address, on the list or not.
    away: HashSet<i64>,
    /// What each calendar says when asked itself, as [`given`] tells it.
    says: HashMap<i64, [bool; 4]>,
    /// Hidden calendars that are there but not in the list.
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
    failed: bool,
    /// How many requests it took.
    requests: usize,
    /// How many requests of its check it made needless.
    replaced: usize,
}

impl LastList {
    fn failed(at: i64) -> Self {
        Self {
            at,
            size: 0,
            failed: true,
            requests: 1,
            replaced: 0,
        }
    }
}

/// How a check treats the list.
pub struct ListCheck<'a> {
    pub known: &'a mut Known,
    /// The connection costs by the byte.
    pub metered: bool,
    /// Ask the principal which home sets there are.
    pub further: bool,
}

/// What a check learned of a calendar.
pub(super) enum Said {
    /// The server's properties of it, when it gave them.
    Here(Option<Box<xml::DavItem>>),
    /// It is missing, and may go (see the module).
    Missing,
}

/// What the principal answered when asked for its home sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// The home sets that [`Known::homes`] has now.
    Homes,
    /// The calendars moved, or there was no answer: no list is whole now.
    Unknown,
}

/// Which home sets to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Homes {
    /// The one the connection keeps, and those with a calendar that is shown.
    InUse,
    All,
}

/// One check of a connection's calendars.
pub(super) struct Calendars<'a> {
    db: &'a Db,
    bus: &'a EventBus,
    t: &'a dyn Transport,
    connection: ConnectionConfig,
    /// The principal. None when there is no home set to list, as for the
    /// address of one calendar.
    principal: Option<String>,
    /// What this check heard from the principal, once it was asked.
    asked: Option<Asked>,
    check: ListCheck<'a>,
    now: i64,
    listing: Option<Listing>,
    /// The home sets this check asked for their calendars.
    tried: Vec<String>,
    /// One of them didn't say.
    failed: bool,
    /// The home set the principal named first in this check.
    named_first: Option<String>,
    /// The user's own home set, once a server said whose one is.
    own: Option<Option<String>>,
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
        let principal = connection
            .principal_url
            .clone()
            .filter(|_| connection.home_set_url.is_some());
        Self {
            db,
            bus,
            t,
            connection,
            principal,
            asked: None,
            check,
            now: clock(),
            listing: None,
            tried: Vec::new(),
            failed: false,
            named_first: None,
            own: None,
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
            self.ask_for_homes().await?;
        }
        if self.due() {
            // The second look at a calendar that was missing needs them all.
            let confirms = |&since: &i64| self.now - since >= GONE_AFTER_MS;
            let missing = self.check.known.missing.values().any(confirms);
            let homes = if self.check.further || missing {
                Homes::All
            } else {
                Homes::InUse
            };
            self.read(homes).await?;
        }
        Ok(())
    }

    fn due(&self) -> bool {
        let Some(last) = self.check.known.last else {
            return true;
        };
        self.now - last.at >= COSTLY_LIST_EVERY_MS
            || (!last.failed
                && last.size <= LARGE_LIST
                && (!self.check.metered || last.replaced > last.requests))
    }

    /// Ask the principal for its home sets. When no calendar known here is in
    /// any of them the calendars moved, which only a new discovery follows:
    /// nothing changes.
    async fn ask_for_homes(&mut self) -> Result<()> {
        let Some(principal) = &self.principal else {
            return Ok(());
        };
        self.asked = Some(Asked::Unknown);
        let mut homes = match discovery::home_sets(self.t, principal).await {
            Ok(homes) => homes,
            Err(error @ (CoreError::NeedsReauth | CoreError::RateLimited { .. })) => {
                return Err(error);
            }
            Err(error) => {
                tracing::debug!(
                    connection_id = self.connection.id,
                    %error,
                    "a calendar connection's principal named no home sets"
                );
                return Ok(());
            }
        };
        let Some(first) = homes.first().cloned() else {
            return Ok(());
        };
        let kept = self.connection.home_set_url.clone().unwrap_or_default();
        let same = |home: &str| collection_identity(home) == collection_identity(&kept);
        if !homes.iter().any(|home| same(home)) && !self.knows_one_in(&homes).await? {
            tracing::info!(
                connection_id = self.connection.id,
                "the home set of a calendar connection moved"
            );
            return Ok(());
        }
        if !homes.iter().any(|home| same(home)) {
            self.keep_home(&first).await?;
        } else if let Some(kept) = homes.iter().position(|home| same(home)) {
            homes[..=kept].rotate_right(1);
        }
        self.asked = Some(Asked::Homes);
        self.named_first = Some(first);
        self.check.known.homes = homes;
        Ok(())
    }

    /// Whether a calendar of the connection is in one of `homes`.
    async fn knows_one_in(&self, homes: &[String]) -> Result<bool> {
        let id = self.connection.id;
        let calendars = self
            .db
            .read(move |conn| repo::caldav::connection_calendars(conn, id))
            .await?;
        Ok(calendars
            .iter()
            .any(|calendar| homes.iter().any(|home| lies_in(&calendar.url, home))))
    }

    /// Have the connection keep the home set at `home`.
    async fn keep_home(&mut self, home: &str) -> Result<()> {
        let kept = self.connection.home_set_url.as_deref().unwrap_or_default();
        if !discovery::same_origin(home, kept) {
            self.t.follow_home_set(home)?;
        }
        let connection = self.connection.clone();
        let first = home.to_owned();
        let stored = self
            .db
            .write(move |conn| repo::caldav::set_home_set(conn, &connection, &first))
            .await?;
        if stored {
            self.connection.home_set_url = Some(home.to_owned());
        }
        Ok(())
    }

    /// The home sets to list.
    fn homes(&self) -> Vec<String> {
        if self.check.known.homes.is_empty() {
            self.connection.home_set_url.iter().cloned().collect()
        } else {
            self.check.known.homes.clone()
        }
    }

    /// The home sets of [`Homes::InUse`].
    async fn homes_in_use(&self) -> Result<Vec<String>> {
        let id = self.connection.id;
        let calendars = self
            .db
            .read(move |conn| repo::caldav::connection_calendars(conn, id))
            .await?;
        let shown = |home: &str| {
            calendars
                .iter()
                .any(|calendar| calendar.enabled && lies_in(&calendar.url, home))
        };
        let mut homes = self.homes();
        let mut first = true;
        homes.retain(|home| std::mem::take(&mut first) || shown(home));
        Ok(homes)
    }

    /// Whether this check asked every home set there is.
    fn asked_all(&self) -> bool {
        self.homes().iter().all(|home| self.tried.contains(home))
    }

    /// Whether what the home sets this check asked list is all they have. A
    /// server that lost its data lists no calendar at all.
    fn whole(&self) -> bool {
        !self.failed
            && self
                .listing
                .as_ref()
                .is_some_and(|listing| listing.whole && !listing.calendars.is_empty())
    }

    /// Read the lists of `which` that this check doesn't have yet and add
    /// what is new in them. Without the one the connection keeps, each
    /// calendar is asked itself. Another that can't be read leaves the list
    /// incomplete.
    async fn read(&mut self, which: Homes) -> Result<()> {
        let Some(principal) = self.principal.clone() else {
            return Ok(());
        };
        let in_use = self.homes_in_use().await?;
        let mut homes = self.homes();
        homes.retain(|home| {
            !self.tried.contains(home) && (which == Homes::All || in_use.contains(home))
        });
        let mut last = match self.check.known.last {
            Some(last) if !self.tried.is_empty() => last,
            _ => LastList {
                requests: 0,
                ..LastList::failed(self.now)
            },
        };
        let mut slow = false;
        for home in homes {
            // What is read only now and then doesn't make each check costly.
            let each_time = in_use.contains(&home);
            last.requests += usize::from(each_time);
            self.tried.push(home.clone());
            match discovery::list_home_set(self.t, &home, &principal).await {
                Ok(listing) => {
                    if each_time {
                        last.size += listing.size;
                    }
                    if let Some(is_own) = listing.own {
                        let named = self.own.get_or_insert(None);
                        if is_own {
                            named.get_or_insert(home);
                        }
                    }
                    match &mut self.listing {
                        Some(list) => list.go_on(listing),
                        None => self.listing = Some(listing),
                    }
                }
                Err(error @ (CoreError::NeedsReauth | CoreError::RateLimited { .. })) => {
                    return Err(error);
                }
                Err(CoreError::Offline) if self.listing.is_none() => {
                    self.timed_out = true;
                    self.failed = true;
                    return Ok(());
                }
                Err(error) => {
                    tracing::warn!(
                        connection_id = self.connection.id,
                        %error,
                        "calendar connection did not list its calendars"
                    );
                    self.failed = true;
                    if self.listing.is_none() {
                        break;
                    }
                    slow |= each_time && matches!(error, CoreError::Offline);
                }
            }
        }
        if self.listing.is_some() {
            // One that keeps every check waiting is asked less often.
            last.failed = slow;
        }
        self.check.known.last = Some(last);
        if self.failed || self.asked_all() {
            self.check.known.last_of_all = Some((self.now, self.whole()));
        }
        if let Some(listing) = &self.listing {
            self.add(listing.calendars.clone()).await?;
        }
        // The home set to keep is the user's own. Where the server doesn't say
        // whose they are, it is the first the principal named.
        let keep = match &self.own {
            Some(own) => own.clone(),
            None if self.asked_all() && !self.failed => self.named_first.clone(),
            None => None,
        };
        if let Some(home) = keep
            && let Some(at) = self
                .check
                .known
                .homes
                .iter()
                .position(|named| *named == home)
            && at > 0
            && discovery::same_origin(&home, &self.check.known.homes[0])
        {
            self.keep_home(&home).await?;
            self.check.known.homes[..=at].rotate_right(1);
        }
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
            Err(
                error @ (CoreError::NeedsReauth
                | CoreError::Offline
                | CoreError::RateLimited { .. }),
            ) => return Err(error),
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
    /// for that when it wasn't yet, unless it was no help a moment ago. A
    /// calendar that refuses the user is missing only when it is in none of
    /// the home sets the principal names now: it is no longer shared.
    async fn is_missing(&mut self, calendar: &Calendar, status: u16) -> Result<bool> {
        let refused = status == 403;
        if !refused && !matches!(status, 404 | 410) {
            self.check.known.is_there(calendar);
            return Ok(false);
        }
        if !refused {
            self.check.known.away.insert(calendar.id);
        }
        // A home set that is new since the principal was asked may have it.
        if self.asked.is_none() {
            let before = self.homes();
            self.ask_for_homes().await?;
            if before != self.homes() {
                self.listing = None;
                self.tried.clear();
                self.failed = false;
                self.check.known.last_of_all = None;
            }
        }
        if refused
            && (self.asked != Some(Asked::Homes)
                || self.homes().iter().any(|home| lies_in(&calendar.url, home)))
        {
            self.check.known.is_there(calendar);
            return Ok(false);
        }
        let missing = self.asked != Some(Asked::Unknown) && {
            let helps = self
                .check
                .known
                .last_of_all
                .is_none_or(|(at, whole)| whole || self.now - at >= COSTLY_LIST_EVERY_MS);
            if helps && !self.failed && !self.asked_all() {
                self.read(Homes::All).await?;
            }
            self.asked_all()
                && self.whole()
                && self
                    .listing
                    .as_ref()
                    .is_some_and(|listing| !listing.names(&calendar.url))
        };
        if missing && refused {
            self.check.known.away.insert(calendar.id);
        }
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
            let whole = self.whole();
            let Some(listing) = self.listing.as_ref().filter(|_| whole) else {
                break;
            };
            // The home sets this check left out are read another time.
            if !self.asked_all() && !self.tried.iter().any(|home| lies_in(&calendar.url, home)) {
                continue;
            }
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
                Err(CoreError::Offline | CoreError::RateLimited { .. }) => break,
                Ok(false) | Err(_) => {
                    self.check.known.unlisted.insert(calendar.id);
                }
            }
        }
        if self.timed_out {
            self.check.known.last = Some(LastList::failed(self.now));
            self.check.known.last_of_all = Some((self.now, false));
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
