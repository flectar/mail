//! Following the calendars a CalDAV server has. A check lists the account's
//! home sets (RFC 4791 §6.2.1), which say of every calendar at once what
//! each would say on its own: whether it changed, and what the user may do
//! with it. There may be several, as for the calendars each other person
//! shares, and together they are one list, whole once every one was read.
//! Each check reads the user's own and those with a calendar that is shown.
//! The first after a start and one every few hours read the others too, once
//! the calendars known synced, as does one that misses a calendar. A check in
//! the background leaves them out, as the system gives it only moments. Only
//! the user's own home set can stop a check: another that hangs or refuses is
//! left out of it, with its calendars.
//! Calendars that are new in the list are added. One the server no longer
//! has goes only after two checks some time apart found so, both in a whole
//! list and at the calendar's own address: a server may lose calendars for a
//! moment, and with a calendar go its color and whether it is shown. The
//! same holds for a calendar that is no longer shared, which refuses the
//! user instead: it goes when the principal no longer names its home set
//! either. A home set that lists nothing at all may have lost its data, so
//! its calendars stay. If the server was wrong, the calendar comes back with
//! the next list, in the server's color and shown.
//! Changes to one that isn't found at its own address wait from the first
//! time on, whatever the list says.
//! A list that failed is asked for again at the next check, then less and
//! less often, down to once an hour for a server that can't list its
//! calendars, unless someone asks for a check. One that asks to wait ends the
//! check (see [`crate::sync::server_wait`]).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Instant;

use crate::db::Db;
use crate::db::repo;
use crate::db::repo::caldav::ConnectionConfig;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::models::Calendar;
use crate::sync::pacing::SOONEST;
use crate::sync::server_wait::ListFailures;

use super::discovery::{self, DiscoveredCalendar, Listing, Patience};
use super::{Transport, collection_identity, lies_in, xml};

/// How long a calendar has to be missing before it goes.
const GONE_AFTER_MS: i64 = 10 * 60_000;
/// How often a list is read that costs more than it saves.
const COSTLY_LIST_EVERY_MS: i64 = 60 * 60_000;
/// The largest list, in bytes, that every check reads.
const LARGE_LIST: usize = 100_000;

/// Milliseconds on a clock that nobody sets, and that goes on while the
/// device sleeps.
pub(super) fn clock() -> i64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    (START.elapsed() + crate::net::slept()).as_millis() as i64
}

/// How long what failed isn't asked for again, for [`clock`].
fn in_ms(failed: ListFailures) -> i64 {
    failed.wait().as_millis() as i64
}

/// What the checks of one connection remember of its calendars.
#[derive(Debug, Default)]
pub struct Known {
    /// The home sets the principal named last, the one the connection keeps
    /// first. Empty until it was asked, when only that one is known.
    homes: Vec<String>,
    /// The principal named another that the password doesn't go to.
    left_out: bool,
    last: Option<LastList>,
    /// When every home set was last read, and whether that was a whole list.
    last_of_all: Option<LastOfAll>,
    /// When the principal last failed to name the home sets, and how often in
    /// a row.
    unnamed: Option<(i64, ListFailures)>,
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

    /// Someone asks for a check: what failed is read again in it, unless that
    /// was only just.
    pub(super) fn asked(&mut self) {
        let now = clock();
        let again = |at: &mut i64| {
            if now - *at >= SOONEST.as_millis() as i64 {
                *at = (*at).min(now - COSTLY_LIST_EVERY_MS);
            }
        };
        if let Some(last) = self.last.as_mut().filter(|last| last.failed.is_some()) {
            again(&mut last.at);
        }
        if let Some(last) = self
            .last_of_all
            .as_mut()
            .filter(|last| last.failed.is_some())
        {
            again(&mut last.at);
        }
        if let Some((at, _)) = &mut self.unnamed {
            again(at);
        }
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
    failed: Option<ListFailures>,
    /// How many requests it took.
    requests: usize,
    /// How many requests of its check it made needless.
    replaced: usize,
}

/// How the last look at the lists of all home sets went.
#[derive(Debug, Clone, Copy)]
struct LastOfAll {
    at: i64,
    /// They had every calendar there is.
    whole: bool,
    failed: Option<ListFailures>,
}

impl LastOfAll {
    /// How long it is no help to look again.
    fn wait_ms(self) -> i64 {
        self.failed.map_or(COSTLY_LIST_EVERY_MS, in_ms)
    }
}

impl LastList {
    /// One that failed after `before`.
    fn failed(at: i64, before: Option<Self>) -> Self {
        Self {
            at,
            size: 0,
            failed: Some(ListFailures::after(before.and_then(|last| last.failed))),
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
    /// Ask the principal which home sets there are, and read them all.
    pub further: bool,
    /// The app isn't in front, and has only moments.
    pub background: bool,
}

/// What a check learned of a calendar.
pub(super) enum Said {
    /// The server's properties of it, when it gave them.
    Here(Option<Box<xml::DavItem>>),
    /// It is missing, and may go (see the module).
    Missing,
    /// Its home set, somebody else's, is left out of this check.
    LeftOut(CoreError),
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
    /// How the lists before this check went, and what it read so far.
    before: Option<LastList>,
    before_of_all: Option<LastOfAll>,
    last: Option<LastList>,
    listing: Option<Listing>,
    /// The home sets this check asked for their calendars.
    tried: Vec<String>,
    /// Those of them that list a calendar.
    filled: HashSet<String>,
    /// One of them didn't say.
    failed: bool,
    /// How the one the connection keeps failed, when that may end the check.
    kept_failed: Option<CoreError>,
    /// The others this check leaves out, and whether they refused the
    /// sign-in rather than weren't reached.
    away: Vec<(String, bool)>,
    patience: Patience,
    /// The principal didn't name the home sets.
    unnamed: bool,
    /// The server answered something in this check.
    answered: bool,
    /// It is time to read the list.
    due: bool,
    others_read: bool,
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
        mut check: ListCheck<'a>,
    ) -> Self {
        let now = clock();
        // A principal that failed is asked again as a list is.
        check.further |= check
            .known
            .unnamed
            .is_some_and(|(at, failed)| now - at >= in_ms(failed));
        // In the background it is enough to know which are in use.
        check.further &= !check.background || check.known.homes.is_empty();
        let before = check.known.last;
        let before_of_all = check.known.last_of_all;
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
            now,
            before,
            before_of_all,
            last: None,
            listing: None,
            tried: Vec::new(),
            filled: HashSet::new(),
            failed: false,
            kept_failed: None,
            away: Vec::new(),
            patience: Patience::default(),
            unnamed: false,
            answered: false,
            due: false,
            others_read: false,
            named_first: None,
            own: None,
            timed_out: false,
            replaced: 0,
            found: HashSet::new(),
            here: HashSet::new(),
        }
    }

    /// Read the lists of the home sets in use when it is time to.
    pub(super) async fn open(&mut self) -> Result<()> {
        if self.check.further {
            self.check.known.says.clear();
            self.check.known.unlisted.clear();
            self.ask_for_homes().await?;
        }
        self.due = self.is_due();
        if !self.due {
            return Ok(());
        }
        self.read(Homes::InUse).await?;
        let Some(error) = self.kept_failed.take() else {
            return Ok(());
        };
        // Until the server says whose it is, the one kept may be somebody
        // else's and the user's own among the others. A server that wasn't
        // reached has nothing to say of them.
        let homes = self.homes();
        if self.answered && self.check.further && !self.check.background && homes.len() > 1 {
            self.read(Homes::All).await?;
            let refused = matches!(error, CoreError::NeedsReauth);
            if self.homes().first() != homes.first() {
                self.away.push((homes[0].clone(), refused));
                return Ok(());
            }
        }
        if matches!(error, CoreError::NeedsReauth) {
            return Err(error);
        }
        self.timed_out = true;
        Ok(())
    }

    /// Read the lists of the home sets that aren't in use when it is time
    /// to, now that the calendars known here synced. Whether it did: new
    /// calendars may have come. Not in the background.
    pub(super) async fn read_others(&mut self) -> Result<bool> {
        if self.others_read || self.check.background || !self.due {
            return Ok(false);
        }
        self.others_read = true;
        // A server that wasn't reached has nothing to say of them either.
        if self.timed_out && !self.answered {
            return Ok(false);
        }
        // The second look at a calendar that was missing needs them all.
        let confirms = |&since: &i64| self.now - since >= GONE_AFTER_MS;
        let missing = self.check.known.missing.values().any(confirms);
        // Those that failed, while the check went on without them.
        let again = self.before_of_all.is_some_and(|last| {
            last.failed
                .is_some_and(|failed| self.now - last.at >= in_ms(failed))
        });
        if !self.check.further && !missing && !again {
            return Ok(false);
        }
        let before = self.tried.len();
        self.read(Homes::All).await?;
        Ok(self.tried.len() > before)
    }

    fn is_due(&self) -> bool {
        let Some(last) = self.check.known.last else {
            return true;
        };
        if let Some(failed) = last.failed {
            return self.now - last.at >= in_ms(failed);
        }
        self.now - last.at >= COSTLY_LIST_EVERY_MS
            || (last.size <= LARGE_LIST && (!self.check.metered || last.replaced > last.requests))
    }

    /// Ask the principal for its home sets. When no calendar known here is in
    /// any of them the calendars moved, which only a new discovery follows:
    /// nothing changes.
    async fn ask_for_homes(&mut self) -> Result<()> {
        let Some(principal) = &self.principal else {
            return Ok(());
        };
        self.asked = Some(Asked::Unknown);
        let named = match discovery::home_sets(self.t, principal).await {
            Ok(named) => named,
            Err(error @ (CoreError::NeedsReauth | CoreError::RateLimited { .. })) => {
                return Err(error);
            }
            Err(error) => {
                tracing::debug!(
                    connection_id = self.connection.id,
                    %error,
                    "a calendar connection's principal named no home sets"
                );
                self.unnamed = true;
                self.answered |= !matches!(error, CoreError::Offline);
                return Ok(());
            }
        };
        self.check.known.unnamed = None;
        self.answered = true;
        // One that was cut off may leave home sets out.
        if !named.whole {
            return Ok(());
        }
        let left_out = !named.left_out.is_empty();
        let mut homes = named.homes;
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
            self.keep_home(&first, false).await?;
        } else if let Some(kept) = homes.iter().position(|home| same(home)) {
            homes[..=kept].rotate_right(1);
        }
        self.asked = Some(Asked::Homes);
        self.named_first = Some(first);
        self.check.known.homes = homes;
        self.check.known.left_out = left_out;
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

    /// Have the connection keep the home set at `home`, which `is_own` says
    /// the server calls the user's own.
    async fn keep_home(&mut self, home: &str, is_own: bool) -> Result<()> {
        let kept = self.connection.home_set_url.as_deref().unwrap_or_default();
        if !discovery::same_origin(home, kept) {
            self.t.follow_home_set(home)?;
        }
        let connection = self.connection.clone();
        let first = home.to_owned();
        let stored = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let stored = repo::caldav::set_home_set(&tx, &connection, &first, is_own)?;
                tx.commit()?;
                Ok(stored)
            })
            .await?;
        if stored {
            self.connection.home_set_url = Some(home.to_owned());
            // The default calendar may be another now.
            self.tell();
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
    /// further one that is named but always fails keeps every list from being
    /// whole, so a calendar gone meanwhile stays here with its error.
    fn whole(&self) -> bool {
        !self.failed
            && !self.check.known.left_out
            && self.listing.as_ref().is_some_and(|listing| listing.whole)
    }

    /// The home set `calendar` is in, of those known.
    fn home_of(&self, calendar: &Calendar) -> Option<String> {
        self.homes()
            .into_iter()
            .filter(|home| lies_in(&calendar.url, home))
            .max_by_key(String::len)
    }

    /// Whether the home set `calendar` is in lists any calendar: a server
    /// that lost its data lists none. One in no home set that is known goes
    /// by the one the connection keeps.
    fn is_filled(&self, calendar: &Calendar) -> bool {
        let home = self
            .home_of(calendar)
            .or_else(|| self.homes().into_iter().next());
        home.is_some_and(|home| self.filled.contains(&home))
    }

    /// The home set `calendar` is in, when it isn't the one the connection
    /// keeps.
    fn further_home(&self, calendar: &Calendar) -> Option<String> {
        self.home_of(calendar)
            .filter(|home| self.homes().first() != Some(home))
    }

    /// Whether `calendar` is in a home set besides the one the connection
    /// keeps: what the user has goes first.
    pub(super) fn is_further(&self, calendar: &Calendar) -> bool {
        self.further_home(calendar).is_some()
    }

    /// Why this check leaves out the home set `calendar` is in.
    fn left_out(&self, calendar: &Calendar) -> Option<CoreError> {
        let home = self.further_home(calendar)?;
        let (_, refused) = self.away.iter().find(|(away, _)| *away == home)?;
        Some(if *refused {
            CoreError::NeedsReauth
        } else {
            CoreError::Offline
        })
    }

    /// Ask `calendar` for its state. When that hangs or refuses the sign-in,
    /// while the server answers otherwise, only its home set is left out.
    async fn ask(
        &mut self,
        calendar: &Calendar,
    ) -> Result<std::result::Result<(u16, Option<xml::DavItem>), CoreError>> {
        if let Some(why) = self.left_out(calendar) {
            return Ok(Err(why));
        }
        match ask(self.t, &calendar.url).await {
            Ok(said) => {
                self.answered = true;
                Ok(Ok(said))
            }
            Err(error @ (CoreError::NeedsReauth | CoreError::Offline)) if self.answered => {
                let Some(home) = self.further_home(calendar) else {
                    return Err(error);
                };
                let refused = matches!(error, CoreError::NeedsReauth);
                self.away.push((home, refused));
                Ok(Err(error))
            }
            Err(error) => Err(error),
        }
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
        let kept = homes.first().cloned();
        homes.retain(|home| {
            !self.tried.contains(home) && (which == Homes::All || in_use.contains(home))
        });
        let mut kept_says = true;
        let mut slow = self.last.is_some_and(|last| last.failed.is_some());
        let mut last = self.last.unwrap_or_else(|| LastList {
            requests: 0,
            ..LastList::failed(self.now, self.before)
        });
        for home in homes {
            if self.patience.is_over() {
                self.failed = true;
                break;
            }
            // What is read only now and then doesn't make each check costly.
            let each_time = in_use.contains(&home);
            let is_kept = kept.as_ref() == Some(&home);
            last.requests += usize::from(each_time);
            self.tried.push(home.clone());
            match discovery::list_home_set(self.t, &home, &principal).await {
                Ok(listing) => {
                    self.answered = true;
                    self.patience.answered(listing.own);
                    if !listing.calendars.is_empty() {
                        self.filled.insert(home.clone());
                    }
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
                Err(error @ CoreError::RateLimited { .. }) => return Err(error),
                Err(error) => {
                    let refused = matches!(error, CoreError::NeedsReauth);
                    let hangs = matches!(error, CoreError::Offline);
                    if hangs {
                        self.patience.timed_out();
                    }
                    tracing::warn!(
                        connection_id = self.connection.id,
                        %error,
                        "calendar connection did not list its calendars"
                    );
                    self.failed = true;
                    if is_kept {
                        kept_says = false;
                        if hangs || refused {
                            self.kept_failed = Some(error);
                            return Ok(());
                        }
                        break;
                    }
                    if hangs || refused {
                        self.away.push((home, refused));
                    }
                    slow |= each_time && hangs;
                }
            }
        }
        // One that keeps every check waiting is asked less often.
        if self.listing.is_some() && !slow {
            last.failed = None;
        }
        self.last = Some(last);
        self.check.known.last = Some(last);
        if self.failed {
            // One in use that fails says nothing of the others.
            if which == Homes::All || self.asked_all() || !kept_says {
                self.check.known.last_of_all = Some(self.failed_of_all());
            }
        } else if self.asked_all() {
            let own_filled = kept.is_some_and(|kept| self.filled.contains(&kept));
            self.check.known.last_of_all = Some(LastOfAll {
                at: self.now,
                whole: self.whole() && own_filled,
                failed: None,
            });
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
            self.keep_home(&home, self.own.is_some()).await?;
            self.check.known.homes[..=at].rotate_right(1);
        }
        Ok(())
    }

    /// That the lists of all home sets failed in this check.
    fn failed_of_all(&self) -> LastOfAll {
        let before = self.before_of_all.and_then(|last| last.failed);
        LastOfAll {
            at: self.now,
            whole: false,
            failed: Some(ListFailures::after(before)),
        }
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
        match self.ask(calendar).await {
            Ok(Ok((status, _))) => {
                self.is_missing(calendar, status).await?;
            }
            // What is to go up waits for its home set.
            Ok(Err(_)) => return Ok(true),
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
        let (status, item) = match self.ask(calendar).await? {
            Ok(said) => said,
            Err(why) => return Ok(Said::LeftOut(why)),
        };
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
                self.filled.clear();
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
        // The home sets not in use are for a check with the app in front: the
        // calendar only sits this one out.
        if self.check.background
            && !self.failed
            && !self.asked_all()
            && self.asked != Some(Asked::Unknown)
        {
            return Ok(true);
        }
        let missing = self.asked != Some(Asked::Unknown) && {
            let helps = self
                .check
                .known
                .last_of_all
                .is_none_or(|last| last.whole || self.now - last.at >= last.wait_ms());
            if helps && !self.failed && !self.asked_all() {
                self.read(Homes::All).await?;
                match self.kept_failed.take() {
                    Some(error @ CoreError::NeedsReauth) => return Err(error),
                    Some(_) => self.timed_out = true,
                    None => {}
                }
            }
            self.asked_all()
                && self.whole()
                && self.is_filled(calendar)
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
            if !self.is_filled(calendar) || self.check.known.unlisted.contains(&calendar.id) {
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
        // Without any answer it wasn't the list or the principal that failed.
        if self.unnamed {
            let unnamed = &mut self.check.known.unnamed;
            if self.answered {
                let before = unnamed.map(|(_, failed)| failed);
                *unnamed = Some((self.now, ListFailures::after(before)));
            } else {
                unnamed.get_or_insert((self.now, ListFailures::NONE));
            }
        }
        if self.timed_out && self.answered {
            self.check.known.last = Some(LastList::failed(self.now, self.before));
            self.check.known.last_of_all = Some(self.failed_of_all());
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
