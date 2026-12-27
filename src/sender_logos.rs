//! A company's certified logo beside its mail, when the user turned logos on.
//! Logos share the sender icons' maps, with their limits and retries, each
//! under a key that no domain can be.

use super::*;

const KEY: &str = "logo:";
/// How many senders are remembered for having no logo, or for having been
/// asked about, a few dozen bytes each.
const MAX_REMEMBERED: usize = 4 * MAX_FAVICON_CACHE_ENTRIES;
/// How often an open message's sender is looked up. The core keeps for longer
/// what it found, and asks the network only when that runs out.
const ASK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// After this many attempts in a row, the next is a day later.
const QUICK_ATTEMPTS: u8 = 5;

/// Whose picture an avatar shows: the sender's domain, and whether its logo
/// may show.
pub(super) struct IconSender {
    domain: String,
    logo_domain: Option<String>,
}

impl From<&MailMessage> for IconSender {
    fn from(message: &MailMessage) -> Self {
        Self {
            domain: message.domain.clone(),
            logo_domain: message.logo_domain.clone(),
        }
    }
}

fn key(domain: &str) -> String {
    format!("{KEY}{domain}")
}

/// The registered domain `host` is in, which a company's domains share.
fn company(host: &str) -> &str {
    flectar_mail_core::bimi::registered_domain(host).unwrap_or(host)
}

/// The picture for a message's avatar: its sender's logo, or else the icon of
/// its domain. A logo never shows on mail whose sender isn't verified, and
/// [`InboxState::keep_icon`] keeps no icon of a company known by its logo.
pub(super) fn sender_icon<'a>(
    icons: &'a HashMap<String, FaviconImages>,
    message: &MailMessage,
) -> Option<&'a FaviconImages> {
    message
        .logo_domain
        .as_deref()
        .and_then(|domain| icons.get(&key(domain)))
        .filter(|logo| logo.may_show())
        .or_else(|| icons.get(&message.domain))
}

/// How long to wait after a failed attempt. A sender chooses what a logo's
/// lookup depends on, and could make it fail without end.
pub(super) fn retry_delay(key: &str, attempts: u8) -> Duration {
    if key.starts_with(KEY) && attempts >= QUICK_ATTEMPTS {
        ASK_EVERY
    } else {
        favicon_retry_delay(attempts)
    }
}

impl InboxState {
    /// Whether pictures of this kind still show.
    pub(super) fn wants_icon(&self, key: &str) -> bool {
        if key.starts_with(KEY) {
            self.sender_logos_enabled
        } else {
            self.remote_images_enabled
        }
    }

    /// What to get next for a sender in a list: its logo if this device has
    /// it, and the domain's icon only once it is known that it doesn't.
    pub(super) fn icon_to_fetch(&self, sender: &IconSender) -> Option<String> {
        if self.sender_logos_enabled
            && let Some(domain) = &sender.logo_domain
        {
            let key = key(domain);
            if self.has_icon(&key) || self.favicon_pending.contains(&key) {
                return None;
            }
            if self.may_ask(&key) {
                return Some(key);
            }
        }
        (self.remote_images_enabled && !sender.domain.is_empty() && self.may_ask(&sender.domain))
            .then(|| sender.domain.clone())
    }

    /// The logo to look up for the sender of an open message, which may take
    /// the network.
    fn logo_to_ask_for(&self, sender: &IconSender) -> Option<String> {
        let key = key(sender.logo_domain.as_deref()?);
        let retry = self.favicon_retry.get(&key);
        let ran_out = self
            .favicon_icons
            .get(&key)
            .is_some_and(|logo| !logo.may_show());
        let was_asked = self
            .sender_logos_asked
            .get(&key)
            .is_some_and(|asked| asked.elapsed() < ASK_EVERY);
        (self.sender_logos_enabled
            && !self.favicon_pending.contains(&key)
            && retry.is_none_or(|retry| retry.retry_at <= Instant::now())
            && (ran_out || !was_asked))
            .then_some(key)
    }

    fn may_ask(&self, key: &str) -> bool {
        !self.has_icon(key)
            && !self.favicon_missing.contains(key)
            && !self.sender_logos_missing.contains(key)
            && !self.favicon_pending.contains(key)
            && self
                .favicon_retry
                .get(key)
                .is_none_or(|retry| retry.retry_at <= Instant::now())
    }

    fn has_icon(&self, key: &str) -> bool {
        self.favicon_icons
            .get(key)
            .is_some_and(FaviconImages::may_show)
    }

    /// Keeps what a lookup found, or that it found nothing. `asked` says that
    /// the lookup was for an open message.
    ///
    /// The icon of a company's website looks much like its logo. Beside mail
    /// that isn't verified it could be taken for that, so once a logo is
    /// known, none of the company's domains has an icon.
    pub(super) fn keep_icon(&mut self, key: String, mut found: Option<FaviconImages>, asked: bool) {
        if let Some(domain) = key.strip_prefix(KEY) {
            if found.is_some() {
                self.favicon_icons
                    .retain(|other, _| other.starts_with(KEY) || company(other) != company(domain));
            }
        } else if self
            .favicon_icons
            .keys()
            .filter_map(|other| other.strip_prefix(KEY))
            .any(|other| company(other) == company(&key))
        {
            found = None;
        }
        if asked {
            if self.sender_logos_asked.len() >= MAX_REMEMBERED
                && let Some(oldest) = self
                    .sender_logos_asked
                    .iter()
                    .min_by_key(|(_, asked)| **asked)
                    .map(|(key, _)| key.clone())
            {
                self.sender_logos_asked.remove(&oldest);
            }
            self.sender_logos_asked.insert(key.clone(), Instant::now());
        }
        if found.is_some() || !key.starts_with(KEY) {
            self.sender_logos_missing.remove(&key);
            insert_bounded_favicon_result(
                &mut self.favicon_icons,
                &mut self.favicon_missing,
                key,
                found,
            );
            return;
        }
        // Most senders have no logo. Among the icons, that would push out
        // what is known of others, which would be looked for again, on and on.
        self.favicon_icons.remove(&key);
        if self.sender_logos_missing.len() >= MAX_REMEMBERED
            && let Some(other) = self.sender_logos_missing.iter().next().cloned()
        {
            self.sender_logos_missing.remove(&other);
        }
        self.sender_logos_missing.insert(key);
    }

    /// The size pictures are drawn at, in pixels. Those of another size are
    /// dropped. Returns whether it changed.
    pub(super) fn set_icon_pixels(&mut self, sides: (u32, u32)) -> bool {
        if self.favicon_pixel_sides == sides {
            return false;
        }
        self.favicon_pixel_sides = sides;
        self.favicon_generation = self.favicon_generation.wrapping_add(1);
        self.favicon_icons.clear();
        self.favicon_pending.clear();
        self.favicon_missing.clear();
        self.sender_logos_missing.clear();
        true
    }

    /// Forgets every sender's picture, and what is still on its way.
    pub(super) fn forget_sender_icons(&mut self) {
        self.favicon_icons.clear();
        self.favicon_pending.clear();
        self.favicon_missing.clear();
        self.sender_logos_missing.clear();
        self.sender_logos_asked.clear();
        self.favicon_retry.clear();
        self.favicon_generation = self.favicon_generation.wrapping_add(1);
    }
}

/// Looks up the logos of the messages the user has open. Only this may ask
/// the network for a logo.
pub(super) fn look_up_opened(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    if !state.borrow().sender_logos_enabled || state.borrow().favicon_pixel_sides == (0, 0) {
        return;
    }
    let mut senders = opened_messages(app, &state.borrow());
    #[cfg(desktop)]
    senders.extend(crate::reader_window::shown_senders());
    for sender in senders {
        let mut state = state.borrow_mut();
        let Some(domain) = state.logo_to_ask_for(&sender) else {
            continue;
        };
        if state.favicon_pending.len() >= FAVICON_CONCURRENCY {
            // One that is done brings the rest.
            return;
        }
        state.favicon_pending.insert(domain.clone());
        let core = state.core.clone();
        let tx = state.favicon_tx.clone();
        let (pixel_sides, generation) = (state.favicon_pixel_sides, state.favicon_generation);
        runtime.spawn(async move {
            let result = load(core, None, &domain, true, pixel_sides).await;
            let _ = tx
                .send(FaviconUpdate {
                    domain,
                    asked: true,
                    pixel_sides,
                    generation,
                    result,
                })
                .await;
        });
    }
}

/// Gets the picture `key` stands for. A logo comes from the network only for
/// a message the user has `opened`. With `core`, which knows the logos, no
/// icon comes for a company that has one.
pub(super) async fn load(
    core: Option<CoreMailSource>,
    icons: Option<FaviconLoader>,
    key: &str,
    opened: bool,
    pixel_sides: (u32, u32),
) -> Result<Option<FaviconImages>, String> {
    let Some(domain) = key.strip_prefix(KEY) else {
        if let Some(core) = core
            && core.is_company_with_logo(key).await
        {
            return Ok(None);
        }
        return match icons {
            Some(icons) => icons.load(key, pixel_sides.0, pixel_sides.1).await,
            None => Ok(None),
        };
    };
    let Some(core) = core else {
        return Ok(None);
    };
    let Some(logo) = core.sender_logo(domain, opened).await? else {
        return Ok(None);
    };
    match favicon::draw_logo(logo.svg, pixel_sides.0, pixel_sides.1).await {
        Ok(images) => Ok(Some(FaviconImages {
            valid_until: Some(logo.valid_until),
            ..images
        })),
        // Drawn again, it would fail again.
        Err(error) => {
            tracing::warn!(%error, "a sender's logo can't be drawn");
            Ok(None)
        }
    }
}

/// Once the logo just kept may no longer show, looks for it again.
pub(super) fn check_again_at(
    until: std::time::SystemTime,
    app: &slint::Weak<AppWindow>,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let wait = until
        .duration_since(std::time::SystemTime::now())
        .unwrap_or_default();
    let app = app.clone();
    let state = Rc::downgrade(state);
    let runtime = runtime.clone();
    Timer::single_shot(wait + Duration::from_secs(1), move || {
        if let (Some(app), Some(state)) = (app.upgrade(), state.upgrade()) {
            refresh_rows_only(&app, &state, &runtime);
            #[cfg(desktop)]
            crate::reader_window::icons_changed();
        }
    });
}

/// Shows the saved choice, also one that a restore, a reset or another device
/// changed. `refresh` is whether mail is on screen yet, which it isn't when
/// the app starts.
pub(super) fn settings_applied(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    enabled: bool,
    refresh: bool,
) {
    let enabled = enabled && cfg!(feature = "remote-content");
    app.global::<RemoteImages>().set_sender_logos(enabled);
    if !enabled && !refresh {
        // The app may have closed before the files were gone.
        delete_kept(&state.borrow(), runtime);
    }
    {
        let mut state = state.borrow_mut();
        if state.sender_logos_enabled == enabled {
            return;
        }
        state.sender_logos_enabled = enabled;
        state.forget_sender_icons();
        if !enabled {
            delete_kept(&state, runtime);
        }
    }
    if !refresh {
        return;
    }
    refresh_rows_only(app, state, runtime);
    #[cfg(desktop)]
    crate::reader_window::icons_changed();
    // Whether an older message may show its sender's logo is found out as it
    // opens. One opened while logos were off has to be read again.
    if enabled && let Some(core) = &state.borrow().core {
        core.show_mail_again();
    }
}

fn delete_kept(state: &InboxState, runtime: &tokio::runtime::Handle) {
    let Some(core) = state.core.clone() else {
        return;
    };
    runtime.spawn(async move {
        if let Err(error) = core.forget_sender_logos().await {
            tracing::warn!(%error, "could not delete the senders' logos");
        }
    });
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let weak = app.as_weak();
    let opened_state = Rc::clone(state);
    let opened_runtime = runtime.clone();
    app.global::<RemoteImages>().on_message_shown(move || {
        if let Some(app) = weak.upgrade() {
            look_up_opened(&app, &opened_state, &opened_runtime);
        }
    });
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    app.global::<RemoteImages>()
        .on_set_sender_logos(move |enabled| {
            let Some(app) = weak.upgrade() else { return };
            let core = state.borrow().core.clone();
            if let Some(core) = core
                && let Err(error) = runtime.block_on(core.set_sender_logos(enabled))
            {
                undo::tell(
                    &app,
                    UiMessage::detail("Could not save the sender logo setting: {}", error),
                );
                let saved = state.borrow().sender_logos_enabled;
                app.global::<RemoteImages>().set_sender_logos(saved);
                return;
            }
            settings_applied(&app, &state, &runtime, enabled, true);
        });
}

#[cfg(test)]
mod tests;
