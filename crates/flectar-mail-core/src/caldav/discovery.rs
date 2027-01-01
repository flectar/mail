//! Bootstrap: from a base URL to the list of VEVENT-capable collections.
//! current-user-principal -> calendar-home-set -> Depth:1 listing (RFC 4791),
//! with two shortcuts: a pasted URL that already is a calendar collection is
//! used directly, and a bare host tries /.well-known/caldav (RFC 6764).

use super::origins::may_hold_home_set;
use super::xml;
use super::{Transport, err};
use crate::error::{CoreError, Result};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct DiscoveredCalendar {
    /// Absolute collection URL.
    pub url: String,
    pub display_name: Option<String>,
    pub color: Option<String>,
    pub rights: Rights,
}

#[derive(Debug, Clone)]
pub struct Discovery {
    pub principal_url: Option<String>,
    pub home_set_url: String,
    /// The server says that home set is the user's own.
    pub is_own: bool,
    pub calendars: Vec<DiscoveredCalendar>,
    /// Home sets that didn't list all their calendars now: nothing says that
    /// a calendar in one of them is gone.
    pub unread: Vec<String>,
}

/// The home sets a principal names (see [`home_sets`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NamedHomes {
    /// In its order, each once.
    pub homes: Vec<String>,
    /// Those on a host that the password doesn't go to.
    pub left_out: Vec<String>,
    /// The answer came to its end.
    pub whole: bool,
}

impl NamedHomes {
    /// Add `home`, named at `principal` after the first. It counts only on
    /// the principal's host or the first one's, as the password goes to no
    /// more than those two.
    pub fn add(&mut self, principal: &url::Url, home: &url::Url) {
        let named = super::collection_identity(home.as_str());
        if self
            .homes
            .iter()
            .any(|known| super::collection_identity(known) == named)
        {
            return;
        }
        let reached = home.origin() == principal.origin()
            || self
                .homes
                .first()
                .is_some_and(|first| same_origin(first, home.as_str()));
        if reached {
            self.homes.push(home.to_string());
        } else {
            self.left_out.push(home.to_string());
        }
    }

    /// What may have collections that nothing lists: the home sets left out,
    /// and after an answer that was cut off, any on the hosts in reach.
    pub fn unread(&self, principal: &str) -> Vec<String> {
        let mut unread = self.left_out.clone();
        if !self.whole {
            for reached in self
                .homes
                .first()
                .map(String::as_str)
                .iter()
                .chain(&[principal])
            {
                unread.extend(resolve(reached, "/"));
            }
        }
        unread
    }
}

/// Whether to go on to the next home set of a principal. One that hangs
/// takes as long as a request may, so the first ends it, unless the user's
/// own may be still to come: then the second does.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Patience {
    /// One answered that is the user's own, as far as the server says.
    settled: bool,
    timeouts: u8,
}

impl Patience {
    /// A home set answered, and whether it is the user's own.
    pub fn answered(&mut self, own: Option<bool>) {
        self.settled |= own != Some(false);
    }

    pub fn timed_out(&mut self) {
        self.timeouts += 1;
    }

    pub fn is_over(self) -> bool {
        self.timeouts > u8::from(!self.settled)
    }
}

/// The lists of a principal's home sets, the user's own first, for a
/// discovery of calendars or address books.
pub(crate) struct HomeLists<L> {
    /// The home sets still to ask, the next last.
    left: Vec<String>,
    /// The first the principal named.
    first: String,
    /// The one the connection keeps, when there is one and it is named.
    kept: Option<String>,
    /// Whether a list is of the user's own home set, when the server says.
    is_own: fn(&L) -> Option<bool>,
    answers: Vec<(String, Result<L>)>,
    patience: Patience,
}

/// What [`HomeLists`] come to.
pub(crate) struct Chosen<L> {
    /// The home set to keep, the user's own as far as that can be told.
    pub home: String,
    /// The server says it is the user's own.
    pub is_own: bool,
    /// Those that came, of `home` first if it did.
    pub lists: Vec<L>,
    /// The home sets that didn't list what they have.
    pub unread: Vec<String>,
}

impl<L> HomeLists<L> {
    /// Of `homes`, for a connection that keeps the one at `kept`. None when
    /// there are none.
    pub fn of(
        homes: Vec<String>,
        kept: Option<&str>,
        is_own: fn(&L) -> Option<bool>,
    ) -> Option<Self> {
        let first = homes.first()?.clone();
        let mut left = homes;
        let kept = kept.map(super::collection_identity).and_then(|kept| {
            let is_kept = |home: &String| super::collection_identity(home) == kept;
            let at = left.iter().position(is_kept)?;
            // What the connection has comes first.
            left[..=at].rotate_right(1);
            Some(left[0].clone()).filter(|home| same_origin(home, &first))
        });
        left.reverse();
        Some(Self {
            left,
            first,
            kept,
            is_own,
            answers: Vec::new(),
            patience: Patience::default(),
        })
    }

    /// The next home set to ask.
    pub fn pop(&mut self) -> Option<String> {
        if self.patience.is_over() {
            return None;
        }
        self.left.pop()
    }

    /// What `home` answered. Only a server that asks to wait ends it all.
    pub fn put(&mut self, home: String, answer: Result<L>) -> Result<()> {
        match &answer {
            Ok(list) => self.patience.answered((self.is_own)(list)),
            Err(CoreError::Offline) => self.patience.timed_out(),
            Err(CoreError::RateLimited { .. }) => return answer.map(|_| ()),
            Err(_) => {}
        }
        self.answers.push((home, answer));
        Ok(())
    }

    /// The home set to keep and the lists that came. Fails when none did.
    pub fn choose(self) -> Result<Chosen<L>> {
        let is_own = self.is_own;
        let own = self.answers.iter().find(|(home, answer)| {
            same_origin(home, &self.first)
                && answer.as_ref().is_ok_and(|list| is_own(list) == Some(true))
        });
        // When the server says that all the others are somebody else's, the
        // user's own is one that didn't answer.
        let away = || {
            let somebody_elses = |list: &L| is_own(list) == Some(false);
            if !self
                .answers
                .iter()
                .all(|(_, answer)| answer.as_ref().map_or(true, somebody_elses))
            {
                return None;
            }
            self.answers
                .iter()
                .filter(|(_, answer)| answer.is_err())
                .map(|(home, _)| home)
                .chain(self.left.iter().rev())
                .find(|home| same_origin(home, &self.first))
                .cloned()
        };
        // Where the server doesn't say whose they are, it is the first.
        let unsaid = || {
            let (home, answer) = self.answers.iter().find(|(home, _)| *home == self.first)?;
            let unsaid = answer.as_ref().is_ok_and(|list| is_own(list).is_none());
            unsaid.then(|| home.clone())
        };
        let own = own.map(|(home, _)| home.clone());
        let is_own = own.is_some();
        let home = own
            .or_else(unsaid)
            .or_else(|| self.kept.clone())
            .or_else(away)
            .unwrap_or_else(|| self.first.clone());
        let mut lists = Vec::new();
        let mut unread: Vec<String> = Vec::new();
        let mut failure = None;
        for (asked, answer) in self.answers {
            match answer {
                Ok(list) if asked == home => lists.insert(0, list),
                Ok(list) => lists.push(list),
                Err(error) => {
                    tracing::warn!(%error, "a home set did not list what it has");
                    failure.get_or_insert(error);
                    unread.push(asked);
                }
            }
        }
        unread.extend(self.left.into_iter().rev());
        if lists.is_empty() {
            return Err(failure.unwrap_or(CoreError::Offline));
        }
        Ok(Chosen {
            home,
            is_own,
            lists,
            unread,
        })
    }
}

/// Resolve a (possibly relative) href against the URL it came from, whose
/// origin it must not leave.
pub fn resolve(base: &str, href: &str) -> Result<String> {
    let (base, joined) = join(base, href)?;
    if joined.origin() != base.origin() {
        return Err(err(
            "calendar href changed origin; refusing to forward credentials",
        ));
    }
    Ok(joined.to_string())
}

/// Resolve the home set the principal at `principal` names, which may be on
/// another host (see [`may_hold_home_set`]).
fn resolve_home_set(principal: &str, href: &str) -> Result<String> {
    let (principal, home_set) = join(principal, href)?;
    if !may_hold_home_set(&principal, &home_set) {
        return Err(err(
            "calendar href changed origin; refusing to forward credentials",
        ));
    }
    Ok(home_set.to_string())
}

fn join(base: &str, href: &str) -> Result<(url::Url, url::Url)> {
    let base = super::http::validated_dav_url(base)?;
    let joined = base
        .join(href)
        .map_err(|e| err(format!("bad calendar href: {e}")))?;
    super::http::validated_dav_url(joined.as_str())?;
    Ok((base, joined))
}

/// PROPFIND `url`. `step` names what is there, such as the principal, in the
/// error, which leaves the address out.
async fn propfind(
    t: &dyn Transport,
    step: &str,
    url: &str,
    depth: &str,
    body: String,
) -> Result<xml::Multistatus> {
    let resp = t
        .request("PROPFIND", url, Some(depth), &[], Some(body))
        .await?;
    if resp.status != 207 {
        return Err(err(propfind_error_message(
            step,
            url,
            resp.status,
            &resp.body,
        )));
    }
    xml::parse_multistatus(&resp.body)
}

/// Google's reply is quoted, as it says which API is off. Another server's
/// may name the calendar's path.
fn propfind_error_message(step: &str, url: &str, status: u16, body: &str) -> String {
    if !url.starts_with(super::GOOGLE_CALDAV_BASE) {
        return format!("PROPFIND {step}: HTTP {status}");
    }
    let detail = response_excerpt(body);
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(" Google response: {detail}")
    };
    match status {
        403 => format!(
            "Enable CalDAV API (caldav.googleapis.com) in the OAuth project's Google Cloud API Library; Google rejected calendar access with HTTP 403.{suffix}"
        ),
        404 => format!(
            "Google could not find this calendar (HTTP 404). Use the account's primary Google email as its Calendar ID and confirm Calendar is available for that user.{suffix}"
        ),
        500..=599 => format!(
            "Google Calendar is temporarily unavailable (HTTP {status}). Retry automatically or try again later.{suffix}"
        ),
        _ => format!("Google CalDAV PROPFIND failed with HTTP {status}.{suffix}"),
    }
}

fn response_excerpt(body: &str) -> String {
    const MAX_CHARS: usize = 240;
    crate::http_body::single_line_excerpt(body, MAX_CHARS)
}

/// How a CalDAV server schedules for the account (RFC 6638): whether it
/// sends attendees' answers itself, and the addresses it does that for.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Scheduling {
    pub auto_schedule: bool,
    /// Lowercase email addresses from the principal's
    /// calendar-user-address-set.
    pub addresses: Vec<String>,
}

impl Scheduling {
    /// The server tells the organizer when `attendee` changes their answer
    /// in their own copy.
    pub fn answers_for(&self, attendee: &str) -> bool {
        self.auto_schedule && self.knows(attendee)
    }

    /// `address` is one the server knows as the user's.
    pub fn knows(&self, address: &str) -> bool {
        let address = address.trim();
        self.addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(address))
    }
}

/// Ask whether the server schedules: `calendar-auto-schedule` in the DAV
/// header of a calendar's OPTIONS (RFC 6638 §2), and the principal's
/// calendar-user-address-set (§2.4.1), the addresses it schedules for.
pub async fn scheduling(
    t: &dyn Transport,
    calendar_url: &str,
    principal_url: Option<&str>,
) -> Result<Scheduling> {
    let options = t.request("OPTIONS", calendar_url, None, &[], None).await?;
    let auto_schedule = options.dav.as_deref().is_some_and(|features| {
        features.split(',').any(|feature| {
            feature
                .trim()
                .eq_ignore_ascii_case("calendar-auto-schedule")
        })
    });
    let Some(principal_url) = principal_url.filter(|_| auto_schedule) else {
        return Ok(Scheduling {
            auto_schedule,
            addresses: Vec::new(),
        });
    };
    let ms = propfind(
        t,
        "principal",
        principal_url,
        "0",
        xml::propfind_scheduling(),
    )
    .await?;
    let addresses = ms
        .items
        .iter()
        .flat_map(|item| &item.calendar_user_addresses)
        .filter_map(|href| {
            let href = href.trim();
            href.get(..7)
                .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
                .map(|_| href[7..].trim().to_ascii_lowercase())
        })
        .collect();
    Ok(Scheduling {
        auto_schedule,
        addresses,
    })
}

/// What the user may do with a calendar's events (see [`access`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Access {
    /// The user may change them (RFC 3744 §3.1: write, write-content or
    /// all), or the server didn't say.
    pub writable: bool,
    /// The user's own calendar, shared with no one: what it keeps of an
    /// event is the user's alone.
    pub private: bool,
}

/// Ask what the user may do with the calendar at `calendar_url`: whose it
/// is (RFC 3744 §5.1), the user's privileges (§5.4) and whether it's
/// shared (see [`xml::DavItem::shared`]). The user is the principal the
/// server names, else `principal_url`. A calendar whose owner the server
/// doesn't name counts as another's.
pub async fn access(
    t: &dyn Transport,
    calendar_url: &str,
    principal_url: Option<&str>,
) -> Result<Access> {
    let ms = propfind(t, "calendar", calendar_url, "0", xml::propfind_access()).await?;
    let Some(item) = ms.items.first() else {
        return Ok(Access::default());
    };
    let rights = Rights::of(item, calendar_url, principal_url);
    Ok(Access {
        writable: rights.writable != Some(false),
        private: !item.shared && rights.shared_in == Some(false),
    })
}

/// Whose a calendar is and whether the user may change its events, as the
/// server answers a PROPFIND of it (RFC 3744 §5.1, §5.4). Each is None when
/// the server didn't say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rights {
    /// The user may change its events: write, write-content or all (RFC 3744
    /// §3.1).
    pub writable: Option<bool>,
    /// The user may take events out of it, as deleting one takes the right to
    /// remove it from the calendar and changing one doesn't (RFC 3744 §3.10
    /// and appendix B).
    pub removes: Option<bool>,
    /// Another's calendar, shared with the user: the owner it names isn't
    /// the user.
    pub shared_in: Option<bool>,
}

impl Rights {
    /// From `item`, the server's answer for the calendar at `calendar_url`.
    /// The user is the principal the server names, else `principal_url`.
    pub fn of(item: &xml::DavItem, calendar_url: &str, principal_url: Option<&str>) -> Self {
        let may = |names: &[&str]| {
            let privileges = item.privileges.as_ref()?;
            Some(privileges.iter().any(|one| names.contains(&one.as_str())))
        };
        let writable = may(&["write", "write-content", "all"]);
        // A server can let the user delete events without listing `unbind`, so
        // that it is missing counts only where `bind` is listed, its
        // counterpart for adding events, or where no event can be changed.
        let removes = may(&["write", "unbind", "all", "remove-resource"])
            .zip(writable)
            .zip(may(&["bind"]))
            .map(|((removes, writable), binds)| removes || (writable && !binds));
        let user = item.current_user_principal.as_deref().or(principal_url);
        let shared_in = item
            .owner
            .as_deref()
            .zip(user)
            .map(|(owner, user)| !same_resource(calendar_url, owner, user));
        Self {
            writable,
            removes,
            shared_in,
        }
    }
}

/// Whether `a` and `b` are on the same host.
pub(crate) fn same_origin(a: &str, b: &str) -> bool {
    let origin = |url: &str| url::Url::parse(url).ok().map(|url| url.origin());
    origin(a) == origin(b)
}

/// Whether `a` and `b`, hrefs from `base`, name the same resource: the same
/// path, however its characters are escaped, with or without a slash at the
/// end. A principal found on the server the user entered counts as the one
/// the home set's host names by the same path (see [`may_hold_home_set`]).
pub(crate) fn same_resource(base: &str, a: &str, b: &str) -> bool {
    let key = |href: &str| {
        let (base, url) = join(base, href).ok()?;
        let path = percent_encoding::percent_decode_str(url.path())
            .decode_utf8_lossy()
            .trim_end_matches('/')
            .to_owned();
        may_hold_home_set(&url, &base).then_some(path)
    };
    key(a).is_some_and(|a| key(b).is_some_and(|b| a == b))
}

/// Whether `url`, the address of a calendar or an address book, names one of
/// `owners`, accounts of its server, as whose it is. Servers list what is
/// shared with a user along with their own. Stalwart keeps what an account
/// has in a folder of its name, and Cyrus what is shared with a user among
/// the user's own, each as `owner.name`.
pub(crate) fn belongs_to(url: &str, owners: &[String]) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    let named = |name: &str| owners.iter().any(|owner| owner.eq_ignore_ascii_case(name));
    url.path_segments().into_iter().flatten().any(|segment| {
        let segment = percent_encoding::percent_decode_str(segment).decode_utf8_lossy();
        named(&segment)
            || segment
                .rsplit_once('.')
                .is_some_and(|(owner, _)| named(owner))
    })
}

/// Whether the server keeps a Schedule-Tag for the event at `url` (RFC 6638
/// §3.2.10): one that changes it only for what changes the meeting.
pub async fn keeps_schedule_tag(t: &dyn Transport, url: &str) -> Result<bool> {
    let ms = propfind(t, "event", url, "0", xml::propfind_schedule_tag()).await?;
    Ok(ms.items.iter().any(|item| item.schedule_tag.is_some()))
}

/// Full discovery from `base_url`. Connection test = this succeeding with at
/// least one usable collection.
pub async fn discover(t: &dyn Transport, base_url: &str) -> Result<Discovery> {
    discover_again(t, base_url, None).await
}

/// As [`discover`], for a connection that keeps the home set at `kept`.
pub async fn discover_again(
    t: &dyn Transport,
    base_url: &str,
    kept: Option<&str>,
) -> Result<Discovery> {
    super::http::validated_dav_url(base_url)?;
    // Shortcut: the URL is itself a calendar collection.
    if let Ok(ms) = propfind(t, "address", base_url, "0", xml::propfind_collections()).await
        && let Some(item) = ms.items.first()
        && item.is_vevent_calendar()
    {
        return Ok(Discovery {
            principal_url: None,
            home_set_url: base_url.to_string(),
            is_own: false,
            calendars: vec![DiscoveredCalendar {
                url: base_url.to_string(),
                display_name: item.displayname.clone(),
                color: item.color.clone(),
                rights: Rights::of(item, base_url, None),
            }],
            unread: Vec::new(),
        });
    }

    // Find the principal: the given URL first, then /.well-known/caldav.
    let mut principal: Option<String> = None;
    for candidate in [
        base_url.to_string(),
        resolve(base_url, "/.well-known/caldav")?,
    ] {
        match propfind(t, "address", &candidate, "0", xml::propfind_principal()).await {
            Ok(ms) => {
                if let Some(p) = ms
                    .items
                    .iter()
                    .find_map(|i| i.current_user_principal.clone())
                {
                    principal = Some(resolve(&candidate, &p)?);
                    break;
                }
            }
            Err(crate::error::CoreError::NeedsReauth) => {
                return Err(crate::error::CoreError::NeedsReauth);
            }
            Err(_) => continue,
        }
    }
    let principal = principal.ok_or_else(|| err("no current-user-principal found"))?;

    // Principal -> calendar home sets -> collections.
    let named = home_sets(t, &principal).await?;
    let mut unread = named.unread(&principal);
    let first = named
        .homes
        .first()
        .ok_or_else(|| err("no calendar-home-set on principal"))?;
    t.follow_home_set(first)?;
    let mut lists = HomeLists::of(named.homes, kept, |listing: &Listing| listing.own)
        .ok_or_else(|| err("no calendar-home-set on principal"))?;
    while let Some(home) = lists.pop() {
        let listing = list_home_set(t, &home, &principal).await;
        lists.put(home, listing)?;
    }
    let chosen = lists.choose()?;
    unread.extend(chosen.unread);
    let mut calendars: Vec<DiscoveredCalendar> = chosen
        .lists
        .into_iter()
        .flat_map(|listing| listing.calendars)
        .collect();
    let mut found = HashSet::new();
    calendars.retain(|calendar| found.insert(super::collection_identity(&calendar.url)));
    if calendars.is_empty() {
        return Err(err("no calendars found on the server"));
    }
    Ok(Discovery {
        principal_url: Some(principal),
        home_set_url: chosen.home,
        is_own: chosen.is_own,
        calendars,
        unread,
    })
}

/// The home sets the principal at `principal` names, in its order, which
/// means nothing (RFC 4791 §6.2.1).
pub(crate) async fn home_sets(t: &dyn Transport, principal: &str) -> Result<NamedHomes> {
    let resp = t
        .request(
            "PROPFIND",
            principal,
            Some("0"),
            &[],
            Some(xml::propfind_home_set()),
        )
        .await?;
    if resp.status != 207 {
        return Err(err(format!("PROPFIND principal: HTTP {}", resp.status)));
    }
    let ms = xml::parse_multistatus(&resp.body)?;
    let mut named = NamedHomes {
        whole: ms.complete,
        ..NamedHomes::default()
    };
    for href in ms.items.iter().flat_map(|item| &item.calendar_home_sets) {
        if named.homes.is_empty() {
            named.homes.push(resolve_home_set(principal, href)?);
            continue;
        }
        let (principal, home) = join(principal, href)?;
        named.add(&principal, &home);
    }
    Ok(named)
}

/// What the server lists in a home set, or in several.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// The calendars that hold events.
    pub calendars: Vec<DiscoveredCalendar>,
    /// Everything listed, by [`super::collection_identity`].
    items: HashMap<String, xml::DavItem>,
    /// Nothing says that something is left out: each answer came to its end,
    /// has the home set itself as RFC 4918 §10.2 asks for, and no entry
    /// failed.
    pub whole: bool,
    /// How many bytes the answers took.
    pub size: usize,
    /// Whether the home set is the user's own, when the server says whose it
    /// is (DAV:owner, RFC 3744 §5.1).
    pub own: Option<bool>,
}

impl Listing {
    /// Whether the list has the collection at `url`, as whatever it is.
    pub fn names(&self, url: &str) -> bool {
        self.items.contains_key(&super::collection_identity(url))
    }

    /// What the server says of the collection at `url`.
    pub fn item(&self, url: &str) -> Option<&xml::DavItem> {
        self.items
            .get(&super::collection_identity(url))
            .filter(|item| (200..300).contains(&item.status))
    }

    /// Go on with what `further` lists, another home set. What both have
    /// stays as it is here.
    pub fn go_on(&mut self, further: Self) {
        self.calendars
            .extend(further.calendars.into_iter().filter(|calendar| {
                !self
                    .items
                    .contains_key(&super::collection_identity(&calendar.url))
            }));
        for (identity, item) in further.items {
            self.items.entry(identity).or_insert(item);
        }
        self.whole &= further.whole;
        self.size += further.size;
    }
}

/// List what the home set at `home` of the principal at `principal` has. A
/// calendar on another host fails the list, as the password must not go
/// there.
pub async fn list_home_set(t: &dyn Transport, home: &str, principal: &str) -> Result<Listing> {
    let resp = t
        .request(
            "PROPFIND",
            home,
            Some("1"),
            &[],
            Some(xml::propfind_collections()),
        )
        .await?;
    if resp.status != 207 {
        return Err(err(format!("PROPFIND home set: HTTP {}", resp.status)));
    }
    let ms = xml::parse_multistatus(&resp.body)?;
    let mut listing = Listing {
        whole: ms.complete,
        size: resp.body.len(),
        ..Listing::default()
    };
    let mut has_home = false;
    for item in ms.items {
        if item.href.is_empty() {
            listing.whole = false;
            continue;
        }
        listing.whole &= (200..300).contains(&item.status);
        let is_home = same_resource(home, &item.href, home);
        has_home |= is_home;
        let url = match resolve(home, &item.href) {
            Ok(url) => url,
            Err(error) if item.is_vevent_calendar() => return Err(error),
            Err(_) => {
                listing.whole = false;
                continue;
            }
        };
        let rights = Rights::of(&item, &url, Some(principal));
        if is_home {
            listing.own = rights.shared_in.map(|shared| !shared);
        }
        if item.is_vevent_calendar() {
            listing.calendars.push(DiscoveredCalendar {
                rights,
                url: url.clone(),
                display_name: item.displayname.clone(),
                color: item.color.clone(),
            });
        }
        listing.items.insert(super::collection_identity(&url), item);
    }
    listing.whole &= has_home;
    // What is in somebody else's home set is theirs too, where the server
    // doesn't say it of each calendar.
    if listing.own == Some(false) {
        for calendar in &mut listing.calendars {
            calendar.rights.shared_in.get_or_insert(true);
        }
    }
    Ok(listing)
}

/// Validate and describe a calendar collection whose URL is already known.
///
/// Google documents `/{calendar_id}/events` as a calendar collection entry
/// point, but its Depth:0 response does not consistently repeat the CalDAV
/// `calendar` resource type. A successful property response is sufficient in
/// this case; requiring generic principal discovery after it rejects a valid
/// Google collection with a misleading `no current-user-principal` error.
pub async fn discover_known_collection(t: &dyn Transport, url: &str) -> Result<Discovery> {
    super::http::validated_dav_url(url)?;
    let ms = propfind(t, "calendar", url, "0", xml::propfind_collections()).await?;
    let item = ms
        .items
        .iter()
        .find(|item| (200..300).contains(&item.status))
        .ok_or_else(|| err("calendar collection returned no successful properties"))?;
    Ok(Discovery {
        principal_url: None,
        home_set_url: url.to_string(),
        is_own: false,
        calendars: vec![DiscoveredCalendar {
            url: url.to_string(),
            display_name: item.displayname.clone(),
            color: item.color.clone(),
            rights: Rights::of(item, url, None),
        }],
        unread: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caldav::http::{DavResponse, MockTransport};

    fn ms(body: &str) -> DavResponse {
        DavResponse {
            dav: None,
            status: 207,
            etag: None,
            body: body.into(),
        }
    }

    const PRINCIPAL: &str = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principals/me/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
    const HOME: &str = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/principals/me/</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>/cal/me/</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
    const COLLECTIONS: &str = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/cal/me/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response><d:response><d:href>/cal/me/work/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Work</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
    const NOT_A_CALENDAR: &str = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;

    #[tokio::test]
    async fn asks_whether_the_server_schedules_and_for_whom() {
        let options = |features: &str| DavResponse {
            status: 200,
            dav: Some(features.into()),
            ..Default::default()
        };
        let addresses = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/principals/me/</d:href><d:propstat><d:prop><c:calendar-user-address-set><d:href>MAILTO:Me@Example.com</d:href><d:href>/principals/me/</d:href></c:calendar-user-address-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let calendar = "https://dav.example.com/cal/me/work/";
        let principal = Some("https://dav.example.com/principals/me/");
        let t = MockTransport::new(vec![
            options("1, 2, access-control, calendar-access, calendar-auto-schedule"),
            ms(addresses),
        ]);
        let found = scheduling(&t, calendar, principal).await.unwrap();
        assert!(found.auto_schedule);
        assert_eq!(found.addresses, ["me@example.com"]);
        assert!(found.answers_for("ME@example.com"));
        assert!(!found.answers_for("alias@example.com"));
        let seen: Vec<(String, String)> = t
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|(method, url, _)| (method.clone(), url.clone()))
            .collect();
        assert_eq!(seen[0], ("OPTIONS".to_string(), calendar.to_string()));
        assert_eq!(seen[1].0, "PROPFIND");

        // A server that doesn't schedule isn't asked for addresses.
        let t = MockTransport::new(vec![options("1, 2, 3, calendar-access, addressbook")]);
        let found = scheduling(&t, calendar, principal).await.unwrap();
        assert_eq!(found, Scheduling::default());
        assert!(!found.answers_for("me@example.com"));
    }

    /// As servers list a user's rights to a calendar: a privilege that holds
    /// others with or without those (RFC 3744 §5.4), and their own beside
    /// them.
    #[test]
    fn changing_events_and_taking_them_out_are_rights_apart() {
        const FULL: &[&str] = &["all", "read", "write", "write-properties", "write-content"];
        const PARTS: &[&str] = &[
            "read",
            "bind",
            "unbind",
            "write-properties",
            "write-content",
        ];
        for (privileges, writable, removes) in [
            (FULL, true, true),
            (PARTS, true, true),
            (&["read", "write"], true, true),
            (&["all"], true, true),
            // Adds and changes events, and no more.
            (
                &["read", "bind", "write-content", "write-properties"],
                true,
                false,
            ),
            (&["read", "bind", "write-content"], true, false),
            // Doesn't tell adding and taking out apart from changing.
            (&["read", "write-content"], true, true),
            // Takes events out by a right of the server's own.
            (&["read", "write-content", "remove-resource"], true, true),
            (
                &["read", "bind", "write-content", "remove-resource"],
                true,
                true,
            ),
            // Only takes away, or only reads.
            (&["read", "unbind"], false, true),
            (&["read", "read-free-busy"], false, false),
            (&[], false, false),
        ] {
            let item = xml::DavItem {
                privileges: Some(privileges.iter().map(|one| one.to_string()).collect()),
                ..Default::default()
            };
            let rights = Rights::of(&item, "https://dav.example.com/cal/me/work/", None);
            let expected = (Some(writable), Some(removes));
            assert_eq!(
                (rights.writable, rights.removes),
                expected,
                "{privileges:?}"
            );
        }
        // No word on them says nothing.
        let rights = Rights::of(&xml::DavItem::default(), "https://dav.example.com/", None);
        assert_eq!(rights, Rights::default());
    }

    #[tokio::test]
    async fn asks_whose_a_calendar_is_and_what_the_user_may_do() {
        let calendar = "https://dav.example.com/cal/me/work/";
        let principal = Some("https://dav.example.com/principals/me/");
        let answer = |props: &str| {
            ms(&format!(
                r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:response><d:href>/cal/me/work/</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
            ))
        };
        let owner = |href: &str| format!("<d:owner><d:href>{href}</d:href></d:owner>");
        let user =
            "<d:current-user-principal><d:href>/principals/me</d:href></d:current-user-principal>";
        let may = |privileges: &[&str]| {
            let privileges: String = privileges
                .iter()
                .map(|privilege| format!("<d:privilege><d:{privilege}/></d:privilege>"))
                .collect();
            format!("<d:current-user-privilege-set>{privileges}</d:current-user-privilege-set>")
        };
        let cases = [
            // The user's, however the server spells the principal.
            (
                format!(
                    "{}{user}{}",
                    owner("/principals/%6De/"),
                    may(&["read", "write"])
                ),
                Access {
                    writable: true,
                    private: true,
                },
            ),
            // The principal found when the account was set up, and no
            // word on privileges.
            (
                owner("/principals/me/"),
                Access {
                    writable: true,
                    private: true,
                },
            ),
            (
                format!("{}{}", owner("/principals/me/"), may(&["all"])),
                Access {
                    writable: true,
                    private: true,
                },
            ),
            (
                format!(
                    "{}{}",
                    owner("/principals/me/"),
                    may(&["read", "write-content"])
                ),
                Access {
                    writable: true,
                    private: true,
                },
            ),
            // Another's, or the user's shared, or owned by no one named.
            (
                format!("{}{user}", owner("/principals/them/")),
                Access {
                    writable: true,
                    private: false,
                },
            ),
            (
                format!(
                    "{}<d:resourcetype><d:collection/><cs:shared/></d:resourcetype>",
                    owner("/principals/me/")
                ),
                Access {
                    writable: true,
                    private: false,
                },
            ),
            (
                user.to_owned(),
                Access {
                    writable: true,
                    private: false,
                },
            ),
            // Only to read.
            (
                format!("{}{}", owner("/principals/me/"), may(&["read", "read-acl"])),
                Access {
                    writable: false,
                    private: true,
                },
            ),
        ];
        for (props, expected) in cases {
            let t = MockTransport::new(vec![answer(&props)]);
            assert_eq!(
                access(&t, calendar, principal).await.unwrap(),
                expected,
                "{props}"
            );
            let seen = t.seen.lock().unwrap();
            assert_eq!(seen[0].0, "PROPFIND");
            assert_eq!(seen[0].1, calendar);
        }
        // Without a principal from anywhere, nothing is the user's.
        let t = MockTransport::new(vec![answer(&owner("/principals/me/"))]);
        assert!(!access(&t, calendar, None).await.unwrap().private);
    }

    #[tokio::test]
    async fn a_refused_request_keeps_its_address_out_of_the_error() {
        // What sabre/dav answers names the calendar's path.
        let reply = r#"<?xml version="1.0" encoding="utf-8"?>
<d:error xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns">
  <s:exception>Sabre\DAV\Exception\NotFound</s:exception>
  <s:message>Could not find node at path: calendars/me/work</s:message>
</d:error>"#;
        let t = MockTransport::new(vec![DavResponse {
            status: 404,
            body: reply.into(),
            ..Default::default()
        }]);
        let calendar = "https://dav.example.com/calendars/me/work/?sync=hidden";
        let refused = propfind(&t, "calendar", calendar, "0", String::new()).await;
        assert_eq!(
            refused.err().unwrap().to_string(),
            "caldav error: PROPFIND calendar: HTTP 404"
        );
    }

    #[tokio::test]
    async fn asks_whether_an_event_keeps_a_schedule_tag() {
        let event = "https://dav.example.com/cal/me/work/a.ics";
        let answer = |props: &str| {
            ms(&format!(
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/cal/me/work/a.ics</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
            ))
        };
        let t = MockTransport::new(vec![
            answer(r#"<d:getetag>"1"</d:getetag><c:schedule-tag>"7"</c:schedule-tag>"#),
            answer(r#"<d:getetag>"1"</d:getetag>"#),
        ]);
        assert!(keeps_schedule_tag(&t, event).await.unwrap());
        assert!(!keeps_schedule_tag(&t, event).await.unwrap());
    }

    #[tokio::test]
    async fn full_discovery_chain() {
        let t = MockTransport::new(vec![
            ms(NOT_A_CALENDAR), // direct-collection probe: not a calendar
            ms(PRINCIPAL),
            ms(HOME),
            ms(COLLECTIONS),
        ]);
        let d = discover(&t, "https://dav.example.com/").await.unwrap();
        assert_eq!(
            d.principal_url.as_deref(),
            Some("https://dav.example.com/principals/me/")
        );
        assert_eq!(d.home_set_url, "https://dav.example.com/cal/me/");
        assert_eq!(d.calendars.len(), 1);
        assert_eq!(d.calendars[0].url, "https://dav.example.com/cal/me/work/");
        assert_eq!(d.calendars[0].display_name.as_deref(), Some("Work"));
    }

    #[tokio::test]
    async fn discovery_tells_whose_each_calendar_is_and_what_the_user_may_do() {
        let shared = COLLECTIONS.replace(
            "<d:displayname>Work</d:displayname>",
            "<d:displayname>Work</d:displayname>\
             <d:current-user-privilege-set><d:privilege><d:read/></d:privilege></d:current-user-privilege-set>\
             <d:owner><d:href>/principals/alice/</d:href></d:owner>",
        );
        for (collections, rights) in [
            (
                shared.as_str(),
                Rights {
                    writable: Some(false),
                    removes: Some(false),
                    shared_in: Some(true),
                },
            ),
            (COLLECTIONS, Rights::default()),
        ] {
            let t = MockTransport::new(vec![
                ms(NOT_A_CALENDAR),
                ms(PRINCIPAL),
                ms(HOME),
                ms(collections),
            ]);
            let d = discover(&t, "https://dav.example.com/").await.unwrap();
            assert_eq!(d.calendars[0].rights, rights);
        }
    }

    #[tokio::test]
    async fn every_home_set_within_reach_is_listed() {
        let homes = HOME.replace(
            "<d:href>/cal/me/</d:href>",
            "<d:href>/cal/me/</d:href><d:href>/cal/team/</d:href>\
             <d:href>https://calendars.example.net/me/</d:href>",
        );
        assert_ne!(homes, HOME);
        let t = MockTransport::new(vec![
            ms(NOT_A_CALENDAR),
            ms(PRINCIPAL),
            ms(&homes),
            ms(COLLECTIONS),
            ms(&COLLECTIONS
                .replace("/cal/me/work/", "/cal/team/plans/")
                .replace("Work", "Plans")),
        ]);
        let d = discover(&t, "https://dav.example.com/").await.unwrap();
        assert_eq!(d.home_set_url, "https://dav.example.com/cal/me/");
        let names: Vec<_> = d
            .calendars
            .iter()
            .filter_map(|calendar| calendar.display_name.as_deref())
            .collect();
        assert_eq!(names, ["Work", "Plans"]);
        assert_eq!(t.seen.lock().unwrap().len(), 5);
    }

    /// Only a calendar on another host fails the list.
    #[tokio::test]
    async fn an_odd_entry_that_is_no_calendar_leaves_the_calendars() {
        let inbox = "<d:response><d:href>https://other.example.net/inbox/</d:href>\
                     <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype>\
                     </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>\
                     </d:multistatus>";
        let list = COLLECTIONS.replace("</d:multistatus>", inbox);
        let listed = |list: String| async move {
            let t = MockTransport::new(vec![ms(&list)]);
            let (home, principal) = (
                "https://dav.example.com/cal/me/",
                "https://dav.example.com/me/",
            );
            list_home_set(&t, home, principal).await
        };
        let listing = listed(list.clone()).await.unwrap();
        assert_eq!(listing.calendars.len(), 1);
        assert!(!listing.whole);
        let calendar = "<d:collection/><c:calendar/></d:resourcetype></d:prop>";
        let list = list.replace("<d:collection/></d:resourcetype></d:prop>", calendar);
        assert!(listed(list).await.is_err());
    }

    #[tokio::test]
    async fn direct_collection_shortcut() {
        let direct = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/cal/me/personal/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Personal</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        let t = MockTransport::new(vec![ms(direct)]);
        let d = discover(&t, "https://dav.example.com/cal/me/personal/")
            .await
            .unwrap();
        assert_eq!(d.calendars.len(), 1);
        assert_eq!(
            d.calendars[0].url,
            "https://dav.example.com/cal/me/personal/"
        );
        assert_eq!(d.principal_url, None);
    }

    #[tokio::test]
    async fn known_collection_does_not_require_a_repeated_resource_type() {
        let t = MockTransport::new(vec![ms(NOT_A_CALENDAR)]);
        let url = "https://apidata.googleusercontent.com/caldav/v2/me%40example.com/events";
        let d = discover_known_collection(&t, url).await.unwrap();
        assert_eq!(d.principal_url, None);
        assert_eq!(d.home_set_url, url);
        assert_eq!(d.calendars[0].url, url);
        assert_eq!(t.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn google_forbidden_error_names_the_separate_caldav_api() {
        let t = MockTransport::new(vec![DavResponse {
            status: 403,
            body: "accessNotConfigured".into(),
            ..Default::default()
        }]);
        let error = discover_known_collection(
            &t,
            "https://apidata.googleusercontent.com/caldav/v2/me%40example.com/events",
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("Enable CalDAV API (caldav.googleapis.com)"));
        assert!(error.contains("accessNotConfigured"));
    }

    #[test]
    fn provider_response_excerpt_is_bounded_and_single_line() {
        let excerpt = response_excerpt(&format!("first\n{}", "x".repeat(300)));
        assert!(!excerpt.contains('\n'));
        assert!(excerpt.ends_with('…'));
        assert_eq!(excerpt.chars().count(), 241);
    }

    #[test]
    fn hrefs_cannot_move_credentials_to_another_origin() {
        let base = "https://dav.example.com/cal/me/";
        assert_eq!(
            resolve(base, "work/event.ics").unwrap(),
            "https://dav.example.com/cal/me/work/event.ics"
        );
        assert!(resolve(base, "https://attacker.example/event.ics").is_err());
        assert!(resolve(base, "//attacker.example/event.ics").is_err());
        assert!(resolve(base, "https://dav.example.com:444/event.ics").is_err());
    }

    /// iCloud's principal on caldav.icloud.com, and the account's home set at
    /// `home_set`.
    fn icloud(home_set: &str) -> Vec<DavResponse> {
        let answer = |href: &str, prop: &str| {
            ms(&format!(
                r#"<multistatus xmlns="DAV:"><response><href>{href}</href><propstat><prop>{prop}</prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#
            ))
        };
        vec![
            answer("/", "<resourcetype><collection/></resourcetype>"),
            answer(
                "/",
                "<current-user-principal><href>/123/principal/</href></current-user-principal>",
            ),
            answer(
                "/123/principal/",
                &format!(
                    r#"<calendar-home-set xmlns="urn:ietf:params:xml:ns:caldav"><href xmlns="DAV:">{home_set}</href></calendar-home-set>"#
                ),
            ),
            answer(
                "/123/calendars/work/",
                r#"<resourcetype><collection/><calendar xmlns="urn:ietf:params:xml:ns:caldav"/></resourcetype><displayname>Work</displayname><owner><href>/123/principal/</href></owner>"#,
            ),
        ]
    }

    #[tokio::test]
    async fn icloud_keeps_the_calendars_on_another_host() {
        let t = MockTransport::new(icloud("https://p52-caldav.icloud.com:443/123/calendars/"));
        let found = discover(&t, "https://caldav.icloud.com/").await.unwrap();
        let principal = "https://caldav.icloud.com/123/principal/";
        assert_eq!(found.principal_url.as_deref(), Some(principal));
        assert_eq!(
            found.home_set_url,
            "https://p52-caldav.icloud.com/123/calendars/"
        );
        let calendar = &found.calendars[0];
        assert_eq!(
            calendar.url,
            "https://p52-caldav.icloud.com/123/calendars/work/"
        );
        assert_eq!(
            calendar.rights.shared_in,
            Some(false),
            "the user's own, though the principal was found on the other host"
        );
        assert!(!same_resource(&calendar.url, "/456/principal/", principal));
        assert!(!same_resource(
            &calendar.url,
            "/123/principal/",
            "https://caldav.example.com/123/principal/"
        ));
    }

    #[tokio::test]
    async fn a_home_set_elsewhere_is_never_asked() {
        for home_set in [
            "https://caldav.example.com/123/calendars/",
            "https://icloud.com.example.com/123/calendars/",
            "http://p52-caldav.icloud.com/123/calendars/",
            "https://p52-caldav.icloud.com:8443/123/calendars/",
            "https://192.0.2.1/123/calendars/",
        ] {
            let t = MockTransport::new(icloud(home_set));
            assert!(
                discover(&t, "https://caldav.icloud.com/").await.is_err(),
                "{home_set}"
            );
            let seen = t.seen.lock().unwrap();
            assert_eq!(seen.len(), 3, "{home_set}");
            assert!(
                seen.iter()
                    .all(|(_, url, _)| url.starts_with("https://caldav.icloud.com/")),
                "{home_set}"
            );
        }
    }

    #[tokio::test]
    async fn only_the_home_set_may_be_on_another_host() {
        let elsewhere = |mut answers: Vec<DavResponse>, at: usize, path: &str| {
            let moved = format!("<href>https://p53-caldav.icloud.com{path}</href>");
            answers[at].body = answers[at]
                .body
                .replace(&format!("<href>{path}</href>"), &moved);
            assert!(answers[at].body.contains(&moved));
            answers
        };
        let home_set = "https://p52-caldav.icloud.com:443/123/calendars/";
        for answers in [
            elsewhere(icloud(home_set), 1, "/123/principal/"),
            elsewhere(icloud(home_set), 3, "/123/calendars/work/"),
        ] {
            let t = MockTransport::new(answers);
            assert!(discover(&t, "https://caldav.icloud.com/").await.is_err());
            assert!(
                t.seen
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(_, url, _)| !url.contains("p53-"))
            );
        }
        let calendar = "https://p52-caldav.icloud.com/123/calendars/work/";
        assert!(resolve(calendar, "https://caldav.icloud.com/123/a.ics").is_err());
    }
}
