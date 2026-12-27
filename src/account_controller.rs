//! Connected-account model projection and desktop host utilities.

use super::*;
use flectar_mail_core::accounts::providers::{GMAIL_INCOMING_HOSTS, GMAIL_SMTP_HOSTS};

pub(super) fn mail_domain(address: &str) -> Option<&str> {
    let address = address.trim();
    if address.is_empty() || address.chars().any(char::is_whitespace) {
        return None;
    }
    let (local, domain) = address.rsplit_once('@')?;
    (!local.is_empty()
        && !local.contains('@')
        && !domain.is_empty()
        && !domain.contains('@')
        && !domain.starts_with('.')
        && !domain.ends_with('.'))
    .then_some(domain)
}

fn same_mail_transport(left: &AccountConfig, right: &AccountConfig) -> bool {
    left.incoming_host
        .eq_ignore_ascii_case(&right.incoming_host)
        && left.incoming_port == right.incoming_port
        && left.smtp_host.eq_ignore_ascii_case(&right.smtp_host)
        && left.smtp_port == right.smtp_port
        && left.settings.connection == right.settings.connection
}

/// Reuse transport details only when every manual account of the form's
/// protocol for the domain agrees. Ambiguous configurations deliberately leave
/// the new form untouched.
fn reusable_mail_transport<'a>(
    configs: &'a [AccountConfig],
    address: &str,
    protocol: MailProtocol,
) -> Option<&'a AccountConfig> {
    let domain = mail_domain(address)?;
    let mut matches = configs.iter().filter(|config| {
        config.provider == Provider::Generic
            && config.mail_protocol == protocol
            && mail_domain(&config.email)
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(domain))
    });
    let first = matches.next()?;
    matches
        .all(|candidate| same_mail_transport(first, candidate))
        .then_some(first)
}

/// Gmail's IMAP and SMTP servers for a gmail.com address, so an app password
/// is all the form still needs. Other Google addresses use their own domain
/// and are left alone.
fn gmail_mail_transport(address: &str, protocol: MailProtocol) -> Option<AccountConfig> {
    let domain = mail_domain(address)?;
    if protocol != MailProtocol::Imap
        || !["gmail.com", "googlemail.com"]
            .iter()
            .any(|gmail| domain.eq_ignore_ascii_case(gmail))
    {
        return None;
    }
    Some(gmail_imap_config(address))
}

/// The same fixed TLS endpoints for address-based suggestions and for
/// someone who chose Gmail on the welcome screen or in Settings.
pub(super) fn gmail_imap_config(address: &str) -> AccountConfig {
    let servers = &flectar_mail_core::accounts::providers::GMAIL;
    AccountConfig {
        id: 0,
        email: address.trim().into(),
        display_name: None,
        name: None,
        avatar_url: None,
        provider: Provider::Generic,
        auth_kind: flectar_mail_core::models::AuthKind::Password,
        mail_protocol: MailProtocol::Imap,
        username: String::new(),
        jmap_url: String::new(),
        jmap_account_id: None,
        ews_url: String::new(),
        incoming_host: servers.incoming_host.into(),
        incoming_port: servers.incoming_port,
        smtp_host: servers.smtp_host.into(),
        smtp_port: servers.smtp_port,
        settings: flectar_mail_core::models::AccountSettings::new(servers.connection()),
    }
}

/// Whether `address` is an account here that signed in through Google and
/// can't do so again, as Google's sign-in isn't available. A password can't
/// take it over.
pub(super) fn misses_google_sign_in(
    configs: &[AccountConfig],
    address: &str,
    google_available: bool,
) -> bool {
    !google_available
        && configs.iter().any(|config| {
            config.provider == Provider::Gmail
                && flectar_mail_core::accounts::same_mailbox(&config.email, address)
        })
}

/// The password a form connects with. Google shows an app password in groups,
/// so for Gmail's servers it loses its spaces, also the no-break ones a web
/// page may have. Other servers may take spaces as part of a password.
pub(super) fn password_to_send(protocol: MailProtocol, server: &str, password: &str) -> String {
    let google = matches!(protocol, MailProtocol::Imap | MailProtocol::Pop3)
        .then_some(&GMAIL_INCOMING_HOSTS[..]);
    without_app_password_spaces(google.unwrap_or_default(), server, password)
}

/// As [`password_to_send`], for the SMTP password of an account that has one.
pub(super) fn smtp_password_to_send(server: &str, password: &str) -> String {
    without_app_password_spaces(&GMAIL_SMTP_HOSTS, server, password)
}

fn without_app_password_spaces(google: &[&str], server: &str, password: &str) -> String {
    let server = server.trim().to_ascii_lowercase();
    if google.contains(&server.as_str()) {
        password.split_whitespace().collect()
    } else {
        password.to_owned()
    }
}

/// The servers to fill in for a new manual account. The user's other
/// accounts on the domain come first, then Gmail's for a Gmail address.
pub(super) fn suggested_mail_transport(
    configs: &[AccountConfig],
    address: &str,
    protocol: MailProtocol,
) -> Option<AccountConfig> {
    reusable_mail_transport(configs, address, protocol)
        .cloned()
        .or_else(|| gmail_mail_transport(address, protocol))
}

pub(super) struct AccountRemovalUpdate {
    pub account_id: i64,
    pub removed: bool,
    /// The shared mailboxes that opened with the account's sign-in and were
    /// removed with it.
    pub removed_with: Vec<i64>,
    pub scope: Scope,
    pub query: String,
    pub metadata: Option<mail::MailMetadata>,
    pub page: Option<mail::MailPage>,
    pub calendar_month: NaiveDate,
    pub calendar_date: NaiveDate,
    pub calendar_events: Option<Vec<calendar::LocalCalendarEvent>>,
    pub calendar_sources: Option<Vec<calendar::LocalCalendarSource>>,
}

impl AccountRemovalUpdate {
    /// The accounts that went: the shared mailboxes removed with the
    /// account, then the account once it's removed.
    pub(super) fn removed_accounts(&self) -> Vec<i64> {
        self.removed_with
            .iter()
            .copied()
            .chain(self.removed.then_some(self.account_id))
            .collect()
    }
}

/// What the window showed as an account went away, read on the UI thread.
pub(super) struct RemovalView {
    scope: Scope,
    query: String,
    limit: i64,
    profile: Option<Vec<i64>>,
    calendar_month: NaiveDate,
    calendar_date: NaiveDate,
}

impl RemovalView {
    /// The view of `state` as `accounts` go. A selection inside one of them
    /// falls back to the unified inbox.
    pub(super) fn of(
        state: &InboxState,
        accounts: &[i64],
        calendar: &calendar::LocalCalendarState,
    ) -> Self {
        Self {
            scope: if accounts
                .iter()
                .any(|account_id| account_owns_scope(state, *account_id))
            {
                Scope::UNIFIED_INBOX
            } else {
                state.scope
            },
            query: state.query.clone(),
            // Keep a surviving selection reachable after browsing past the
            // first page, including when deleting from a unified scope.
            limit: state.messages.len().max(PAGE_SIZE) as i64,
            profile: state.profile_accounts.clone(),
            calendar_month: calendar.visible_month,
            calendar_date: calendar.selected_date,
        }
    }
}

/// Reads what the window shows once `account_id` is gone, with the shared
/// mailboxes `removed_with` it: the mail page and counts without them, and
/// the calendars that remain. `accounts` are the ones left, read after the
/// removal.
pub(super) async fn read_account_removal(
    core: &CoreMailSource,
    account_id: i64,
    removed: bool,
    removed_with: Vec<i64>,
    accounts: Option<&mail::AccountSnapshot>,
    view: RemovalView,
) -> AccountRemovalUpdate {
    // Match the selection `reconcile_removed_account` will leave.
    let scope = accounts.map_or(view.scope, |snapshot| {
        let shown = snapshot
            .accounts
            .iter()
            .filter(|account| {
                view.profile
                    .as_ref()
                    .is_none_or(|accounts| accounts.binary_search(&account.id).is_ok())
            })
            .cloned()
            .collect::<Vec<_>>();
        view.scope.visible_for(&shown)
    });
    let (metadata, page) = if removed {
        let (metadata, page) = tokio::join!(
            core.load_mail_metadata(scope),
            core.load_page(scope, &view.query, None, view.limit, false)
        );
        (metadata.ok(), page.ok())
    } else {
        (None, None)
    };
    let calendar_sources = core
        .load_calendars(None)
        .await
        .ok()
        .map(calendar::calendar_sources);
    let calendar_events =
        calendar::load_shown_events(core, view.calendar_month, view.calendar_date)
            .await
            .ok();
    AccountRemovalUpdate {
        account_id,
        removed,
        removed_with,
        scope,
        query: view.query,
        metadata,
        page,
        calendar_month: view.calendar_month,
        calendar_date: view.calendar_date,
        calendar_events,
        calendar_sources,
    }
}

pub(super) fn account_was_removed(
    account_id: i64,
    result: &Result<(), String>,
    snapshot: Option<&mail::AccountSnapshot>,
) -> bool {
    result.is_ok()
        || snapshot.is_some_and(|snapshot| {
            !snapshot
                .accounts
                .iter()
                .any(|account| account.id == account_id)
        })
}

pub(super) fn snapshot_is_current(state: &Rc<RefCell<InboxState>>, revision: u64) -> bool {
    state
        .borrow()
        .core
        .as_ref()
        .is_some_and(|core| core.account_revision() == revision)
}

/// Whether the selected scope shows only mail of `account_id`.
pub(super) fn account_owns_scope(state: &InboxState, account_id: i64) -> bool {
    scope_owned_by(state, state.scope, account_id)
}

/// Whether `scope` is one of the account's own mailboxes or labels.
pub(super) fn scope_owned_by(state: &InboxState, scope: Scope, account_id: i64) -> bool {
    match scope {
        Scope::Account {
            account_id: owner, ..
        } => owner == account_id,
        Scope::Folder(_) => state
            .mailboxes
            .iter()
            .any(|mailbox| mailbox.account_id == account_id && mailbox.scope == Some(scope)),
        Scope::Label { id, .. } => state
            .labels
            .iter()
            .any(|label| label.id == id && label.owner_account_id == Some(account_id)),
        Scope::Unified(_) | Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled => {
            false
        }
    }
}

/// Apply the local half of deletion before projecting any account or mail
/// models. Even if reloading fails after deletion, no deleted rows survive.
pub(super) fn reconcile_removed_account(state: &mut InboxState, account_id: i64) {
    let selection_removed = account_owns_scope(state, account_id);
    if state
        .messages
        .iter()
        .any(|message| message.account_id == account_id && Some(message.id) == state.selected_id)
    {
        state.selected_id = None;
        state.preview_closed = true;
        state.kept.open.reset_images();
    }
    state
        .messages
        .retain(|message| message.account_id != account_id);
    crate::sidebar_state::forget_account(state, account_id);
    state
        .mailboxes
        .retain(|mailbox| mailbox.account_id != account_id);
    if state
        .local_mail
        .is_some_and(|local| local.account_id == account_id)
    {
        state.local_mail = None;
    }
    let accounts = std::mem::take(&mut state.connected_accounts)
        .into_iter()
        .filter(|account| account.id != account_id)
        .collect();
    // Paging and the worker generation are reset below either way.
    let _ = state.set_connected_accounts(accounts);
    if selection_removed {
        state.set_scope(Scope::UNIFIED_INBOX);
    }
    state
        .account_configs
        .retain(|config| config.id != account_id);
    state.account_presentation.remove_account(account_id);
    state
        .calendar_connections
        .retain(|connection| connection.account_id != account_id);
    state.calendar_errors.remove(&account_id);
    state.profile_avatar_images.remove(&account_id);
    state.profile_avatar_missing.remove(&account_id);
    state.profile_avatar_pending.remove(&account_id);
    state.non_empty_views.remove_account(account_id);
    state.clear_checks();
    state.next_cursor = None;
    state.page = 1;
    state.inbox_count = 0;
    for mailbox in &mut state.unified_mailboxes {
        mailbox.count = 0;
    }
    state.sidebar_badges = Default::default();
    if !state.has_mail() {
        state.messages.clear();
        state.mailboxes.clear();
        state.unified_mailboxes.clear();
        state.labels = Rc::default();
        state.set_scope(Scope::UNIFIED_INBOX);
        state.query.clear();
        state.selected_id = None;
    }
    mail_work::invalidate(state);
}

#[allow(
    clippy::too_many_arguments,
    reason = "Projects the independently loaded account, connection, avatar, and presentation data into one UI model."
)]
pub(super) fn apply_connected_accounts(
    app: &AppWindow,
    accounts: &[Account],
    configs: &[AccountConfig],
    calendar_connections: &[CalendarConnection],
    carddav_connections: &[CardDavConnection],
    jmap_contacts: &[JmapContacts],
    calendar_errors: &HashMap<i64, String>,
    avatars: &HashMap<i64, ProfileAvatarImages>,
    presentation: &AccountPresentationSettings,
    has_local_mail: bool,
) {
    let configs: HashMap<i64, &AccountConfig> =
        configs.iter().map(|config| (config.id, config)).collect();
    let mut account_calendars: HashMap<i64, Vec<&CalendarConnection>> = HashMap::new();
    for connection in calendar_connections {
        account_calendars
            .entry(connection.account_id)
            .or_default()
            .push(connection);
    }
    let carddav_connections: HashMap<i64, &CardDavConnection> = carddav_connections
        .iter()
        .map(|connection| (connection.account_id, connection))
        .collect();
    let jmap_contacts: HashMap<i64, &JmapContacts> = jmap_contacts
        .iter()
        .map(|contacts| (contacts.account_id, contacts))
        .collect();
    let now = Local::now();
    let rows = accounts
        .iter()
        .filter_map(|account| {
            let config = configs.get(&account.id)?;
            let name = account.label().to_owned();
            let avatar = avatars.get(&account.id);
            let calendars = account_calendars
                .get(&account.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let carddav = carddav_connections.get(&account.id);
            let jmap = jmap_contacts.get(&account.id);
            let profile = presentation.profile(account.id);
            let (checked_day, checked_at) =
                account_status::last_checked(account.caught_up_at, &now);
            let (resume_day, resume_at) = if account.sync_state == "throttled" {
                account_status::checks_again(account.sync_retry_at, &now)
            } else {
                (-1, String::new())
            };
            let device_account = account.mail_protocol == MailProtocol::Exchange
                && account.auth_kind == flectar_mail_core::models::AuthKind::Device;
            Some(AccountRow {
                id: i32::try_from(account.id).ok()?,
                drag_key: account.id.to_string().into(),
                name: name.clone().into(),
                custom_name: account.name.clone().unwrap_or_default().into(),
                default_name: flectar_mail_core::models::account_label(
                    None,
                    account.display_name.as_deref(),
                    &account.email,
                )
                .into(),
                email: account.email.clone().into(),
                provider: account.provider.as_str().to_owned().into(),
                mail_protocol: account.mail_protocol.as_str().to_owned().into(),
                status: account.sync_state.clone().into(),
                sync_error: account.sync_error.clone().unwrap_or_default().into(),
                checked_day,
                checked_at: checked_at.into(),
                resume_day,
                resume_at: resume_at.into(),
                initials: avatar_initials(&name).into(),
                avatar_tone: crate::avatar_tone::avatar_tone(&account.email),
                avatar: avatar
                    .map(|images| slint_image(&images.regular))
                    .unwrap_or_default(),
                avatar_small: avatar
                    .map(|images| slint_image(&images.small))
                    .unwrap_or_default(),
                has_avatar: avatar.is_some(),
                profile_id: profile
                    .map(|profile| profile.id.clone())
                    .unwrap_or_default()
                    .into(),
                profile_name: profile
                    .map(|profile| profile.name.clone())
                    .unwrap_or_default()
                    .into(),
                profile_color: presentation.marker_color(account.id),
                has_profile: profile.is_some(),
                has_account_color: presentation.has_account_color(account.id),
                username: config.username.clone().into(),
                jmap_url: config.jmap_url.clone().into(),
                ews_url: config.ews_url.clone().into(),
                organization_sign_in: account.mail_protocol == MailProtocol::Exchange
                    && account.auth_kind == flectar_mail_core::models::AuthKind::Oauth2,
                device_account,
                device_sign_in: device_account
                    && exchange_setup::holds_device_sign_in(app, &config.username),
                incoming_security: config.settings.connection.incoming_security.as_str().into(),
                smtp_security: config.settings.connection.smtp_security.as_str().into(),
                trusted_certificate_pem: config
                    .settings
                    .connection
                    .trusted_certificate_pem
                    .clone()
                    .into(),
                certificate_exceptions: certificate_trust::rows(
                    &config.settings.connection.certificate_exceptions,
                ),
                dhe_servers: older_encryption::rows(&config.settings.connection.dhe_servers),
                incoming_host: config.incoming_host.clone().into(),
                incoming_port: config.incoming_port.to_string().into(),
                smtp_host: config.smtp_host.clone().into(),
                smtp_port: config.smtp_port.to_string().into(),
                receive_only: !config.sends_mail(),
                read_only: account.read_only,
                incoming_login: config.settings.connection.incoming_login.as_str().into(),
                smtp_login: config.settings.connection.smtp_login.as_str().into(),
                smtp_username: config
                    .settings
                    .connection
                    .smtp_username
                    .clone()
                    .unwrap_or_default()
                    .into(),
                mail_history: config.settings.mail_history.as_str().into(),
                download: config.settings.download.as_str().into(),
                sent_copy_policy: config.settings.sent_copy_policy.as_str().into(),
                keep_on_server: config.settings.keep_on_server.as_str().into(),
                subscribed_folders_only: config.settings.subscribed_folders_only,
                check_interval: check_interval_choice(config.settings.check_interval).into(),
                push: config.settings.push,
                notifications: config.settings.notifications,
                server_timeout: config
                    .settings
                    .connection
                    .server_timeout()
                    .as_secs()
                    .to_string()
                    .into(),
                server_keeps_mail_days: account
                    .server_keeps_mail_days
                    .and_then(|days| i32::try_from(days).ok())
                    .unwrap_or(-1),
                calendar_connections: calendar_connection_rows(calendars),
                provider_calendar_connected: calendars.iter().any(|connection| {
                    matches!(
                        connection.kind,
                        flectar_mail_core::models::CalendarConnectionKind::Google
                            | flectar_mail_core::models::CalendarConnectionKind::Microsoft
                    )
                }),
                provider_calendar_error: calendar_errors
                    .get(&account.id)
                    .cloned()
                    .unwrap_or_default()
                    .into(),
                carddav_connected: carddav.is_some(),
                directory_available: config.can_search_company_directory(),
                directory_enabled: config.can_search_company_directory()
                    && config.settings.company_directory,
                outlook_contacts: carddav.map_or_else(
                    || config.can_sync_outlook_contacts(),
                    |connection| {
                        connection.kind == flectar_mail_core::models::CardDavKind::Microsoft
                    },
                ),
                carddav_google: carddav.is_some_and(|connection| {
                    connection.kind == flectar_mail_core::models::CardDavKind::Google
                }),
                carddav_enabled: carddav.is_some_and(|connection| connection.enabled),
                carddav_status: carddav
                    .and_then(|connection| connection.last_error.clone())
                    .unwrap_or_default()
                    .into(),
                carddav_url: carddav
                    .map(|connection| connection.base_url.clone())
                    .unwrap_or_default()
                    .into(),
                carddav_username: carddav
                    .map(|connection| connection.username.clone())
                    .unwrap_or_else(|| config.username.clone())
                    .into(),
                jmap_contacts: jmap.is_some(),
                jmap_contacts_enabled: jmap.is_some_and(|contacts| contacts.enabled),
                jmap_contacts_status: jmap
                    .and_then(|contacts| contacts.last_error.clone())
                    .unwrap_or_default()
                    .into(),
                opened_with: config.shared_mailbox_owner().unwrap_or_default().into(),
                opened_with_id: configs
                    .values()
                    .find(|owner| owner.opens_shared_mailbox(config))
                    .and_then(|owner| i32::try_from(owner.id).ok())
                    .unwrap_or(-1),
                opens_shared_mailboxes: config.opens_shared_mailboxes(),
                shared_mailbox_count: i32::try_from(
                    configs
                        .values()
                        .filter(|shared| config.opens_shared_mailbox(shared))
                        .count(),
                )
                .unwrap_or(i32::MAX),
            })
        })
        .collect::<Vec<_>>();
    apply_connected_account_rows(app, rows);
    app.set_has_device_mail(
        has_local_mail
            || accounts
                .iter()
                .any(|account| account.mail_protocol == MailProtocol::Pop3),
    );
    let known_accounts = accounts
        .iter()
        .map(|account| account.id)
        .collect::<HashSet<_>>();
    let profile_row = |profile: &MailProfile| MailProfileRow {
        id: profile.id.clone().into(),
        name: profile.name.clone().into(),
        color: parse_marker_color(&profile.color)
            .unwrap_or_else(|| slint::Color::from_rgb_u8(107, 114, 128)),
        account_count: i32::try_from(
            profile
                .account_ids
                .iter()
                .filter(|account_id| known_accounts.contains(account_id))
                .count(),
        )
        .unwrap_or(i32::MAX),
    };
    app.set_mail_profiles(ModelRc::new(VecModel::from(
        presentation
            .profiles
            .iter()
            .map(profile_row)
            .collect::<Vec<_>>(),
    )));
    app.set_active_mail_profile(
        presentation
            .active_profile()
            .map(profile_row)
            .unwrap_or_default(),
    );
    show_profile_menu(app);
    app.set_show_account_markers(presentation.show_markers);
}

/// Lists the profiles in the profile switcher's menu, with a check on the one
/// the mail view shows. Slint writes each entry (`ProfileMenu.entry`), so the
/// words in it are in the app's language, and a change of language lists them
/// again.
pub(super) fn show_profile_menu(app: &AppWindow) {
    let active = app.get_active_mail_profile().id;
    let menu = app.global::<ProfileMenu>();
    let entries = app
        .get_mail_profiles()
        .iter()
        .map(|profile| menu.invoke_entry(profile, active.clone()))
        .collect::<Vec<_>>();
    menu.set_entries(ModelRc::new(VecModel::from(entries)));
}

pub(super) fn refresh_connected_accounts(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    let weak_state = Rc::downgrade(state);
    let state = state.borrow();
    apply_connected_accounts(
        app,
        &state.connected_accounts,
        &state.account_configs,
        &state.calendar_connections,
        &state.carddav_connections,
        &state.jmap_contacts,
        &state.calendar_errors,
        &state.profile_avatar_images,
        &state.account_presentation,
        state.local_mail.is_some(),
    );
    product_news::accounts_changed(app);
    let ui = app.global::<LocalMailUi>();
    ui.set_can_send(!state.connected_accounts.is_empty());
    ui.set_can_start(cfg!(desktop));
    ui.set_account_id(
        state
            .local_mail
            .and_then(|local| i32::try_from(local.account_id).ok())
            .unwrap_or(-1),
    );
    ui.set_messages(
        state
            .local_mail
            .map_or(0, |local| i32::try_from(local.messages).unwrap_or(i32::MAX)),
    );
    ui.set_size(
        state
            .local_mail
            .map(|local| crate::number_format::bytes(local.bytes))
            .unwrap_or_default()
            .into(),
    );
    prefer_shown_compose_account(app, &state);
    // An account or mail kept on this device can join or leave the view.
    app.set_mail_spans_accounts(state.view_spans_accounts());
    drop(state);
    app.global::<AccountMailPreferences>()
        .invoke_context_changed();
    app.global::<FilesUi>().invoke_context_changed();
    // A link that waited for an account to send from can open now.
    mailto_links::open_pending_soon(app);
    // The accounts may have come with other states. Outside any borrow the
    // caller still holds.
    let app = app.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let (Some(app), Some(state)) = (app.upgrade(), weak_state.upgrade()) {
            account_status::refresh(&app, &state);
        }
    });
}

/// Show the mail kept on this device, or that there is none.
pub(super) fn apply_local_mail(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    local_mail: Option<flectar_mail_core::models::LocalMail>,
) {
    state.borrow_mut().local_mail = local_mail;
    refresh_connected_accounts(app, state);
}

/// Reload the mail kept on this device, as an import or its removal left it.
/// Counting a large import takes a moment, so it happens off the UI thread.
pub(super) fn refresh_local_mail(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let (core, reload) = {
        let mut state = state.borrow_mut();
        let Some(core) = state.core.clone() else {
            return;
        };
        state.local_mail_reloads += 1;
        (core, state.local_mail_reloads)
    };
    let load: documents::DocumentFuture<Option<flectar_mail_core::models::LocalMail>> =
        Box::pin(async move { core.load_local_mail().await });
    let app = app.as_weak();
    let state = Rc::clone(state);
    documents::run_request(runtime, load, move |local_mail| {
        let Some(app) = app.upgrade() else {
            return;
        };
        if state.borrow().local_mail_reloads != reload {
            return;
        }
        match local_mail {
            Ok(local_mail) => apply_local_mail(&app, &state, local_mail),
            Err(error) => tracing::warn!(%error, "reloading local mail failed"),
        }
    });
}

pub(super) fn update_connected_accounts(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    accounts: Vec<Account>,
    configs: Vec<AccountConfig>,
) {
    // A new account is in no profile yet: show every account rather than
    // hide its mail behind the active one.
    let shows_new_account = {
        let state = state.borrow();
        state.profile_accounts.is_some()
            && !state.connected_accounts.is_empty()
            && accounts.iter().any(|account| {
                !state
                    .connected_accounts
                    .iter()
                    .any(|known| known.id == account.id)
            })
    };
    let scope_changed = {
        let mut state = state.borrow_mut();
        let previous_urls = state
            .connected_accounts
            .iter()
            .map(|account| (account.id, account.avatar_url.clone()))
            .collect::<HashMap<_, _>>();
        let current_urls = accounts
            .iter()
            .map(|account| (account.id, account.avatar_url.clone()))
            .collect::<HashMap<_, _>>();
        let unchanged = |account_id: &i64| {
            current_urls.get(account_id) == previous_urls.get(account_id)
                && current_urls
                    .get(account_id)
                    .and_then(Option::as_ref)
                    .is_some()
        };
        state.profile_avatar_images.retain(|id, _| unchanged(id));
        state.profile_avatar_missing.retain(unchanged);
        state.profile_avatar_pending.retain(unchanged);
        state.account_configs = configs;
        state.set_connected_accounts(accounts)
    };
    refresh_connected_accounts(app, state);
    // Adding or removing an account can make the selected mailbox invisible.
    // Reload as a navigation so pages for the previous selection are retired.
    if scope_changed {
        {
            let mut state = state.borrow_mut();
            state.page = 1;
            state.next_cursor = None;
            state.clear_checks();
        }
        if let Err(error) = refresh_from_source(app, state, runtime, false, &[]) {
            app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
        }
    }
    refresh_sidebar(state);
    schedule_profile_avatar_fetches(app, state, runtime);
    if shows_new_account {
        app.invoke_select_mail_profile("".into());
    }
}

/// One account's calendar connections as settings shows them.
fn calendar_connection_rows(connections: &[&CalendarConnection]) -> ModelRc<CalendarConnectionRow> {
    let rows = connections
        .iter()
        .filter_map(|connection| {
            Some(CalendarConnectionRow {
                id: i32::try_from(connection.id).ok()?,
                kind: connection.kind.as_str().into(),
                base_url: connection.base_url.as_str().into(),
                host: url::Url::parse(&connection.base_url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_default()
                    .into(),
                username: connection.username.as_str().into(),
                calendar_name: match connection.calendars.as_slice() {
                    [name] => name.as_str().into(),
                    _ => Default::default(),
                },
                calendar_count: i32::try_from(connection.calendars.len()).unwrap_or(i32::MAX),
                enabled: connection.enabled,
                error: connection.last_error.as_deref().unwrap_or_default().into(),
                switches_to_jmap: connection.switches_to_jmap,
            })
        })
        .collect::<Vec<_>>();
    ModelRc::new(VecModel::from(rows))
}

pub(super) fn connected_account_rows(app: &AppWindow) -> Vec<AccountRow> {
    let model = app.get_connected_accounts();
    (0..model.row_count())
        .filter_map(|index| model.row_data(index))
        .collect()
}

/// The accounts mail can be written from, leaving out those that only
/// receive mail (#252).
pub(super) fn sending_accounts(app: &AppWindow) -> ModelRc<AccountRow> {
    ModelRc::new(VecModel::from(
        connected_account_rows(app)
            .into_iter()
            .filter(|account| !account.receive_only)
            .collect::<Vec<_>>(),
    ))
}

/// Builds the cards of the accounts in Settings again as the answer to what
/// the user chose there arrives. A control keeps what the user chose, and no
/// longer follows its account, so one whose choice was refused would go on
/// showing it.
pub(super) fn renew_account_rows(app: &AppWindow) {
    app.set_connected_accounts(ModelRc::new(VecModel::from(connected_account_rows(app))));
}

/// Changes only the rows that differ while the accounts and their order stay,
/// so Settings keeps the cards it built, with a name being typed in one.
fn show_account_rows(app: &AppWindow, shown: &[AccountRow], mut rows: Vec<AccountRow>) {
    let same_accounts = shown
        .iter()
        .map(|account| account.id)
        .eq(rows.iter().map(|account| account.id));
    if !same_accounts {
        app.set_connected_accounts(ModelRc::new(VecModel::from(rows)));
        return;
    }
    let model = app.get_connected_accounts();
    for (index, (row, shown)) in rows.iter_mut().zip(shown).enumerate() {
        // Models are equal only when they are the same one.
        keep_equal_model(
            &mut row.certificate_exceptions,
            &shown.certificate_exceptions,
        );
        keep_equal_model(&mut row.dhe_servers, &shown.dhe_servers);
        keep_equal_model(&mut row.calendar_connections, &shown.calendar_connections);
        if *row != *shown {
            model.set_row_data(index, std::mem::take(row));
        }
    }
}

fn keep_equal_model<T: PartialEq + 'static>(model: &mut ModelRc<T>, shown: &ModelRc<T>) {
    if model.iter().eq(shown.iter()) {
        *model = shown.clone();
    }
}

pub(super) fn apply_connected_account_rows(app: &AppWindow, rows: Vec<AccountRow>) {
    let selected = rows
        .iter()
        .find(|account| account.id == app.get_new_mail_account() && !account.receive_only)
        .or_else(|| {
            rows.iter()
                .find(|account| account.id == app.get_compose_account_id() && !account.receive_only)
        })
        .or_else(|| rows.iter().find(|account| !account.receive_only));
    if selected.is_none() && !rows.is_empty() {
        app.set_compose_account_id(-1);
        app.set_compose_from_label(app.global::<I18n>().invoke_no_sending_account());
    } else {
        set_compose_account(app, selected);
    }
    let before = connected_account_rows(app);
    show_account_rows(app, &before, rows);
    oauth_browser::accounts_changed(app, &before);
    crate::company_directory::accounts_changed(app);
    show_new_mail_accounts(app);
    composer::accounts_changed(app);
    #[cfg(any(mobile, test))]
    crate::notifications::ui::ask_for_permission(app);
}

/// New mail starts from the account the last message was written from,
/// unless Settings names an account that sends to start it from.
pub(super) fn remember_compose_account(app: &AppWindow, account_id: i32) {
    let configured = app.get_new_mail_account();
    if app.get_compose_account_id() == account_id
        || new_mail_choices(app)
            .iter()
            .any(|account| account.id == configured)
    {
        return;
    }
    if let Some(account) = connected_account_rows(app)
        .iter()
        .find(|account| account.id == account_id && !account.receive_only)
    {
        set_compose_account(app, Some(account));
    }
}

fn set_compose_account(app: &AppWindow, account: Option<&AccountRow>) {
    if let Some(account) = account {
        app.set_compose_account_id(account.id);
        app.set_compose_from_label(if account.name == account.email {
            account.email.clone()
        } else {
            format!("{}  <{}>", account.name, account.email).into()
        });
    } else {
        app.set_compose_account_id(-1);
        app.set_compose_from_label(app.global::<I18n>().invoke_no_connected_account());
    }
}

/// New mail starts from the account Settings names (#571), else from the
/// account whose mailbox, folder or label the mail view shows, else from an
/// account the view shows, so writing from a profile sends from one of its
/// accounts.
pub(super) fn prefer_shown_compose_account(app: &AppWindow, state: &InboxState) {
    let rows = connected_account_rows(app);
    let sending = |id: i64| {
        rows.iter()
            .find(|account| i64::from(account.id) == id && !account.receive_only)
    };
    let chosen = sending(i64::from(app.get_new_mail_account()))
        .or_else(|| state.scope_account().and_then(sending));
    if let Some(account) = chosen {
        if account.id != app.get_compose_account_id() {
            set_compose_account(app, Some(account));
        }
        return;
    }
    if state.shows_account(i64::from(app.get_compose_account_id())) {
        return;
    }
    if let Some(account) = rows
        .iter()
        .find(|account| state.shows_account(i64::from(account.id)) && !account.receive_only)
    {
        set_compose_account(app, Some(account));
    }
}

/// What Settings offers new mail to start from (#571): the account the mail
/// view shows, then each account that sends, by address.
fn show_new_mail_accounts(app: &AppWindow) {
    let accounts = new_mail_choices(app);
    let configured = app.get_new_mail_account();
    let mut choices = vec![app.global::<I18n>().invoke_new_mail_from_view()];
    choices.extend(accounts.iter().map(|account| account.email.clone()));
    let index = accounts
        .iter()
        .position(|account| account.id == configured)
        .map_or(0, |index| index + 1);
    app.set_new_mail_account_choices(ModelRc::new(VecModel::from(choices)));
    app.set_new_mail_account_index(i32::try_from(index).unwrap_or(0));
}

/// The accounts Settings lists for new mail to start from, in its order.
fn new_mail_choices(app: &AppWindow) -> Vec<AccountRow> {
    connected_account_rows(app)
        .into_iter()
        .filter(|account| !account.receive_only)
        .collect()
}

/// The account choice `index` of Settings names, or none for the account
/// the mail view shows.
pub(super) fn new_mail_account_at(app: &AppWindow, index: i32) -> Option<i64> {
    let index = usize::try_from(index).ok()?.checked_sub(1)?;
    new_mail_choices(app)
        .get(index)
        .map(|account| i64::from(account.id))
}

/// Start new mail from `account`, or from the account the mail view shows
/// when there is none.
pub(super) fn apply_new_mail_account(app: &AppWindow, account: Option<i64>) {
    app.set_new_mail_account(
        account
            .and_then(|account| i32::try_from(account).ok())
            .unwrap_or(-1),
    );
    show_new_mail_accounts(app);
    if let Some(account) = new_mail_choices(app)
        .iter()
        .find(|row| row.id == app.get_new_mail_account())
    {
        set_compose_account(app, Some(account));
    }
}

/// How Settings names an account's check interval: "app", the minutes, or
/// "manual".
fn check_interval_choice(interval: CheckInterval) -> String {
    match interval {
        CheckInterval::App => "app".to_owned(),
        CheckInterval::Minutes(minutes) => minutes.to_string(),
        CheckInterval::Manual => "manual".to_owned(),
    }
}

/// The interval Settings' choice `value` names.
pub(super) fn check_interval_from_choice(value: &str) -> Option<CheckInterval> {
    let interval = match value {
        "app" => CheckInterval::App,
        "manual" => CheckInterval::Manual,
        minutes => CheckInterval::Minutes(minutes.parse().ok()?),
    };
    interval.is_offered().then_some(interval)
}

/// Accounts' checks moved on: their states, and when a check last caught
/// each Inbox up. Only the status shown for them changes.
pub(super) fn apply_account_states(
    app: &AppWindow,
    inbox_state: &Rc<RefCell<InboxState>>,
    states: &HashMap<i64, crate::startup::AccountSyncState>,
    caught_up: &HashMap<i64, i64>,
) {
    let mut state_guard = inbox_state.borrow_mut();
    let InboxState {
        connected_accounts,
        account_activity,
        ..
    } = &mut *state_guard;
    let mut changed = false;
    // The accounts at rest that were checked, most of which never showed it.
    let mut checked = Vec::new();
    for account in connected_accounts {
        if let Some(synced) = states.get(&account.id) {
            if account.sync_state != synced.state {
                account.sync_state.clone_from(&synced.state);
                changed = true;
            }
            if account.sync_error != synced.error {
                account.sync_error.clone_from(&synced.error);
                changed = true;
            }
            if account.sync_retry_at != synced.retry_at {
                account.sync_retry_at = synced.retry_at;
                changed = true;
            }
            if let Some(began) = synced.checking_since {
                account_activity.checks_since(account.id, began);
                changed = true;
            }
        }
        if let Some(&at) = caught_up.get(&account.id) {
            if account.caught_up_at != Some(at) {
                account.caught_up_at = Some(at);
                changed = true;
            }
            if account.sync_state == "idle" {
                checked.push(account.id);
            }
        }
    }
    drop(state_guard);
    if changed {
        account_status::refresh(app, inbox_state);
    }
    for account_id in checked {
        oauth_browser::account_checked(app, account_id);
    }
}

pub(super) fn reorder_connected_account_rows(
    app: &AppWindow,
    source_id: i64,
    target_id: i64,
    after: bool,
) -> bool {
    let mut rows = connected_account_rows(app);
    let Some(source_index) = rows
        .iter()
        .position(|account| i64::from(account.id) == source_id)
    else {
        return false;
    };
    let source = rows.remove(source_index);
    let Some(target_index) = rows
        .iter()
        .position(|account| i64::from(account.id) == target_id)
    else {
        return false;
    };
    rows.insert(target_index + usize::from(after), source);
    apply_connected_account_rows(app, rows);
    true
}

/// Print the message `reader` shows, and tell what came of it.
pub(super) fn print_shown_message(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    reader: ReaderKey,
) {
    if let Err(error) = start_printing(app, state, runtime, reader) {
        crate::undo::tell(app, error);
    }
}

/// An error that is known at once. The page can take a moment to read, and tells
/// of itself.
pub(super) fn start_printing(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    reader: ReaderKey,
) -> Result<(), UiMessage> {
    let failed = |error: String| UiMessage::detail("Could not print message: {}", error);
    let message = crate::reader_host::shown_message(state, reader)
        .ok_or_else(|| failed("no message is selected".to_owned()))?;
    // Its first words alone would read as the whole message on paper.
    if !message.has_body() && message.body_pending {
        return Err(if message.body_failure.is_empty() {
            UiMessage::plain("This message is still loading. Print it again in a moment.")
        } else {
            UiMessage::plain("This message couldn't be downloaded.")
        });
    }
    let pictures = crate::reader_host::renderer(state, reader)
        .map(|renderer| renderer.borrow().pictures_from_the_web())
        .unwrap_or_default();
    let page = crate::mail_render_projection::html_source(&message);
    let weak = app.as_weak();
    crate::reader_host::with_whole_page(state, runtime, page, move |html| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let opened = html.and_then(|html| {
            let page = crate::print_page::of(&app, &message, &html, pictures);
            open_temporary_html(PRINTED_FILE, &page, tell_later(&app, failed))
        });
        match opened {
            Ok(()) => app.set_render_status(UiMessage::plain("Opened the system print view.")),
            Err(error) => crate::undo::tell(&app, failed(error)),
        }
    });
    Ok(())
}

/// Open the message `reader` shows in the browser, and tell what came of it.
pub(super) fn open_shown_message_in_browser(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    reader: ReaderKey,
) {
    let failed = |error| UiMessage::detail("Could not open message in browser: {}", error);
    let tell = move |app: &AppWindow, opened: Result<(), String>| match opened {
        Ok(()) => app.set_render_status(UiMessage::plain("Opened the message in your browser.")),
        Err(error) => crate::undo::tell(app, failed(error)),
    };
    let Some(message) = crate::reader_host::shown_message(state, reader) else {
        return tell(app, Err("selected message is no longer available".into()));
    };
    let page = crate::mail_render_projection::html_source(&message);
    let weak = app.as_weak();
    crate::reader_host::with_whole_page(state, runtime, page, move |html| {
        if let Some(app) = weak.upgrade() {
            let opened = html.and_then(|html| {
                let page = crate::email_document::export_html(&html);
                open_temporary_html(MESSAGE_FILE, &page, tell_later(&app, failed))
            });
            tell(&app, opened);
        }
    });
}

/// How the names of the files start that a browser prints and opens messages from.
const PRINTED_FILE: &str = "flectar-mail-print-";
const MESSAGE_FILE: &str = "flectar-mail-message-";
/// How long a browser has to load such a file.
const FILE_KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The folders for these files, the best one first. Programs outside the Flatpak can't see its
/// temporary folder. They can see the one every Flatpak has in memory for the time of a login,
/// where no mail reaches the disk, and its cache folder.
fn pages_folders() -> Vec<std::path::PathBuf> {
    #[cfg(all(linux_desktop, feature = "flatpak"))]
    {
        let login = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|login| login.is_absolute())
            .map(|login| login.join("app/com.flectar.mail"));
        let paths = flectar_mail_core::config::Paths::default_dirs().ok();
        login
            .into_iter()
            .chain(paths.map(|paths| paths.temp_dir()))
            .collect()
    }
    #[cfg(not(all(linux_desktop, feature = "flatpak")))]
    vec![std::env::temp_dir()]
}

/// Delete the files that an earlier run opened in a browser and couldn't delete itself. Those
/// it leaves for being too new go as soon as no browser needs them any more.
pub(super) async fn clear_left_temporary_html() {
    let clear = || tokio::task::spawn_blocking(|| delete_left_temporary_html(&pages_folders()));
    if clear().await.unwrap_or(false) {
        tokio::time::sleep(FILE_KEPT_FOR).await;
        let _ = clear().await;
    }
}

/// Delete the files in `folders` that an earlier run opened in a browser and couldn't delete
/// itself. Newer ones may belong to another run of the app. Tells whether there are any.
fn delete_left_temporary_html(folders: &[std::path::PathBuf]) -> bool {
    let mut newer = false;
    let entries = folders.iter().flat_map(std::fs::read_dir).flatten();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|name| {
            name.ends_with(".html")
                && (name.starts_with(PRINTED_FILE) || name.starts_with(MESSAGE_FILE))
        });
        let left = || {
            let file = entry.metadata().ok().filter(|file| file.is_file())?;
            file.modified().ok()?.elapsed().ok()
        };
        if ours && let Some(age) = left() {
            if age > FILE_KEPT_FOR {
                let _ = std::fs::remove_file(entry.path());
            } else {
                newer = true;
            }
        }
    }
    newer
}

/// Materialize browser/print HTML without a predictable path or permissive
/// mode, then remove it after the browser has had ample time to load it.
/// `failed` hears of what goes wrong after this returned.
fn open_temporary_html(
    prefix: &str,
    html: &str,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    use std::io::Write;
    let write = |file: &mut std::fs::File| file.write_all(html.as_bytes());
    let file =
        temporary_html(&pages_folders(), prefix, write).map_err(|error| error.to_string())?;
    #[cfg(all(linux_desktop, feature = "flatpak"))]
    {
        hand_over(file, crate::browser::open_page, FILE_KEPT_FOR, failed)
    }
    #[cfg(not(all(linux_desktop, feature = "flatpak")))]
    {
        // The browser is started before this returns.
        drop(failed);
        let (_file, path) = file.keep().map_err(|error| error.error.to_string())?;
        let url = reqwest::Url::from_file_path(&path)
            .map_err(|()| "could not convert the temporary HTML path to a URL".to_owned())?;
        if let Err(error) = start_browser(url.as_str()) {
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
        let _ = std::thread::Builder::new()
            .name("flectar-mail-temp-cleanup".into())
            .spawn(move || {
                std::thread::sleep(FILE_KEPT_FOR);
                let _ = std::fs::remove_file(path);
            });
        Ok(())
    }
}

#[cfg(test)]
type Browser = fn(&str) -> Result<(), String>;

#[cfg(test)]
thread_local! {
    /// What a test has in place of the browser.
    static BROWSER: std::cell::Cell<Option<Browser>> = const { std::cell::Cell::new(None) };
}

#[cfg(not(all(linux_desktop, feature = "flatpak")))]
fn start_browser(url: &str) -> Result<(), String> {
    #[cfg(test)]
    if let Some(browser) = BROWSER.get() {
        return browser(url);
    }
    webbrowser::open(url).map_err(|error| error.to_string())
}

/// What `write` writes in a new file that only its owner can read, in the first of `folders`
/// that is there and has room for all of it.
fn temporary_html(
    folders: &[std::path::PathBuf],
    prefix: &str,
    write: impl Fn(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<tempfile::NamedTempFile> {
    let mut failed = std::io::Error::from(std::io::ErrorKind::NotFound);
    for folder in folders {
        let file = tempfile::Builder::new()
            .prefix(prefix)
            .suffix(".html")
            .tempfile_in(folder);
        // A file that isn't whole is deleted as it is dropped here.
        match file.and_then(|mut file| write(file.as_file_mut()).map(|()| file)) {
            Ok(file) => return Ok(file),
            Err(error) => failed = error,
        }
    }
    Err(failed)
}

/// Have the desktop open `page` with `open`, which returns once the person has answered what the
/// desktop asks. That can take a while, so it runs on a thread of its own. The file stays for
/// `kept_for` after a browser got it, and goes at once when none did.
#[cfg(all(linux_desktop, any(test, feature = "flatpak")))]
fn hand_over(
    page: tempfile::NamedTempFile,
    open: impl FnOnce(&std::fs::File) -> Result<crate::browser::Handed, String> + Send + 'static,
    kept_for: std::time::Duration,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    // The desktop refuses a file that is open for writing. The path deletes the file when it is
    // dropped, also when the thread can't start.
    let path = page.into_temp_path();
    let file = std::fs::File::open(&path).map_err(|error| error.to_string())?;
    std::thread::Builder::new()
        .name("flectar-mail-page".into())
        .spawn(move || {
            let opened = open(&file);
            drop(file);
            if opened == Ok(crate::browser::Handed::Opened) {
                std::thread::sleep(kept_for);
            }
            drop(path);
            if let Err(error) = opened {
                failed(error);
            }
        })
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Tells of an error that came after the action, in the words of `message`.
pub(super) fn tell_later(
    app: &AppWindow,
    message: fn(String) -> UiMessage,
) -> impl FnOnce(String) + Send + use<> {
    let app = app.as_weak();
    move |error| {
        let _ = app.upgrade_in_event_loop(move |app| {
            crate::undo::tell(&app, message(error));
        });
    }
}

pub(super) fn normalize_appimage_environment() {
    let Ok(xdg_data_dirs) = std::env::var("XDG_DATA_DIRS") else {
        return;
    };

    // Older cargo-appimage launchers can accidentally include the variable
    // name in its value. Let desktop/font discovery fall back to the host's
    // normal search paths instead of feeding that malformed value to Slint.
    if xdg_data_dirs.starts_with("XDG_DATA_DIRS=") {
        // SAFETY: `run` calls this before backend selection, the Tokio runtime,
        // or any application worker thread exists, so no concurrent environment
        // access can race this process-wide mutation.
        unsafe { std::env::remove_var("XDG_DATA_DIRS") };
    }
}

#[cfg(test)]
mod temporary_html_tests {
    use super::*;

    #[test]
    fn files_an_earlier_run_opened_in_a_browser_are_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let old = std::time::SystemTime::now() - FILE_KEPT_FOR - FILE_KEPT_FOR;
        let file = |name: &str, old_since: Option<std::time::SystemTime>| {
            let file = std::fs::File::create(folder.path().join(name)).unwrap();
            if let Some(time) = old_since {
                file.set_modified(time).unwrap();
            }
        };
        file("flectar-mail-print-abc123.html", Some(old));
        file("flectar-mail-message-abc123.html", Some(old));
        file("flectar-mail-print-new123.html", None);
        file("flectar-mail-print-abc123.pdf", Some(old));
        file("notes.html", Some(old));
        std::fs::create_dir(folder.path().join("flectar-mail-print-folder.html")).unwrap();

        // One of the folders is missing, as the one for a login can be.
        let folders = [folder.path().join("missing"), folder.path().into()];
        assert!(delete_left_temporary_html(&folders));

        let left = std::fs::read_dir(folder.path()).unwrap();
        let mut left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(
            left,
            [
                "flectar-mail-print-abc123.pdf",
                "flectar-mail-print-folder.html",
                "flectar-mail-print-new123.html",
                "notes.html",
            ]
        );
        // Nothing is left to come back for once no browser needs the new one.
        file("flectar-mail-print-new123.html", Some(old));
        assert!(!delete_left_temporary_html(&folders));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_page_goes_where_it_fits_and_leaves_no_half_of_it() {
        use std::io::{Error, ErrorKind, Write};
        let (small, large) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let missing = small.path().join("missing");
        let folders = [missing, small.path().into(), large.path().into()];
        let tries = std::cell::Cell::new(0);
        let write = |room: usize| {
            let tries = &tries;
            move |file: &mut std::fs::File| {
                tries.set(tries.get() + 1);
                file.write_all(b"one ")?;
                if tries.get() < room {
                    return Err(Error::from(ErrorKind::StorageFull));
                }
                file.write_all(b"letter")
            }
        };
        let page = temporary_html(&folders, PRINTED_FILE, write(2)).unwrap();
        assert_eq!(page.path().parent(), Some(large.path()));
        assert_eq!(std::fs::read(page.path()).unwrap(), b"one letter");
        let files = |folder: &std::path::Path| std::fs::read_dir(folder).unwrap().count();
        assert_eq!((files(small.path()), files(large.path())), (0, 1));
        drop(page);

        // Neither has room.
        let error = temporary_html(&folders, PRINTED_FILE, write(9)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::StorageFull);
        assert_eq!((files(small.path()), files(large.path())), (0, 0));
    }

    #[cfg(linux_desktop)]
    mod handed_to_the_desktop {
        use super::*;
        use crate::browser::Handed;
        use std::io::{Read, Write};
        use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};
        use std::sync::mpsc::{Receiver, Sender, channel};
        use std::time::{Duration, Instant};

        /// The desktop's question about one page, which waits until the test answers it.
        struct Question {
            read: String,
            mode: u32,
            open_for: i32,
            answer: Sender<Result<Handed, String>>,
        }

        /// Hands a page that says `words` over to a stand-in for the desktop's portal.
        fn print(
            folder: &std::path::Path,
            words: &str,
            kept_for: Duration,
        ) -> (Receiver<Question>, Receiver<String>) {
            let write = |file: &mut std::fs::File| file.write_all(words.as_bytes());
            let page = temporary_html(&[folder.into()], PRINTED_FILE, write).unwrap();
            let (asked, questions) = channel();
            let portal = move |mut file: &std::fs::File| {
                let mut read = String::new();
                file.read_to_string(&mut read).unwrap();
                let mode = file.metadata().unwrap().permissions().mode() & 0o777;
                // SAFETY: the descriptor is open for as long as `file` is borrowed.
                let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
                let (answer, answered) = channel();
                let question = Question {
                    read,
                    mode,
                    open_for: flags & libc::O_ACCMODE,
                    answer,
                };
                asked.send(question).unwrap();
                answered.recv().unwrap()
            };
            let (failed, errors) = channel();
            let failed = move |error| failed.send(error).unwrap();
            hand_over(page, portal, kept_for, failed).unwrap();
            (questions, errors)
        }

        fn question(questions: &Receiver<Question>) -> Question {
            questions.recv_timeout(Duration::from_secs(20)).unwrap()
        }

        fn pages(folder: &std::path::Path) -> usize {
            std::fs::read_dir(folder).unwrap().count()
        }

        fn until_gone(folder: &std::path::Path) {
            let end = Instant::now() + Duration::from_secs(20);
            while pages(folder) > 0 {
                assert!(Instant::now() < end, "the page is still there");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        const LONG: Duration = Duration::from_secs(600);

        #[test]
        fn a_page_is_its_owners_alone_and_open_for_reading_only() {
            let folder = tempfile::tempdir().unwrap();
            let (questions, _errors) = print(folder.path(), "one letter", LONG);
            let asked = question(&questions);
            assert_eq!(asked.read, "one letter");
            assert_eq!(asked.mode, 0o600);
            assert_eq!(asked.open_for, libc::O_RDONLY);
            asked.answer.send(Ok(Handed::Cancelled)).unwrap();
            until_gone(folder.path());
        }

        /// Two prints wait side by side, and each goes its own way.
        #[test]
        fn a_page_waits_for_the_answer_and_stays_for_the_browser() {
            let folder = tempfile::tempdir().unwrap();
            let kept_for = Duration::from_millis(400);
            let (first, first_errors) = print(folder.path(), "first", kept_for);
            let (second, second_errors) = print(folder.path(), "second", kept_for);
            let (first, second) = (question(&first), question(&second));
            assert_eq!((&*first.read, &*second.read), ("first", "second"));
            // The questions may stay open longer than a browser needs for the page.
            std::thread::sleep(kept_for * 2);
            assert_eq!(pages(folder.path()), 2);

            second.answer.send(Ok(Handed::Cancelled)).unwrap();
            assert!(second_errors.recv_timeout(LONG).is_err());
            assert_eq!(pages(folder.path()), 1);

            let opened = Instant::now();
            first.answer.send(Ok(Handed::Opened)).unwrap();
            until_gone(folder.path());
            assert!(opened.elapsed() >= kept_for);
            assert!(first_errors.recv_timeout(LONG).is_err());
        }

        #[test]
        fn a_page_no_browser_got_goes_at_once_and_the_error_is_told() {
            let folder = tempfile::tempdir().unwrap();
            let (questions, errors) = print(folder.path(), "one letter", LONG);
            let asked = question(&questions);
            asked.answer.send(Err("no portal".into())).unwrap();
            let error = errors.recv_timeout(Duration::from_secs(20));
            assert_eq!(error.unwrap(), "no portal");
            assert_eq!(pages(folder.path()), 0);
        }
    }
}

#[cfg(all(test, desktop))]
mod told_errors_tests {
    use super::*;
    use crate::mail_scope::Scope;
    use crate::reader_host::ReaderRef;
    use crate::reader_window_tests::{inbox_with_events, list, show_in_main, until};
    use crate::{ExternalUrlOpener, Notice, ReaderWindows};

    #[test]
    fn what_goes_wrong_after_the_action_is_told_in_the_window() {
        let (inbox, events) = inbox_with_events();
        let opener = ExternalUrlOpener::new(|_| Ok(()));
        crate::undo::install(&inbox.app, &inbox.state, inbox.runtime.handle(), opener);
        let failed = |error| UiMessage::detail("Could not print message: {}", error);
        let later = tell_later(&inbox.app, failed);
        std::thread::spawn(move || later("no portal".into()));
        let notice = inbox.app.global::<Notice>();
        until(&inbox, &events, || notice.get_shown());
        assert_eq!(notice.get_message().key, "Could not print message: {}");
        assert_eq!(notice.get_message().argument, "no portal");
    }

    #[test]
    fn a_number_no_program_can_call_is_told() {
        let (inbox, _events) = inbox_with_events();
        let opener = ExternalUrlOpener::new(|_| Err("no program".into()));
        let runtime = inbox.runtime.handle();
        crate::undo::install(&inbox.app, &inbox.state, runtime, opener.clone());
        crate::renderer_input_controller::register_renderer_input_callbacks(
            &ReaderRef::main(&inbox.app),
            &Rc::new(RefCell::new(GpuEmailRenderer::default())),
            false,
            opener,
        );
        inbox.app.invoke_open_email_link("tel:+123456789".into());
        let notice = inbox.app.global::<Notice>();
        assert!(notice.get_shown());
        assert_eq!(notice.get_message().key, "Could not open link: {}");
        assert_eq!(notice.get_message().argument, "no program");
    }

    #[test]
    fn both_windows_tell_when_no_browser_opens_a_message() {
        let (inbox, _events) = inbox_with_events();
        let opener = ExternalUrlOpener::new(|_| Ok(()));
        crate::undo::install(&inbox.app, &inbox.state, inbox.runtime.handle(), opener);
        BROWSER.set(Some(|_| Err("no browser".into())));
        let row = list(&inbox, Scope::UNIFIED_INBOX);
        show_in_main(&inbox, &row, 1);
        inbox.app.global::<ReaderWindows>().invoke_open(row.id);
        crate::reader_window::load_now(1, &inbox.runtime);
        let host = crate::reader_window::host(1).unwrap().upgrade();
        let Some(ReaderRef::Window { window, .. }) = host else {
            panic!("the message has no window");
        };

        let notice = inbox.app.global::<Notice>();
        let told = || {
            assert!(notice.get_shown());
            let message = notice.get_message();
            assert_eq!(message.key, "Could not open message in browser: {}");
            assert_eq!(message.argument, "no browser");
            notice.invoke_dismiss();
            assert!(!notice.get_shown());
        };
        let runtime = inbox.runtime.handle();
        open_shown_message_in_browser(&inbox.app, &inbox.state, runtime, ReaderKey::Main);
        told();
        window.invoke_open_message_in_browser();
        told();
        crate::reader_window::close_all();
    }
}

#[cfg(test)]
mod mail_transport_suggestion_tests {
    use super::*;

    fn config(id: i64, email: &str, incoming_host: &str, smtp_host: &str) -> AccountConfig {
        AccountConfig {
            id,
            email: email.into(),
            display_name: None,
            name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: flectar_mail_core::models::AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: email.into(),
            jmap_url: String::new(),
            jmap_account_id: None,
            ews_url: String::new(),
            incoming_host: incoming_host.into(),
            incoming_port: 993,
            smtp_host: smtp_host.into(),
            smtp_port: 465,
            settings: flectar_mail_core::models::AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            )),
        }
    }

    #[test]
    fn reuses_the_unique_transport_for_a_matching_domain() {
        let configs = vec![config(
            1,
            "first@Example.com",
            "imap.example.com",
            "smtp.example.com",
        )];
        let suggestion =
            reusable_mail_transport(&configs, "second@example.COM", MailProtocol::Imap).unwrap();
        assert_eq!(suggestion.incoming_host, "imap.example.com");
        assert_eq!(suggestion.smtp_host, "smtp.example.com");
    }

    #[test]
    fn leaves_ambiguous_or_incomplete_addresses_untouched() {
        let configs = vec![
            config(
                1,
                "first@example.com",
                "imap-a.example.com",
                "smtp.example.com",
            ),
            config(
                2,
                "other@example.com",
                "imap-b.example.com",
                "smtp.example.com",
            ),
        ];
        assert!(reusable_mail_transport(&configs, "new@example.com", MailProtocol::Imap).is_none());
        assert!(reusable_mail_transport(&configs, "new@", MailProtocol::Imap).is_none());
    }

    #[test]
    fn only_accounts_of_the_form_protocol_are_reused() {
        let mut pop3 = config(2, "pop@example.com", "pop.example.com", "smtp.example.com");
        pop3.mail_protocol = MailProtocol::Pop3;
        let configs = vec![
            config(
                1,
                "imap@example.com",
                "imap.example.com",
                "smtp.example.com",
            ),
            pop3,
        ];
        let host = |protocol| {
            reusable_mail_transport(&configs, "new@example.com", protocol)
                .map(|config| config.incoming_host.as_str())
        };
        assert_eq!(host(MailProtocol::Pop3), Some("pop.example.com"));
        assert_eq!(host(MailProtocol::Imap), Some("imap.example.com"));
        assert_eq!(host(MailProtocol::Jmap), None);
    }

    #[test]
    fn gmail_addresses_get_gmails_servers() {
        let suggestion =
            suggested_mail_transport(&[], "Someone@GMail.com", MailProtocol::Imap).unwrap();
        assert_eq!(
            (suggestion.incoming_host.as_str(), suggestion.incoming_port),
            ("imap.gmail.com", 993)
        );
        assert_eq!(
            (suggestion.smtp_host.as_str(), suggestion.smtp_port),
            ("smtp.gmail.com", 465)
        );
        assert_eq!(
            suggestion.settings.connection,
            MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
        );
        assert!(
            suggested_mail_transport(&[], "someone@googlemail.com", MailProtocol::Imap).is_some()
        );
        assert!(suggested_mail_transport(&[], "someone@gmail.com", MailProtocol::Pop3).is_none());
        assert!(suggested_mail_transport(&[], "someone@gmail.co", MailProtocol::Imap).is_none());
    }

    #[test]
    fn an_account_signed_in_through_google_is_known_by_its_address() {
        let mut google = config(1, "jane.doe@gmail.com", "", "");
        google.provider = Provider::Gmail;
        let own_domain = config(2, "jane@example.com", "imap.gmail.com", "smtp.gmail.com");
        let configs = [google, own_domain];
        let misses = |address, available| misses_google_sign_in(&configs, address, available);
        assert!(misses(" JaneDoe@googlemail.com ", false));
        assert!(!misses(" JaneDoe@googlemail.com ", true));
        assert!(!misses("jane@example.com", false));
        assert!(!misses("jane@gmail.com", false));
    }

    #[test]
    fn a_google_app_password_loses_its_spaces() {
        const PASTED: &str = "abcd efgh\u{a0}ijkl mnop";
        let sent = |protocol, server| password_to_send(protocol, server, PASTED);
        assert_eq!(
            sent(MailProtocol::Imap, " IMAP.gmail.com"),
            "abcdefghijklmnop"
        );
        assert_eq!(
            sent(MailProtocol::Pop3, "pop.gmail.com"),
            "abcdefghijklmnop"
        );
        assert_eq!(
            sent(MailProtocol::Imap, "imap.googlemail.com"),
            "abcdefghijklmnop"
        );
        assert_eq!(
            sent(MailProtocol::Pop3, "pop.googlemail.com"),
            "abcdefghijklmnop"
        );
        assert_eq!(sent(MailProtocol::Imap, "imap.example.com"), PASTED);
        // The form keeps the servers of a type that was chosen before.
        assert_eq!(sent(MailProtocol::Jmap, "imap.gmail.com"), PASTED);
        assert_eq!(sent(MailProtocol::Exchange, "imap.gmail.com"), PASTED);
        // An SMTP password of its own goes to the sending server alone.
        for server in [" SMTP.gmail.com", "smtp.googlemail.com"] {
            assert_eq!(smtp_password_to_send(server, PASTED), "abcdefghijklmnop");
        }
        assert_eq!(smtp_password_to_send("smtp.example.com", PASTED), PASTED);
    }

    #[test]
    fn the_users_own_gmail_settings_win() {
        let configs = vec![config(
            1,
            "first@gmail.com",
            "imap.proxy.example",
            "smtp.proxy.example",
        )];
        let suggestion =
            suggested_mail_transport(&configs, "second@gmail.com", MailProtocol::Imap).unwrap();
        assert_eq!(suggestion.incoming_host, "imap.proxy.example");
    }
}

#[cfg(test)]
mod new_mail_account_tests {
    use super::*;
    use slint::platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };

    struct Headless(Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn row(id: i32, receive_only: bool) -> AccountRow {
        AccountRow {
            id,
            email: format!("account-{id}@example.test").into(),
            name: format!("Account {id}").into(),
            receive_only,
            ..Default::default()
        }
    }

    fn choices(app: &AppWindow) -> Vec<String> {
        app.get_new_mail_account_choices()
            .iter()
            .map(|choice| choice.to_string())
            .collect()
    }

    fn calendar(host: &str) -> ModelRc<crate::CalendarConnectionRow> {
        ModelRc::new(VecModel::from(vec![crate::CalendarConnectionRow {
            id: 1,
            host: host.into(),
            ..Default::default()
        }]))
    }

    // One test, as a platform belongs to one thread.
    fn accounts_that_stay_keep_their_model(app: &AppWindow) {
        let rows = |second: &str, host: &str| {
            let mut rows = vec![row(1, false), row(2, false)];
            rows[0].calendar_connections = calendar(host);
            rows[1].name = second.into();
            rows
        };
        apply_connected_account_rows(app, rows("Second", "one.example.test"));
        let model = app.get_connected_accounts();
        let connections = model.row_data(0).unwrap().calendar_connections;

        apply_connected_account_rows(app, rows("Renamed", "one.example.test"));
        assert!(app.get_connected_accounts() == model);
        assert_eq!(model.row_data(1).unwrap().name, "Renamed");
        // Equal connections keep their model, which nothing builds again.
        assert!(model.row_data(0).unwrap().calendar_connections == connections);

        apply_connected_account_rows(app, rows("Renamed", "two.example.test"));
        assert!(app.get_connected_accounts() == model);
        let changed = model.row_data(0).unwrap().calendar_connections;
        assert_eq!(changed.row_data(0).unwrap().host, "two.example.test");

        // Another order, another account and the answer to a choice in
        // Settings each make a new one.
        let mut turned = rows("Renamed", "two.example.test");
        turned.reverse();
        apply_connected_account_rows(app, turned);
        let turned = app.get_connected_accounts();
        assert!(turned != model);
        apply_connected_account_rows(app, vec![row(2, false)]);
        let one = app.get_connected_accounts();
        assert!(one != turned);
        renew_account_rows(app);
        assert!(app.get_connected_accounts() != one);
        assert_eq!(app.get_connected_accounts().row_data(0).unwrap().id, 2);
    }

    #[test]
    fn new_mail_starts_from_the_account_settings_or_the_view_names() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let mut state = InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::new(runtime.handle(), dir.path().join("warm.json")),
        );
        apply_new_mail_account(&app, None);
        apply_connected_account_rows(&app, vec![row(1, false), row(2, false), row(3, true)]);
        assert_eq!(app.get_compose_account_id(), 1);
        // Settings lists the accounts that send, after the account the view
        // shows.
        assert_eq!(
            choices(&app)[1..],
            ["account-1@example.test", "account-2@example.test"]
        );
        assert_eq!(app.get_new_mail_account_index(), 0);

        // The account whose mailbox the view shows, and the last one in a
        // view across accounts.
        state.scope = Scope::Account {
            account_id: 2,
            mailbox: StandardMailbox::Inbox,
        };
        prefer_shown_compose_account(&app, &state);
        assert_eq!(app.get_compose_account_id(), 2);
        state.scope = Scope::UNIFIED_INBOX;
        prefer_shown_compose_account(&app, &state);
        assert_eq!(app.get_compose_account_id(), 2);
        // A receive-only account's mailbox leaves it as it was.
        state.scope = Scope::Account {
            account_id: 3,
            mailbox: StandardMailbox::Inbox,
        };
        prefer_shown_compose_account(&app, &state);
        assert_eq!(app.get_compose_account_id(), 2);

        // The account Settings names holds wherever the view goes, and
        // writing from another account once doesn't change it.
        assert_eq!(new_mail_account_at(&app, 1), Some(1));
        assert_eq!(new_mail_account_at(&app, 0), None);
        assert_eq!(new_mail_account_at(&app, 3), None);
        apply_new_mail_account(&app, Some(1));
        assert_eq!(app.get_compose_account_id(), 1);
        assert_eq!(app.get_new_mail_account_index(), 1);
        state.scope = Scope::Account {
            account_id: 2,
            mailbox: StandardMailbox::Inbox,
        };
        prefer_shown_compose_account(&app, &state);
        assert_eq!(app.get_compose_account_id(), 1);
        remember_compose_account(&app, 2);
        assert_eq!(app.get_compose_account_id(), 1);
        apply_connected_account_rows(&app, vec![row(2, false), row(1, false)]);
        assert_eq!(app.get_compose_account_id(), 1);
        assert_eq!(app.get_new_mail_account_index(), 2);

        // Back to the account the view shows.
        apply_new_mail_account(&app, None);
        prefer_shown_compose_account(&app, &state);
        assert_eq!(app.get_compose_account_id(), 2);
        assert_eq!(app.get_new_mail_account_index(), 0);

        // Once the account Settings named is gone, new mail starts as if it
        // named none.
        apply_new_mail_account(&app, Some(1));
        apply_connected_account_rows(&app, vec![row(2, false), row(4, false)]);
        assert_eq!(app.get_compose_account_id(), 2);
        assert_eq!(app.get_new_mail_account_index(), 0);
        remember_compose_account(&app, 4);
        assert_eq!(app.get_compose_account_id(), 4);

        accounts_that_stay_keep_their_model(&app);
    }
}
