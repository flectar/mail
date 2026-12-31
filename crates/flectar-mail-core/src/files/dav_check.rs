//! Looks into a WebDAV storage for what changed there. Asks without holding up
//! the view, puts each folder in by itself, and goes on where it stopped.
use super::{
    ConnectionSettings,
    dav::DavClient,
    store::{self, Kept},
    sync::Checked,
    transport,
};
use crate::{
    Core,
    error::{CoreError, Result},
};
use std::collections::HashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::time::Instant;

pub(super) const MINUTE: Duration = Duration::from_secs(60);
/// The view asks every minute while it shows a storage.
const LOOKED_AT_FOR: Duration = Duration::from_secs(150);
pub(super) const QUARTER_HOUR: Duration = Duration::from_secs(15 * 60);
/// A storage that nobody looks at has a quarter of an hour for each request
/// that a check takes, up to this many of them.
const MOST_QUARTERS: u32 = 24;
/// Without tags that tell of everything below them, a check goes through all
/// folders, and takes this part of the time at most.
const PART_OF_THE_TIME: u32 = 20;
/// How long one storage is asked before the others have their turn.
const TURN: Duration = Duration::from_secs(10);
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const MOST_DEPTH: usize = 64;

/// What the view tells the worker that checks the storages.
#[derive(Default)]
pub(crate) struct Attention {
    accounts: Mutex<HashMap<i64, Wish>>,
    /// Counts what was changed in the storages, or found changed by the view.
    changes: AtomicU64,
    called: tokio::sync::Notify,
    /// The worker has them while it runs. It ends when the user leaves the
    /// Files view, and the next one goes on from here.
    pub(super) storages: tokio::sync::Mutex<HashMap<i64, Checked>>,
}

#[derive(Default)]
struct Wish {
    looked: Option<Instant>,
    everything: bool,
    connected_anew: bool,
}

impl Attention {
    fn wish<T>(&self, account: i64, tell: impl FnOnce(&mut Wish) -> T) -> T {
        let mut accounts = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
        tell(accounts.entry(account).or_default())
    }

    /// The account's storage is on the screen.
    pub(super) fn looks(&self, account: i64) {
        let now = Instant::now();
        let before = self.wish(account, |wish| wish.looked.replace(now));
        if !before.is_some_and(|at| now - at < LOOKED_AT_FOR) {
            self.call();
        }
    }

    pub(super) fn looked_at(&self, account: i64) -> bool {
        let looked = self.wish(account, |wish| wish.looked);
        looked.is_some_and(|at| at.elapsed() < LOOKED_AT_FOR)
    }

    /// Every folder of the storage is to be looked into, whatever its tag says.
    pub(super) fn want_everything(&self, account: i64) {
        self.wish(account, |wish| wish.everything = true);
        self.call();
    }

    pub(super) fn take_everything(&self, account: i64) -> bool {
        self.wish(account, |wish| std::mem::take(&mut wish.everything))
    }

    /// The account's storage has another address or a new sign-in.
    pub(crate) fn connected_anew(&self, account: i64) {
        self.wish(account, |wish| wish.connected_anew = true);
        self.call();
    }

    pub(super) fn take_connected_anew(&self, account: i64) -> bool {
        self.wish(account, |wish| std::mem::take(&mut wish.connected_anew))
    }

    /// The worker looks at what there is to do.
    pub(super) fn call(&self) {
        self.called.notify_one();
    }

    pub(super) async fn called(&self) {
        self.called.notified().await;
    }

    /// Only for whoever holds `Core::file_work_lock`. What was read of a folder
    /// before isn't put in after it.
    pub(super) fn note_change(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }
}

/// The checks of one storage. A check may be dropped at any moment, so what it
/// did is noted here only once it is done.
#[derive(Default)]
pub(super) struct DavCheck {
    space: Option<i64>,
    walk: Option<Walk>,
    /// Kept while a walk goes on, with the address it was made for.
    client: Option<(String, DavClient)>,
    tags_reach_up: Option<bool>,
    /// The next check goes into every folder.
    pub(super) everything: bool,
    /// The next check is due whatever the time.
    pub(super) soon: bool,
    /// When the last check began that came to its end, or when one failed.
    last: Option<Instant>,
    failures: u32,
    /// What the last check took that came to its end.
    requests: u32,
    asked_for: Duration,
}

impl DavCheck {
    pub(super) fn of_everything() -> Self {
        Self {
            everything: true,
            ..Self::default()
        }
    }

    /// When to ask again. On a metered connection, only a storage that is
    /// looked at is asked, so this only says when to look again.
    pub(super) fn due(&self, looked_at: bool, metered: bool) -> Instant {
        let now = Instant::now();
        if self.soon {
            return now;
        }
        if metered && !looked_at {
            return now + QUARTER_HOUR;
        }
        let Some(last) = self.last else {
            return now;
        };
        if self.failures == 0 && self.goes_on() {
            return now;
        }
        let one_request = self.tags_reach_up == Some(true);
        let unseen = QUARTER_HOUR * self.requests.clamp(1, MOST_QUARTERS);
        last + if looked_at && self.failures > 0 {
            (MINUTE * (1 << (self.failures - 1).min(4))).min(QUARTER_HOUR)
        } else if looked_at && one_request {
            MINUTE
        } else if looked_at {
            // Not less often than while nobody looks.
            MINUTE.max(self.asked_for * PART_OF_THE_TIME).min(unseen)
        } else if one_request || self.failures > 0 {
            QUARTER_HOUR
        } else {
            unseen
        }
    }

    /// What was kept or failed with the address or the sign-in before says
    /// nothing any more.
    pub(super) fn connected_anew(&mut self) {
        self.client = None;
        self.failures = 0;
        self.soon = true;
    }

    /// The network came back. What failed without it is tried now, and a
    /// storage on the screen is asked.
    pub(super) fn network_returned(&mut self, looked_at: bool, metered: bool) {
        self.soon |= looked_at || self.failures > 0 && !metered;
    }

    /// Whether a walk stopped before its end.
    pub(super) fn goes_on(&self) -> bool {
        self.walk.is_some()
    }

    /// Asks for what changed, for one turn.
    pub(super) async fn check(&mut self, core: &Core, account: i64) -> Result<()> {
        let started = Instant::now();
        let result = self.take_turn(core, account).await;
        self.soon = false;
        self.last = Some(match result {
            Ok(began) => began.unwrap_or(started),
            Err(_) => Instant::now(),
        });
        self.failures = match result {
            Ok(_) => 0,
            Err(_) => self.failures.saturating_add(1),
        };
        if result.is_err() || !self.goes_on() {
            self.client = None;
        }
        result.map(|_| ())
    }

    /// Returns when the walk began that came to its end, if one did.
    async fn take_turn(&mut self, core: &Core, account: i64) -> Result<Option<Instant>> {
        let settings = core.file_connection_settings(account).await?;
        if !settings.webdav {
            self.walk = None;
            return Ok(None);
        }
        let kept = self.client.take();
        let client = match kept.filter(|(endpoint, _)| *endpoint == settings.endpoint) {
            Some((_, client)) => client,
            None => core.webdav_to_read(account, &settings.endpoint).await?,
        };
        let Some(space) = still_there(core, account, &settings, &client.root).await? else {
            self.walk = None;
            return Ok(None);
        };
        if self.space != Some(space) {
            *self = Self {
                space: Some(space),
                everything: self.everything,
                failures: self.failures,
                ..Self::default()
            };
        }
        if self.everything && self.walk.as_ref().is_some_and(|walk| !walk.everything) {
            self.walk = None;
        }
        if self.walk.is_none() {
            self.walk = self.begin(core, space, &client).await?;
        }
        self.everything = false;
        let Some(walk) = &mut self.walk else {
            return Ok(None);
        };
        let ended = walk.go(core, space, &client).await;
        if !matches!(ended, Ok(true)) {
            if !walk.is_under_way() {
                // The next one asks for the tag first.
                self.everything = walk.everything || walk.then_everything;
                self.walk = None;
            }
            self.client = Some((settings.endpoint, client));
            return ended.map(|_| None);
        }
        if walk.changed {
            let _guard = core.file_work_lock.lock().await;
            // What the check found stays, and the next change sweeps again.
            if let Err(error) = super::cache::sweep(core, account).await {
                tracing::warn!(account_id = account, %error, "could not tidy the kept files");
            }
        }
        if walk.notes_end {
            store::note_looked_through(&core.files_db, space).await?;
        }
        (self.requests, self.asked_for) = (walk.requests, walk.asked_for);
        let began = walk.began;
        self.walk = walk.then_everything.then(|| Walk {
            by_tags: true,
            notes_end: true,
            ..Walk::new(true)
        });
        self.client = Some((settings.endpoint, client));
        Ok(Some(began))
    }

    /// A new walk, or none when the top folder says that nothing changed.
    async fn begin(&mut self, core: &Core, space: i64, client: &DavClient) -> Result<Option<Walk>> {
        let mut walk = Walk::new(self.everything);
        if self.tags_reach_up == Some(false) {
            return Ok(Some(walk));
        }
        let top = match walk.ask(client.top()).await {
            Ok(top) => top,
            Err(error) if is_away(&error) => return Err(error),
            // It may still list its folders. This says nothing of its tags.
            Err(_) => return Ok(Some(walk)),
        };
        // Something between here and the server may weaken them.
        let tag = strong(top.tag).filter(|_| top.tags_reach_up);
        self.tags_reach_up = Some(tag.is_some());
        if tag.is_none() {
            return Ok(Some(walk));
        }
        walk.by_tags = true;
        // Nextcloud finds changes in storages of others only when it is asked
        // for the folder, so all of them have their turn once a day.
        let last = store::looked_through(&core.files_db, space).await?;
        let now = chrono::Utc::now().timestamp_millis();
        let everything = walk.everything || last.is_some_and(|at| (now - at).abs() >= DAY_MS);
        let (_, known) = store::known_as(&core.files_db, space, String::new()).await?;
        if known == tag && last.is_some() && !everything {
            return Ok(None);
        }
        // After an update from a version without tags, the way goes through all
        // folders. So does the very first one.
        let all_new = last.is_none() || !store::has_tags(&core.files_db, space).await?;
        // What the tags tell of comes first, as all folders take long.
        let tags_first = known != tag && !all_new;
        walk.then_everything = everything && tags_first;
        walk.everything = everything && !tags_first;
        walk.notes_end = walk.everything || all_new;
        Ok(Some(walk))
    }
}

/// The storage of the account as it is kept, unless it was disconnected or
/// changed since `settings` were read.
async fn still_there(
    core: &Core,
    account: i64,
    settings: &ConnectionSettings,
    root: &str,
) -> Result<Option<i64>> {
    let _guard = core.file_work_lock.lock().await;
    if core.file_connection_settings(account).await? != *settings {
        return Ok(None);
    }
    let root = root.to_owned();
    store::space(&core.files_db, account, root.clone(), root, "dav")
        .await
        .map(Some)
}

/// A tag that tells two versions apart. A weak one may stay the same.
fn strong(tag: Option<String>) -> Option<String> {
    tag.filter(|tag| !tag.is_empty() && !tag.starts_with("W/"))
}

/// The server can't be asked for anything now.
fn is_away(error: &CoreError) -> bool {
    let error = error.to_string();
    [
        transport::UNREACHABLE,
        transport::TIMED_OUT,
        transport::EXPIRED,
        transport::TOO_MANY,
    ]
    .contains(&error.as_str())
}

#[derive(Clone)]
enum Step {
    /// Look into a folder, or into the top one.
    Into {
        folder: Option<String>,
        depth: usize,
    },
    /// All that is below a folder was looked at since it had this tag, if
    /// nothing went wrong and nothing was changed since then.
    Known {
        folder: String,
        tag: Option<String>,
        changes: u64,
    },
}

/// A way through the folders that may have changed.
struct Walk {
    /// What is left to do, the last one first. Each stays until it is done.
    steps: Vec<Step>,
    /// The tag of a folder tells of everything below it.
    by_tags: bool,
    /// Goes into every folder nonetheless.
    everything: bool,
    /// Another one that goes into every folder follows it.
    then_everything: bool,
    /// Its end is noted, as that of a walk through all folders.
    notes_end: bool,
    changed: bool,
    /// The folder that could not be read last time.
    failed: Option<String>,
    requests: u32,
    asked_for: Duration,
    began: Instant,
}

impl Walk {
    /// From the top folder, without the help of tags.
    fn new(everything: bool) -> Self {
        Self {
            steps: vec![Step::Into {
                folder: None,
                depth: 0,
            }],
            by_tags: false,
            everything,
            then_everything: false,
            notes_end: false,
            changed: false,
            failed: None,
            requests: 0,
            asked_for: Duration::ZERO,
            began: Instant::now(),
        }
    }

    /// Whether it got further than the top folder.
    fn is_under_way(&self) -> bool {
        !matches!(self.steps[..], [Step::Into { folder: None, .. }])
    }

    /// Counts a request, and how long the server takes for it.
    async fn ask<T>(&mut self, request: impl Future<Output = T>) -> T {
        let started = Instant::now();
        let answer = request.await;
        self.requests = self.requests.saturating_add(1);
        self.asked_for += started.elapsed();
        answer
    }

    /// Goes on for one turn. Returns whether it came to its end.
    async fn go(&mut self, core: &Core, space: i64, client: &DavClient) -> Result<bool> {
        let started = Instant::now();
        while let Some(step) = self.steps.last().cloned() {
            if started.elapsed() >= TURN {
                return Ok(false);
            }
            let (folder, depth) = match step {
                Step::Into { folder, depth } => (folder, depth),
                Step::Known {
                    folder,
                    tag,
                    changes,
                } => {
                    if let Some(tag) = tag {
                        let _guard = core.file_work_lock.lock().await;
                        if core.file_attention.changes() == changes {
                            store::know_by_tag(&core.files_db, space, folder, tag).await?;
                        }
                    }
                    self.steps.pop();
                    continue;
                }
            };
            match self.look_into(core, space, client, &folder, depth).await {
                Ok(Some(below)) => {
                    self.steps.pop();
                    self.steps.extend(below);
                }
                // The storage was disconnected.
                Ok(None) => self.steps.clear(),
                Err(error) => {
                    let text = error.to_string();
                    let closed = [transport::FORBIDDEN, transport::NOT_FOUND];
                    if folder.is_some() && closed.contains(&text.as_str()) {
                        // It went meanwhile, or isn't for this account.
                        self.steps.pop();
                        continue;
                    }
                    let again = folder.is_some() && self.failed == folder;
                    // A server may take too long for one folder only.
                    if again && (text == transport::TIMED_OUT || !is_away(&error)) {
                        // The second time the others go on without it, and
                        // those above it stay to be looked at.
                        self.steps.pop();
                        for step in &mut self.steps {
                            if let Step::Known { tag, .. } = step {
                                *tag = None;
                            }
                        }
                    }
                    self.failed = folder;
                    return Err(error);
                }
            }
        }
        Ok(true)
    }

    /// Puts in what is in a folder. Returns what is to be done for the folders
    /// in it, or none when the storage isn't there any more.
    async fn look_into(
        &mut self,
        core: &Core,
        space: i64,
        client: &DavClient,
        folder: &Option<String>,
        depth: usize,
    ) -> Result<Option<Vec<Step>>> {
        let db = &core.files_db;
        let url = folder.as_deref().unwrap_or(&client.root);
        let key = folder.clone().unwrap_or_default();
        if !self.by_tags
            && let (Some(token), _) = store::known_as(db, space, key.clone()).await?
            && let Ok((false, _)) = self.ask(client.collection_changed(url, &token)).await
        {
            let below = store::folders_in(db, space, folder.clone()).await?;
            return Ok(Some(into(below, depth).collect()));
        }
        loop {
            // Not while something is being changed.
            let guard = core.file_work_lock.lock().await;
            let changes = core.file_attention.changes();
            drop(guard);
            let listing = self.ask(client.list(url)).await?;
            let guard = core.file_work_lock.lock().await;
            if core.file_attention.changes() != changes {
                // This can be older than what the view put in.
                continue;
            }
            let tag = strong(listing.current.etag).filter(|_| self.by_tags);
            let mut nodes = listing.nodes;
            let mut below = Vec::new();
            for node in &mut nodes {
                node.parent_id = folder.clone();
                if node.is_directory() {
                    below.push((node.id.clone(), strong(node.etag.clone())));
                }
            }
            let known = tag.clone().filter(|_| below.is_empty());
            let token = listing.sync_token;
            match store::keep_listing(db, space, folder.clone(), nodes, token, known).await? {
                Kept::NoStorage => return Ok(None),
                Kept::NoFolder => return Ok(Some(Vec::new())),
                Kept::Changed => self.changed = true,
                Kept::Same => {}
            }
            drop(guard);
            if below.is_empty() {
                return Ok(Some(Vec::new()));
            }
            let below = if self.by_tags && !self.everything {
                store::changed_by_tag(db, space, below).await?
            } else {
                below.into_iter().map(|(folder, _)| folder).collect()
            };
            let known = Step::Known {
                folder: key,
                tag,
                changes,
            };
            return Ok(Some(
                std::iter::once(known).chain(into(below, depth)).collect(),
            ));
        }
    }
}

/// Looks into `folders`, which are in one of this depth, the first one first.
fn into(folders: Vec<String>, depth: usize) -> impl Iterator<Item = Step> {
    let folders = folders.into_iter().rev();
    folders
        .filter(move |_| depth < MOST_DEPTH)
        .map(move |folder| Step::Into {
            folder: Some(folder),
            depth: depth + 1,
        })
}
