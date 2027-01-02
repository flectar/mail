//! ArkTS bridge: native code calls closures installed from the UI page.
//!
//! The messenger window is an ArkTS XComponent page. Services that only exist
//! as ArkTS APIs (opening the system browser through a Want, the system file
//! picker) cannot be reached from native code directly. The page installs
//! closures with `setBridge({ ... })` on the module object handed to its
//! `onLoad` callback, and this module wraps each closure in a NAPI thread-safe
//! function so any thread can invoke it.
//!
//! Request/response calls (file pickers) additionally use
//! `submitBridgeResult(requestId, path, error)`, which the page calls back into
//! the module when the interactive flow finishes.

use core::ffi::c_void;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use flectar_mail::{ScanError, ScanResult, ScanTexts};
use slint_ohos_backend::ffi::{self, napi_env, napi_value};
use slint_ohos_backend::hold::PresentationHold;
use tokio::sync::oneshot;

/// Thread-safe handles to the ArkTS closures; `0` until installed.
static OPEN_URL: AtomicUsize = AtomicUsize::new(0);
static PICK_OPEN: AtomicUsize = AtomicUsize::new(0);
static PICK_OPEN_MANY: AtomicUsize = AtomicUsize::new(0);
static PICK_SAVE: AtomicUsize = AtomicUsize::new(0);
static SCAN_QR: AtomicUsize = AtomicUsize::new(0);
static SHOW_IME: AtomicUsize = AtomicUsize::new(0);
static HIDE_IME: AtomicUsize = AtomicUsize::new(0);
static IME_UPDATE_CURSOR: AtomicUsize = AtomicUsize::new(0);
static READ_CLIPBOARD: AtomicUsize = AtomicUsize::new(0);
static NOTIFY: AtomicUsize = AtomicUsize::new(0);
static WITHDRAW_NOTIFICATIONS: AtomicUsize = AtomicUsize::new(0);
static SET_BADGE: AtomicUsize = AtomicUsize::new(0);
static CHECKS_WANTED: AtomicUsize = AtomicUsize::new(0);
static WITHDRAW_PRIVACY: AtomicUsize = AtomicUsize::new(0);
static REQUEST_NOTIFICATION_PERMISSION: AtomicUsize = AtomicUsize::new(0);
static OPEN_NOTIFICATION_SETTINGS: AtomicUsize = AtomicUsize::new(0);
/// 0 = not asked/unknown, 1 = allowed, 2 = denied, as the page reports it.
static NOTIFICATION_AVAILABILITY: AtomicI32 = AtomicI32::new(0);
static SET_APP_LANGUAGE: AtomicUsize = AtomicUsize::new(0);
static APP_LANGUAGE: OnceLock<flectar_mail::AppLanguage> = OnceLock::new();
static SET_APP_ICON: AtomicUsize = AtomicUsize::new(0);
static SHOW_MAGNIFIER: AtomicUsize = AtomicUsize::new(0);
static MAGNIFIER_PENDING: Mutex<Option<MagnifierCall>> = Mutex::new(None);
static MAGNIFIER_SCHEDULED: AtomicBool = AtomicBool::new(false);
/// The last icon the shared app chose, replayed once the page installs its
/// bridge: startup applies the saved icon before the page has loaded.
static APP_ICON: Mutex<Option<String>> = Mutex::new(None);

/// Request ids for the callback-based picker flows.
static NEXT_REQUEST: AtomicI64 = AtomicI64::new(1);
/// A picker's reported path and picked name, or why it failed.
type PickerReply = Result<(String, String), String>;

/// In place of a name: the scanned picture has no QR code.
const NO_CODE: &str = "no-code";

/// How long one picked or saved document may take, picker included.
const PICKER_TIMEOUT: Duration = Duration::from_secs(600);
/// Several documents can be gigabytes of mail to copy.
const SEVERAL_TIMEOUT: Duration = Duration::from_secs(3600);

/// Arguments of one `notify` call, as JSON for the ArkTS page: the
/// notification's localized words, stable id, actions and the payload that
/// brings a click or a button back to the app.
struct NotifyRequest {
    sender: String,
    subject: String,
    preview: String,
    expires_at: i64,
    sound: bool,
    group: String,
    open: String,
    actions: Vec<NotifyAction>,
}

struct NotifyAction {
    title: String,
    payload: String,
}

/// One open picker: where its result goes, and the hold that keeps the Slint
/// thread from presenting while the picker window covers the app. The page
/// releases the hold when that window closes, before it copies the files.
struct Pending {
    sender: oneshot::Sender<PickerReply>,
    hold: Option<PresentationHold>,
}

fn pending() -> &'static Mutex<HashMap<i64, Pending>> {
    static PENDING: OnceLock<Mutex<HashMap<i64, Pending>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Display names of shared files staged by the ArkTS page, keyed by their
/// cache path. `OhosDocuments::copy_shared` consumes each entry once.
pub(super) fn take_shared_name(path: &str) -> Option<String> {
    SHARED_FILES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(path)
}

/// Removes the request entry, and with it the presentation hold, when the
/// awaiting future goes away (cancellation, timeout); a late page-side result
/// is then dropped.
struct PendingGuard(i64);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = pending().lock() {
            map.remove(&self.0);
        }
    }
}

/// `setBridge(bridge)` implementation, exported on the module object for the
/// ArkTS page (`XComponent` `onLoad` hands over the module's exports).
pub(super) unsafe extern "C" fn set_bridge(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: the NAPI runtime provides a live `env`/`info` pair for this
    // callback, and `argv` has room for the single `bridge` argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc != ffi::NAPI_OK || argc < 1 || argv[0].is_null() {
            slint_ohos_backend::ohos_error!("mail: setBridge: missing bridge object (rc={rc})");
            return undefined(env);
        }
        install_property(env, argv[0], b"openUrl\0", &OPEN_URL, call_open_url);
        install_property(env, argv[0], b"pickOpen\0", &PICK_OPEN, call_pick_open);
        install_property(
            env,
            argv[0],
            b"pickOpenMany\0",
            &PICK_OPEN_MANY,
            call_pick_open_many,
        );
        install_property(env, argv[0], b"pickSave\0", &PICK_SAVE, call_pick_save);
        install_property(env, argv[0], b"scanQr\0", &SCAN_QR, call_scan_qr);
        install_property(env, argv[0], b"showIme\0", &SHOW_IME, call_show_ime);
        install_property(env, argv[0], b"hideIme\0", &HIDE_IME, call_zero_arg);
        install_property(
            env,
            argv[0],
            b"imeUpdateCursor\0",
            &IME_UPDATE_CURSOR,
            call_cursor_update,
        );
        install_property(
            env,
            argv[0],
            b"readClipboard\0",
            &READ_CLIPBOARD,
            call_request_id,
        );
        install_property(env, argv[0], b"notify\0", &NOTIFY, call_notify);
        install_property(
            env,
            argv[0],
            b"withdrawNotifications\0",
            &WITHDRAW_NOTIFICATIONS,
            call_string_arg,
        );
        install_property(env, argv[0], b"setBadge\0", &SET_BADGE, call_int_arg);
        install_property(
            env,
            argv[0],
            b"checksWanted\0",
            &CHECKS_WANTED,
            call_checks_wanted,
        );
        install_property(
            env,
            argv[0],
            b"withdrawPrivacyConsent\0",
            &WITHDRAW_PRIVACY,
            call_withdraw_privacy,
        );
        install_property(
            env,
            argv[0],
            b"requestNotificationPermission\0",
            &REQUEST_NOTIFICATION_PERMISSION,
            call_notification_permission,
        );
        install_property(
            env,
            argv[0],
            b"openNotificationSettings\0",
            &OPEN_NOTIFICATION_SETTINGS,
            call_open_notification_settings,
        );
        install_property(
            env,
            argv[0],
            b"setAppPreferredLanguage\0",
            &SET_APP_LANGUAGE,
            call_app_language,
        );
        install_property(env, argv[0], b"setAppIcon\0", &SET_APP_ICON, call_app_icon);
        install_property(
            env,
            argv[0],
            b"showMagnifier\0",
            &SHOW_MAGNIFIER,
            call_magnifier,
        );
        // The shared app may apply the saved language or icon before ArkTS
        // installs its callbacks. Flush the host's last values now.
        if let Some(language) = APP_LANGUAGE.get() {
            language.replay();
        }
        replay_app_icon();
        undefined(env)
    }
}

/// `pickerClosed(requestId)` implementation: the picker window has closed, so
/// the app may present again while the page copies the picked files.
pub(super) unsafe extern "C" fn picker_closed(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the one
    // expected argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut(); 1];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc != ffi::NAPI_OK || argc < 1 {
            slint_ohos_backend::ohos_error!("mail: pickerClosed: bad arguments (rc={rc})");
            return undefined(env);
        }
        let id = read_int64(env, argv[0]).unwrap_or(0);
        // Released outside the registry lock, since the last hold wakes the
        // Slint thread.
        let hold = pending()
            .lock()
            .ok()
            .and_then(|mut map| map.get_mut(&id).and_then(|request| request.hold.take()));
        drop(hold);
        undefined(env)
    }
}

/// `submitBridgeResult(requestId, path, name, error)` implementation, exported
/// for the page's asynchronous flows.
pub(super) unsafe extern "C" fn submit_bridge_result(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the four
    // expected arguments.
    unsafe {
        let mut argc: usize = 4;
        let mut argv: [napi_value; 4] = [core::ptr::null_mut(); 4];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc != ffi::NAPI_OK || argc < 1 {
            slint_ohos_backend::ohos_error!("mail: submitBridgeResult: bad arguments (rc={rc})");
            return boolean(env, false);
        }
        let id = read_int64(env, argv[0]).unwrap_or(0);
        let path = if argc > 1 {
            read_string(env, argv[1]).unwrap_or_default()
        } else {
            String::new()
        };
        let name = if argc > 2 {
            read_string(env, argv[2]).unwrap_or_default()
        } else {
            String::new()
        };
        let error = if argc > 3 {
            read_string(env, argv[3]).unwrap_or_default()
        } else {
            String::new()
        };
        // Empty path + empty error means "the user cancelled".
        let accepted = finish(
            id,
            if !path.is_empty() || error.is_empty() {
                Ok((path, name))
            } else {
                Err(error)
            },
        );
        // The page deletes a staged import when the request timed out or was
        // cancelled before the result arrived; otherwise it would leak a copy
        // in the cache directory.
        boolean(env, accepted)
    }
}

/// Answers the request `id`. `false` when nobody waits for it any more.
fn finish(id: i64, reply: PickerReply) -> bool {
    let request = pending().lock().ok().and_then(|mut map| map.remove(&id));
    let Some(Pending { sender, .. }) = request else {
        slint_ohos_backend::ohos_info!("mail: bridge result for an unknown request id (dropped)");
        return false;
    };
    sender.send(reply).is_ok()
}

/// Create a JS boolean return value for a NAPI callback.
unsafe fn boolean(env: napi_env, value: bool) -> napi_value {
    let mut result: napi_value = core::ptr::null_mut();
    // SAFETY: NAPI call on the JS thread.
    unsafe { ffi::napi_get_boolean(env, value, &mut result) };
    result
}

/// Open `url` in the system browser. Callable from any thread.
pub(super) fn open_url(url: &str) -> Result<(), String> {
    let url = CString::new(url).map_err(|_| "authorization address is malformed".to_owned())?;
    call_closure(&OPEN_URL, "openUrl", url)
}

/// Registers a picker request. Its entry holds presentation until the page
/// reports the result or the request is dropped, whichever thread awaits it.
fn register_picker() -> Result<(i64, oneshot::Receiver<PickerReply>), String> {
    let id = NEXT_REQUEST.fetch_add(1, Ordering::SeqCst);
    let (sender, receiver) = oneshot::channel();
    let request = Pending {
        sender,
        hold: Some(PresentationHold::acquire()),
    };
    pending()
        .lock()
        .map_err(|_| "the picker registry is poisoned".to_owned())?
        .insert(id, request);
    Ok((id, receiver))
}

/// One picked document: the private staged path and its original display name.
pub(super) struct PickedFile {
    pub(super) path: String,
    pub(super) name: String,
}

/// Run the system file picker for one document. `Ok(None)` = user cancelled.
pub(super) async fn pick_open() -> Result<Option<PickedFile>, String> {
    let (id, receiver) = register_picker()?;
    let guard = PendingGuard(id);
    call_closure(&PICK_OPEN, "pickOpen", id)?;
    let (path, name) = await_result(receiver, PICKER_TIMEOUT).await?;
    drop(guard);
    Ok((!path.is_empty()).then_some(PickedFile { path, name }))
}

/// Arguments of one multi-file picker request.
struct OpenManyRequest {
    id: i64,
    limit: i64,
}

/// Run the system file picker for several documents. The ArkTS page serializes
/// the staged files as `[{ "path": ..., "name": ... }]` in the normal bridge
/// result, keeping the presentation hold and timeout behavior unchanged.
pub(super) async fn pick_open_many(limit: usize) -> Result<Vec<PickedFile>, String> {
    let (id, receiver) = register_picker()?;
    let guard = PendingGuard(id);
    call_closure(
        &PICK_OPEN_MANY,
        "pickOpenMany",
        OpenManyRequest {
            id,
            limit: i64::try_from(limit.max(1)).unwrap_or(i64::MAX),
        },
    )?;
    let (json, _name) = await_result(receiver, SEVERAL_TIMEOUT).await?;
    drop(guard);
    if json.is_empty() {
        return Ok(Vec::new());
    }
    staged_files(&json)
        .map_err(|error| format!("the file picker returned invalid metadata: {error}"))
}

/// The files the page staged, serialized as `[{ "path": ..., "name": ... }]`,
/// leaving out any without a path.
fn staged_files(json: &str) -> Result<Vec<PickedFile>, serde_json::Error> {
    let values: Vec<serde_json::Value> = serde_json::from_str(json)?;
    let mut files = Vec::with_capacity(values.len());
    for value in values {
        let path = value
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        let name = value
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        files.push(PickedFile {
            path: path.to_owned(),
            name: name.to_owned(),
        });
    }
    Ok(files)
}

/// Scan a QR code with Scan Kit's scanner, or in a picture from the camera or
/// the gallery, whose menu shows `texts`. `Ok(None)` = the person closed it.
pub(super) async fn scan_qr(texts: ScanTexts) -> ScanResult {
    let (id, receiver) = register_picker().map_err(ScanError::Unavailable)?;
    let guard = PendingGuard(id);
    let request = ScanRequest { id, texts };
    call_closure(&SCAN_QR, "scanQr", request).map_err(ScanError::Unavailable)?;
    let reply = await_result(receiver, PICKER_TIMEOUT).await;
    drop(guard);
    scanned(reply)
}

/// What a scan's reply means.
fn scanned(reply: PickerReply) -> ScanResult {
    match reply {
        Ok((code, _)) if !code.is_empty() => Ok(Some(code)),
        Ok((_, why)) if why == NO_CODE => Err(ScanError::NoCode),
        Ok(_) => Ok(None),
        Err(error) => Err(ScanError::Unavailable(error)),
    }
}

/// Ask the system file picker for a destination and copy `source_path` there.
/// `Ok(None)` = user cancelled.
pub(super) async fn pick_save(
    source_path: String,
    suggested_name: String,
) -> Result<Option<String>, String> {
    let (id, receiver) = register_picker()?;
    let guard = PendingGuard(id);
    let request = SaveRequest {
        id,
        source: source_path,
        name: suggested_name,
    };
    call_closure(&PICK_SAVE, "pickSave", request)?;
    let (path, _name) = await_result(receiver, PICKER_TIMEOUT).await?;
    drop(guard);
    Ok((!path.is_empty()).then_some(path))
}

/// Above any message id: a summary gets one notification id per account, so
/// summaries replace each other and never a conversation's.
const SUMMARY_IDS: i64 = 1 << 30;
const MESSAGE_IDS: i64 = 0x1fff_ffff;

/// The number `notificationManager` uses for this alert, kept in the signed
/// 31-bit range the API accepts. `None` for a reminder, which this host does
/// not show yet.
fn notification_id(id: flectar_mail::AlertId) -> Option<i64> {
    use flectar_mail::AlertId;
    match id {
        AlertId::Message { message_id, .. } => {
            let id = message_id & MESSAGE_IDS;
            Some(if id == 0 { 1 } else { id })
        }
        AlertId::Summary { account_id } => Some(SUMMARY_IDS | (account_id & 0x0fff_ffff)),
        AlertId::Reminder { .. } => None,
    }
}

/// The group a notification belongs to: a conversation or an account, so the
/// system can bundle and cancel it with its siblings. `None` for a reminder.
fn notification_group(id: flectar_mail::AlertId, open: flectar_mail::Route) -> Option<String> {
    use flectar_mail::AlertId;
    match id {
        AlertId::Message { account_id, .. } => Some(open.thread_id.map_or_else(
            || format!("account-{account_id}"),
            |thread_id| format!("thread-{thread_id}"),
        )),
        AlertId::Summary { account_id } => Some(format!("account-{account_id}")),
        AlertId::Reminder { .. } => None,
    }
}

/// Publish a new-mail notification through the ArkTS NotificationKit hook.
/// Fails while the page hasn't installed the hook, so core tries again later.
/// The page keys a notification by its stable id, and every click or button
/// carries a payload that [`notification_response`] hands back to core.
pub(super) fn notify(alert: &flectar_mail::Alert) -> Result<(), String> {
    let Some(id) = notification_id(alert.id) else {
        return Err("reminders are not shown on this system".into());
    };
    let Some(group) = notification_group(alert.id, alert.open) else {
        return Err("reminders are not shown on this system".into());
    };
    let request = NotifyRequest {
        sender: alert.title.clone(),
        subject: alert.body.clone(),
        preview: alert.preview.clone().unwrap_or_default(),
        expires_at: alert.expires_at.unwrap_or(0),
        sound: alert.sound,
        group,
        open: flectar_mail::payload(alert.open, flectar_mail::Act::Open),
        actions: alert
            .actions
            .iter()
            .map(|(act, title)| NotifyAction {
                title: title.clone(),
                payload: flectar_mail::payload(alert.open, *act),
            })
            .collect(),
    };
    let json = serde_json::json!({
        "id": id,
        "title": request.sender,
        "body": request.subject,
        "preview": request.preview,
        "expiresAt": request.expires_at,
        "sound": request.sound,
        "group": request.group,
        "open": request.open,
        "actions": request.actions.iter().map(|action| serde_json::json!({
            "title": action.title,
            "payload": action.payload,
        })).collect::<Vec<_>>(),
    });
    let json = CString::new(json.to_string())
        .map_err(|_| "the notification contains an interior NUL".to_owned())?;
    call_closure(&NOTIFY, "notify", json)
}

/// Ask the ArkTS page to clear the stored consent and stop the app.
pub(super) fn withdraw_privacy_consent() -> Result<(), String> {
    call_closure(&WITHDRAW_PRIVACY, "withdrawPrivacyConsent", ())
}

/// Ask the ArkTS page to show the system notification prompt.
pub(super) fn request_notification_permission() -> Result<(), String> {
    call_closure(
        &REQUEST_NOTIFICATION_PERMISSION,
        "requestNotificationPermission",
        (),
    )
}

/// Ask the ArkTS page to open this app's system notification settings.
pub(super) fn open_notification_settings() -> Result<(), String> {
    call_closure(&OPEN_NOTIFICATION_SETTINGS, "openNotificationSettings", ())
}

/// The notification state last reported by the page: 0 unknown, 1 allowed,
/// 2 denied.
pub(super) fn notification_availability() -> i32 {
    NOTIFICATION_AVAILABILITY.load(Ordering::Relaxed)
}

/// `setNotificationAvailability(state)` from the ArkTS page.
pub(super) unsafe extern "C" fn set_notification_availability(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        let changed = if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(state) = read_int64(env, argv[0])
        {
            let state = state.clamp(0, 2) as i32;
            NOTIFICATION_AVAILABILITY.swap(state, Ordering::Relaxed) != state
        } else {
            false
        };
        // The page reports the state asynchronously; refresh the Settings view
        // only when it changed, so the legacy poll's unchanged reports don't
        // each start one.
        if changed {
            flectar_mail::refresh_notification_availability();
        }
        undefined(env)
    }
}

/// Whether ArkTS has passed the system's languages on.
static LANGUAGES_KNOWN: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// The longest the app's start waits for the system's languages. The page
/// passes them on as soon as this module has loaded, so this only keeps a page
/// that failed to from holding the window back.
const LANGUAGES_WAIT: Duration = Duration::from_secs(1);

/// `setSystemLanguages(languages)` from ArkTS: the languages chosen in the
/// system's settings, best first and separated by commas.
pub(super) unsafe extern "C" fn set_system_languages(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the one
    // expected argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(languages) = read_string(env, argv[0])
        {
            let languages: Vec<String> = languages
                .split(',')
                .filter(|language| !language.is_empty())
                .map(str::to_owned)
                .collect();
            tracing::info!(count = languages.len(), "mail: the system's languages");
            flectar_mail::platform::configure_system_languages(languages);
        }
        let (known, passed) = &LANGUAGES_KNOWN;
        *known.lock().unwrap_or_else(PoisonError::into_inner) = true;
        passed.notify_all();
        undefined(env)
    }
}

/// Wait until the page has passed the system's languages on: the app picks its
/// language, date formats and fonts as it starts.
pub(super) fn wait_for_system_languages() {
    let (known, passed) = &LANGUAGES_KNOWN;
    let known = known.lock().unwrap_or_else(PoisonError::into_inner);
    let (_known, wait) = passed
        .wait_timeout_while(known, LANGUAGES_WAIT, |known| !*known)
        .unwrap_or_else(PoisonError::into_inner);
    if wait.timed_out() {
        tracing::warn!("mail: starting without the system's languages");
    }
}

/// Give the host hook the shared app's language selection.
pub(super) fn install_app_language(language: flectar_mail::AppLanguage) {
    let _ = APP_LANGUAGE.set(language);
}

/// Set the HarmonyOS app-preferred language so ArkTS resources load in the
/// same language as the Slint UI. The system applies a chosen language at
/// once, and "default", which follows the system, from the next cold start.
pub(super) fn set_app_language(mode: &str, selected: &str) -> Result<(), String> {
    // A catalog's name as a language tag: "zh_Hans" is "zh-Hans".
    let language = if mode == "system" {
        "default".to_owned()
    } else {
        selected.replace('_', "-")
    };
    let language = CString::new(language).map_err(|_| "app language is malformed".to_owned())?;
    call_closure(&SET_APP_LANGUAGE, "setAppPreferredLanguage", language)
}

/// `mailtoLink(uri)` from the ArkTS page: a mailto: link that launched the
/// app or arrived while it was running, queued for the shared composer.
pub(super) unsafe extern "C" fn mailto_link_napi(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the one
    // expected argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(link) = read_string(env, argv[0])
            && !link.is_empty()
        {
            flectar_mail::open_external_links(std::iter::once(link));
        }
        undefined(env)
    }
}

/// Apply the icon chosen in Settings through the page's `setAppIcon` closure.
pub(super) fn set_app_icon(icon: &str) -> Result<(), String> {
    *APP_ICON.lock().unwrap_or_else(|e| e.into_inner()) = Some(icon.to_owned());
    call_app_icon_closure(icon)
}

fn call_app_icon_closure(icon: &str) -> Result<(), String> {
    if SET_APP_ICON.load(Ordering::SeqCst) == 0 {
        return Ok(());
    }
    let icon = CString::new(icon).map_err(|_| "app icon name is malformed".to_owned())?;
    call_closure(&SET_APP_ICON, "setAppIcon", icon)
}

fn replay_app_icon() {
    let icon = APP_ICON.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(icon) = icon
        && let Err(error) = call_app_icon_closure(&icon)
    {
        tracing::warn!(%error, "mail: could not replay app icon");
    }
}

/// `dragHover(hovering)` from the ArkTS page: a file drag entered or left
/// the XComponent, to show or hide the drop hint in the shared UI.
pub(super) unsafe extern "C" fn drag_hover_napi(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the one
    // expected boolean argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK && argc >= 1 {
            let mut hovering = false;
            if ffi::napi_get_value_bool(env, argv[0], &mut hovering) == ffi::NAPI_OK {
                flectar_mail::drag_files_hovered(hovering);
            }
        }
        undefined(env)
    }
}

/// `filesDropped(filesJson)` from the ArkTS page: copies of the files another
/// app dropped on the XComponent, staged and serialized as the picker's are.
pub(super) unsafe extern "C" fn files_dropped_napi(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the JSON
    // string argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(json) = read_string(env, argv[0])
            && !json.is_empty()
        {
            match staged_files(&json) {
                Ok(files) if !files.is_empty() => flectar_mail::files_dropped(
                    files
                        .into_iter()
                        .map(super::documents::OhosDocuments::imported)
                        .collect(),
                ),
                Ok(_) => {}
                // The error itself can quote the list, which names files.
                Err(error) => slint_ohos_backend::ohos_error!(
                    "mail: filesDropped: invalid file list ({:?})",
                    error.classify()
                ),
            }
        }
        undefined(env)
    }
}

/// `findQrCode(requestId, pixels, width, height)` from the ArkTS page: ends the
/// scan with the QR code in a decoded picture. The pixels are copied during
/// the call, and the search runs on a thread of its own, so the page goes on
/// meanwhile.
#[cfg(not(feature = "scan-kit"))]
pub(super) unsafe extern "C" fn find_qr_code(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the four
    // expected arguments, and the pixels are only read during this call.
    unsafe {
        let mut argc: usize = 4;
        let mut argv: [napi_value; 4] = [core::ptr::null_mut(); 4];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc != ffi::NAPI_OK || argc < 4 {
            slint_ohos_backend::ohos_error!("mail: findQrCode: bad arguments (rc={rc})");
            return undefined(env);
        }
        let id = read_int64(env, argv[0]).unwrap_or(0);
        let side = |value| {
            read_int64(env, value)
                .and_then(|side| usize::try_from(side).ok())
                .unwrap_or(0)
        };
        let mut data: *mut c_void = core::ptr::null_mut();
        let mut length: usize = 0;
        let rc = ffi::napi_get_arraybuffer_info(env, argv[1], &mut data, &mut length);
        let picture = if rc == ffi::NAPI_OK && !data.is_null() {
            let pixels = core::slice::from_raw_parts(data.cast::<u8>(), length);
            super::qr::Picture::new(pixels, side(argv[2]), side(argv[3]))
        } else {
            None
        };
        let search = std::thread::Builder::new()
            .name("qr-code".into())
            .spawn(move || finish_scan(id, picture));
        if let Err(error) = search {
            finish(id, Err(error.to_string()));
        }
        undefined(env)
    }
}

/// Answers the scan `id` with the code in `picture`, or that there is none, as
/// for a picture the system couldn't decode.
#[cfg(not(feature = "scan-kit"))]
fn finish_scan(id: i64, picture: Option<super::qr::Picture>) {
    // The scan's request goes when it is answered or waited too long.
    let waits = || pending().lock().is_ok_and(|map| map.contains_key(&id));
    let code = picture.and_then(|picture| picture.code(waits));
    slint_ohos_backend::ohos_info!("mail: QR code found: {}", code.is_some());
    finish(
        id,
        Ok(match code {
            Some(code) => (code, String::new()),
            None => (String::new(), NO_CODE.to_owned()),
        }),
    );
}

/// `dropFailed(message)` from the ArkTS page: the files another app dropped
/// couldn't be copied, and why.
pub(super) unsafe extern "C" fn drop_failed_napi(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the one
    // expected string argument.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(message) = read_string(env, argv[0])
        {
            flectar_mail::files_drop_failed(message);
        }
        undefined(env)
    }
}

struct MagnifierCall {
    visible: bool,
    x_px: f32,
    y_px: f32,
}

/// Show or hide the ArkTS `UIContext.getMagnifier` over the XComponent while
/// the user drags a text selection. Callable from any thread. Pointer moves
/// coalesce to the latest coordinates, so at most one thread-safe call is
/// queued at a time.
pub(super) fn show_magnifier(visible: bool, x_px: f32, y_px: f32) -> Result<(), String> {
    if SHOW_MAGNIFIER.load(Ordering::SeqCst) == 0 {
        return Ok(());
    }
    *MAGNIFIER_PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(MagnifierCall {
        visible,
        x_px,
        y_px,
    });
    if MAGNIFIER_SCHEDULED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    if let Err(error) = call_closure(&SHOW_MAGNIFIER, "showMagnifier", ()) {
        MAGNIFIER_SCHEDULED.store(false, Ordering::SeqCst);
        return Err(error);
    }
    Ok(())
}

/// Arguments of one `imeUpdateCursor` call.
struct CursorUpdate {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// Arguments of one `scanQr` call, boxed into the thread-safe-function data.
struct ScanRequest {
    id: i64,
    texts: ScanTexts,
}

/// Arguments of one `pickSave` call, boxed into the thread-safe-function data.
struct SaveRequest {
    id: i64,
    source: String,
    name: String,
}

async fn await_result(receiver: oneshot::Receiver<PickerReply>, timeout: Duration) -> PickerReply {
    match tokio::time::timeout(timeout, receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the file picker was closed".to_owned()),
        Err(_) => Err("the file picker timed out".to_owned()),
    }
}

/// Raise the system keyboard through the ArkTS hook. Callable from any thread.
/// `reason` is the ArkTS `RequestKeyboardReason` of the focus event.
pub(super) fn show_ime(password: bool, reason: i32) {
    let _ = call_closure(&SHOW_IME, "showIme", (password, reason));
}

/// Lower the system keyboard through the ArkTS hook.
pub(super) fn hide_ime() {
    let _ = call_closure(&HIDE_IME, "hideIme", ());
}

/// Forward the caret rectangle to the ArkTS input-method controller.
pub(super) fn update_cursor(left: f32, top: f32, width: f32, height: f32) {
    let _ = call_closure(
        &IME_UPDATE_CURSOR,
        "imeUpdateCursor",
        CursorUpdate {
            left,
            top,
            width,
            height,
        },
    );
}

/// Ask the page to read the clipboard for a paste; it answers through
/// `clipboardResult`. Returns `false` when the page cannot be asked.
pub(super) fn read_clipboard(id: u64) -> bool {
    let Ok(id) = i64::try_from(id) else {
        return false;
    };
    call_closure(&READ_CLIPBOARD, "readClipboard", id).is_ok()
}

/// `clipboardResult(requestId, status, text, html, imagePath)`: the page's
/// answer to `readClipboard`. Status 0 is a read, 1 a read the system refused,
/// and anything else a failure. `imagePath` is a cache file the page staged
/// for a picture, which the host removes after reading it.
pub(super) unsafe extern "C" fn clipboard_result(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the five
    // expected arguments.
    unsafe {
        let mut argc: usize = 5;
        let mut argv: [napi_value; 5] = [core::ptr::null_mut(); 5];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc != ffi::NAPI_OK || argc < 2 {
            slint_ohos_backend::ohos_error!("mail: clipboardResult: bad arguments (rc={rc})");
            return undefined(env);
        }
        let Some(id) = read_int64(env, argv[0]).and_then(|id| u64::try_from(id).ok()) else {
            return undefined(env);
        };
        let read = |index: usize| {
            (argc > index)
                .then(|| read_string(env, argv[index]))
                .flatten()
                .filter(|value| !value.is_empty())
        };
        // The page packs a clipboard picture into a cache file; read only a
        // bounded one and remove the staging file either way.
        const MAX_CLIPBOARD_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
        let image_png = read(4).and_then(|path| {
            let bounded =
                fs::metadata(&path).is_ok_and(|file| file.len() <= MAX_CLIPBOARD_IMAGE_BYTES);
            let image = if bounded { fs::read(&path).ok() } else { None };
            let _ = fs::remove_file(&path);
            image
        });
        let outcome = match read_int64(env, argv[1]) {
            // HTML longer than a formatted paste uses is not kept.
            Some(0) => slint_ohos_backend::clipboard::ReadOutcome::Read(
                slint_ohos_backend::clipboard::Contents {
                    text: read(2),
                    html: read(3).filter(|html| {
                        html.len() <= flectar_mail::platform::MAX_CLIPBOARD_HTML_BYTES
                    }),
                    image_png: image_png.map(Arc::from),
                },
            ),
            Some(1) => slint_ohos_backend::clipboard::ReadOutcome::Refused,
            _ => slint_ohos_backend::clipboard::ReadOutcome::Failed,
        };
        slint_ohos_backend::clipboard::complete_read(id, outcome);
        undefined(env)
    }
}

/// `imeCommit(text)`: committed text from the soft keyboard.
pub(super) unsafe extern "C" fn ime_commit(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(text) = read_string(env, argv[0])
        {
            slint_ohos_backend::ime::commit_text(&text);
        }
        undefined(env)
    }
}

/// `imeDelete(count)`: the soft keyboard deleted `count` characters.
pub(super) unsafe extern "C" fn ime_delete(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        let count = if rc == ffi::NAPI_OK && argc >= 1 {
            // JS numbers arrive as doubles through the int64 reader's error
            // path; read as int64 when possible and fall back to one.
            read_int64(env, argv[0]).unwrap_or(1).clamp(1, 64) as usize
        } else {
            1
        };
        slint_ohos_backend::ime::delete_left(count);
        undefined(env)
    }
}

/// `imeExtendAction(action)`: the input method reported select-all, cut, copy
/// or paste as an extend action, for Ctrl+A/C/X/V or from its editing panel.
pub(super) unsafe extern "C" fn ime_extend_action(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        if ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) == ffi::NAPI_OK
            && argc >= 1
            && let Some(action) = read_int64(env, argv[0])
            && let Ok(action) = i32::try_from(action)
        {
            slint_ohos_backend::ime::extend_action(action);
        }
        undefined(env)
    }
}

/// `setColorScheme(dark)`: report the system light/dark preference.
pub(super) unsafe extern "C" fn set_color_scheme(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live NAPI env/info; argv holds one boolean.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        if ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) == ffi::NAPI_OK
            && argc >= 1
        {
            let mut dark = false;
            if ffi::napi_get_value_bool(env, argv[0], &mut dark) == ffi::NAPI_OK {
                slint_ohos_backend::set_color_scheme(dark);
            }
        }
        undefined(env)
    }
}

/// `reduceMotion(reduced)`: report the accessibility setting that asks apps
/// for less animation.
pub(super) unsafe extern "C" fn reduce_motion(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live NAPI env/info; argv holds one boolean.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        if ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) == ffi::NAPI_OK
            && argc >= 1
        {
            let mut reduced = false;
            if ffi::napi_get_value_bool(env, argv[0], &mut reduced) == ffi::NAPI_OK {
                flectar_mail::platform::set_reduce_motion(reduced);
            }
        }
        undefined(env)
    }
}

/// `suspendPreview()`: the app is leaving the foreground; release any preview
/// resource the core keeps alive, and keep the messages being written.
pub(super) unsafe extern "C" fn suspend_preview(
    env: napi_env,
    _info: ffi::napi_callback_info,
) -> napi_value {
    flectar_mail::suspend_file_preview();
    flectar_mail::platform::app_was_hidden();
    undefined(env)
}

/// `memoryLevel(level)`: the ability reported an `onMemoryLevel` level.
pub(super) unsafe extern "C" fn memory_level(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live NAPI env/info; argv holds one number.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        if ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) == ffi::NAPI_OK
            && argc >= 1
            && let Some(level) = read_int64(env, argv[0])
            && let Ok(level) = i32::try_from(level)
        {
            flectar_mail::platform::memory_level(level);
        }
        undefined(env)
    }
}

/// `imeFunction(key)`: the action key of the soft keyboard was pressed.
pub(super) unsafe extern "C" fn ime_function(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK && argc >= 1 {
            // `sendFunctionKey` fires only for the keyboard's action key. The
            // reported EnterKeyType varies by keyboard and field, so any of
            // them means "activate": send Return.
            slint_ohos_backend::ime::function_key_enter();
        }
        undefined(env)
    }
}

/// Take these notifications back from the system.
pub(super) fn withdraw(ids: &[flectar_mail::AlertId]) -> Result<(), String> {
    let ids = ids
        .iter()
        .filter_map(|id| notification_id(*id))
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let json = serde_json::to_string(&ids)
        .map_err(|error| format!("could not encode notification ids: {error}"))?;
    let json = CString::new(json)
        .map_err(|_| "the notification ids contain an interior NUL".to_owned())?;
    call_closure(&WITHDRAW_NOTIFICATIONS, "withdrawNotifications", json)
}

/// Show `count` on the app icon, or clear it with zero.
pub(super) fn set_badge(count: u32) -> Result<(), String> {
    call_closure(&SET_BADGE, "setBadge", i64::from(count))
}

/// Ask the ArkTS page to start or stop the system's periodic background
/// check for new mail.
pub(super) fn checks_wanted(wanted: bool) -> Result<(), String> {
    call_closure(&CHECKS_WANTED, "checksWanted", wanted)
}

/// A click or a button on a notification, from ArkTS. The shared app queues
/// it until the window's mail store is ready, then opens the conversation or
/// performs the action. A payload from an untrusted Want may only open.
pub(super) fn notification_response(payload: &str, actions_allowed: bool) {
    let Some((route, act)) = flectar_mail::parse_payload(payload) else {
        slint_ohos_backend::ohos_error!("mail: unrecognized notification payload");
        return;
    };
    if !actions_allowed && !matches!(act, flectar_mail::Act::Open) {
        slint_ohos_backend::ohos_error!(
            "mail: refused a notification action from an untrusted want"
        );
        return;
    }
    slint_ohos_backend::ohos_info!("mail: notification response ({act:?})");
    flectar_mail::respond(flectar_mail::Response {
        route,
        act,
        activation_token: None,
    });
}

/// Queue one thread-safe call to an ArkTS closure, boxing `payload` for the
/// trampoline (which owns and drops it).
fn call_closure<T>(slot: &AtomicUsize, name: &str, payload: T) -> Result<(), String> {
    let handle = slot.load(Ordering::SeqCst);
    let data = Box::into_raw(Box::new(payload)).cast::<c_void>();
    if handle == 0 {
        // The trampoline will never run; reclaim the payload here.
        unsafe { drop(Box::from_raw(data.cast::<T>())) };
        return Err(format!("the OHOS window bridge has no {name} closure"));
    }
    // Non-blocking (0): queue the call and return; the trampoline owns `data`.
    let rc = unsafe {
        ffi::napi_call_threadsafe_function(handle as ffi::napi_threadsafe_function, data, 0)
    };
    if rc != ffi::NAPI_OK {
        // The trampoline will never see the data; reclaim it here.
        unsafe { drop(Box::from_raw(data.cast::<T>())) };
        return Err(format!("the OHOS window bridge rejected {name} ({rc})"));
    }
    Ok(())
}

fn undefined(env: napi_env) -> napi_value {
    let mut value: napi_value = core::ptr::null_mut();
    // SAFETY: plain NAPI call on the JS thread.
    unsafe { ffi::napi_get_undefined(env, &mut value) };
    value
}

/// Wrap one property of the bridge object in a thread-safe function and store
/// its handle in `slot`.
unsafe fn install_property(
    env: napi_env,
    bridge: napi_value,
    name: &'static [u8],
    slot: &'static AtomicUsize,
    trampoline: ffi::napi_threadsafe_function_call_js,
) {
    let label = std::str::from_utf8(&name[..name.len() - 1]).unwrap_or("bridge");
    // SAFETY: NAPI calls run on the JS thread; every handle is borrowed for the
    // duration of the call.
    let handle = unsafe {
        let mut closure: napi_value = core::ptr::null_mut();
        let rc = ffi::napi_get_named_property(env, bridge, name.as_ptr().cast(), &mut closure);
        // A missing closure reads as `undefined`, not as an error.
        let mut kind: ffi::napi_valuetype = 0;
        if rc != ffi::NAPI_OK
            || ffi::napi_typeof(env, closure, &mut kind) != ffi::NAPI_OK
            || kind != ffi::NAPI_FUNCTION
        {
            slint_ohos_backend::ohos_info!(
                "mail: setBridge: no {label} closure (rc={rc}); that service stays disabled"
            );
            return;
        }
        let mut resource: napi_value = core::ptr::null_mut();
        ffi::napi_create_string_utf8(env, name.as_ptr().cast(), name.len() - 1, &mut resource);
        let mut handle: ffi::napi_threadsafe_function = core::ptr::null_mut();
        let rc = ffi::napi_create_threadsafe_function(
            env,
            closure,
            core::ptr::null_mut(),
            resource,
            0,
            1,
            core::ptr::null_mut(),
            None,
            core::ptr::null_mut(),
            Some(trampoline),
            &mut handle,
        );
        if rc != ffi::NAPI_OK || handle.is_null() {
            slint_ohos_backend::ohos_error!("mail: setBridge: {label} is not callable (rc={rc})");
            return;
        }
        handle
    };
    let previous = slot.swap(handle as usize, Ordering::SeqCst);
    if previous != 0 {
        // A page reload installed a fresh closure; drop this handle's reference
        // (the initial JS thread keeps the previous function alive).
        unsafe {
            ffi::napi_release_threadsafe_function(previous as ffi::napi_threadsafe_function, 0);
        }
    }
    slint_ohos_backend::ohos_info!("mail: setBridge: {label} installed");
}

/// JS-thread half of [`open_url`].
unsafe extern "C" fn call_open_url(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `CString` boxed in `open_url`; this callback owns it.
    let url = unsafe { Box::from_raw(data.cast::<CString>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles.
    unsafe {
        let Some(argument) = string_value(env, url.as_bytes()) else {
            return;
        };
        call_with_args(env, js_callback, &[argument], "openUrl");
    }
}

/// JS-thread half of [`set_app_language`].
unsafe extern "C" fn call_app_language(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `CString` boxed in `set_app_language`; this
    // callback owns it.
    let language = unsafe { Box::from_raw(data.cast::<CString>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles.
    unsafe {
        let Some(argument) = string_value(env, language.as_bytes()) else {
            return;
        };
        call_with_args(env, js_callback, &[argument], "setAppPreferredLanguage");
    }
}

/// JS-thread half of [`set_app_icon`].
unsafe extern "C" fn call_app_icon(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `CString` boxed in `call_app_icon_closure`; this
    // callback owns it.
    let icon = unsafe { Box::from_raw(data.cast::<CString>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles.
    unsafe {
        let Some(argument) = string_value(env, icon.as_bytes()) else {
            return;
        };
        call_with_args(env, js_callback, &[argument], "setAppIcon");
    }
}

/// JS-thread half of [`show_magnifier`] (visibility and window coordinates).
unsafe extern "C" fn call_magnifier(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the unit boxed by `show_magnifier`; this callback owns
    // it.
    unsafe { drop(Box::from_raw(data.cast::<()>())) };
    MAGNIFIER_SCHEDULED.store(false, Ordering::SeqCst);
    let call = MAGNIFIER_PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let Some(call) = call else {
        return;
    };
    let mut visible: napi_value = core::ptr::null_mut();
    // SAFETY: NAPI calls on the JS thread with live handles.
    unsafe {
        if ffi::napi_get_boolean(env, call.visible, &mut visible) != ffi::NAPI_OK {
            return;
        }
        let mut x: napi_value = core::ptr::null_mut();
        let mut y: napi_value = core::ptr::null_mut();
        if ffi::napi_create_double(env, f64::from(call.x_px), &mut x) != ffi::NAPI_OK
            || ffi::napi_create_double(env, f64::from(call.y_px), &mut y) != ffi::NAPI_OK
        {
            return;
        }
        call_with_args(env, js_callback, &[visible, x, y], "showMagnifier");
    }
}

/// JS-thread half of [`pick_open`].
unsafe extern "C" fn call_pick_open(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `i64` boxed in `pick_open`; this callback owns it.
    let id = unsafe { Box::from_raw(data.cast::<i64>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles.
    unsafe {
        let Some(argument) = int_value(env, *id) else {
            return;
        };
        call_with_args(env, js_callback, &[argument], "pickOpen");
    }
}

/// JS-thread half of [`read_clipboard`] (request id).
unsafe extern "C" fn call_request_id(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `i64` boxed by `call_closure`; this callback owns
    // it.
    let id = unsafe { Box::from_raw(data.cast::<i64>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles.
    unsafe {
        let Some(argument) = int_value(env, *id) else {
            return;
        };
        call_with_args(env, js_callback, &[argument], "request");
    }
}

/// JS-thread half of [`scan_qr`].
unsafe extern "C" fn call_scan_qr(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `ScanRequest` boxed in `scan_qr`; this callback
    // owns it.
    let request = unsafe { Box::from_raw(data.cast::<ScanRequest>()) };
    let texts = &request.texts;
    // SAFETY: NAPI calls are made on the JS thread with live handles, and the
    // argument strings outlive the call.
    unsafe {
        let (Some(id), Some(title), Some(photo), Some(picture)) = (
            int_value(env, request.id),
            string_value(env, texts.title.as_bytes()),
            string_value(env, texts.photo.as_bytes()),
            string_value(env, texts.picture.as_bytes()),
        ) else {
            return;
        };
        call_with_args(env, js_callback, &[id, title, photo, picture], "scanQr");
    }
}

/// JS-thread half of [`pick_open_many`] (request id and selection limit).
unsafe extern "C" fn call_pick_open_many(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `OpenManyRequest` boxed in `pick_open_many`; this
    // callback owns it.
    let request = unsafe { Box::from_raw(data.cast::<OpenManyRequest>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles.
    unsafe {
        let (Some(id), Some(limit)) = (int_value(env, request.id), int_value(env, request.limit))
        else {
            return;
        };
        call_with_args(env, js_callback, &[id, limit], "pickOpenMany");
    }
}

/// JS-thread half of [`pick_save`].
unsafe extern "C" fn call_pick_save(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `SaveRequest` boxed in `pick_save`; this callback
    // owns it.
    let request = unsafe { Box::from_raw(data.cast::<SaveRequest>()) };
    // SAFETY: NAPI calls are made on the JS thread with live handles, and the
    // argument strings outlive the call.
    unsafe {
        let (Some(id), Some(source), Some(name)) = (
            int_value(env, request.id),
            string_value(env, request.source.as_bytes()),
            string_value(env, request.name.as_bytes()),
        ) else {
            return;
        };
        call_with_args(env, js_callback, &[id, source, name], "pickSave");
    }
}

/// JS-thread half of [`show_ime`] (password field and focus reason).
unsafe extern "C" fn call_show_ime(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `(bool, i32)` payload boxed by `call_closure`; this
    // callback owns it.
    let payload = unsafe { Box::from_raw(data.cast::<(bool, i32)>()) };
    let (password, reason) = *payload;
    let mut password_value: napi_value = core::ptr::null_mut();
    // SAFETY: NAPI call on the JS thread with a live boolean payload.
    let rc = unsafe { ffi::napi_get_boolean(env, password, &mut password_value) };
    // SAFETY: NAPI call on the JS thread with a live integer payload.
    let reason_value = unsafe { int_value(env, i64::from(reason)) };
    if rc == ffi::NAPI_OK
        && let Some(reason_value) = reason_value
    {
        // SAFETY: NAPI call on the JS thread with live handles.
        unsafe { call_with_args(env, js_callback, &[password_value, reason_value], "showIme") };
    }
}

/// JS-thread half of [`update_cursor`] (four doubles).
unsafe extern "C" fn call_cursor_update(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `CursorUpdate` payload boxed by `call_closure`;
    // this callback owns it.
    let update = unsafe { Box::from_raw(data.cast::<CursorUpdate>()) };
    let mut args: [napi_value; 4] = [core::ptr::null_mut(); 4];
    let values = [
        update.left as f64,
        update.top as f64,
        update.width as f64,
        update.height as f64,
    ];
    for (index, value) in values.into_iter().enumerate() {
        // SAFETY: NAPI call on the JS thread; `args` outlives the call.
        let rc = unsafe { ffi::napi_create_double(env, value, &mut args[index]) };
        if rc != ffi::NAPI_OK {
            return;
        }
    }
    // SAFETY: NAPI call on the JS thread with live handles.
    unsafe { call_with_args(env, js_callback, &args, "imeUpdateCursor") };
}

/// JS-thread half of [`notify`] (one JSON string).
unsafe extern "C" fn call_notify(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `CString` boxed by `call_closure`.
    let request = unsafe { Box::from_raw(data.cast::<CString>()) };
    // SAFETY: NAPI call on the JS thread; the string lives for the call.
    if let Some(value) = unsafe { string_value(env, request.as_bytes()) } {
        unsafe { call_with_args(env, js_callback, &[value], "notify") };
    }
}

/// JS-thread half of [`withdraw`] (one JSON string).
unsafe extern "C" fn call_string_arg(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `CString` boxed by `call_closure`.
    let request = unsafe { Box::from_raw(data.cast::<CString>()) };
    // SAFETY: NAPI call on the JS thread; the string lives for the call.
    if let Some(value) = unsafe { string_value(env, request.as_bytes()) } {
        unsafe { call_with_args(env, js_callback, &[value], "notification") };
    }
}

/// JS-thread half of [`set_badge`] (one integer).
unsafe extern "C" fn call_int_arg(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `i64` payload boxed by `call_closure`.
    let number = unsafe { Box::from_raw(data.cast::<i64>()) };
    // SAFETY: NAPI call on the JS thread; the number lives for the call.
    if let Some(value) = unsafe { int_value(env, *number) } {
        unsafe { call_with_args(env, js_callback, &[value], "setBadge") };
    }
}

/// JS-thread half of [`checks_wanted`] (one boolean).
unsafe extern "C" fn call_checks_wanted(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `bool` payload boxed by `call_closure`.
    let wanted = unsafe { Box::from_raw(data.cast::<bool>()) };
    let mut value: napi_value = core::ptr::null_mut();
    // SAFETY: NAPI call on the JS thread with a live boolean payload.
    let rc = unsafe { ffi::napi_get_boolean(env, *wanted, &mut value) };
    if rc == ffi::NAPI_OK {
        // SAFETY: NAPI call on the JS thread with live handles.
        unsafe { call_with_args(env, js_callback, &[value], "checksWanted") };
    }
}

/// `notificationResponse(payload, openOnly)` from the ArkTS page: a click or
/// a button on a notification, queued until the window's mail store is ready.
pub(super) unsafe extern "C" fn notification_response_napi(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info` from the NAPI runtime; `argv` holds the payload
    // and whether the Want may only open.
    unsafe {
        let mut argc: usize = 2;
        let mut argv: [napi_value; 2] = [core::ptr::null_mut(); 2];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        // A missing or invalid second argument must not grant actions.
        let mut open_only = true;
        if argc >= 2 {
            let mut value = false;
            if ffi::napi_get_value_bool(env, argv[1], &mut value) == ffi::NAPI_OK {
                open_only = value;
            }
        }
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(payload) = read_string(env, argv[0])
        {
            notification_response(&payload, !open_only);
        }
        undefined(env)
    }
}

/// `oauthRedirect(uri)` from the ArkTS page: the browser sent the sign-in
/// back to the app's custom scheme.
pub(super) unsafe extern "C" fn oauth_redirect_napi(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info`; argv holds the redirect URI.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        if ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) == ffi::NAPI_OK
            && argc >= 1
            && let Some(uri) = read_string(env, argv[0])
        {
            match crate::oauth::deliver_redirect(&uri) {
                Ok(()) => slint_ohos_backend::ohos_info!("mail: accepted OAuth callback"),
                Err(error) => tracing::warn!(%error, "mail: rejected OAuth callback"),
            }
        }
        undefined(env)
    }
}

/// `appSetActive(active)` from the ArkTS page's window and ability
/// lifecycle: whether the app is in front of the user.
pub(super) unsafe extern "C" fn app_set_active(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live NAPI env/info; argv holds one boolean.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        if ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) == ffi::NAPI_OK
            && argc >= 1
        {
            let mut active = false;
            if ffi::napi_get_value_bool(env, argv[0], &mut active) == ffi::NAPI_OK {
                slint_ohos_backend::ohos_info!("mail: app active = {active}");
                flectar_mail::platform::set_app_active(active);
            }
        }
        undefined(env)
    }
}

/// JS-thread half of [`hide_ime`] (zero arguments).
unsafe extern "C" fn call_zero_arg(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `()` payload boxed by `call_closure`; this callback
    // owns it.
    let _payload = unsafe { Box::from_raw(data.cast::<()>()) };
    // SAFETY: NAPI call on the JS thread.
    unsafe { call_with_args(env, js_callback, &[], "notice") };
}

/// `sharedReceived(json)` from the ArkTS page: another app shared text and/or
/// files to start a new message. Files are already copied into the app cache;
/// the JSON is `{ subject, text, files: [{ path, name }] }`.
pub(super) unsafe extern "C" fn shared_received(
    env: napi_env,
    info: ffi::napi_callback_info,
) -> napi_value {
    // SAFETY: live `env`/`info`; `argv` holds one JSON string.
    unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [core::ptr::null_mut()];
        let rc = ffi::napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        if rc == ffi::NAPI_OK
            && argc >= 1
            && let Some(json) = read_string(env, argv[0])
            && !json.is_empty()
            && let Some(content) = shared_content(&json)
            && (content.text.is_some() || !content.files.is_empty())
        {
            let paths = content.files.iter().map(|(path, _)| path.clone()).collect();
            let files_map = SHARED_FILES.get_or_init(|| Mutex::new(HashMap::new()));
            let mut map = files_map.lock().unwrap_or_else(|e| e.into_inner());
            for (path, name) in content.files {
                if let Some(name) = name {
                    map.insert(path, name);
                }
            }
            flectar_mail::open_shared(flectar_mail::Shared {
                link: None,
                extras: flectar_mail::flectar_mail_core::mailto::Extras {
                    to: Vec::new(),
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: content.subject,
                    text: content.text,
                },
                files: paths,
            });
        }
        undefined(env)
    }
}

/// Names staged by `shared_received`, consumed by `OhosDocuments::copy_shared`.
static SHARED_FILES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

/// Parsed shared content: subject, text and (path, name) files.
struct SharedContent {
    subject: Option<String>,
    text: Option<String>,
    files: Vec<(String, Option<String>)>,
}

/// Parse the shared-content JSON into subject, text and (path, name) files.
fn shared_content(json: &str) -> Option<SharedContent> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let text = value
        .get("text")
        .and_then(|text| text.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let subject = value
        .get("subject")
        .and_then(|subject| subject.as_str())
        .map(str::trim)
        .filter(|subject| !subject.is_empty())
        .map(str::to_owned);
    let mut files = Vec::new();
    if let Some(array) = value.get("files").and_then(|files| files.as_array()) {
        for file in array {
            let Some(path) = file.get("path").and_then(|path| path.as_str()) else {
                continue;
            };
            let name = file
                .get("name")
                .and_then(|name| name.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            files.push((path.to_owned(), name));
        }
    }
    Some(SharedContent {
        subject,
        text,
        files,
    })
}

/// JS-thread half of [`withdraw_privacy_consent`].
unsafe extern "C" fn call_withdraw_privacy(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `()` payload boxed by `call_closure`; this callback
    // owns it.
    let _payload = unsafe { Box::from_raw(data.cast::<()>()) };
    // SAFETY: NAPI call on the JS thread.
    unsafe { call_with_args(env, js_callback, &[], "withdrawPrivacyConsent") };
}

/// JS-thread half of [`request_notification_permission`].
unsafe extern "C" fn call_notification_permission(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `()` payload boxed by `call_closure`; this callback
    // owns it.
    let _payload = unsafe { Box::from_raw(data.cast::<()>()) };
    // SAFETY: NAPI call on the JS thread.
    unsafe { call_with_args(env, js_callback, &[], "requestNotificationPermission") };
}

/// JS-thread half of [`open_notification_settings`].
unsafe extern "C" fn call_open_notification_settings(
    env: napi_env,
    js_callback: napi_value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `()` payload boxed by `call_closure`; this callback
    // owns it.
    let _payload = unsafe { Box::from_raw(data.cast::<()>()) };
    // SAFETY: NAPI call on the JS thread.
    unsafe { call_with_args(env, js_callback, &[], "openNotificationSettings") };
}

unsafe fn string_value(env: napi_env, bytes: &[u8]) -> Option<napi_value> {
    let mut value: napi_value = core::ptr::null_mut();
    // SAFETY: NAPI call with a byte slice that stays alive for the call.
    let rc = unsafe {
        ffi::napi_create_string_utf8(env, bytes.as_ptr().cast(), bytes.len(), &mut value)
    };
    (rc == ffi::NAPI_OK).then_some(value)
}

unsafe fn int_value(env: napi_env, number: i64) -> Option<napi_value> {
    let mut value: napi_value = core::ptr::null_mut();
    // SAFETY: plain NAPI call.
    let rc = unsafe { ffi::napi_create_int64(env, number, &mut value) };
    (rc == ffi::NAPI_OK).then_some(value)
}

unsafe fn call_with_args(env: napi_env, js_callback: napi_value, args: &[napi_value], label: &str) {
    if js_callback.is_null() {
        return;
    }
    // SAFETY: NAPI calls on the JS thread; `args` outlives the call.
    unsafe {
        let mut recv: napi_value = core::ptr::null_mut();
        ffi::napi_get_undefined(env, &mut recv);
        let mut result: napi_value = core::ptr::null_mut();
        let rc = ffi::napi_call_function(
            env,
            recv,
            js_callback,
            args.len(),
            args.as_ptr(),
            &mut result,
        );
        if rc != ffi::NAPI_OK {
            slint_ohos_backend::ohos_error!("mail: {label} call failed (rc={rc})");
        }
    }
}

unsafe fn read_int64(env: napi_env, value: napi_value) -> Option<i64> {
    let mut number: i64 = 0;
    // SAFETY: plain NAPI call.
    let rc = unsafe { ffi::napi_get_value_int64(env, value, &mut number) };
    (rc == ffi::NAPI_OK).then_some(number)
}

pub(super) unsafe fn read_string(env: napi_env, value: napi_value) -> Option<String> {
    // SAFETY: NAPI two-step string read; the buffer matches the reported size.
    unsafe {
        let mut length: usize = 0;
        if ffi::napi_get_value_string_utf8(env, value, core::ptr::null_mut(), 0, &mut length)
            != ffi::NAPI_OK
        {
            return None;
        }
        let mut buffer = vec![0u8; length + 1];
        if ffi::napi_get_value_string_utf8(
            env,
            value,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut length,
        ) != ffi::NAPI_OK
        {
            return None;
        }
        buffer.truncate(length);
        String::from_utf8(buffer).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_ends_with_a_code_without_one_or_closed() {
        let said = |code: &str, why: &str| scanned(Ok((code.to_owned(), why.to_owned())));
        assert_eq!(said("code", ""), Ok(Some("code".to_owned())));
        assert_eq!(said("", NO_CODE), Err(ScanError::NoCode));
        assert_eq!(said("", ""), Ok(None));
        assert_eq!(
            scanned(Err("no camera".to_owned())),
            Err(ScanError::Unavailable("no camera".to_owned()))
        );
    }

    /// A picture the system couldn't decode arrives as none.
    #[cfg(not(feature = "scan-kit"))]
    #[test]
    fn a_picture_that_cannot_be_read_ends_the_scan_without_a_code() {
        let id = NEXT_REQUEST.fetch_add(1, Ordering::SeqCst);
        let (sender, mut receiver) = oneshot::channel();
        let request = Pending { sender, hold: None };
        pending().lock().unwrap().insert(id, request);
        finish_scan(id, None);
        assert_eq!(
            scanned(receiver.try_recv().unwrap()),
            Err(ScanError::NoCode)
        );
        assert!(!pending().lock().unwrap().contains_key(&id));
    }

    #[test]
    fn shared_content_reads_text_and_files_from_json() {
        let parsed = shared_content(
            r#"{"subject":" Report ","text":"hello","files":[{"path":"/cache/imports/a","name":"a.pdf"},{"path":"/cache/imports/b"}]}"#,
        )
        .unwrap();
        assert_eq!(parsed.subject.as_deref(), Some("Report"));
        assert_eq!(parsed.text.as_deref(), Some("hello"));
        assert_eq!(
            parsed.files,
            vec![
                ("/cache/imports/a".to_owned(), Some("a.pdf".to_owned())),
                ("/cache/imports/b".to_owned(), None),
            ]
        );
        assert!(shared_content("not json").is_none());
        assert!(
            shared_content(r#"{"subject":"","text":"  ","files":[]}"#)
                .is_some_and(|content| content.text.is_none() && content.files.is_empty())
        );
    }

    #[test]
    fn notification_ids_are_stable_and_in_range() {
        let message = flectar_mail::AlertId::Message {
            account_id: 1,
            message_id: 42,
        };
        assert_eq!(notification_id(message), Some(42));
        assert_eq!(
            notification_id(flectar_mail::AlertId::Summary { account_id: 2 }),
            Some(SUMMARY_IDS | 2)
        );
        let reminder = flectar_mail::AlertId::Reminder {
            account_id: 1,
            event_id: 2,
            occurrence: 3,
        };
        assert_eq!(notification_id(reminder), None);
    }

    #[test]
    fn groups_follow_the_conversation_or_account() {
        let open = flectar_mail::Route {
            account_id: 4,
            thread_id: Some(9),
            message_id: None,
            event: None,
        };
        assert_eq!(
            notification_group(
                flectar_mail::AlertId::Message {
                    account_id: 4,
                    message_id: 1
                },
                open
            )
            .as_deref(),
            Some("thread-9")
        );
        assert_eq!(
            notification_group(flectar_mail::AlertId::Summary { account_id: 4 }, open).as_deref(),
            Some("account-4")
        );
    }
}
