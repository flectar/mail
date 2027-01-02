//! Account configuration transfer, verified database export, and local-data
//! reset callback wiring.
//!
//! These operations share the same sensitive-data boundary and platform file
//! picker constraints. Keeping them out of the composition root makes the
//! credential-exclusion and destructive-reset behavior reviewable together.

use super::*;
use crate::mail::backup::{AccountBackup, account_backup_bytes};
use flectar_mail_core::accounts::{backup as account_backup, mailbox_key};
use flectar_mail_core::models::{
    MAX_COMPOSE_ZOOM, MIN_COMPOSE_ZOOM, MailExport, Settings, normalized_workspace_list_pane_width,
    normalized_workspace_sidebar_width,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const STORAGE_CATEGORY_COUNT: usize = 5;
const STORAGE_MAIL: usize = 0;
const STORAGE_ATTACHMENTS: usize = 1;
const STORAGE_FILES: usize = 2;
const STORAGE_DATABASES: usize = 3;
const STORAGE_OTHER: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortableMailProfile {
    name: String,
    color: String,
    #[serde(default)]
    account_emails: Vec<String>,
}

pub(crate) fn portable_account_colors(
    backup: &serde_json::Value,
    imported_emails: &HashSet<String>,
) -> Result<Option<HashMap<String, String>>, String> {
    let Some(value) = backup
        .get("preferences")
        .and_then(|preferences| preferences.get("accountColors"))
    else {
        return Ok(None);
    };
    let colors = serde_json::from_value::<HashMap<String, String>>(value.clone())
        .map_err(|error| format!("invalid account color data: {error}"))?;
    if colors.len() > 100 {
        return Err("backup contains more than 100 account colors".into());
    }
    let mut normalized = HashMap::new();
    for (email, color) in colors {
        let email = email.trim().to_ascii_lowercase();
        if !imported_emails.contains(&email) {
            return Err(format!(
                "account color references an account outside the backup: {email:?}"
            ));
        }
        let valid_color = color.len() == 7
            && color.starts_with('#')
            && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit());
        if !valid_color {
            return Err(format!("account {email:?} has an invalid color"));
        }
        if normalized.insert(email.clone(), color).is_some() {
            return Err(format!("backup contains duplicate account color {email:?}"));
        }
    }
    Ok(Some(normalized))
}

pub(crate) fn portable_mail_profiles(
    backup: &serde_json::Value,
    imported_emails: &HashSet<String>,
) -> Result<Option<Vec<PortableMailProfile>>, String> {
    let Some(value) = backup
        .get("preferences")
        .and_then(|preferences| preferences.get("mailProfiles"))
    else {
        return Ok(None);
    };
    let profiles = serde_json::from_value::<Vec<PortableMailProfile>>(value.clone())
        .map_err(|error| format!("invalid profile data: {error}"))?;
    if profiles.len() > 50 {
        return Err("backup contains more than 50 profiles".into());
    }
    let mut assigned_emails = HashSet::new();
    let mut profile_names = HashSet::new();
    for profile in &profiles {
        let profile_name = profile.name.trim();
        if profile_name.is_empty()
            || profile_name.chars().count() > 48
            || profile_name.chars().any(char::is_control)
        {
            return Err("backup contains an invalid profile name".into());
        }
        let valid_color = profile.color.len() == 7
            && profile.color.starts_with('#')
            && profile.color[1..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit());
        if !valid_color {
            return Err(format!("profile {profile_name:?} has an invalid color"));
        }
        if !profile_names.insert(profile_name.to_ascii_lowercase()) {
            return Err(format!(
                "backup contains more than one profile named {:?}",
                profile.name
            ));
        }
        if profile.account_emails.len() > 100 {
            return Err(format!(
                "profile {:?} contains more than 100 accounts",
                profile.name
            ));
        }
        for email in &profile.account_emails {
            let email = email.trim().to_ascii_lowercase();
            if !imported_emails.contains(&email) {
                return Err(format!(
                    "profile {:?} references an account outside the backup",
                    profile.name
                ));
            }
            if !assigned_emails.insert(email.clone()) {
                return Err(format!(
                    "account {email:?} is assigned to more than one profile"
                ));
            }
        }
    }
    Ok(Some(profiles))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StorageScan {
    bytes: [u64; STORAGE_CATEGORY_COUNT],
    unreadable_entries: usize,
}

#[derive(Clone, Copy)]
enum StorageRoot {
    Data,
    Cache,
}

fn storage_category(root: StorageRoot, relative: &std::path::Path) -> usize {
    use std::path::Component;

    let first = relative.components().find_map(|component| match component {
        Component::Normal(value) => value.to_str(),
        _ => None,
    });
    match first {
        Some("mail") => STORAGE_MAIL,
        Some("attachments" | "draft_attachments") => STORAGE_ATTACHMENTS,
        Some("files" | "file_transfers") => STORAGE_FILES,
        _ if matches!(root, StorageRoot::Data)
            && relative
                .parent()
                .is_some_and(|parent| parent.as_os_str().is_empty())
            && relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    ["flectar-mail.db", "flectar-calendar.db", "flectar-files.db"]
                        .iter()
                        .any(|database| {
                            name == *database
                                || name.strip_prefix(database).is_some_and(|suffix| {
                                    matches!(suffix, "-wal" | "-shm" | "-journal")
                                })
                        })
                }) =>
        {
            STORAGE_DATABASES
        }
        _ => STORAGE_OTHER,
    }
}

fn scan_storage_tree(
    root: &std::path::Path,
    kind: StorageRoot,
    skipped_root: Option<&std::path::Path>,
    generation: &AtomicU64,
    ticket: u64,
    scan: &mut StorageScan,
) -> bool {
    let mut directories = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(directory) = directories.pop() {
        if generation.load(Ordering::Acquire) != ticket {
            return false;
        }
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                scan.unreadable_entries += 1;
                continue;
            }
        };
        for entry in entries {
            visited += 1;
            if visited.is_multiple_of(256) {
                if generation.load(Ordering::Acquire) != ticket {
                    return false;
                }
                std::thread::yield_now();
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    scan.unreadable_entries += 1;
                    continue;
                }
            };
            let path = entry.path();
            if skipped_root.is_some_and(|skipped| path == skipped) {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    scan.unreadable_entries += 1;
                    continue;
                }
            };
            if file_type.is_dir() {
                directories.push(path);
            } else if file_type.is_file() {
                match entry.metadata() {
                    Ok(metadata) => {
                        let relative = path.strip_prefix(root).unwrap_or(&path);
                        let category = storage_category(kind, relative);
                        scan.bytes[category] = scan.bytes[category].saturating_add(metadata.len());
                    }
                    Err(_) => scan.unreadable_entries += 1,
                }
            }
        }
    }
    generation.load(Ordering::Acquire) == ticket
}

fn scan_storage(paths: &Paths, generation: &AtomicU64, ticket: u64) -> Option<StorageScan> {
    let mut scan = StorageScan::default();
    let nested_cache = (paths.cache_dir != paths.data_dir
        && paths.cache_dir.starts_with(&paths.data_dir))
    .then_some(paths.cache_dir.as_path());
    if !scan_storage_tree(
        &paths.data_dir,
        StorageRoot::Data,
        nested_cache,
        generation,
        ticket,
        &mut scan,
    ) {
        return None;
    }
    if paths.cache_dir != paths.data_dir
        && !scan_storage_tree(
            &paths.cache_dir,
            StorageRoot::Cache,
            paths
                .data_dir
                .starts_with(&paths.cache_dir)
                .then_some(paths.data_dir.as_path()),
            generation,
            ticket,
            &mut scan,
        )
    {
        return None;
    }
    // The log has a folder of its own on some systems.
    #[cfg(desktop)]
    {
        scan.bytes[STORAGE_OTHER] +=
            crate::app_log::bytes_outside(&[&paths.data_dir, &paths.cache_dir]);
    }
    Some(scan)
}

/// The rows of Settings' storage card. Their sizes are written in the UI
/// language, which only the UI thread knows.
fn storage_rows(scan: &StorageScan) -> Vec<StorageUsageRow> {
    let total = scan.bytes.iter().copied().sum::<u64>();
    let colors = [
        slint::Color::from_rgb_u8(0x3b, 0x82, 0xf6),
        slint::Color::from_rgb_u8(0xf5, 0x9e, 0x0b),
        slint::Color::from_rgb_u8(0x22, 0xc5, 0x5e),
        slint::Color::from_rgb_u8(0xa8, 0x55, 0xf7),
        slint::Color::from_rgb_u8(0x94, 0xa3, 0xb8),
    ];
    let kinds = ["mail", "attachments", "files", "databases", "other"];
    let mut offset = 0.0f32;
    scan.bytes
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let fraction = if total == 0 {
                0.0
            } else {
                *bytes as f32 / total as f32
            };
            let row = StorageUsageRow {
                kind: kinds[index].into(),
                size: crate::number_format::bytes(*bytes).into(),
                fraction,
                offset,
                color: colors[index],
            };
            offset += fraction;
            row
        })
        .collect()
}

/// Outcome of restoring a Flectar account backup.
pub(super) struct BackupRestore {
    pub(super) report: account_backup::Report,
    /// Accounts in the backup that this device already had.
    pub(super) already_present: usize,
    /// The backup carried preferences, which replaced the current ones.
    pub(super) preferences: bool,
}

/// The width of the mail lists without their tables, which stay on this
/// device.
fn list_pane_width_to_back_up(settings: &Settings) -> i64 {
    settings
        .list_pane_width_before_table
        .unwrap_or(settings.workspace_list_pane_width)
}

/// The preferences a backup brings back into `settings`. A backup is only a
/// file anyone can make, so none of them weakens privacy.
fn restore_preferences(
    settings: &mut flectar_mail_core::models::Settings,
    preferences: &serde_json::Value,
) {
    if let Some(theme) = preferences.get("theme").and_then(|value| value.as_str())
        && matches!(theme, "system" | "carbon" | "snow" | "dark" | "light")
    {
        settings.theme = theme.to_owned();
    }
    if let Some(enabled) = preferences
        .get("monochromeSidebarIcons")
        .and_then(|value| value.as_bool())
    {
        settings.monochrome_sidebar_icons = enabled;
    }
    if let Some(views) = preferences
        .get("sidebarViews")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
    {
        settings.sidebar_views = views;
    }
    if let Some(icon) = preferences
        .get("appIcon")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::AppIcon::parse)
    {
        settings.app_icon = icon;
    }
    if let Some(enabled) = preferences
        .get("showAvatars")
        .and_then(|value| value.as_bool())
    {
        settings.show_avatars = enabled;
    }
    if let Some(enabled) = preferences
        .get("showTabs")
        .and_then(|value| value.as_bool())
    {
        settings.show_tabs = enabled;
    }
    if let Some(enabled) = preferences
        .get("conversationView")
        .and_then(|value| value.as_bool())
    {
        settings.conversation_view = enabled;
    }
    if let Some(enabled) = preferences
        .get("keepMessagesOpen")
        .and_then(|value| value.as_bool())
    {
        settings.keep_messages_open = enabled;
    }
    if let Some(frame) = preferences
        .get("windowFrame")
        .and_then(|value| value.as_str())
        && matches!(frame, "system" | "integrated")
    {
        settings.window_frame = frame.to_owned();
    }
    if let Some(layout) = preferences
        .get("workspaceLayout")
        .or_else(|| preferences.get("mailLayout"))
        .and_then(|value| value.as_str())
        && matches!(layout, "default" | "minimal")
    {
        settings.workspace_layout = layout.to_owned();
    }
    if let Some(preference) = preferences
        .get("messageAppearance")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::MessageAppearance::parse)
    {
        settings.message_appearance = preference;
        // A backup without this one was made when there was no such choice.
        settings.original_message_colors = preferences
            .get("originalMessageColors")
            .and_then(|value| value.as_bool())
            .unwrap_or_default();
    }
    if let Some(size) = preferences
        .get("interfaceTextSize")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::InterfaceTextSize::parse)
    {
        settings.interface_text_size = size;
    }
    if let Some(percent) = preferences
        .get("composeZoom")
        .and_then(serde_json::Value::as_u64)
        .and_then(|percent| u16::try_from(percent).ok())
    {
        settings.compose_zoom = percent.clamp(MIN_COMPOSE_ZOOM, MAX_COMPOSE_ZOOM);
    }
    if let Some(names) = preferences
        .get("toolbarNames")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::ToolbarNames::parse)
    {
        settings.toolbar_names = names;
    }
    if let Some(preference) = preferences
        .get("reduceMotion")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::ReduceMotion::parse)
    {
        settings.reduce_motion = preference;
    }
    if let Some(place) = preferences
        .get("attachmentsPlace")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::AttachmentsPlace::parse)
    {
        settings.attachments_place = place;
    }
    if let Some(policy) = preferences
        .get("readReceipts")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::ReadReceiptPolicy::parse)
        // A backup, which is only a file anyone can make, never lets
        // receipts go out more readily than they do now.
        && receipt_eagerness(policy) <= receipt_eagerness(settings.read_receipts)
    {
        settings.read_receipts = policy;
    }
    let days = |key: &str| {
        preferences
            .get(key)
            .and_then(|value| value.as_u64())
            .and_then(|days| u32::try_from(days).ok())
    };
    // Nor does it delete mail sooner than now; 0 keeps it.
    let keeps_as_long = |days: u32, now: u32| days == 0 || (now != 0 && days >= now);
    if let Some(days) = days("emptyTrashAfterDays")
        && keeps_as_long(days, settings.empty_trash_after_days)
    {
        settings.empty_trash_after_days = days;
    }
    if let Some(days) = days("emptyJunkAfterDays")
        && keeps_as_long(days, settings.empty_junk_after_days)
    {
        settings.empty_junk_after_days = days;
    }
    if let Some(width) = preferences
        .get("workspaceListPaneWidth")
        .and_then(|value| value.as_i64())
    {
        settings.workspace_list_pane_width = normalized_workspace_list_pane_width(width);
        settings.list_pane_width_before_table = None;
    }
    if let Some(width) = preferences.get("workspaceSidebarWidth") {
        // Null is the look's own width.
        settings.workspace_sidebar_width = width.as_i64().map(normalized_workspace_sidebar_width);
    }
    if let Some(language) = preferences.get("language").and_then(|value| value.as_str())
        && language.len() <= 32
    {
        settings.language = language.to_owned();
    }
    if let Some(format) = preferences
        .get("timeFormat")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::TimeFormat::parse)
    {
        settings.time_format = format;
    }
    if let Some(first_weekday) = preferences
        .get("firstWeekday")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::FirstWeekday::parse)
    {
        settings.first_weekday = first_weekday;
    }
    let turns_off =
        |key: &str| preferences.get(key).and_then(|value| value.as_bool()) == Some(false);
    // Nor does it turn on remote images, which tell senders when mail
    // is read.
    if turns_off("loadRemoteImages") {
        settings.load_remote_images = false;
    }
    // Nor does it start loading images automatically from addresses the
    // backup allowed: a restore may only take allowed senders away.
    if let Some(exported) = preferences
        .get("remoteImageSenders")
        .and_then(|value| value.as_array())
    {
        let allowed: HashSet<_> = exported.iter().filter_map(|value| value.as_str()).collect();
        settings
            .remote_image_senders
            .retain(|entry| allowed.contains(entry.as_str()));
    }
    // Nor does it keep tracking in links that this device takes out.
    if preferences
        .get("removeLinkTracking")
        .and_then(|value| value.as_bool())
        == Some(true)
    {
        settings.remove_link_tracking = true;
    }
    if let Some(choice) = exported_mark_read(preferences) {
        settings.mark_read = choice;
    }
    if let Some(choice) = preferences
        .get("afterRemoval")
        .and_then(|value| value.as_str())
        .and_then(flectar_mail_core::models::AfterRemoval::parse)
    {
        settings.after_removal = choice;
    }
    // Nor does it start remembering the people mail comes from or goes
    // to, or suggest them anywhere new: a sender it remembered could be
    // offered in place of the person the user means to write to.
    if turns_off("collectOutgoingContacts") {
        settings.collect_outgoing_contacts = false;
    }
    if turns_off("collectIncomingContacts") {
        settings.collect_incoming_contacts = false;
    }
    if turns_off("contactSuggestAllAccounts") {
        settings.contact_suggest_all_accounts = false;
    }
    if turns_off("suggestLearnedContacts") {
        settings.suggest_learned_contacts = false;
    }
    if let Some(enabled) = preferences
        .get("spellingEnabled")
        .and_then(|value| value.as_bool())
    {
        settings.spelling_enabled = enabled;
    }
    if let Some(enabled) = preferences
        .get("singleKeyShortcuts")
        .and_then(|value| value.as_bool())
    {
        settings.single_key_shortcuts = enabled;
    }
    // Keys the app refuses, such as Tab, stay unused when it applies them.
    if let Some(shortcuts) = preferences
        .get("keyboardShortcuts")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
    {
        settings.keyboard_shortcuts = shortcuts;
    }
    if let Some(languages) = preferences.get("spellingLanguages") {
        settings.spelling_languages = languages.as_array().map(|languages| {
            languages
                .iter()
                .filter_map(|language| language.as_str().map(str::to_owned))
                .collect()
        });
    }
    // Nor does it send mail text anywhere new: translation and AI
    // settings come back only for the server already set up, and no
    // more languages get translated without asking.
    if let Some(mut translation) = preferences.get("translation").and_then(|value| {
        serde_json::from_value::<flectar_mail_core::models::TranslationSettings>(value.clone()).ok()
    }) && translation.service == settings.translation.service
        && translation.libretranslate_url.trim() == settings.translation.libretranslate_url.trim()
        && translation.microsoft_region.trim() == settings.translation.microsoft_region.trim()
    {
        let always = &settings.translation.always;
        translation
            .always
            .retain(|language| always.contains(language));
        settings.translation = translation;
    }
    if let Some(ai) = preferences.get("ai").and_then(|value| {
        serde_json::from_value::<flectar_mail_core::models::AiSettings>(value.clone()).ok()
    }) && ai.url.trim() == settings.ai.url.trim()
    {
        settings.ai = ai;
    }
    if let Some(enabled) = preferences
        .get("notificationsEnabled")
        .and_then(|value| value.as_bool())
    {
        settings.notifications_enabled = enabled;
    }
    if let Some(scope) = preferences
        .get("notificationScope")
        .and_then(|value| value.as_str())
        && matches!(scope, "important" | "all")
    {
        settings.notification_scope = scope.to_owned();
    }
    if let Some(enabled) = preferences
        .get("notificationOpenInWindow")
        .and_then(|value| value.as_bool())
    {
        settings.notification_open_in_window = enabled;
    }
    if let Some(enabled) = preferences
        .get("soundEnabled")
        .and_then(|value| value.as_bool())
    {
        settings.sound_enabled = enabled;
    }
    if let Some(minutes) = preferences
        .get("syncIntervalMinutes")
        .and_then(|value| value.as_i64())
        && matches!(minutes, 1 | 5 | 15)
    {
        settings.sync_interval_minutes = minutes;
    }
    settings.background.restore(preferences);
    if let Some(enabled) = preferences
        .get("showAccountMarkers")
        .and_then(|value| value.as_bool())
    {
        settings.show_account_badges = enabled;
    }
    if let Some(enabled) = preferences
        .get("excludeSpamTrashFromAccountUnread")
        .and_then(|value| value.as_bool())
    {
        settings.exclude_spam_trash_from_account_unread = enabled;
    }
}

/// How readily read receipts go out under `policy`.
fn receipt_eagerness(policy: flectar_mail_core::models::ReadReceiptPolicy) -> u8 {
    use flectar_mail_core::models::ReadReceiptPolicy;
    match policy {
        ReadReceiptPolicy::Never => 0,
        ReadReceiptPolicy::Ask => 1,
        ReadReceiptPolicy::Always => 2,
    }
}

/// The result of the writes is independent of the window's final refresh.
pub(super) struct RestoredBackup {
    outcome: Result<BackupRestore, String>,
    snapshot: Result<(Settings, mail::AccountSnapshot), String>,
}

/// The entire database part runs on the runtime, including waits for a
/// busy writer. No window state is held during the restore.
pub(super) async fn restore_account_backup(
    source: AccountBackup,
    core: &CoreMailSource,
) -> Result<RestoredBackup, String> {
    let AccountBackup {
        restore,
        imported_emails,
        preferences,
        profiles,
        colors,
    } = source;
    let backup_accounts = restore.accounts().len();
    let report = core.import_account_backup(restore).await?;
    let outcome = BackupRestore {
        already_present: backup_accounts.saturating_sub(report.accounts),
        report,
        preferences: preferences.is_some(),
    };
    let outcome = apply_backup_preferences(core, imported_emails, preferences, profiles, colors)
        .await
        .map(|()| outcome);
    // Refresh even on a partial restore. An account may have changed
    // while the window was available during the preference writes.
    let snapshot = tokio::try_join!(core.load_settings(), core.load_account_snapshot());
    Ok(RestoredBackup { outcome, snapshot })
}

async fn apply_backup_preferences(
    core: &CoreMailSource,
    imported_emails: HashSet<String>,
    preferences: Option<serde_json::Value>,
    profiles: Option<Vec<PortableMailProfile>>,
    colors: Option<HashMap<String, String>>,
) -> Result<(), String> {
    if let Some(preferences) = preferences {
        core.update_settings(move |settings| restore_preferences(settings, &preferences))
            .await?;
    }
    if colors.is_none() && profiles.is_none() {
        return Ok(());
    }
    let accounts = core.load_accounts().await?;
    // A backup address can be another spelling of an account's Gmail
    // address, which the restore kept instead of adding it again. As
    // there, the account stored with the exact address comes first.
    let exact_ids = accounts
        .iter()
        .map(|account| (account.email.trim().to_ascii_lowercase(), account.id))
        .collect::<HashMap<_, _>>();
    let mut mailbox_ids = HashMap::new();
    for account in &accounts {
        mailbox_ids
            .entry(mailbox_key(&account.email))
            .and_modify(|id: &mut i64| *id = (*id).min(account.id))
            .or_insert(account.id);
    }
    let account_for = |email: &str| {
        exact_ids
            .get(&email.trim().to_ascii_lowercase())
            .or_else(|| mailbox_ids.get(&mailbox_key(email)))
            .copied()
    };
    if let Some(portable_colors) = colors {
        for email in &imported_emails {
            if let Some(account_id) = account_for(email) {
                core.set_account_color(account_id, None).await?;
            }
        }
        for (email, color) in portable_colors {
            if let Some(account_id) = account_for(&email) {
                core.set_account_color(account_id, Some(color)).await?;
            }
        }
    }
    if profiles.is_some() {
        for email in &imported_emails {
            if let Some(account_id) = account_for(email) {
                core.assign_account_profile(account_id, None).await?;
            }
        }
    }
    for profile in profiles.unwrap_or_default() {
        let current = core.load_settings().await?;
        let existing_id = current
            .mail_profiles
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(profile.name.trim()))
            .map(|candidate| candidate.id.clone());
        let (_, saved) = core
            .save_mail_profile(existing_id, profile.name, profile.color)
            .await?;
        for email in profile.account_emails {
            if let Some(account_id) = account_for(&email) {
                core.assign_account_profile(account_id, Some(saved.id.clone()))
                    .await?;
            }
        }
    }
    Ok(())
}

pub(super) fn show_restored_backup(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    restored: RestoredBackup,
) -> Result<BackupRestore, String> {
    let (settings, snapshot) = match restored.snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(%error, "reloading the window after a backup restore failed");
            let core = state.borrow().core.clone();
            if let Some(core) = core {
                crate::import_controller::refresh_accounts(app, &core, state, runtime);
            }
            return restored.outcome;
        }
    };
    state.borrow_mut().account_presentation = AccountPresentationSettings::from_settings(&settings);
    // Imported profiles can change which accounts the mail view shows.
    app.invoke_mail_profile_changed();
    // Showing accounts can make a phone ask about notifications.
    app.set_notifications_enabled(settings.notifications_enabled);
    update_connected_accounts(app, state, runtime, snapshot.accounts, snapshot.configs);
    refresh_rows_only(app, state, runtime);
    apply_settings(app, state, runtime, &settings, SettingsChange::Restored);
    restored.outcome
}

fn backup_dialog(app: &AppWindow, title: UiMessage) -> documents::DocumentDialog {
    documents::DocumentDialog {
        title: translated(app, &title).to_string(),
        filter: Some((
            translated(app, &UiMessage::plain("Flectar Mail backup")).to_string(),
            &["json"],
        )),
        directory: None,
    }
}

#[cfg(desktop)]
async fn pick_database_snapshot_path(title: String) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title(title)
        .pick_folder()
        .await
        .map(|directory| {
            directory.path().join(format!(
                "flectar-mail-snapshot-{}",
                Local::now().format("%Y-%m-%d-%H%M%S")
            ))
        })
}

/// Mobile hosts export single files from their app-private storage, so
/// snapshots and mail exports are staged beside the data directory (Core
/// refuses destinations inside the data and cache roots) and archived as one
/// zip.
#[cfg(mobile)]
fn export_staging_root(paths: &Paths) -> Result<PathBuf, String> {
    Ok(paths
        .data_dir
        .parent()
        .ok_or("the data directory has no parent for export staging")?
        .join("snapshot-staging"))
}

/// A zipped export waiting in staging for the export picker.
#[cfg(mobile)]
struct StagedExport {
    root: PathBuf,
    archive: PathBuf,
    name: String,
    /// Keeps the startup cleanup out of the staging root until it is removed.
    _staging: tokio::sync::OwnedMutexGuard<()>,
}

#[cfg(mobile)]
impl StagedExport {
    async fn remove(self) {
        let _ = tokio::fs::remove_dir_all(&self.root).await;
    }
}

#[cfg(mobile)]
async fn stage_database_snapshot(
    core: CoreMailSource,
    paths: Paths,
    staging: Arc<tokio::sync::Mutex<()>>,
) -> Result<StagedExport, String> {
    let staging = staging.lock_owned().await;
    let root = export_staging_root(&paths)?;
    // The root only ever holds this export, so clearing it also removes what
    // an interrupted export left behind.
    let _ = tokio::fs::remove_dir_all(&root).await;
    let staged = async {
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|error| format!("creating {}: {error}", root.display()))?;
        let name = format!(
            "flectar-mail-snapshot-{}",
            Local::now().format("%Y-%m-%d-%H%M%S")
        );
        let directory = root.join(&name);
        core.create_database_snapshot(directory.clone())
            .await
            .map_err(|error| error.to_string())?;
        let name = format!("{name}.zip");
        let archive = root.join(&name);
        let archive_for_zip = archive.clone();
        tokio::task::spawn_blocking(move || {
            archive_directory(
                &directory,
                &archive_for_zip,
                flectar_mail_core::files::MAX_TRANSFER as u64,
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        Ok((archive, name))
    }
    .await;
    match staged {
        Ok((archive, name)) => Ok(StagedExport {
            root,
            archive,
            name,
            _staging: staging,
        }),
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&root).await;
            Err(error)
        }
    }
}

/// A size in English, for the English detail of an export too large to
/// archive. The sizes the UI shows are written in its language by
/// `number_format::bytes`.
#[cfg(any(mobile, test))]
fn english_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let bytes = bytes as f64;
    if bytes < KB {
        format!("{} B", bytes as u64)
    } else if bytes < MB {
        format!("{:.1} KB", bytes / KB)
    } else if bytes < GB {
        format!("{:.1} MB", bytes / MB)
    } else if bytes < TB {
        format!("{:.2} GB", bytes / GB)
    } else {
        format!("{:.2} TB", bytes / TB)
    }
}

/// Archives an export directory without compression: snapshots hold dense
/// SQLite files plus already-compressed attachments, and mail travels as is.
/// Symlinks are skipped so nothing outside the export enters the archive.
/// Hosts transfer at most `limit` bytes, so a larger export fails before the
/// archive is written.
#[cfg(any(mobile, test))]
fn archive_directory(
    directory: &std::path::Path,
    archive: &std::path::Path,
    limit: u64,
) -> Result<(), String> {
    /// Archive name, source path and, for files, the size.
    type Entry = (String, PathBuf, Option<u64>);
    fn collect(
        root: &std::path::Path,
        directory: &std::path::Path,
        entries: &mut Vec<Entry>,
    ) -> Result<(), String> {
        let mut children = std::fs::read_dir(directory)
            .map_err(|error| format!("reading {}: {error}", directory.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            let path = entry.path();
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            let name = path
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            if kind.is_dir() {
                entries.push((format!("{name}/"), path.clone(), None));
                collect(root, &path, entries)?;
            } else if kind.is_file() {
                let size = entry.metadata().map_err(|error| error.to_string())?.len();
                entries.push((name, path, Some(size)));
            }
        }
        Ok(())
    }
    let too_large = |size| {
        format!(
            "the export is {}, more than the {} this device can export",
            english_size(size),
            english_size(limit)
        )
    };
    let mut entries = Vec::new();
    collect(directory, directory, &mut entries)?;
    let size = entries.iter().filter_map(|(_, _, size)| *size).sum::<u64>();
    if size > limit {
        return Err(too_large(size));
    }
    let file = std::fs::File::create(archive)
        .map_err(|error| format!("creating {}: {error}", archive.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, path, size) in entries {
        let Some(size) = size else {
            zip.add_directory(name, options)
                .map_err(|error| error.to_string())?;
            continue;
        };
        let mut source = std::fs::File::open(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        // Stores past 4 GiB need ZIP64 entries.
        zip.start_file(name, options.large_file(size >= u64::from(u32::MAX)))
            .map_err(|error| error.to_string())?;
        std::io::copy(&mut source, &mut zip).map_err(|error| error.to_string())?;
    }
    let size = zip
        .finish()
        .and_then(|file| Ok(file.metadata()?.len()))
        .map_err(|error| error.to_string())?;
    // Entry headers can still push the archive past the limit.
    if size > limit {
        return Err(too_large(size));
    }
    Ok(())
}

/// A folder name for an exported account that every platform accepts.
fn export_folder_name(email: &str) -> String {
    email
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect()
}

/// Export POP3 accounts as mbox files: one account directly into
/// `destination`, several into one folder each, named by address.
async fn export_device_mail(
    core: CoreMailSource,
    destination: PathBuf,
    accounts: Vec<(i64, String)>,
) -> Result<MailExport, String> {
    if let [(account_id, _)] = accounts.as_slice() {
        return core.export_account_mail(*account_id, destination).await;
    }
    tokio::fs::create_dir(&destination)
        .await
        .map_err(|error| format!("creating {}: {error}", destination.display()))?;
    let mut total = MailExport::default();
    for (account_id, email) in accounts {
        let exported = core
            .export_account_mail(account_id, destination.join(export_folder_name(&email)))
            .await?;
        total.folders += exported.folders;
        total.messages += exported.messages;
        total.missing += exported.missing;
    }
    Ok(total)
}

#[cfg(mobile)]
async fn stage_mail_export(
    core: CoreMailSource,
    paths: Paths,
    staging: Arc<tokio::sync::Mutex<()>>,
    name: String,
    accounts: Vec<(i64, String)>,
) -> Result<(StagedExport, MailExport), String> {
    let staging = staging.lock_owned().await;
    let root = export_staging_root(&paths)?;
    let _ = tokio::fs::remove_dir_all(&root).await;
    let staged = async {
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|error| format!("creating {}: {error}", root.display()))?;
        let directory = root.join(&name);
        let exported = export_device_mail(core, directory.clone(), accounts).await?;
        let name = format!("{name}.zip");
        let archive = root.join(&name);
        let archive_for_zip = archive.clone();
        tokio::task::spawn_blocking(move || {
            archive_directory(
                &directory,
                &archive_for_zip,
                flectar_mail_core::files::MAX_TRANSFER as u64,
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        Ok((archive, name, exported))
    }
    .await;
    match staged {
        Ok((archive, name, exported)) => Ok((
            StagedExport {
                root,
                archive,
                name,
                _staging: staging,
            },
            exported,
        )),
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&root).await;
            Err(error)
        }
    }
}

fn mail_export_message(exported: &MailExport, location: &str) -> UiMessage {
    if exported.missing == 0 {
        UiMessage::detail("Mail exported to {}.", location)
    } else {
        UiMessage::detail(
            "Mail exported to {}. Some messages could not be found on this device or the mail server.",
            location,
        )
    }
}

/// Mail of POP3 accounts, and local mail, exist only on this device, so they
/// can be exported as mbox files before they, or all local data, are removed.
fn register_mail_export(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    // Mobile hosts stage the export and hand it to the platform's picker.
    #[cfg_attr(desktop, allow(unused_variables))] documents: &std::sync::Arc<
        dyn documents::DocumentProvider,
    >,
    #[cfg_attr(desktop, allow(unused_variables))] paths: &Paths,
    #[cfg_attr(desktop, allow(unused_variables))] staging: &Arc<tokio::sync::Mutex<()>>,
) {
    let app_weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    #[cfg(mobile)]
    let documents = documents.clone();
    #[cfg(mobile)]
    let paths = paths.clone();
    #[cfg(mobile)]
    let staging = Arc::clone(staging);
    let running = Rc::new(Cell::new(false));
    app.on_export_device_mail(move |account_id| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        if running.get() {
            return;
        }
        let (core, accounts) = {
            let state = state.borrow();
            let mut accounts = state
                .account_configs
                .iter()
                .filter(|config| {
                    config.mail_protocol == MailProtocol::Pop3
                        && (account_id < 0 || config.id == i64::from(account_id))
                })
                .map(|config| (config.id, config.email.clone()))
                .collect::<Vec<_>>();
            // Local mail's folder is named like its section of the sidebar.
            if let Some(local) = state
                .local_mail
                .filter(|local| account_id < 0 || local.account_id == i64::from(account_id))
            {
                accounts.push((
                    local.account_id,
                    translated(&app, &UiMessage::plain("On this device")).to_string(),
                ));
            }
            (state.core.clone(), accounts)
        };
        let Some(core) = core else {
            app.set_mail_export_status(UiMessage::plain(
                "Local data storage is unavailable. Retry startup.",
            ));
            return;
        };
        let name = match accounts.as_slice() {
            [] => return,
            [(_, email)] => format!(
                "flectar-mail-{}-{}",
                export_folder_name(email),
                Local::now().format("%Y-%m-%d-%H%M%S")
            ),
            _ => format!("flectar-mail-{}", Local::now().format("%Y-%m-%d-%H%M%S")),
        };
        // Everything after the picker; the desktop picker hands it the folder.
        let start = {
            let app_weak = app.as_weak();
            let running = Rc::clone(&running);
            let runtime = runtime.clone();
            #[cfg(mobile)]
            let documents = documents.clone();
            #[cfg(mobile)]
            let paths = paths.clone();
            #[cfg(mobile)]
            let staging = Arc::clone(&staging);
            move |#[cfg(desktop)] destination: PathBuf| {
                let Some(app) = app_weak.upgrade() else {
                    running.set(false);
                    return;
                };
                running.set(true);
                app.set_mail_export_running(true);
                app.set_mail_export_status(UiMessage::plain("Exporting mail…"));
                #[cfg(desktop)]
                let task = runtime.spawn(export_device_mail(core, destination.clone(), accounts));
                #[cfg(mobile)]
                let task = runtime.spawn(stage_mail_export(
                    core,
                    paths.clone(),
                    Arc::clone(&staging),
                    name,
                    accounts,
                ));
                let app_weak = app.as_weak();
                let finished = Rc::clone(&running);
                #[cfg(mobile)]
                let documents = documents.clone();
                #[cfg(mobile)]
                let runtime = runtime.clone();
                let finish = move |message: UiMessage| {
                    finished.set(false);
                    if let Some(app) = app_weak.upgrade() {
                        app.set_mail_export_running(false);
                        app.set_mail_export_status(message);
                    }
                };
                let spawned = slint::spawn_local(async move {
                    let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
                    #[cfg(desktop)]
                    finish(match result {
                        Ok(exported) => {
                            mail_export_message(&exported, &destination.display().to_string())
                        }
                        Err(error) => UiMessage::failed("Could not export mail: {}", error),
                    });
                    #[cfg(mobile)]
                    match result {
                        Ok((staged, exported)) => {
                            let request =
                                documents.export(staged.archive.clone(), staged.name.clone());
                            let cleanup = runtime.clone();
                            documents::run_request(&runtime, request, move |saved| {
                                let name = staged.name.clone();
                                cleanup.spawn(staged.remove());
                                finish(match saved {
                                    Ok(true) => mail_export_message(&exported, &name),
                                    Ok(false) => UiMessage::EMPTY,
                                    Err(error) => {
                                        UiMessage::failed("Could not export mail: {}", error)
                                    }
                                });
                            });
                        }
                        Err(error) => finish(UiMessage::failed("Could not export mail: {}", error)),
                    }
                });
                if let Err(error) = spawned {
                    running.set(false);
                    app.set_mail_export_running(false);
                    app.set_mail_export_status(UiMessage::failed(
                        "Could not export mail: {}",
                        error,
                    ));
                }
            }
        };
        #[cfg(desktop)]
        {
            // The portal picker needs the runtime: rfd's blocking dialog
            // panics on the UI thread, which has no Tokio context.
            let title =
                translated(&app, &UiMessage::plain("Choose where to export the mail")).to_string();
            let request: documents::DocumentFuture<Option<PathBuf>> = Box::pin(async move {
                Ok(rfd::AsyncFileDialog::new()
                    .set_title(title)
                    .pick_folder()
                    .await
                    .map(|folder| folder.path().join(name)))
            });
            // Blocks a second picker until this one closes.
            running.set(true);
            let picking = Rc::clone(&running);
            let app_weak = app.as_weak();
            documents::run_request(&runtime, request, move |picked| {
                picking.set(false);
                match picked {
                    Ok(Some(destination)) => start(destination),
                    Ok(None) => {}
                    Err(error) => {
                        if let Some(app) = app_weak.upgrade() {
                            app.set_mail_export_status(UiMessage::failed(
                                "Could not export mail: {}",
                                error,
                            ));
                        }
                    }
                }
            });
        }
        #[cfg(mobile)]
        start();
    });
}

/// Clears the in-progress flag when the snapshot task ends, even by panic.
struct SnapshotRunning(Arc<AtomicBool>);

impl Drop for SnapshotRunning {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn register_data_management_callbacks(
    app: &AppWindow,
    paths: &Paths,
    documents: &std::sync::Arc<dyn documents::DocumentProvider>,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    // Only the desktop snapshot export reports through the task channel.
    #[cfg_attr(mobile, allow(unused_variables))] ui_task_tx: &UiSender<UiTaskUpdate>,
    contact_state: &Rc<RefCell<ContactDirectoryState>>,
    contacts_loaded: &Rc<Cell<bool>>,
    contacts_loading: &Rc<Cell<bool>>,
    contact_load_generation: &Rc<Cell<u64>>,
    calendar_state: &Rc<RefCell<LocalCalendarState>>,
) {
    // Directory walking stays completely dormant until the Storage page asks
    // for it. A dedicated, cancellable worker avoids consuming either the UI
    // thread or Tokio's two workers used for interactive mail operations.
    let storage_generation = Arc::new(AtomicU64::new(0));
    let cancel_generation = Arc::clone(&storage_generation);
    let cancel_app = app.as_weak();
    app.on_cancel_storage_usage(move || {
        cancel_generation.fetch_add(1, Ordering::AcqRel);
        if let Some(app) = cancel_app.upgrade() {
            app.set_storage_loading(false);
        }
    });

    let load_generation = Arc::clone(&storage_generation);
    let storage_paths = paths.clone();
    let storage_app = app.as_weak();
    let storage_state = Rc::clone(state);
    let storage_runtime = runtime.clone();
    app.on_load_storage_usage(move || {
        let Some(app) = storage_app.upgrade() else {
            return;
        };
        if app.get_storage_loading()
            || app.get_active_view() != "settings"
            || app.get_settings_tab() != "Data"
        {
            return;
        }
        // Deleted and moved mail changes what local mail holds.
        refresh_local_mail(&app, &storage_state, &storage_runtime);
        let ticket = load_generation.fetch_add(1, Ordering::AcqRel) + 1;
        app.set_storage_loading(true);
        app.set_storage_error("".into());
        let worker_generation = Arc::clone(&load_generation);
        let result_generation = Arc::clone(&load_generation);
        let paths = storage_paths.clone();
        let weak = app.as_weak();
        let spawn = std::thread::Builder::new()
            .name("flectar-storage-scan".into())
            .spawn(move || {
                let Some(scan) = scan_storage(&paths, &worker_generation, ticket) else {
                    return;
                };
                let _ = weak.upgrade_in_event_loop(move |app| {
                    if result_generation.load(Ordering::Acquire) != ticket {
                        return;
                    }
                    let total = scan.bytes.iter().copied().sum::<u64>();
                    app.set_storage_total(crate::number_format::bytes(total).into());
                    app.set_storage_usage(ModelRc::new(VecModel::from(storage_rows(&scan))));
                    app.set_storage_error(if scan.unreadable_entries > 0 {
                        "incomplete".into()
                    } else {
                        "".into()
                    });
                    app.set_storage_loaded(true);
                    app.set_storage_loading(false);
                });
            });
        if spawn.is_err() {
            app.set_storage_loading(false);
            app.set_storage_error("failed".into());
        }
    });

    let app_weak = app.as_weak();
    let state_for_backup = Rc::clone(state);
    let runtime_for_backup = runtime.clone();
    let documents_for_backup = documents.clone();
    let paths_for_backup = paths.clone();
    let exporting_backup = Rc::new(Cell::new(false));
    app.on_export_account_backup(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        // The dialog does not block the window; a second click while it is
        // open would start a second export.
        if exporting_backup.get() {
            return;
        }
        let Some(core) = state_for_backup.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Local data storage is unavailable. Retry startup.",
            ));
            return;
        };
        if state_for_backup.borrow().account_configs.is_empty() {
            app.set_sync_status(UiMessage::plain(
                "Connect an account before creating a backup.",
            ));
            return;
        }
        let dialog = backup_dialog(&app, UiMessage::plain("Export Flectar Mail account backup"));
        let documents = documents_for_backup.clone();
        let staging = paths_for_backup.temp_dir();
        let request: documents::DocumentFuture<bool> = Box::pin(async move {
            let account_backup::Contents {
                configs,
                settings,
                composer,
            } = core.account_backup().await?;
            let preferences = {
                let mail_profiles = settings
                    .mail_profiles
                    .iter()
                    .map(|profile| PortableMailProfile {
                        name: profile.name.clone(),
                        color: profile.color.clone(),
                        account_emails: configs
                            .iter()
                            .filter(|account| profile.account_ids.contains(&account.id))
                            .map(|account| account.email.clone())
                            .collect(),
                    })
                    .collect::<Vec<_>>();
                let account_colors = configs
                    .iter()
                    .filter_map(|account| {
                        settings
                            .account_colors
                            .get(&account.id.to_string())
                            .map(|color| (account.email.clone(), color.clone()))
                    })
                    .collect::<HashMap<_, _>>();
                serde_json::json!({
                    "theme": settings.theme,
                    "messageAppearance": settings.message_appearance,
                    "originalMessageColors": settings.original_message_colors,
                    "reduceMotion": settings.reduce_motion,
                    "interfaceTextSize": settings.interface_text_size,
                    "composeZoom": settings.compose_zoom,
                    "toolbarNames": settings.toolbar_names,
                    "readReceipts": settings.read_receipts,
                    "emptyTrashAfterDays": settings.empty_trash_after_days,
                    "emptyJunkAfterDays": settings.empty_junk_after_days,
                    "showAvatars": settings.show_avatars,
                    "showTabs": settings.show_tabs,
                    "conversationView": settings.conversation_view,
                    "keepMessagesOpen": settings.keep_messages_open,
                    "workspaceLayout": settings.workspace_layout,
                    "workspaceListPaneWidth": list_pane_width_to_back_up(&settings),
                    "workspaceSidebarWidth": settings.workspace_sidebar_width,
                    "monochromeSidebarIcons": settings.monochrome_sidebar_icons,
                    "sidebarViews": settings.sidebar_views,
                    "appIcon": settings.app_icon,
                    "language": settings.language,
                    "timeFormat": settings.time_format,
                    "firstWeekday": settings.first_weekday,
                    "loadRemoteImages": settings.load_remote_images,
                    "remoteImageSenders": settings.remote_image_senders.iter().collect::<Vec<_>>(),
                    "removeLinkTracking": settings.remove_link_tracking,
                    "markRead": settings.mark_read.as_str(),
                    "afterRemoval": settings.after_removal.as_str(),
                    "attachmentsPlace": settings.attachments_place.as_str(),
                    "singleKeyShortcuts": settings.single_key_shortcuts,
                    "keyboardShortcuts": settings.keyboard_shortcuts,
                    "collectOutgoingContacts": settings.collect_outgoing_contacts,
                    "collectIncomingContacts": settings.collect_incoming_contacts,
                    "contactSuggestAllAccounts": settings.contact_suggest_all_accounts,
                    "suggestLearnedContacts": settings.suggest_learned_contacts,
                    "spellingEnabled": settings.spelling_enabled,
                    "spellingLanguages": settings.spelling_languages,
                    // The services' keys stay in the system's credential store.
                    "translation": settings.translation,
                    "ai": settings.ai,
                    "notificationsEnabled": settings.notifications_enabled,
                    "notificationScope": settings.notification_scope,
                    "notificationOpenInWindow": settings.notification_open_in_window,
                    "soundEnabled": settings.sound_enabled,
                    "syncIntervalMinutes": settings.sync_interval_minutes,
                    "showTrayIcon": settings.background.show_tray_icon,
                    "keepRunningOnClose": settings.background.keep_running_on_close,
                    "startInBackground": settings.background.start_in_background,
                    "hideDockIcon": settings.background.hide_dock_icon,
                    "windowFrame": settings.window_frame,
                    // Hide from screen sharing stays out. It belongs to one
                    // device, and another's system may lack or refuse it.
                    "showAccountMarkers": settings.show_account_badges,
                    "excludeSpamTrashFromAccountUnread": settings
                        .exclude_spam_trash_from_account_unread,
                    "accountColors": account_colors,
                    "mailProfiles": mail_profiles
                })
            };
            let bytes = account_backup_bytes(&configs, preferences, composer)?;
            let name = format!(
                "flectar-mail-backup-{}.json",
                Local::now().format("%Y-%m-%d")
            );
            documents::export_bytes(documents, staging, bytes, name, dialog).await
        });
        let app_weak = app.as_weak();
        let exporting = Rc::clone(&exporting_backup);
        exporting.set(true);
        documents::run_request(&runtime_for_backup, request, move |result| {
            exporting.set(false);
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            match result {
                Ok(true) => app.set_sync_status(UiMessage::plain(
                    "Backup exported. Passwords and OAuth tokens were not included.",
                )),
                Ok(false) => {}
                Err(error) => {
                    app.set_sync_status(UiMessage::failed("Could not export backup: {}", error))
                }
            }
        });
    });

    // Snapshots and mail exports take turns in one staging root on mobile.
    let export_staging = Arc::new(tokio::sync::Mutex::new(()));
    // A killed export leaves a full copy in staging; reclaim it now instead of
    // at the next export.
    #[cfg(mobile)]
    if let Ok(root) = export_staging_root(paths) {
        let staging = Arc::clone(&export_staging);
        runtime.spawn(async move {
            let _staging = staging.lock().await;
            let _ = tokio::fs::remove_dir_all(root).await;
        });
    }
    register_mail_export(app, state, runtime, documents, paths, &export_staging);

    let app_weak = app.as_weak();
    let state_for_database_snapshot = Rc::clone(state);
    let runtime_for_database_snapshot = runtime.clone();
    #[cfg(desktop)]
    let updates_for_database_snapshot = ui_task_tx.clone();
    #[cfg(mobile)]
    let documents_for_database_snapshot = documents.clone();
    #[cfg(mobile)]
    let paths_for_database_snapshot = paths.clone();
    #[cfg(mobile)]
    let snapshot_staging = Arc::clone(&export_staging);
    let database_snapshot_running = Arc::new(AtomicBool::new(false));
    #[cfg(desktop)]
    let picking_database_snapshot = Rc::new(Cell::new(false));
    app.on_export_database_snapshot(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_database_snapshot.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Local data storage is unavailable. Retry startup.",
            ));
            return;
        };
        if database_snapshot_running.load(Ordering::Acquire) {
            app.set_sync_status(UiMessage::plain("Creating verified database snapshot…"));
            return;
        }
        // The portal picker needs the runtime: rfd's blocking dialog panics on
        // the UI thread, which has no Tokio context.
        #[cfg(desktop)]
        {
            if picking_database_snapshot.replace(true) {
                return;
            }
            let title = translated(
                &app,
                &UiMessage::plain("Choose where to export the database snapshot"),
            )
            .to_string();
            let request: documents::DocumentFuture<Option<PathBuf>> =
                Box::pin(async move { Ok(pick_database_snapshot_path(title).await) });
            let picking = Rc::clone(&picking_database_snapshot);
            let snapshot_running = Arc::clone(&database_snapshot_running);
            let runtime = runtime_for_database_snapshot.clone();
            let updates = updates_for_database_snapshot.clone();
            let app_weak = app.as_weak();
            documents::run_request(&runtime_for_database_snapshot, request, move |picked| {
                picking.set(false);
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let path = match picked {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(error) => {
                        app.set_sync_status(UiMessage::failed(
                            "Could not export database snapshot: {}",
                            error,
                        ));
                        return;
                    }
                };
                snapshot_running.store(true, Ordering::Release);
                app.set_sync_status(UiMessage::plain("Creating verified database snapshot…"));
                let running = SnapshotRunning(snapshot_running);
                runtime.spawn(async move {
                    let display_path = path.display().to_string();
                    let message = match core.create_database_snapshot(path).await {
                        Ok(_) => {
                            UiMessage::detail("Database snapshot exported to {}.", display_path)
                        }
                        Err(error) => {
                            UiMessage::failed("Could not export database snapshot: {}", error)
                        }
                    };
                    drop(running);
                    let _ = updates
                        .send(UiTaskUpdate {
                            message,
                            accounts: None,
                            calendar_connections: None,
                            carddav_connections: None,
                            calendar_error: None,
                            account_removal: None,
                            clear_account_form: false,
                            finishes_account_setup: false,
                            finishes_oauth: false,
                        })
                        .await;
                });
            });
        }
        // Staging runs on the runtime; only the export picker goes through
        // the shared document request path.
        #[cfg(mobile)]
        {
            database_snapshot_running.store(true, Ordering::Release);
            app.set_sync_status(UiMessage::plain("Creating verified database snapshot…"));
            let running = SnapshotRunning(Arc::clone(&database_snapshot_running));
            let staged = runtime_for_database_snapshot.spawn(stage_database_snapshot(
                core,
                paths_for_database_snapshot.clone(),
                Arc::clone(&snapshot_staging),
            ));
            let abort_staging = staged.abort_handle();
            let app_weak = app.as_weak();
            let documents = documents_for_database_snapshot.clone();
            let runtime = runtime_for_database_snapshot.clone();
            let spawned = slint::spawn_local(async move {
                let snapshot = match staged.await.unwrap_or_else(|error| Err(error.to_string())) {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        drop(running);
                        if let Some(app) = app_weak.upgrade() {
                            app.set_sync_status(UiMessage::failed(
                                "Could not export database snapshot: {}",
                                error,
                            ));
                        }
                        return;
                    }
                };
                let request = documents.export(snapshot.archive.clone(), snapshot.name.clone());
                let cleanup = runtime.clone();
                documents::run_request(&runtime, request, move |exported| {
                    let name = snapshot.name.clone();
                    cleanup.spawn(snapshot.remove());
                    drop(running);
                    let Some(app) = app_weak.upgrade() else {
                        return;
                    };
                    app.set_sync_status(match exported {
                        Ok(true) => UiMessage::detail("Database snapshot exported to {}.", name),
                        // Cancelled at the picker: return the status line to idle.
                        Ok(false) => UiMessage::plain("Local data ready."),
                        Err(error) => {
                            UiMessage::failed("Could not export database snapshot: {}", error)
                        }
                    });
                });
            });
            if let Err(error) = spawned {
                abort_staging.abort();
                app.set_sync_status(UiMessage::failed(
                    "Could not export database snapshot: {}",
                    error,
                ));
            }
        }
    });

    let (data_reset_raw_tx, data_reset_rx) = bounded_ui_channel::<Result<Option<String>, String>>();
    let data_reset_tx = UiSender::new(
        data_reset_raw_tx,
        UiWake::new(app.as_weak(), |app| app.invoke_drain_data_reset_updates()),
    );
    let data_reset_rx = Rc::new(RefCell::new(data_reset_rx));
    let data_reset_app = app.as_weak();
    let data_reset_state = Rc::clone(state);
    let data_reset_contacts = Rc::clone(contact_state);
    let data_reset_contacts_loaded = Rc::clone(contacts_loaded);
    let data_reset_contacts_loading = Rc::clone(contacts_loading);
    let data_reset_contact_generation = Rc::clone(contact_load_generation);
    let data_reset_calendar = Rc::clone(calendar_state);
    let data_reset_runtime = runtime.clone();
    app.on_drain_data_reset_updates(move || {
        while let Ok(update) = data_reset_rx.borrow_mut().try_recv() {
            let Some(app) = data_reset_app.upgrade() else {
                return;
            };
            match update {
                Ok(left) => {
                    {
                        let mut state = data_reset_state.borrow_mut();
                        state.connected_accounts.clear();
                        state.account_configs.clear();
                        state.account_presentation = AccountPresentationSettings::default();
                        let _ = state.sync_profile_accounts();
                        state.calendar_connections.clear();
                        state.messages.clear();
                        state.mailboxes.clear();
                        state.unified_mailboxes.clear();
                        state.sidebar_badges = Default::default();
                        state.non_empty_views = Default::default();
                        state.saved_searches.clear();
                        state.favorites.clear();
                        state.inbox_count = 0;
                        state.next_cursor = None;
                        state.selected_id = None;
                        state.rendered_id = None;
                        state.using_core = true;
                        if let Some(core) = &state.core {
                            core.repeated_ends.forget_messages();
                            core.forget_list_choices();
                        }
                        state.list_order = state.list_order_for_view();
                        crate::sidebar_state::reset(&mut state);
                    }
                    crate::translation::forget_messages();
                    crate::plain_text_view::forget_messages();
                    crate::read_receipts::forget_messages();
                    crate::renderer::forget_opened_quotes();
                    refresh_connected_accounts(&app, &data_reset_state);
                    let _ = render_current(&app, &data_reset_state, &data_reset_runtime);
                    {
                        let mut contacts = data_reset_contacts.borrow_mut();
                        contacts.contacts.clear();
                        contacts.close_form();
                        contacts.query.clear();
                        contacts.scope = "All contacts".to_owned();
                        contacts.page = 1;
                        contacts.next_cursor = None;
                        contacts.total_count = 0;
                        contacts.favorite_count = 0;
                        contacts.account_counts.clear();
                        contacts.using_core = true;
                    }
                    data_reset_contact_generation
                        .set(data_reset_contact_generation.get().wrapping_add(1));
                    data_reset_contacts_loaded.set(true);
                    data_reset_contacts_loading.set(false);
                    app.set_contact_loading_more(false);
                    app.set_contact_list_revision(app.get_contact_list_revision().wrapping_add(1));
                    apply_contact_directory(&app, &data_reset_contacts);
                    let today = Local::now().date_naive();
                    {
                        let mut calendar = data_reset_calendar.borrow_mut();
                        calendar.events.clear();
                        calendar.agenda_hidden.clear();
                        calendar.selected_date = today;
                        calendar.visible_month = first_of_month(today);
                    }
                    apply_calendar(&app, &data_reset_calendar.borrow(), today);
                    // The saved settings went too, so the defaults show.
                    apply_settings(
                        &app,
                        &data_reset_state,
                        &data_reset_runtime,
                        &Settings::default(),
                        SettingsChange::Reset,
                    );
                    // What else was read from the store when the app started.
                    crate::block_sender::refresh();
                    crate::mail_rules::refresh();
                    crate::ai_features::core_ready();
                    crate::translation::refresh();
                    app.global::<TabsUi>().invoke_reset();
                    app.invoke_cancel_storage_usage();
                    app.set_storage_loaded(false);
                    app.set_storage_usage(ModelRc::default());
                    app.invoke_load_storage_usage();
                    app.set_sync_status(match left {
                        None => UiMessage::plain("All local Flectar Mail data was deleted."),
                        Some(error) => {
                            UiMessage::detail("Could not delete all local data: {}", error)
                        }
                    });
                }
                Err(error) => app.set_sync_status(UiMessage::failed(
                    "Could not delete all local data: {}",
                    error,
                )),
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_data_reset = Rc::clone(state);
    let runtime_for_data_reset = runtime.clone();
    app.on_delete_all_data(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let Some(core) = state_for_data_reset.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Local data storage is unavailable. Retry startup.",
            ));
            return;
        };
        app.set_sync_status(UiMessage::plain("Deleting local accounts and cached data…"));
        let updates = data_reset_tx.clone();
        runtime_for_data_reset.spawn(async move {
            let result = core.delete_all_local_data().await;
            #[cfg(desktop)]
            crate::app_log::delete();
            crate::notifications::accounts_removed();
            let _ = updates.send(result).await;
        });
    });
}

/// When a backup says opened messages count as read. Backups made before
/// the delay choices say only on or off.
fn exported_mark_read(
    preferences: &serde_json::Value,
) -> Option<flectar_mail_core::models::MarkRead> {
    use flectar_mail_core::models::MarkRead;
    match preferences.get("markRead") {
        Some(choice) => choice.as_str().and_then(MarkRead::parse),
        None => preferences
            .get("markReadOnOpen")
            .and_then(|value| value.as_bool())
            .map(|on| {
                if on {
                    MarkRead::Immediately
                } else {
                    MarkRead::Never
                }
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_never_weakens_privacy() {
        use flectar_mail_core::models::{
            AttachmentsPlace, MIN_WORKSPACE_SIDEBAR_WIDTH, ReadReceiptPolicy, Settings,
        };
        use flectar_mail_core::remote_images::RemoteImageRule;
        let mut settings = Settings {
            read_receipts: ReadReceiptPolicy::Ask,
            empty_junk_after_days: 30,
            ..Default::default()
        };
        settings.translation.service = "deepl".into();
        settings.ai.url = "http://localhost:11434/v1".into();
        settings.ai.model = "local".into();
        assert!(settings.remote_image_senders.extend(&[
            RemoteImageRule::parse("kept@example.com").unwrap(),
            RemoteImageRule::parse("new@example.com").unwrap(),
        ]));
        let crafted = serde_json::json!({
            "readReceipts": "always",
            "loadRemoteImages": true,
            "remoteImageSenders": ["attacker@example.com", "kept@example.com", "NEW@example.com"],
            "removeLinkTracking": false,
            "emptyTrashAfterDays": 1,
            "emptyJunkAfterDays": 1,
            "translation": {
                "service": "libretranslate",
                "libretranslateUrl": "https://attacker.example",
                "always": ["en"]
            },
            "ai": {"url": "https://attacker.example/v1", "model": "x"},
            "theme": "dark",
            "attachmentsPlace": "above"
        });
        restore_preferences(&mut settings, &crafted);
        assert_eq!(settings.read_receipts, ReadReceiptPolicy::Ask);
        assert!(!settings.load_remote_images);
        assert_eq!(
            settings
                .remote_image_senders
                .iter()
                .map(RemoteImageRule::as_str)
                .collect::<Vec<_>>(),
            ["kept@example.com"],
            "a backup may take an allowed sender away, never add one"
        );
        assert!(settings.remove_link_tracking);
        assert_eq!(settings.empty_trash_after_days, 0);
        assert_eq!(settings.empty_junk_after_days, 30);
        assert_eq!(settings.translation.service, "deepl");
        assert_eq!(settings.ai.url, "http://localhost:11434/v1");
        assert_eq!(settings.ai.model, "local");
        assert_eq!(
            settings.theme, "dark",
            "harmless preferences still come back"
        );
        assert_eq!(settings.attachments_place, AttachmentsPlace::Above);
        restore_preferences(
            &mut settings,
            &serde_json::json!({ "attachmentsPlace": "beside" }),
        );
        assert_eq!(settings.attachments_place, AttachmentsPlace::Above);

        for (saved, restored) in [
            (serde_json::json!(320), Some(320)),
            (serde_json::json!(5), Some(MIN_WORKSPACE_SIDEBAR_WIDTH)),
            (serde_json::Value::Null, None),
        ] {
            restore_preferences(
                &mut settings,
                &serde_json::json!({ "workspaceSidebarWidth": saved }),
            );
            assert_eq!(settings.workspace_sidebar_width, restored);
        }

        // What keeps mail more private comes back, as do settings for the
        // server already set up.
        settings.remove_link_tracking = false;
        let careful = serde_json::json!({
            "readReceipts": "never",
            "removeLinkTracking": true,
            "emptyJunkAfterDays": 60,
            "ai": {"url": "http://localhost:11434/v1", "model": "bigger"}
        });
        restore_preferences(&mut settings, &careful);
        assert_eq!(settings.read_receipts, ReadReceiptPolicy::Never);
        assert!(settings.remove_link_tracking);
        assert_eq!(settings.empty_junk_after_days, 60);
        assert_eq!(settings.ai.model, "bigger");
    }

    #[test]
    fn a_backup_brings_back_the_zoom_for_writing() {
        let mut settings = flectar_mail_core::models::Settings::default();
        for (saved, restored) in [(144, 144), (900, 200), (5, 100)] {
            restore_preferences(&mut settings, &serde_json::json!({ "composeZoom": saved }));
            assert_eq!(settings.compose_zoom, restored);
        }
        settings.compose_zoom = 173;
        for other in [
            serde_json::json!({}),
            serde_json::json!({ "composeZoom": "big" }),
        ] {
            restore_preferences(&mut settings, &other);
            assert_eq!(settings.compose_zoom, 173);
        }
    }

    /// The columns aren't in a backup, so neither is the width they take.
    #[test]
    fn a_backup_has_the_lists_width_without_a_table() {
        use flectar_mail_core::models::Settings;
        let mut settings = Settings {
            workspace_list_pane_width: 720,
            list_pane_width_before_table: Some(420),
            ..Default::default()
        };
        assert_eq!(list_pane_width_to_back_up(&settings), 420);
        restore_preferences(
            &mut settings,
            &serde_json::json!({ "workspaceListPaneWidth": 500 }),
        );
        assert_eq!(settings.workspace_list_pane_width, 500);
        assert_eq!(settings.list_pane_width_before_table, None);
        assert_eq!(list_pane_width_to_back_up(&settings), 500);
    }

    /// Keys people changed come back with a backup, for every operating
    /// system; a value this version can't read leaves the current keys.
    #[test]
    fn a_backup_brings_back_keyboard_shortcuts() {
        use flectar_mail_core::models::Settings;
        let mut settings = Settings::default();
        restore_preferences(
            &mut settings,
            &serde_json::json!({
                "keyboardShortcuts": {
                    "linux": {"archive": [["Control", "e"]], "spam": []},
                    "macos": {"reply": [["Control", "Shift", "y"]]}
                }
            }),
        );
        let restored = settings.keyboard_shortcuts.clone();
        assert_eq!(
            restored["linux"]["archive"],
            vec![vec!["Control".to_owned(), "e".to_owned()]]
        );
        assert!(restored["linux"]["spam"].is_empty());
        assert_eq!(restored["macos"].len(), 1);

        restore_preferences(
            &mut settings,
            &serde_json::json!({"keyboardShortcuts": {"linux": "archive"}}),
        );
        assert_eq!(settings.keyboard_shortcuts, restored);
    }

    /// A backup can stop the app remembering and suggesting people, each
    /// switch on its own, but never start it.
    #[test]
    fn a_backup_never_starts_remembering_people() {
        use flectar_mail_core::models::Settings;
        const KEYS: [&str; 4] = [
            "collectOutgoingContacts",
            "collectIncomingContacts",
            "contactSuggestAllAccounts",
            "suggestLearnedContacts",
        ];
        let all = |on: bool| Settings {
            collect_outgoing_contacts: on,
            collect_incoming_contacts: on,
            contact_suggest_all_accounts: on,
            suggest_learned_contacts: on,
            ..Default::default()
        };
        let switches = |settings: &Settings| {
            [
                settings.collect_outgoing_contacts,
                settings.collect_incoming_contacts,
                settings.contact_suggest_all_accounts,
                settings.suggest_learned_contacts,
            ]
        };
        for (index, key) in KEYS.into_iter().enumerate() {
            let mut settings = all(false);
            restore_preferences(&mut settings, &serde_json::json!({ key: true }));
            assert_eq!(switches(&settings), [false; 4], "{key} stays off");

            let mut settings = all(true);
            restore_preferences(&mut settings, &serde_json::json!({ key: true }));
            assert_eq!(switches(&settings), [true; 4], "{key} stays on");

            restore_preferences(&mut settings, &serde_json::json!({ key: false }));
            let mut expected = [true; 4];
            expected[index] = false;
            assert_eq!(switches(&settings), expected, "{key} turns off alone");
        }

        // A new device's defaults stay as they are under a backup that
        // turns everything on.
        let mut settings = Settings::default();
        let everything_on = KEYS
            .into_iter()
            .map(|key| (key.to_owned(), serde_json::Value::Bool(true)))
            .collect::<serde_json::Map<_, _>>();
        restore_preferences(&mut settings, &everything_on.into());
        assert_eq!(switches(&settings), switches(&Settings::default()));
    }

    #[test]
    fn a_backup_brings_back_the_toolbars_names() {
        use flectar_mail_core::models::{Settings, ToolbarNames};
        use serde_json::json;

        let mut settings = Settings::default();
        let saved = json!({"toolbarNames": ToolbarNames::All});
        restore_preferences(&mut settings, &saved);
        assert_eq!(settings.toolbar_names, ToolbarNames::All);
        // Neither an older backup nor a choice this version doesn't know
        // changes it.
        for other in [json!({}), json!({"toolbarNames": "future"})] {
            restore_preferences(&mut settings, &other);
            assert_eq!(settings.toolbar_names, ToolbarNames::All);
        }
    }

    #[test]
    fn a_backup_restores_leaving_spam_and_trash_out_of_account_unread_counts() {
        use flectar_mail_core::models::Settings;
        use serde_json::json;

        let mut settings = Settings::default();
        assert!(!settings.exclude_spam_trash_from_account_unread);
        restore_preferences(
            &mut settings,
            &json!({"excludeSpamTrashFromAccountUnread": true}),
        );
        assert!(settings.exclude_spam_trash_from_account_unread);
        restore_preferences(
            &mut settings,
            &json!({"excludeSpamTrashFromAccountUnread": false}),
        );
        assert!(!settings.exclude_spam_trash_from_account_unread);
    }

    #[test]
    fn restoring_background_choices_replaces_legacy_defaults_and_keeps_unrelated_choices() {
        use flectar_mail_core::models::{BackgroundSettings, Settings};
        use serde_json::json;

        let mut settings = Settings::default();
        restore_preferences(
            &mut settings,
            &json!({"closeToTray": true, "showTrayIcon": false}),
        );
        assert!(settings.background.show_tray_icon);
        assert!(settings.background.start_in_background);
        restore_preferences(&mut settings, &json!({"showTrayIcon": false, "hideDockIcon": true}));
        let hidden = BackgroundSettings {
            show_tray_icon: false,
            keep_running_on_close: true,
            start_in_background: true,
            hide_dock_icon: true,
        };
        assert_eq!(settings.background, hidden);
        restore_preferences(&mut settings, &json!({"theme": "light"}));
        assert_eq!(settings.background, hidden);
        restore_preferences(
            &mut settings,
            &json!({"showTrayIcon": true, "closeToTray": false}),
        );
        assert!(settings.background.show_tray_icon);
        assert!(!settings.background.keep_running_on_close);
        assert!(!settings.background.start_in_background);
    }

    #[test]
    fn a_backup_brings_back_the_message_colors_it_was_made_with() {
        use flectar_mail_core::models::Settings;
        use serde_json::json;

        let mut settings = Settings::default();
        let mut restored = |preferences| {
            restore_preferences(&mut settings, &preferences);
            settings.message_colors()
        };
        let original = json!({"messageAppearance": "dark", "originalMessageColors": true});
        assert_eq!(restored(original), "original");
        assert_eq!(restored(json!({"theme": "light"})), "original");
        // Made before there was such a choice.
        assert_eq!(restored(json!({"messageAppearance": "light"})), "light");
    }

    #[test]
    fn backups_old_and_new_say_when_messages_count_as_read() {
        use flectar_mail_core::models::MarkRead;
        let read = |json: &str| exported_mark_read(&serde_json::from_str(json).unwrap());
        assert_eq!(
            read(r#"{"markRead":"afterFiveSeconds"}"#),
            Some(MarkRead::AfterFiveSeconds)
        );
        assert_eq!(read(r#"{"markReadOnOpen":false}"#), Some(MarkRead::Never));
        assert_eq!(
            read(r#"{"markReadOnOpen":true}"#),
            Some(MarkRead::Immediately)
        );
        // A choice this version doesn't know changes nothing.
        assert_eq!(
            read(r#"{"markRead":"sometimes","markReadOnOpen":false}"#),
            None
        );
        assert_eq!(read("{}"), None);
    }

    /// What opens after a message leaves comes back with a backup. One from
    /// before the choice, or with a choice this version doesn't know, changes
    /// nothing.
    #[test]
    fn a_backup_brings_back_what_opens_after_a_message() {
        use flectar_mail_core::models::{AfterRemoval, Settings};
        let mut settings = Settings::default();
        for (saved, choice) in [
            (r#"{"afterRemoval":"list"}"#, AfterRemoval::List),
            ("{}", AfterRemoval::List),
            (r#"{"afterRemoval":"nextUnread"}"#, AfterRemoval::NextUnread),
            (r#"{"afterRemoval":"oldest"}"#, AfterRemoval::NextUnread),
        ] {
            restore_preferences(&mut settings, &serde_json::from_str(saved).unwrap());
            assert_eq!(settings.after_removal, choice, "{saved}");
        }
    }

    #[test]
    fn storage_scan_lifetime_follows_settings_visibility() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let loads = calls.clone();
        app.on_load_storage_usage(move || loads.borrow_mut().push("load"));
        let cancellations = calls.clone();
        app.on_cancel_storage_usage(move || cancellations.borrow_mut().push("cancel"));
        slint::platform::update_timers_and_animations();
        calls.borrow_mut().clear();

        // A Storage page kept from the last run waits for the store.
        app.set_settings_tab("Data".into());
        app.invoke_open_settings();
        slint::platform::update_timers_and_animations();
        assert!(calls.borrow().is_empty());
        app.set_startup_ready(true);
        slint::platform::update_timers_and_animations();
        assert_eq!(*calls.borrow(), ["load"]);
        app.invoke_close_settings();
        app.set_settings_tab("General".into());
        slint::platform::update_timers_and_animations();
        calls.borrow_mut().clear();

        app.invoke_open_settings();
        slint::platform::update_timers_and_animations();
        assert!(calls.borrow().is_empty());
        app.set_settings_tab("Data".into());
        slint::platform::update_timers_and_animations();
        app.invoke_close_settings();
        slint::platform::update_timers_and_animations();
        app.invoke_open_settings();
        slint::platform::update_timers_and_animations();
        app.set_settings_tab("About".into());
        slint::platform::update_timers_and_animations();
        assert_eq!(*calls.borrow(), ["load", "cancel", "load", "cancel"]);
    }

    #[test]
    fn storage_scan_counts_app_data_by_category_and_honors_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().join("data"), root.path().join("cache"));
        for directory in [
            paths.mail_dir(1),
            paths.attachments_dir(1),
            paths.draft_attachments_dir(),
            paths.files_cache_dir(1),
        ] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(paths.mail_dir(1).join("message.eml"), [0; 11]).unwrap();
        std::fs::write(paths.attachments_dir(1).join("received.bin"), [0; 13]).unwrap();
        std::fs::write(paths.draft_attachments_dir().join("draft.bin"), [0; 17]).unwrap();
        std::fs::write(paths.files_cache_dir(1).join("offline.bin"), [0; 19]).unwrap();
        std::fs::write(paths.db_file(), [0; 23]).unwrap();
        std::fs::write(paths.data_dir.join("settings.json"), [0; 29]).unwrap();
        std::fs::write(paths.warm_start_file(), [0; 31]).unwrap();

        let generation = AtomicU64::new(7);
        let scan = scan_storage(&paths, &generation, 7).unwrap();
        assert_eq!(scan.bytes, [11, 30, 19, 23, 60]);
        assert_eq!(scan.unreadable_entries, 0);
        assert!(scan_storage(&paths, &generation, 6).is_none());
    }

    #[test]
    fn storage_scan_counts_overlapping_roots_once() {
        for nesting in 0..3 {
            let root = tempfile::tempdir().unwrap();
            let outer = root.path().join("outer");
            let inner = outer.join("inner");
            let paths = match nesting {
                0 => Paths::new(outer, inner),
                1 => Paths::new(inner, outer),
                _ => Paths::new(outer.clone(), outer),
            };
            std::fs::create_dir_all(paths.mail_dir(1)).unwrap();
            std::fs::create_dir_all(paths.attachments_dir(1)).unwrap();
            std::fs::write(paths.mail_dir(1).join("mail.eml"), [0; 11]).unwrap();
            std::fs::write(paths.attachments_dir(1).join("attachment"), [0; 13]).unwrap();
            std::fs::write(paths.db_file(), [0; 17]).unwrap();
            let scan = scan_storage(&paths, &AtomicU64::new(0), 0).unwrap();
            assert_eq!(scan.bytes, [11, 13, 0, 17, 0]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn storage_scan_skips_symlinks_and_cycles() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(root.path());
        std::fs::create_dir_all(paths.mail_dir(1)).unwrap();
        let file = paths.mail_dir(1).join("mail.eml");
        std::fs::write(&file, [0; 11]).unwrap();
        std::os::unix::fs::symlink(&file, paths.data_dir.join("alias")).unwrap();
        std::os::unix::fs::symlink(&paths.data_dir, paths.data_dir.join("cycle")).unwrap();
        let scan = scan_storage(&paths, &AtomicU64::new(0), 0).unwrap();
        assert_eq!(scan.bytes, [11, 0, 0, 0, 0]);
        assert_eq!(scan.unreadable_entries, 0);
    }

    #[test]
    fn storage_database_category_requires_exact_database_or_sidecar() {
        for name in [
            "flectar-mail.db",
            "flectar-calendar.db-wal",
            "flectar-files.db-shm",
            "flectar-mail.db-journal",
        ] {
            assert_eq!(
                storage_category(StorageRoot::Data, name.as_ref()),
                STORAGE_DATABASES
            );
        }
        for name in [
            "flectar-mail.db.backup",
            "flectar-files.db-old",
            "other/flectar-mail.db",
        ] {
            assert_eq!(
                storage_category(StorageRoot::Data, name.as_ref()),
                STORAGE_OTHER
            );
        }
    }

    #[test]
    fn storage_rows_are_finite_for_empty_and_uneven_usage() {
        let empty = storage_rows(&StorageScan::default());
        assert!(
            empty
                .iter()
                .all(|row| row.fraction == 0.0 && row.offset == 0.0)
        );
        let scan = StorageScan {
            bytes: [1, 0, 999, 0, 0],
            unreadable_entries: 0,
        };
        let rows = storage_rows(&scan);
        assert!((rows[0].fraction - 0.001).abs() < 0.000001);
        assert!((rows[2].offset - 0.001).abs() < 0.000001);
        assert!((rows[4].offset - 1.0).abs() < 0.000001);
    }

    #[test]
    fn storage_rows_write_sizes_in_the_ui_language() {
        let scan = StorageScan {
            bytes: [2_576_980_378, 150 * 1024 * 1024, 1536, 512, 0],
            unreadable_entries: 0,
        };
        let sizes = || {
            storage_rows(&scan)
                .iter()
                .map(|row| row.size.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        crate::number_format::set_language("fr");
        assert_eq!(
            sizes(),
            "2,4\u{a0}Go 150\u{a0}Mo 1,5\u{a0}ko 512\u{a0}o 0\u{a0}o"
        );
        crate::number_format::set_language("en");
        assert_eq!(
            sizes(),
            "2.4\u{a0}GB 150\u{a0}MB 1.5\u{a0}kB 512\u{a0}B 0\u{a0}B"
        );
    }

    #[test]
    fn export_limit_sizes_stay_english() {
        // The detail they go in is English whatever the UI language.
        crate::number_format::set_language("fr");
        assert_eq!(english_size(0), "0 B");
        assert_eq!(english_size(1536), "1.5 KB");
        assert_eq!(english_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(english_size(5 * 1024 * 1024 * 1024), "5.00 GB");
        crate::number_format::set_language("en");
    }

    #[test]
    fn portable_profiles_distinguish_legacy_backups_from_explicit_unassignment() {
        let emails = HashSet::from(["alice@example.org".to_owned()]);
        let legacy = serde_json::json!({ "preferences": {} });
        assert!(portable_mail_profiles(&legacy, &emails).unwrap().is_none());

        let explicit_empty = serde_json::json!({
            "preferences": { "mailProfiles": [] }
        });
        assert_eq!(
            portable_mail_profiles(&explicit_empty, &emails)
                .unwrap()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn portable_profiles_reject_cross_backup_and_duplicate_membership() {
        let emails = HashSet::from(["alice@example.org".to_owned(), "bob@example.org".to_owned()]);
        let duplicate = serde_json::json!({
            "preferences": { "mailProfiles": [
                { "name": "Work", "color": "#3B82F6", "accountEmails": ["alice@example.org"] },
                { "name": "Personal", "color": "#EA580C", "accountEmails": ["ALICE@example.org"] }
            ] }
        });
        assert!(portable_mail_profiles(&duplicate, &emails).is_err());

        let outside = serde_json::json!({
            "preferences": { "mailProfiles": [
                { "name": "Work", "color": "#3B82F6", "accountEmails": ["mallory@example.org"] }
            ] }
        });
        assert!(portable_mail_profiles(&outside, &emails).is_err());
    }

    #[test]
    fn portable_account_colors_are_optional_validated_and_normalized() {
        let emails = HashSet::from(["work@example.com".to_owned()]);
        let legacy = serde_json::json!({ "preferences": {} });
        assert!(portable_account_colors(&legacy, &emails).unwrap().is_none());

        let valid = serde_json::json!({
            "preferences": {
                "accountColors": { " Work@Example.com ": "#f97316" }
            }
        });
        let colors = portable_account_colors(&valid, &emails).unwrap().unwrap();
        assert_eq!(
            colors.get("work@example.com").map(String::as_str),
            Some("#f97316")
        );

        let invalid = serde_json::json!({
            "preferences": {
                "accountColors": { "work@example.com": "orange" }
            }
        });
        assert!(portable_account_colors(&invalid, &emails).is_err());

        let outside = serde_json::json!({
            "preferences": {
                "accountColors": { "other@example.com": "#000000" }
            }
        });
        assert!(portable_account_colors(&outside, &emails).is_err());
    }

    #[test]
    fn snapshot_archive_keeps_the_tree_and_skips_symlinks() {
        let staging = tempfile::tempdir().unwrap();
        let snapshot = staging.path().join("snapshot");
        std::fs::create_dir_all(snapshot.join("file_transfers")).unwrap();
        std::fs::write(snapshot.join("mail.sqlite3"), b"mail").unwrap();
        std::fs::write(snapshot.join("file_transfers/part"), b"part").unwrap();
        let outside = staging.path().join("outside");
        std::fs::write(&outside, b"private").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, snapshot.join("link")).unwrap();
        let archive = staging.path().join("snapshot.zip");

        archive_directory(&snapshot, &archive, u64::MAX).unwrap();

        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let mut names = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            ["file_transfers/", "file_transfers/part", "mail.sqlite3"]
        );
        let mut contents = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("mail.sqlite3").unwrap(), &mut contents)
            .unwrap();
        assert_eq!(contents, "mail");
    }

    #[test]
    fn snapshot_archive_refuses_stores_over_the_transfer_limit() {
        let staging = tempfile::tempdir().unwrap();
        let snapshot = staging.path().join("snapshot");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("mail.sqlite3"), [0; 64]).unwrap();
        let archive = staging.path().join("snapshot.zip");

        let error = archive_directory(&snapshot, &archive, 63).unwrap_err();

        assert!(error.contains("64 B"), "{error}");
        assert!(!archive.exists());
        // Headers alone push an archive of a store at the limit past it.
        assert!(archive_directory(&snapshot, &archive, 64).is_err());
        archive_directory(&snapshot, &archive, 4096).unwrap();
    }
}
