//! New-mail notifications on macOS and iOS, through the User Notifications
//! framework.
//!
//! On macOS only that framework: once a bundle id has used it, macOS refuses
//! the older NSUserNotificationCenter for that id, so the two never mix. It
//! needs the app bundle, known to Launch Services and signed as a whole; the
//! release build's ad-hoc bundle signature is enough (Telegram measured
//! authorization and delivery for such bundles on macOS 27). Outside a
//! bundle the framework aborts the process, so a build run from the command
//! line shows none. An iOS app always runs from its bundle, whose id a
//! sideloading store rewrites.
//!
//! The delegate is installed before the app finishes launching, as Apple
//! requires, so the click that launched the app reaches it. The system asks
//! the user to allow notifications the first time the app asks, which it does
//! when there is mail to show or when they are turned on.
//!
//! Reminders still to come are handed to the system ahead, and it shows
//! each at its time by itself: iOS starts no app at a set time, and on
//! macOS they show after the app quits. iOS keeps 64 such requests of an
//! app at most, and drops the ones added first without a word beyond that,
//! so the app hands it fewer (see `super::reminders`), the soonest last,
//! and macOS as many.

use super::{
    Act, Alert, AlertId, Availability, Badge, Controls, Failure, FixedWords, HostFuture,
    NotificationHost, Response, parse_payload, payload,
};
use block2::RcBlock;
#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
use objc2::{
    AnyThread, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSApplication, NSWorkspace};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSSet, NSString};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSBundle, NSURL};
use objc2_foundation::{
    NSCalendar, NSCalendarIdentifierGregorian, NSDateComponents, NSInteger, NSTimeZone,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNErrorCode, UNErrorDomain,
    UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSettings, UNNotificationSound,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use objc2_user_notifications::{UNCalendarNotificationTrigger, UNNotificationContent};
use std::collections::{HashMap, HashSet};
use std::{
    cell::OnceCell,
    future::Future,
    ptr::NonNull,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::sync::oneshot;

/// Whether the system refused this copy of the app outright, as macOS does
/// for one outside a proper bundle. It then answers the permission request
/// with an error, while its settings still say nobody was asked.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Permission requests waiting for their answer. Apple doesn't say what a
/// request answers while an earlier one's prompt is still up, so only a
/// request sent while none was waiting can show a refusal.
static ASKING: AtomicUsize = AtomicUsize::new(0);

/// Note an answer saying that macOS refuses the app's notifications, and
/// show it in Settings right away rather than at the window's next focus.
fn note_refusal(error: Option<&NSError>) {
    let refused = error.is_some_and(|error| {
        error.code() == UNErrorCode::NotificationsNotAllowed.0
            // SAFETY: the framework's own constant, set when it loads.
            && unsafe { UNErrorDomain }.is_some_and(|domain| error.domain().isEqualToString(domain))
    });
    if refused && !REFUSED.swap(true, Ordering::Relaxed) {
        let _ = slint::invoke_from_event_loop(super::ui::refresh_availability);
    }
}

/// The bundle the framework knows the app by (platform/macos/Info.plist.in).
#[cfg(target_os = "macos")]
const BUNDLE_ID: &str = "com.flectar.mail";
/// Where a notification keeps what a click on it opens.
const ROUTE_KEY: &str = "route";
/// The button sets of mail notifications, which the system knows by name:
/// what the message's folders allow, archiving where the account can and
/// deleting otherwise.
const MAIL_CATEGORIES: [(&str, &[Act]); 5] = [
    ("mail-archive", &[Act::MarkRead, Act::Archive]),
    ("mail-delete", &[Act::MarkRead, Act::Delete]),
    ("mail-read", &[Act::MarkRead]),
    ("mail-archive-only", &[Act::Archive]),
    ("mail-delete-only", &[Act::Delete]),
];
/// The button sets of reminders: Join leads where the event has a meeting
/// link.
const REMINDER_CATEGORY: &str = "reminder";
const REMINDER_JOIN_CATEGORY: &str = "reminder-join";
/// What follows a reminder's key in the identifier of one handed to the
/// system ahead, before the time it shows at: an occurrence may wait with
/// several of its alarms.
const AT_MARK: char = '@';

thread_local! {
    /// The center keeps only a weak reference to its delegate.
    static DELEGATE: OnceCell<Retained<Delegate>> = const { OnceCell::new() };
}

pub(crate) fn host() -> Option<Arc<dyn NotificationHost>> {
    #[cfg(target_os = "macos")]
    if !in_app_bundle() {
        return None;
    }
    let delegate = DELEGATE.with(|delegate| delegate.get_or_init(Delegate::new).clone());
    UNUserNotificationCenter::currentNotificationCenter()
        .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    Some(Arc::new(Host))
}

/// macOS launches the app for a click like any other launch, and hands the
/// click to the delegate once it has finished launching.
#[cfg(target_os = "macos")]
pub(crate) fn launched_for_click() -> bool {
    false
}

/// Whether this process runs from the Flectar Mail app bundle.
#[cfg(target_os = "macos")]
fn in_app_bundle() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle
        .bundleIdentifier()
        .is_some_and(|identifier| identifier.to_string() == BUNDLE_ID)
        && bundle.bundlePath().to_string().ends_with(".app")
}

struct Host;

/// Call `start` now with a completion that sends its answer, and wait for
/// that. The framework's objects stay in `start`: they may not cross threads,
/// and the future does.
fn answer<T: Send + 'static>(
    gone: T,
    start: impl FnOnce(Box<dyn Fn(T) + Send + Sync>),
) -> impl Future<Output = T> + Send {
    let (sender, receiver) = oneshot::channel();
    let sender = Mutex::new(Some(sender));
    start(Box::new(move |value| {
        if let Some(sender) = sender.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = sender.send(value);
        }
    }));
    async move { receiver.await.unwrap_or(gone) }
}

impl NotificationHost for Host {
    fn show(&self, alerts: Vec<Alert>) -> HostFuture<Vec<Result<(), Failure>>> {
        Box::pin(async move {
            let mut shown = Vec::with_capacity(alerts.len());
            for alert in &alerts {
                shown.push(show(alert).await);
            }
            shown
        })
    }

    fn withdraw(&self, ids: Vec<AlertId>) -> HostFuture<()> {
        let keys = ids.iter().map(|id| id.key()).collect::<Vec<_>>();
        let identifiers = keys
            .iter()
            .map(|key| NSString::from_str(key))
            .collect::<Vec<_>>();
        UNUserNotificationCenter::currentNotificationCenter()
            .removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(
                &identifiers,
            ));
        // A reminder the system showed by itself goes by its key and time.
        if ids.iter().any(|id| matches!(id, AlertId::Reminder { .. })) {
            return Box::pin(withdraw_handed(keys));
        }
        Box::pin(std::future::ready(()))
    }

    fn schedules_reminders(&self) -> bool {
        true
    }

    fn schedule_reminders(
        &self,
        reminders: Vec<(Alert, i64)>,
    ) -> HostFuture<Option<Vec<(AlertId, i64)>>> {
        let pending = pending_handed();
        Box::pin(async move {
            let pending = pending.await?;
            let (mut held, added) = hand(&reminders, &pending);
            for (id, at, added) in added {
                match added.await {
                    None => held.push((id, at)),
                    Some(error) => {
                        tracing::info!(%error, "notifications: the system did not take a reminder");
                    }
                }
            }
            Some(held)
        })
    }

    fn availability(&self) -> HostFuture<Availability> {
        Box::pin(answer(Availability::Unavailable, |done| {
            let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                // SAFETY: the framework passes a valid settings object for
                // the block's call.
                let status = unsafe { settings.as_ref() }.authorizationStatus();
                done(match availability(status) {
                    // Nobody can be asked about an app macOS refuses.
                    Availability::NotAsked if REFUSED.load(Ordering::Relaxed) => {
                        Availability::Refused
                    }
                    availability => availability,
                });
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .getNotificationSettingsWithCompletionHandler(&block);
        }))
    }

    fn request_permission(&self) -> HostFuture<Availability> {
        let alone = ASKING.fetch_add(1, Ordering::Relaxed) == 0;
        let asked = answer(false, move |done| {
            let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
                ASKING.fetch_sub(1, Ordering::Relaxed);
                if alone {
                    // SAFETY: a non-null error is a valid NSError for the call.
                    note_refusal(unsafe { error.as_ref() });
                }
                done(granted.as_bool());
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .requestAuthorizationWithOptions_completionHandler(
                    // The system shows the app icon's count only for an app
                    // allowed badges; without asking for them, no switch
                    // appears in its settings.
                    UNAuthorizationOptions::Alert
                        | UNAuthorizationOptions::Sound
                        | UNAuthorizationOptions::Badge,
                    &block,
                );
        });
        Box::pin(async move {
            // The answer to the request tells only whether alerts are on; the
            // settings say the rest.
            asked.await;
            Host.availability().await
        })
    }

    fn controls(&self) -> Controls {
        Controls {
            settings: true,
            sound: true,
            badge: true,
        }
    }

    /// The Dock tile's badge, with the count's digits grouped as the UI
    /// groups them. AppKit wants its own thread: the window's while the app
    /// runs, and this one as it quits, once that loop has ended.
    #[cfg(target_os = "macos")]
    fn set_badge(&self, badge: Option<Badge>) -> HostFuture<()> {
        let apply = move || {
            let Some(main_thread) = MainThreadMarker::new() else {
                return;
            };
            let label = badge.map(|badge| {
                NSString::from_str(&crate::number_format::count(u64::from(badge.count)))
            });
            NSApplication::sharedApplication(main_thread)
                .dockTile()
                .setBadgeLabel(label.as_deref());
        };
        if MainThreadMarker::new().is_some() {
            apply();
        } else {
            let _ = slint::invoke_from_event_loop(apply);
        }
        Box::pin(std::future::ready(()))
    }

    /// The count on the home screen icon, which the system formats.
    #[cfg(not(target_os = "macos"))]
    fn set_badge(&self, badge: Option<Badge>) -> HostFuture<()> {
        let count = badge.map_or(0, |badge| badge.count);
        Box::pin(answer((), move |done| {
            let block = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: a non-null error is a valid NSError for the call.
                if let Some(error) = unsafe { error.as_ref() } {
                    tracing::debug!(
                        error = %error.localizedDescription(),
                        "notifications: could not show the count on the app icon"
                    );
                }
                done(());
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .setBadgeCount_withCompletionHandler(
                    objc2_foundation::NSInteger::try_from(count)
                        .unwrap_or(objc2_foundation::NSInteger::MAX),
                    Some(&block),
                );
        }))
    }

    /// The app's page of Notifications in System Settings. macOS has no
    /// documented link; this is the one Chromium opens, tested by its authors
    /// on macOS 13 to 26.
    #[cfg(target_os = "macos")]
    fn open_settings(&self) {
        let link = NSString::from_str(&format!(
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={BUNDLE_ID}"
        ));
        if let Some(url) = NSURL::URLWithString(&link) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    /// The app's notification settings, where iOS keeps them.
    #[cfg(not(target_os = "macos"))]
    fn open_settings(&self) {
        crate::platform::open_notification_settings();
    }

    fn set_words(&self, words: &FixedWords) {
        let action = |act: Act, title: &str, options: UNNotificationActionOptions| {
            UNNotificationAction::actionWithIdentifier_title_options(
                &NSString::from_str(act.key()),
                &NSString::from_str(title),
                options,
            )
        };
        let category = |identifier: &str, actions: &[Retained<UNNotificationAction>]| {
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &NSString::from_str(identifier),
                &NSArray::from_retained_slice(actions),
                &NSArray::new(),
                UNNotificationCategoryOptions::empty(),
            )
        };
        // A phone's lock screen shows the buttons too: moving mail away
        // waits for whoever holds it to unlock it.
        #[cfg(target_os = "macos")]
        let moves = UNNotificationActionOptions::empty();
        #[cfg(not(target_os = "macos"))]
        let moves = UNNotificationActionOptions::AuthenticationRequired;
        // An app in the background can't open a link on iOS, so joining
        // brings it to the front.
        #[cfg(target_os = "macos")]
        let joins = UNNotificationActionOptions::empty();
        #[cfg(not(target_os = "macos"))]
        let joins = UNNotificationActionOptions::Foreground;
        let mail = MAIL_CATEGORIES.iter().map(|(identifier, acts)| {
            let actions = acts
                .iter()
                .map(|act| match act {
                    Act::Archive => action(*act, &words.archive, moves),
                    Act::Delete => action(
                        *act,
                        &words.delete,
                        UNNotificationActionOptions::Destructive | moves,
                    ),
                    _ => action(*act, &words.mark_read, UNNotificationActionOptions::empty()),
                })
                .collect::<Vec<_>>();
            category(identifier, &actions)
        });
        let reminder = |identifier: &str, join: bool| {
            let none = UNNotificationActionOptions::empty();
            let mut actions = Vec::with_capacity(3);
            if join {
                actions.push(action(Act::Join, &words.join, joins));
            }
            actions.push(action(Act::Snooze, &words.snooze, none));
            actions.push(action(Act::Dismiss, &words.dismiss, none));
            category(identifier, &actions)
        };
        let categories = mail
            .chain([
                reminder(REMINDER_CATEGORY, false),
                reminder(REMINDER_JOIN_CATEGORY, true),
            ])
            .collect::<Vec<_>>();
        let categories = NSSet::from_retained_slice(&categories);
        // Replaces what was registered: the categories of notifications from
        // an earlier run keep their buttons, in the new language.
        UNUserNotificationCenter::currentNotificationCenter()
            .setNotificationCategories(&categories);
    }
}

fn availability(status: UNAuthorizationStatus) -> Availability {
    match status {
        UNAuthorizationStatus::Authorized
        | UNAuthorizationStatus::Provisional
        | UNAuthorizationStatus::Ephemeral => Availability::Allowed,
        UNAuthorizationStatus::NotDetermined => Availability::NotAsked,
        UNAuthorizationStatus::Denied => Availability::Denied,
        _ => Availability::Unavailable,
    }
}

fn show(alert: &Alert) -> impl Future<Output = Result<(), Failure>> + Send {
    let added = answer(
        Some("the notification center did not answer".to_owned()),
        |done| {
            let block = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: a non-null error is a valid NSError for the call.
                done(
                    unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string()),
                );
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .addNotificationRequest_withCompletionHandler(&request(alert), Some(&block));
        },
    );
    async move {
        match added.await {
            None => Ok(()),
            // Denied, or a prompt still waiting for its answer: settled as
            // not allowed, so mail doesn't pile up behind it.
            Some(error) => Err(Failure::Unavailable(error)),
        }
    }
}

/// A notification request for `alert`, under its stable identifier so it can
/// be replaced and taken back.
fn request(alert: &Alert) -> Retained<UNNotificationRequest> {
    UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&alert.id.key()),
        &content(alert),
        None,
    )
}

/// What the notification of `alert` shows and plays, and where a click on it
/// leads.
fn content(alert: &Alert) -> Retained<UNMutableNotificationContent> {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&alert.title));
    match alert
        .preview
        .as_deref()
        .filter(|preview| !preview.is_empty())
    {
        Some(preview) => {
            content.setSubtitle(&NSString::from_str(&alert.body));
            content.setBody(&NSString::from_str(preview));
        }
        None => content.setBody(&NSString::from_str(&summary_body(alert))),
    }
    // macOS groups a mail app's notifications by account, and reminders
    // apart from mail.
    let (thread, category) = match alert.id {
        AlertId::Reminder { .. } => (
            "reminders".to_owned(),
            Some(if alert.actions.iter().any(|(act, _)| *act == Act::Join) {
                REMINDER_JOIN_CATEGORY
            } else {
                REMINDER_CATEGORY
            }),
        ),
        AlertId::Message { account_id, .. } | AlertId::Summary { account_id } => (
            format!("account-{account_id}"),
            MAIL_CATEGORIES
                .iter()
                .find(|(_, acts)| alert.actions.iter().map(|(act, _)| act).eq(acts.iter()))
                .map(|(identifier, _)| *identifier),
        ),
    };
    content.setThreadIdentifier(&NSString::from_str(&thread));
    if let Some(category) = category {
        content.setCategoryIdentifier(&NSString::from_str(category));
    }
    if alert.sound {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
    }
    let route = NSDictionary::from_retained_objects(
        &[&*NSString::from_str(ROUTE_KEY)],
        &[NSString::from_str(&payload(alert.open, Act::Open))],
    );
    // SAFETY: the dictionary holds only strings, which the framework stores
    // as property-list values.
    unsafe {
        content.setUserInfo(&Retained::cast_unchecked::<NSDictionary>(route));
    }
    content
}

/// The identifier of a reminder handed to the system to show at `at`.
fn handed_identifier(id: AlertId, at: i64) -> String {
    format!("{}{AT_MARK}{at}", id.key())
}

/// Whether `identifier` is a reminder's handed to the system ahead.
fn is_handed(identifier: &str) -> bool {
    identifier.starts_with("reminder-") && identifier.contains(AT_MARK)
}

/// Whether `identifier` is of a reminder handed ahead under one of `keys`.
fn handed_under(identifier: &str, keys: &[String]) -> bool {
    keys.iter().any(|key| {
        identifier
            .strip_prefix(key.as_str())
            .is_some_and(|rest| rest.starts_with(AT_MARK))
    })
}

/// What a notification shows, plays and leads to: a request handed before
/// that looks the same stays as it is.
#[derive(Debug, PartialEq, Eq)]
struct Look {
    title: String,
    subtitle: String,
    body: String,
    category: String,
    thread: String,
    sound: bool,
    route: Option<String>,
}

impl Look {
    fn of(content: &UNNotificationContent) -> Self {
        let route = content
            .userInfo()
            .objectForKey(&NSString::from_str(ROUTE_KEY))
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|route| route.to_string());
        // A text nobody set is nil here, although the framework's headers
        // rule that out, and the bindings' own getters panic on it.
        let text = |text: Option<Retained<NSString>>| {
            text.map(|text| text.to_string()).unwrap_or_default()
        };
        // SAFETY: each getter takes no argument and returns a string or nil.
        let (title, subtitle, body) = unsafe {
            (
                text(msg_send![content, title]),
                text(msg_send![content, subtitle]),
                text(msg_send![content, body]),
            )
        };
        Self {
            title,
            subtitle,
            body,
            category: content.categoryIdentifier().to_string(),
            thread: content.threadIdentifier().to_string(),
            sound: content.sound().is_some(),
            route,
        }
    }
}

/// The reminders the system holds to show ahead, by identifier.
fn pending_handed() -> impl Future<Output = Option<HashMap<String, Look>>> + Send {
    answer(None, |done| {
        let block = RcBlock::new(move |requests: NonNull<NSArray<UNNotificationRequest>>| {
            // SAFETY: the framework passes a valid array for the block's call.
            let requests = unsafe { requests.as_ref() };
            let mut handed = HashMap::new();
            for request in requests.to_vec() {
                let identifier = request.identifier().to_string();
                if is_handed(&identifier) {
                    handed.insert(identifier, Look::of(&request.content()));
                }
            }
            done(Some(handed));
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getPendingNotificationRequestsWithCompletionHandler(&block);
    })
}

/// A reminder being handed to the system, and its answer: `None` once it
/// took it, else why not.
type Adding = (
    AlertId,
    i64,
    std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send>>,
);

/// Hand the system `reminders` in place of the `pending` ones: the ones not
/// among them are taken back, the ones that look the same stay, and the
/// rest are added, the soonest last. The ones it holds already, and the ones
/// being added.
fn hand(
    reminders: &[(Alert, i64)],
    pending: &HashMap<String, Look>,
) -> (Vec<(AlertId, i64)>, Vec<Adding>) {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let wanted: HashSet<String> = reminders
        .iter()
        .map(|(alert, at)| handed_identifier(alert.id, *at))
        .collect();
    let gone = pending
        .keys()
        .filter(|identifier| !wanted.contains(*identifier))
        .map(|identifier| NSString::from_str(identifier))
        .collect::<Vec<_>>();
    if !gone.is_empty() {
        center
            .removePendingNotificationRequestsWithIdentifiers(&NSArray::from_retained_slice(&gone));
    }
    let mut held = Vec::new();
    let mut added: Vec<Adding> = Vec::new();
    for (alert, at) in reminders.iter().rev() {
        let identifier = handed_identifier(alert.id, *at);
        let content = content(alert);
        if pending.get(&identifier) == Some(&Look::of(&content)) {
            held.push((alert.id, *at));
            continue;
        }
        let Some(trigger) = trigger_at(*at) else {
            continue;
        };
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&identifier),
            &content,
            Some(&**trigger),
        );
        let answered = answer(
            Some("the notification center did not answer".to_owned()),
            move |done| {
                let block = RcBlock::new(move |error: *mut NSError| {
                    // SAFETY: a non-null error is a valid NSError for the call.
                    done(
                        unsafe { error.as_ref() }
                            .map(|error| error.localizedDescription().to_string()),
                    );
                });
                UNUserNotificationCenter::currentNotificationCenter()
                    .addNotificationRequest_withCompletionHandler(&request, Some(&block));
            },
        );
        added.push((alert.id, *at, Box::pin(answered)));
    }
    (held, added)
}

/// A trigger at `at`, in milliseconds: that moment on the Gregorian
/// calendar in UTC, which neither a change of time zone nor the calendar the
/// user picked moves.
fn trigger_at(at: i64) -> Option<Retained<UNCalendarNotificationTrigger>> {
    use chrono::{Datelike, Timelike};
    let moment = chrono::DateTime::from_timestamp_millis(at)?;
    let field = |value: u32| NSInteger::try_from(value).ok();
    // SAFETY: the framework's own constant, set when it loads.
    let calendar = NSCalendar::calendarWithIdentifier(unsafe { NSCalendarIdentifierGregorian })?;
    let utc = NSTimeZone::timeZoneForSecondsFromGMT(0);
    calendar.setTimeZone(&utc);
    let components = NSDateComponents::new();
    components.setCalendar(Some(&calendar));
    components.setTimeZone(Some(&utc));
    components.setYear(NSInteger::try_from(moment.year()).ok()?);
    components.setMonth(field(moment.month())?);
    components.setDay(field(moment.day())?);
    components.setHour(field(moment.hour())?);
    components.setMinute(field(moment.minute())?);
    components.setSecond(field(moment.second())?);
    Some(
        UNCalendarNotificationTrigger::triggerWithDateMatchingComponents_repeats(
            &components,
            false,
        ),
    )
}

/// Take back the reminders under `keys` that the system showed by itself.
fn withdraw_handed(keys: Vec<String>) -> impl Future<Output = ()> + Send {
    answer((), move |done| {
        let block = RcBlock::new(move |notifications: NonNull<NSArray<UNNotification>>| {
            // SAFETY: the framework passes a valid array for the block's call.
            let notifications = unsafe { notifications.as_ref() };
            let handed = notifications
                .to_vec()
                .into_iter()
                .map(|notification| notification.request().identifier())
                .filter(|identifier| handed_under(&identifier.to_string(), &keys))
                .collect::<Vec<_>>();
            if !handed.is_empty() {
                UNUserNotificationCenter::currentNotificationCenter()
                    .removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(
                        &handed,
                    ));
            }
            done(());
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getDeliveredNotificationsWithCompletionHandler(&block);
    })
}

/// A summary names the account it sums up when there are several.
fn summary_body(alert: &Alert) -> String {
    match (alert.id, &alert.account) {
        (AlertId::Summary { .. }, Some(account)) => format!("{}\n{account}", alert.body),
        _ => alert.body.clone(),
    }
}

/// What a click on a notification, or one of its buttons, asks for.
fn response(response: &UNNotificationResponse) -> Option<Response> {
    let action = response.actionIdentifier();
    // SAFETY: the framework exports the identifier as a constant string.
    let act = if &*action == unsafe { UNNotificationDefaultActionIdentifier } {
        Act::Open
    } else {
        Act::parse(&action.to_string())?
    };
    let info = response.notification().request().content().userInfo();
    let value = info.objectForKey(&NSString::from_str(ROUTE_KEY))?;
    let route = value.downcast::<NSString>().ok()?.to_string();
    let (route, _) = parse_payload(&route)?;
    Some(Response {
        route,
        act,
        activation_token: None,
    })
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class keeps
    // no state.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "FlectarMailNotificationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        /// A notification while the app is frontmost: the dispatcher already
        /// left out mail the window shows, so show the rest as usual.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion_handler.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        /// A click or a button. Where the system suspends the app once told
        /// the response was handled, it is told only once a button's action
        /// is done.
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let Some(response) = self::response(response) else {
                completion_handler.call(());
                return;
            };
            #[cfg(background_checks)]
            {
                let completion = Completion(completion_handler.copy());
                super::respond_then(response, move || completion.call());
            }
            #[cfg(not(background_checks))]
            {
                // Record the click before dispatching to the UI thread, which
                // may already be handling the corresponding reopen.
                if response.mail_to_open().is_some() {
                    crate::notification_claim::record(std::time::Instant::now());
                }
                super::respond(response);
                completion_handler.call(());
            }
        }
    }
);

/// The system's completion handler for a response, called once the app has
/// handled it.
#[cfg(background_checks)]
struct Completion(RcBlock<dyn Fn()>);

// SAFETY: the block is the framework's completion handler, which it lets the
// app call from any thread; copying and releasing a block is thread-safe.
#[cfg(background_checks)]
unsafe impl Send for Completion {}

#[cfg(background_checks)]
impl Completion {
    fn call(self) {
        self.0.call(());
    }
}

impl Delegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_reads_texts_nobody_set_as_empty() {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str("Lunch"));
        content.setBody(&NSString::from_str("12:00"));
        let look = Look::of(&content);
        assert_eq!(look.title, "Lunch");
        assert_eq!(look.subtitle, "");
        assert_eq!(look.body, "12:00");

        let empty = Look::of(&UNMutableNotificationContent::new());
        assert_eq!((empty.title.as_str(), empty.body.as_str()), ("", ""));
    }
}
