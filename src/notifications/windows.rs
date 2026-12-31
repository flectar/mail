//! New-mail notifications on Windows: toasts, kept in the notification
//! center.
//!
//! A toast belongs to an app id (AUMID) the system knows, with a COM class
//! Windows starts the app through when the toast or one of its buttons is
//! clicked, also after the app has quit. The Store package declares both in
//! its manifest. The installer puts them on the installed copy's Start menu
//! shortcut and registers the class, the way Microsoft documents it for
//! desktop apps. Installed and portable copies also register their app id and
//! class for the current user at every start, as Windows App SDK registers
//! unpackaged apps: Windows 11 26H2 accepted the installed copy's toasts but
//! showed none until its AppUserModelId key existed. Each kind of copy has a
//! class of its own: a packaged class would take over an unpackaged one's
//! clicks.
//!
//! COM calls the class on a thread of the multithreaded apartment, which this
//! module owns; winit keeps the window's thread in the single-threaded one.
//! The toasts are shown from that thread too.
//!
//! Reminders still to come are scheduled with Windows, which shows each at
//! its time, also after the app has quit. It drops one when the computer
//! stays off more than five minutes past its time, so once one comes due
//! the app checks that Windows showed it, and shows it itself when Windows
//! didn't.

use super::{
    Act, Alert, AlertId, Availability, Badge, Controls, Failure, HostFuture, NotificationHost,
    Response, parse_payload, payload, respond,
};
use crate::platform::windows_install::{command_executable, package_family_name, same_file};
use flectar_mail_core::models::now_ms;
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    ffi::c_void,
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::sync::oneshot;
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::{DateTime, IReference, PropertyValue},
    UI::Notifications::{
        BadgeNotification, BadgeUpdateManager, NotificationSetting, ScheduledToastNotification,
        ToastNotification, ToastNotificationHistory, ToastNotificationManager, ToastNotifier,
    },
    Win32::{
        Foundation::{CLASS_E_NOAGGREGATION, E_POINTER},
        System::Com::{
            CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
            IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
        },
        UI::{
            Notifications::{
                INotificationActivationCallback, INotificationActivationCallback_Impl,
                NOTIFICATION_USER_INPUT_DATA,
            },
            Shell::SetCurrentProcessExplicitAppUserModelID,
        },
    },
    core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement},
};

/// The installed copy's app id, on its process, its Start menu shortcut and
/// its toasts (platform/windows/installer.iss).
const INSTALLED_AUMID: &str = "Flectar.FlectarMail";
/// A portable copy's app id, apart from the installed copy's.
const PORTABLE_AUMID: &str = "Flectar.FlectarMail.Test";
/// The `Application Id` in platform/windows/msix/AppxManifest.xml.in.
const PACKAGE_APPLICATION_ID: &str = "FlectarMail";
/// The activator class the installer registers.
const INSTALLED_ACTIVATOR: GUID = GUID::from_u128(0xED445996_CA23_4190_9817_4AABA2693036);
/// The activator class a portable copy registers for itself.
const PORTABLE_ACTIVATOR: GUID = GUID::from_u128(0x9C3D5A17_6E42_4B8F_A1D6_52E07B94C3F1);
/// The activator class the Store package declares.
const PACKAGED_ACTIVATOR: GUID = GUID::from_u128(0x6D5AB7B0_F5FC_4A63_B767_DB4CE788E699);
/// What COM starts the app with for a click while it isn't running, before
/// its own `-Embedding`.
const ACTIVATION_ARGUMENT: &str = "--toast-activated";
/// The new-mail sound of the user's sound scheme.
const MAIL_SOUND: &str = "ms-winsoundevent:Notification.Mail";
/// The reminder sound of the user's sound scheme.
const REMINDER_SOUND: &str = "ms-winsoundevent:Notification.Reminder";
/// What reading the notification setting of an app without package identity
/// fails with until the app has shown a notification: ERROR_NOT_FOUND.
const SETTING_NOT_KEPT_YET: HRESULT = HRESULT(0x8007_0490_u32 as i32);
/// The tag and group of the toast that introduces a copy to Windows, apart
/// from those of mail.
const INTRODUCTION_TAG: &str = "introduction";
const INTRODUCTION_GROUP: &str = "app";
/// How long the app gives Windows to show a reminder it scheduled: it looks
/// for the toast no sooner after the reminder's time, and once more this
/// much later for one it didn't find, which Windows may be showing at that
/// moment.
const SHOWING_PAUSE: Duration = Duration::from_secs(2);
/// How soon after a reminder's time the app takes one gone from Windows'
/// schedule as shown, though the notification center doesn't hold it, as
/// when the user closed it at once or has Windows keep none there: Windows
/// drops one only when the computer stays off more than five minutes past
/// its time.
const SHOWN_WITHIN: i64 = 60_000;

/// How this copy of Flectar Mail is installed, which decides its app id and
/// activator.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Install {
    /// The Microsoft Store package; its manifest registers both.
    Packaged { aumid: String },
    /// Installed by the setup program, which also puts both on the Start menu
    /// shortcut.
    Installed,
    /// Run from the portable ZIP, so without a Start menu shortcut.
    Portable,
}

impl Install {
    fn of_this_process() -> Self {
        if let Some(family) = package_family_name() {
            return Self::Packaged {
                aumid: format!("{family}!{PACKAGE_APPLICATION_ID}"),
            };
        }
        let installed = std::env::current_exe().ok().is_some_and(|executable| {
            registered_server(INSTALLED_ACTIVATOR)
                .is_some_and(|registered| same_file(&registered, &executable))
        });
        if installed {
            Self::Installed
        } else {
            Self::Portable
        }
    }

    fn aumid(&self) -> &str {
        match self {
            Self::Packaged { aumid } => aumid,
            Self::Installed => INSTALLED_AUMID,
            Self::Portable => PORTABLE_AUMID,
        }
    }

    fn activator(&self) -> GUID {
        match self {
            Self::Packaged { .. } => PACKAGED_ACTIVATOR,
            Self::Installed => INSTALLED_ACTIVATOR,
            Self::Portable => PORTABLE_ACTIVATOR,
        }
    }

    /// The app id and activator this copy registers for itself. The Store
    /// package's manifest registers both.
    fn registration(&self) -> Option<(&'static str, GUID)> {
        match self {
            Self::Packaged { .. } => None,
            Self::Installed => Some((INSTALLED_AUMID, INSTALLED_ACTIVATOR)),
            Self::Portable => Some((PORTABLE_AUMID, PORTABLE_ACTIVATOR)),
        }
    }
}

/// A copy of Flectar Mail without package identity, whose taskbar button,
/// shortcuts and toasts share its app id.
pub(crate) struct Unpackaged {
    pub(crate) app_id: &'static str,
    /// Run from the portable ZIP, so without a Start menu shortcut.
    pub(crate) portable: bool,
}

/// This copy, unless it runs from the Store package.
pub(crate) fn unpackaged() -> Option<Unpackaged> {
    match Install::of_this_process() {
        Install::Packaged { .. } => None,
        Install::Installed => Some(Unpackaged {
            app_id: INSTALLED_AUMID,
            portable: false,
        }),
        Install::Portable => Some(Unpackaged {
            app_id: PORTABLE_AUMID,
            portable: true,
        }),
    }
}

/// Whether COM started this process for a click on a toast. The click
/// itself arrives through the activator once it is registered; until then
/// the process starts like a sign-in launch, so a button needs no window.
pub(crate) fn launched_for_click() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|argument| argument == ACTIVATION_ARGUMENT)
}

/// Whether COM passed `argument` to start the app for a click: ours, or its
/// own `-Embedding`.
pub(crate) fn click_argument(argument: &std::ffi::OsStr) -> bool {
    argument == ACTIVATION_ARGUMENT
        || argument.eq_ignore_ascii_case("-Embedding")
        || argument.eq_ignore_ascii_case("/Embedding")
}

pub(crate) fn host() -> Option<Arc<dyn NotificationHost>> {
    let install = Install::of_this_process();
    if !matches!(install, Install::Packaged { .. }) {
        // Before any window: its taskbar button and the toasts share the
        // app id of the Start menu shortcut.
        // SAFETY: the argument is a NUL-terminated string that outlives the
        // call.
        if let Err(error) =
            unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(install.aumid())) }
        {
            tracing::warn!(%error, "notifications: could not set the app id");
        }
    }
    if let Some((aumid, activator)) = install.registration()
        && let Err(error) = register_unpackaged(aumid, activator)
    {
        tracing::warn!(%error, "notifications: could not register the app id");
    }
    let (jobs, inbox) = mpsc::channel::<Job>();
    let thread_install = install.clone();
    let started = std::thread::Builder::new()
        .name("flectar-notifications".into())
        .spawn(move || serve(&thread_install, &inbox));
    if let Err(error) = started {
        tracing::warn!(%error, "notifications: could not start the toast thread");
        return None;
    }
    Some(Arc::new(Host {
        jobs,
        packaged: matches!(install, Install::Packaged { .. }),
    }))
}

/// Work for the toast thread, with where its answer goes.
enum Job {
    Show(Vec<Alert>, oneshot::Sender<Vec<Result<(), Failure>>>),
    Withdraw(Vec<AlertId>, oneshot::Sender<()>),
    Availability(oneshot::Sender<Availability>),
    Badge(Option<u32>, oneshot::Sender<()>),
    Schedule(
        Vec<(Alert, i64)>,
        oneshot::Sender<Option<Vec<(AlertId, i64)>>>,
    ),
    Shown(Vec<(AlertId, i64)>, oneshot::Sender<Vec<bool>>),
}

struct Host {
    jobs: mpsc::Sender<Job>,
    /// Runs from the Store package, which has Windows' own badges.
    packaged: bool,
}

impl Host {
    fn ask<T: Send + 'static>(
        &self,
        job: impl FnOnce(oneshot::Sender<T>) -> Job,
        gone: T,
    ) -> HostFuture<T> {
        let (answer, answered) = oneshot::channel();
        let sent = self.jobs.send(job(answer)).is_ok();
        Box::pin(async move {
            if !sent {
                return gone;
            }
            answered.await.unwrap_or(gone)
        })
    }
}

impl NotificationHost for Host {
    fn show(&self, alerts: Vec<Alert>) -> HostFuture<Vec<Result<(), Failure>>> {
        let gone = vec![Err(Failure::Retry("the toast thread stopped".into())); alerts.len()];
        self.ask(|answer| Job::Show(alerts, answer), gone)
    }

    fn withdraw(&self, ids: Vec<AlertId>) -> HostFuture<()> {
        self.ask(|answer| Job::Withdraw(ids, answer), ())
    }

    fn availability(&self) -> HostFuture<Availability> {
        self.ask(Job::Availability, Availability::Unavailable)
    }

    fn controls(&self) -> Controls {
        Controls {
            settings: true,
            sound: true,
            badge: true,
        }
    }

    fn schedules_reminders(&self) -> bool {
        true
    }

    fn schedule_reminders(
        &self,
        reminders: Vec<(Alert, i64)>,
    ) -> HostFuture<Option<Vec<(AlertId, i64)>>> {
        self.ask(|answer| Job::Schedule(reminders, answer), None)
    }

    fn shown_by_system(&self, handed: Vec<(AlertId, i64)>) -> HostFuture<Vec<bool>> {
        let jobs = self.jobs.clone();
        Box::pin(async move {
            // Windows shows a toast about half a second after its time, and
            // the app looks right at it.
            let latest = handed.iter().map(|&(_, at)| at).max().unwrap_or(i64::MIN);
            let since = u64::try_from(now_ms().saturating_sub(latest)).unwrap_or(0);
            tokio::time::sleep(SHOWING_PAUSE.saturating_sub(Duration::from_millis(since))).await;
            let gone = vec![true; handed.len()];
            let (answer, answered) = oneshot::channel();
            if jobs.send(Job::Shown(handed, answer)).is_err() {
                return gone;
            }
            answered.await.unwrap_or(gone)
        })
    }

    /// The Store package has Windows' own badge, which stays while the app
    /// is closed and so is cleared as it quits. Other copies draw a count
    /// over the main window's taskbar button, on the window's thread; it goes
    /// with the window.
    fn set_badge(&self, badge: Option<Badge>) -> HostFuture<()> {
        if self.packaged {
            let count = badge.map(|badge| badge.count);
            return self.ask(|answer| Job::Badge(count, answer), ());
        }
        let badge = badge.map(|badge| (badge.count, badge.description));
        let _ =
            slint::invoke_from_event_loop(move || crate::window_chrome::set_taskbar_badge(badge));
        Box::pin(std::future::ready(()))
    }

    fn open_settings(&self) {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let page: Vec<u16> = "ms-settings:notifications\0".encode_utf16().collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        // SAFETY: both strings are NUL-terminated and outlive the call; the
        // other arguments may be null.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                page.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

/// The toast thread: joins the multithreaded apartment, takes clicks from
/// now on, and then shows and withdraws toasts as asked.
fn serve(install: &Install, jobs: &mpsc::Receiver<Job>) {
    // SAFETY: called once on this thread, before any other COM use on it.
    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if let Err(error) = joined.ok() {
        tracing::warn!(%error, "notifications: could not start COM");
        return;
    }
    let factory: IClassFactory = Factory.into();
    // SAFETY: the class id outlives the call, and COM keeps its own reference
    // to the factory for the life of the process.
    let registered = unsafe {
        CoRegisterClassObject(
            &install.activator(),
            &factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )
    };
    if let Err(error) = registered {
        tracing::warn!(%error, "notifications: could not take clicks on toasts");
    }
    let toasts = Toasts::new(install);
    while let Ok(job) = jobs.recv() {
        match job {
            Job::Show(alerts, answer) => {
                let _ = answer.send(toasts.show(&alerts));
            }
            Job::Withdraw(ids, answer) => {
                for id in ids {
                    toasts.withdraw(id);
                }
                let _ = answer.send(());
            }
            Job::Badge(count, answer) => {
                if let Err(error) = system_badge(count) {
                    tracing::debug!(%error, "notifications: could not set the app's badge");
                }
                let _ = answer.send(());
            }
            Job::Availability(answer) => {
                let _ = answer.send(toasts.availability());
            }
            Job::Schedule(reminders, answer) => {
                let _ = answer.send(toasts.schedule(&reminders));
            }
            Job::Shown(handed, answer) => {
                let _ = answer.send(toasts.shown(&handed));
            }
        }
    }
}

/// Toasts under this copy's app id.
struct Toasts {
    /// `None` for the Store package, which uses the calls without an id.
    aumid: Option<HSTRING>,
    /// Whether this run introduced the copy to Windows (see [`Toasts::setting`]).
    introduced: Cell<bool>,
}

impl Toasts {
    fn new(install: &Install) -> Self {
        Self {
            aumid: match install {
                Install::Packaged { .. } => None,
                install => Some(HSTRING::from(install.aumid())),
            },
            introduced: Cell::new(false),
        }
    }

    fn notifier(&self) -> windows::core::Result<ToastNotifier> {
        match &self.aumid {
            Some(aumid) => ToastNotificationManager::CreateToastNotifierWithId(aumid),
            None => ToastNotificationManager::CreateToastNotifier(),
        }
    }

    fn availability(&self) -> Availability {
        if elevated() {
            // Windows shows no toasts from a process run as administrator.
            return Availability::Unavailable;
        }
        match self.setting() {
            Ok(NotificationSetting::Enabled) => Availability::Allowed,
            Ok(
                NotificationSetting::DisabledForApplication | NotificationSetting::DisabledForUser,
            ) => Availability::Denied,
            Ok(_) | Err(_) => Availability::Unavailable,
        }
    }

    /// Whether Windows lets this copy show notifications.
    ///
    /// Windows keeps that setting for an app without package identity only
    /// once the app has shown a notification, and reading it fails with
    /// ERROR_NOT_FOUND until then, so an installed or portable copy that read
    /// it first would never show one. Like the Windows Community Toolkit, such
    /// a copy then introduces itself with a toast that neither pops up nor
    /// stays, once per run, and reads the setting again.
    fn setting(&self) -> windows::core::Result<NotificationSetting> {
        match self.notifier().and_then(|notifier| notifier.Setting()) {
            Err(error)
                if error.code() == SETTING_NOT_KEPT_YET
                    && self.aumid.is_some()
                    && !self.introduced.replace(true) =>
            {
                if let Err(error) = self.introduce() {
                    tracing::debug!(%error, "notifications: could not introduce the app to Windows");
                }
                self.notifier().and_then(|notifier| notifier.Setting())
            }
            setting => setting,
        }
    }

    /// Shows a toast that doesn't pop up, sound or outlive the next seconds,
    /// and takes it back at once.
    fn introduce(&self) -> windows::core::Result<()> {
        let notifier = self.notifier()?;
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(
            r#"<toast><visual><binding template="ToastGeneric"><text>Flectar Mail test</text></binding></visual><audio silent="true"/></toast>"#,
        ))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.SetTag(&HSTRING::from(INTRODUCTION_TAG))?;
        toast.SetGroup(&HSTRING::from(INTRODUCTION_GROUP))?;
        toast.SetSuppressPopup(true)?;
        // In case taking it back fails.
        let expires = date_time(chrono::Utc::now().timestamp_millis() + 15_000);
        let expires: IReference<DateTime> = PropertyValue::CreateDateTime(expires)?.cast()?;
        toast.SetExpirationTime(&expires)?;
        notifier.Show(&toast)?;
        self.remove(INTRODUCTION_TAG, INTRODUCTION_GROUP)
    }

    /// Show a batch's toasts, reading the setting once for all of them.
    fn show(&self, alerts: &[Alert]) -> Vec<Result<(), Failure>> {
        // Microsoft asks apps to read the setting rather than wait for a
        // failure: Show doesn't fail while notifications are off.
        let refused = match self.availability() {
            Availability::Allowed => None,
            Availability::Denied => Some("notifications are turned off in Windows settings"),
            Availability::NotAsked | Availability::Unavailable | Availability::Refused => {
                Some("Windows shows no notifications for this app")
            }
        };
        if let Some(reason) = refused {
            return vec![Err(Failure::Unavailable(reason.into())); alerts.len()];
        }
        let notifier = self.notifier();
        alerts
            .iter()
            .map(|alert| {
                let shown = (|| -> windows::core::Result<()> {
                    let notifier = notifier.as_ref().map_err(Clone::clone)?;
                    let document = XmlDocument::new()?;
                    document.LoadXml(&HSTRING::from(toast_xml(alert)))?;
                    let toast = ToastNotification::CreateToastNotification(&document)?;
                    let (tag, group) = tag_and_group(alert.id);
                    toast.SetTag(&HSTRING::from(tag))?;
                    toast.SetGroup(&HSTRING::from(group))?;
                    // The notification center drops it once it no longer
                    // applies, also while the app isn't running.
                    if let Some(expires_at) = alert
                        .expires_at
                        .filter(|&at| at > chrono::Utc::now().timestamp_millis())
                    {
                        let expires: IReference<DateTime> =
                            PropertyValue::CreateDateTime(date_time(expires_at))?.cast()?;
                        toast.SetExpirationTime(&expires)?;
                    }
                    notifier.Show(&toast)
                })();
                shown.map_err(|error| Failure::Retry(error.message()))
            })
            .collect()
    }

    fn withdraw(&self, id: AlertId) {
        let (tag, group) = tag_and_group(id);
        if let Err(error) = self.remove(&tag, &group) {
            tracing::debug!(%error, "notifications: could not withdraw a toast");
        }
    }

    /// Takes a toast back from the notification center.
    fn remove(&self, tag: &str, group: &str) -> windows::core::Result<()> {
        let (tag, group) = (HSTRING::from(tag), HSTRING::from(group));
        let history: ToastNotificationHistory = ToastNotificationManager::History()?;
        match &self.aumid {
            Some(aumid) => history.RemoveGroupedTagWithId(&tag, &group, aumid),
            None => history.RemoveGroupedTag(&tag, &group),
        }
    }

    /// Have Windows show `reminders`, each at its time, in place of the ones
    /// scheduled before: a reminder scheduled already for the same time
    /// that looks the same stays, the other scheduled ones come off, and the
    /// rest are added. Windows shows none while notifications are off for
    /// the app, so then none stays: the app keeps them and says why as they
    /// come due. The ones scheduled now, or `None` when the schedule
    /// couldn't be read.
    fn schedule(&self, reminders: &[(Alert, i64)]) -> Option<Vec<(AlertId, i64)>> {
        let notifier = self.notifier().ok()?;
        let scheduled = scheduled_reminders(&notifier).ok()?;
        let reminders = if self.availability() == Availability::Allowed {
            reminders
        } else {
            &[]
        };
        let wanted: Vec<(String, String)> = reminders
            .iter()
            .map(|(alert, _)| {
                let xml = toast_xml(alert);
                let look = look(&xml, alert.expires_at);
                (xml, look)
            })
            .collect();
        let mut kept = vec![false; reminders.len()];
        for toast in &scheduled {
            let same = (|| -> windows::core::Result<Option<usize>> {
                let tag = toast.Tag()?.to_string();
                let at = unix_ms(toast.DeliveryTime()?);
                let look = toast.Id()?.to_string();
                Ok((0..reminders.len()).find(|&index| {
                    !kept[index]
                        && reminders[index].1 == at
                        && wanted[index].1 == look
                        && tag_and_group(reminders[index].0.id).0 == tag
                }))
            })();
            match same {
                Ok(Some(index)) => kept[index] = true,
                Ok(None) | Err(_) => {
                    if let Err(error) = notifier.RemoveFromSchedule(toast) {
                        tracing::debug!(%error, "notifications: could not take a reminder off the schedule");
                    }
                }
            }
        }
        let mut held = Vec::with_capacity(reminders.len());
        for (((alert, at), (xml, look)), kept) in reminders.iter().zip(&wanted).zip(kept) {
            if kept {
                held.push((alert.id, *at));
                continue;
            }
            match schedule_one(&notifier, alert, *at, xml, look) {
                Ok(()) => held.push((alert.id, *at)),
                Err(error) => {
                    tracing::info!(%error, "notifications: Windows did not take a reminder");
                }
            }
        }
        Some(held)
    }

    /// Whether Windows showed each of these reminders handed to it, by id
    /// and the time it was to show at, in order: whether its toast is in the
    /// notification center, or left the schedule less than [`SHOWN_WITHIN`]
    /// after its time. One still on the schedule comes off it, for the app
    /// to show now, unless Windows was showing it meanwhile: taking back one
    /// it showed does nothing. One that left the schedule later and isn't in
    /// the center was dropped, as Windows drops one when the computer stays
    /// off past its time, or closed already.
    fn shown(&self, handed: &[(AlertId, i64)]) -> Vec<bool> {
        let notifier = self.notifier().ok();
        let scheduled = notifier
            .as_ref()
            .and_then(|notifier| scheduled_reminders(notifier).ok());
        let center = self.center();
        let now = now_ms();
        let shown_now = |&(id, at): &(AlertId, i64)| {
            if center.iter().any(|toast| toast.is(id, at)) {
                return true;
            }
            let (Some(notifier), Some(scheduled)) = (&notifier, &scheduled) else {
                return false;
            };
            match scheduled.iter().find(|toast| scheduled_for(toast, id, at)) {
                // Windows showed it, as it drops none this soon, and the
                // user closed it or has Windows keep none in the center.
                None => now - at < SHOWN_WITHIN,
                Some(toast) => {
                    if let Err(error) = notifier.RemoveFromSchedule(toast) {
                        tracing::debug!(%error, "notifications: could not take a reminder off the schedule");
                    }
                    false
                }
            }
        };
        let mut shown: Vec<bool> = handed.iter().map(shown_now).collect();
        if shown.iter().all(|&shown| shown) {
            return shown;
        }
        // Windows may be putting one in the center at this moment, even one
        // just taken back.
        std::thread::sleep(SHOWING_PAUSE);
        let center = self.center();
        for (shown, &(id, at)) in shown.iter_mut().zip(handed) {
            *shown = *shown || center.iter().any(|toast| toast.is(id, at));
        }
        shown
    }

    /// The reminders' toasts in the notification center.
    fn center(&self) -> Vec<CenterToast> {
        let read = || -> windows::core::Result<Vec<CenterToast>> {
            let history: ToastNotificationHistory = ToastNotificationManager::History()?;
            let toasts = match &self.aumid {
                Some(aumid) => history.GetHistoryWithId(aumid)?,
                None => history.GetHistory()?,
            };
            let mut center = Vec::new();
            for index in 0..toasts.Size()? {
                let toast = toasts.GetAt(index)?;
                if toast.Group()? != REMINDERS_GROUP {
                    continue;
                }
                let shown_at = toast
                    .Content()
                    .and_then(|content| content.DocumentElement())
                    .and_then(|root| root.GetAttribute(&HSTRING::from("displayTimestamp")))
                    .ok()
                    .and_then(|timestamp| read_timestamp(&timestamp.to_string()));
                center.push(CenterToast {
                    tag: toast.Tag()?.to_string(),
                    shown_at,
                });
            }
            Ok(center)
        };
        read().unwrap_or_else(|error| {
            tracing::debug!(%error, "notifications: could not read the notification center");
            Vec::new()
        })
    }
}

/// A reminder's toast in the notification center.
struct CenterToast {
    tag: String,
    /// The time the toast says it was raised at, when it says.
    shown_at: Option<i64>,
}

impl CenterToast {
    /// Whether it is the toast of reminder `id`, raised at `at`: a toast
    /// raised to the second then, or one that doesn't say when.
    fn is(&self, id: AlertId, at: i64) -> bool {
        self.tag == tag_and_group(id).0
            && self
                .shown_at
                .is_none_or(|shown_at| shown_at.div_euclid(1000) == at.div_euclid(1000))
    }
}

/// Whether `toast` is reminder `id`'s, scheduled for `at`.
fn scheduled_for(toast: &ScheduledToastNotification, id: AlertId, at: i64) -> bool {
    toast
        .Tag()
        .is_ok_and(|tag| tag == tag_and_group(id).0.as_str())
        && toast.DeliveryTime().is_ok_and(|time| unix_ms(time) == at)
}

/// The reminders on this copy's schedule with Windows.
fn scheduled_reminders(
    notifier: &ToastNotifier,
) -> windows::core::Result<Vec<ScheduledToastNotification>> {
    let scheduled = notifier.GetScheduledToastNotifications()?;
    let mut reminders = Vec::new();
    for index in 0..scheduled.Size()? {
        let toast = scheduled.GetAt(index)?;
        if toast.Group()? == REMINDERS_GROUP {
            reminders.push(toast);
        }
    }
    Ok(reminders)
}

/// Schedule the toast of reminder `alert` with Windows for `at`, from its
/// `xml`, under its `look`.
fn schedule_one(
    notifier: &ToastNotifier,
    alert: &Alert,
    at: i64,
    xml: &str,
    look: &str,
) -> windows::core::Result<()> {
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(xml))?;
    let toast =
        ScheduledToastNotification::CreateScheduledToastNotification(&document, date_time(at))?;
    let (tag, group) = tag_and_group(alert.id);
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from(group))?;
    toast.SetId(&HSTRING::from(look))?;
    // The notification center drops it once it no longer applies, as for a
    // reminder the app shows.
    if let Some(expires_at) = alert.expires_at.filter(|&expires_at| expires_at > at) {
        let expires: IReference<DateTime> =
            PropertyValue::CreateDateTime(date_time(expires_at))?.cast()?;
        toast.SetExpirationTime(&expires)?;
    }
    notifier.AddToSchedule(&toast)
}

/// What a scheduled toast shows, plays, leads to and when it goes, from its
/// XML and expiry, kept as its id: a reminder scheduled before that looks
/// the same stays as it is. Windows refuses an id longer than 15
/// characters.
fn look(xml: &str, expires_at: Option<i64>) -> String {
    let mut digest = Sha256::new();
    digest.update(xml.as_bytes());
    digest.update(expires_at.unwrap_or(0).to_le_bytes());
    digest.finalize()[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Windows' own badge on the Store package's taskbar button and tiles: the
/// number, which Windows shows as 99+ beyond that, or none.
fn system_badge(count: Option<u32>) -> windows::core::Result<()> {
    let updater = BadgeUpdateManager::CreateBadgeUpdaterForApplication()?;
    let Some(count) = count else {
        return updater.Clear();
    };
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(format!("<badge value=\"{count}\"/>")))?;
    updater.Update(&BadgeNotification::CreateBadgeNotification(&document)?)
}

/// A toast's tag and group, each under the 64 characters Windows allows: the
/// group per account for mail, as the notification center groups them, and
/// one for reminders.
fn tag_and_group(id: AlertId) -> (String, String) {
    match id {
        AlertId::Message {
            account_id,
            message_id,
        } => (
            format!("message-{message_id}"),
            format!("account-{account_id}"),
        ),
        AlertId::Summary { account_id } => ("summary".to_owned(), format!("account-{account_id}")),
        AlertId::Reminder {
            event_id,
            occurrence,
            ..
        } => (
            format!("reminder-{event_id}-{occurrence}"),
            REMINDERS_GROUP.to_owned(),
        ),
    }
}

/// The group of reminders' toasts.
const REMINDERS_GROUP: &str = "reminders";

/// The toast's XML. Text goes in escaped, so nothing a sender wrote is read
/// as markup. A reminder stays on screen until answered, as Windows'
/// reminder scenario keeps it.
fn toast_xml(alert: &Alert) -> String {
    let launch = payload(alert.open, Act::Open);
    let reminder = matches!(alert.id, AlertId::Reminder { .. });
    let mut xml = format!(
        r#"<toast launch="{}" displayTimestamp="{}"{}>"#,
        xml_escape(&launch),
        timestamp(alert.received_at),
        if reminder {
            r#" scenario="reminder""#
        } else {
            ""
        },
    );
    if let Some(account) = &alert.account {
        let inbox = super::Route {
            account_id: alert.id.account_id(),
            thread_id: None,
            message_id: None,
            event: None,
        };
        xml.push_str(&format!(
            r#"<header id="account-{}" title="{}" arguments="{}"/>"#,
            alert.id.account_id(),
            xml_escape(account),
            xml_escape(&payload(inbox, Act::Open)),
        ));
    }
    xml.push_str(r#"<visual><binding template="ToastGeneric">"#);
    xml.push_str(&format!(
        r#"<text hint-maxLines="1">{}</text><text>{}</text>"#,
        xml_escape(&alert.title),
        xml_escape(&alert.body),
    ));
    if let Some(preview) = alert
        .preview
        .as_deref()
        .filter(|preview| !preview.is_empty())
    {
        xml.push_str(&format!("<text>{}</text>", xml_escape(preview)));
    }
    xml.push_str("</binding></visual>");
    if !alert.actions.is_empty() {
        xml.push_str("<actions>");
        for (act, label) in &alert.actions {
            // Joining opens a meeting, which may take the foreground.
            let activation = if *act == Act::Join {
                "foreground"
            } else {
                "background"
            };
            xml.push_str(&format!(
                r#"<action content="{}" arguments="{}" activationType="{activation}"/>"#,
                xml_escape(label),
                xml_escape(&payload(alert.open, *act)),
            ));
        }
        xml.push_str("</actions>");
    }
    if alert.sound {
        let sound = if reminder { REMINDER_SOUND } else { MAIL_SOUND };
        xml.push_str(&format!(r#"<audio src="{sound}"/>"#));
    } else {
        xml.push_str(r#"<audio silent="true"/>"#);
    }
    xml.push_str("</toast>");
    xml
}

/// When the mail arrived, as the ISO 8601 time Windows shows on the toast.
fn timestamp(received_at: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(received_at)
        .unwrap_or_else(chrono::Utc::now)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// A time [`timestamp`] wrote, in milliseconds.
fn read_timestamp(timestamp: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|time| time.timestamp_millis())
}

/// 1601 to 1970 in 100-nanosecond intervals.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// A Unix time in milliseconds as a Windows date and time: 100-nanosecond
/// intervals since 1601.
fn date_time(unix_ms: i64) -> DateTime {
    DateTime {
        UniversalTime: UNIX_EPOCH + unix_ms * 10_000,
    }
}

/// A Windows date and time as a Unix time in milliseconds.
fn unix_ms(time: DateTime) -> i64 {
    (time.UniversalTime - UNIX_EPOCH).div_euclid(10_000)
}

/// Escape text for XML, dropping the characters XML 1.0 cannot hold.
fn xml_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\n' | '\r' => escaped.push(character),
            character if character < ' ' || matches!(character, '\u{FFFE}' | '\u{FFFF}') => {}
            character => escaped.push(character),
        }
    }
    escaped
}

/// Hands a click on a toast, or one of its buttons, to the app: COM calls it
/// on the toast thread, in this process or in one COM started for it.
#[implement(INotificationActivationCallback)]
struct Activator;

impl INotificationActivationCallback_Impl for Activator_Impl {
    fn Activate(
        &self,
        _appusermodelid: &PCWSTR,
        invokedargs: &PCWSTR,
        _data: *const NOTIFICATION_USER_INPUT_DATA,
        _count: u32,
    ) -> windows::core::Result<()> {
        if invokedargs.is_null() {
            return Ok(());
        }
        // SAFETY: COM passes a NUL-terminated string valid for the call.
        let arguments = unsafe { invokedargs.to_string() }.unwrap_or_default();
        if let Some((route, act)) = parse_payload(&arguments) {
            respond(Response {
                route,
                act,
                activation_token: None,
            });
        }
        Ok(())
    }
}

/// Makes the activator for COM.
#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        interface: *const GUID,
        object: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if object.is_null() || interface.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM passes a writable pointer for the object.
        unsafe { *object = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activator: INotificationActivationCallback = Activator.into();
        // SAFETY: both pointers were checked above and COM keeps them valid
        // for the call.
        unsafe { activator.query(interface, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

/// The current user's registration of an app id, where Windows looks for the
/// name, icon and activator of an unpackaged app's notifications.
fn app_model_id_key(aumid: &str) -> String {
    format!(r"Software\Classes\AppUserModelId\{aumid}")
}

/// Register an unpackaged copy's app id and activator for the current user,
/// pointing at this executable, as Windows App SDK registers unpackaged apps.
/// Runs at every start for installed and portable copies alike: the installer's
/// Start menu shortcut was not enough for Windows 11 26H2 to show the installed
/// copy's toasts, and a portable copy that moved registers its new place.
fn register_unpackaged(aumid: &str, activator: GUID) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let activator = guid_text(activator);
    let app = windows_registry::CURRENT_USER
        .create(app_model_id_key(aumid))
        .map_err(|error| error.to_string())?;
    app.set_expand_string("DisplayName", "Flectar Mail test")
        .and_then(|()| app.set_string("CustomActivator", &activator))
        .map_err(|error| error.to_string())?;
    // A picture already there has the color chosen in Settings, which aren't
    // read yet; src/app_icon/taskbar.rs writes it once they are.
    let default = crate::app_icon::notification_picture(Default::default());
    if let Some(picture) = picture_file(aumid)
        && (picture.exists() || write_picture(aumid, default).is_ok())
    {
        app.set_expand_string("IconUri", picture.to_string_lossy())
            .map_err(|error| error.to_string())?;
    }
    windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\CLSID\{activator}\LocalServer32"))
        .and_then(|key| {
            key.set_string(
                "",
                format!(r#""{}" {ACTIVATION_ARGUMENT}"#, executable.display()),
            )
        })
        .map_err(|error| error.to_string())
}

/// The file with the icon of an unpackaged copy's toasts, in the user's local
/// app data. Each app id has its own, so uninstalling the installed copy
/// (platform/windows/installer.iss) leaves a portable one's.
fn picture_file(aumid: &str) -> Option<std::path::PathBuf> {
    let directory = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join(flectar_mail_core::config::FOLDER);
    Some(directory.join(format!("notification-icon-{aumid}.png")))
}

/// Whether `picture` is the icon of the toasts of the unpackaged copy with
/// this app id.
pub(crate) fn has_picture(aumid: &str, picture: &[u8]) -> bool {
    picture_file(aumid)
        .and_then(|file| std::fs::read(file).ok())
        .is_some_and(|written| written == picture)
}

/// Make `picture` the icon of the toasts of the unpackaged copy with this app
/// id. Windows reads the file anew for each toast, and never finds it half
/// written.
pub(crate) fn write_picture(aumid: &str, picture: &[u8]) -> std::io::Result<()> {
    if has_picture(aumid, picture) {
        return Ok(());
    }
    let file = picture_file(aumid).ok_or(std::io::ErrorKind::NotFound)?;
    let directory = file.parent().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(directory)?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    std::io::Write::write_all(&mut staged, picture)?;
    staged.persist(&file).map_err(|error| error.error)?;
    Ok(())
}

/// The executable a registered activator class starts, from the user's or
/// the machine's classes.
fn registered_server(class: GUID) -> Option<std::path::PathBuf> {
    let command = windows_registry::CLASSES_ROOT
        .open(format!(r"CLSID\{}\LocalServer32", guid_text(class)))
        .and_then(|key| key.get_string(""))
        .ok()?;
    command_executable(&command)
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`, as the registry writes classes.
fn guid_text(guid: GUID) -> String {
    format!("{{{guid:?}}}")
}

/// Whether the process runs as administrator.
fn elevated() -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handle of the current process needs no closing, and
    // `token` receives a handle closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut length = 0_u32;
    // SAFETY: `elevation` is writable for the size passed.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0),
            &mut length,
        )
    };
    // SAFETY: `token` is the handle OpenProcessToken returned.
    unsafe { CloseHandle(token) };
    read != 0 && elevation.TokenIsElevated != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(account: Option<&str>, sound: bool) -> Alert {
        Alert {
            id: AlertId::Message {
                account_id: 2,
                message_id: 70,
            },
            count: 1,
            title: "Ann & Bo".into(),
            body: "<Plans>".into(),
            preview: Some("See you \u{1}there".into()),
            account: account.map(str::to_owned),
            received_at: 1_762_590_900_000,
            sound,
            expires_at: None,
            open: super::super::Route {
                account_id: 2,
                thread_id: Some(7),
                message_id: Some(70),
                event: None,
            },
            actions: vec![(Act::MarkRead, "Mark as read".into())],
        }
    }

    #[test]
    fn toasts_escape_what_senders_write() {
        let xml = toast_xml(&alert(None, true));
        assert!(xml.contains(r#"<text hint-maxLines="1">Ann &amp; Bo</text>"#));
        assert!(xml.contains("<text>&lt;Plans&gt;</text>"));
        // XML 1.0 has no place for control characters.
        assert!(xml.contains("<text>See you there</text>"));
        assert!(xml.contains(r#"displayTimestamp="2025-11-08T08:35:00Z""#));
        assert!(xml.contains(&format!(r#"<audio src="{MAIL_SOUND}"/>"#)));
        assert!(!xml.contains("<header"));
        assert!(xml.contains(r#"activationType="background""#));
        assert!(!xml.contains("scenario"));
    }

    #[test]
    fn reminders_stay_until_answered_with_the_reminder_sound() {
        let reminder = Alert {
            id: AlertId::Reminder {
                account_id: 2,
                event_id: 8,
                occurrence: 0,
            },
            title: "Standup".into(),
            body: "Today · 10:00 – 10:30".into(),
            preview: Some("Room 4".into()),
            expires_at: Some(1_762_594_500_000),
            open: super::super::Route {
                account_id: 2,
                thread_id: None,
                message_id: None,
                event: Some(super::super::EventRoute {
                    event_id: 8,
                    occurrence: 0,
                    starts_at: 1_762_592_400_000,
                }),
            },
            actions: vec![(Act::Join, "Join".into()), (Act::Dismiss, "Dismiss".into())],
            ..alert(None, true)
        };
        let xml = toast_xml(&reminder);
        assert!(xml.contains(r#"scenario="reminder""#));
        assert!(xml.contains(&format!(r#"<audio src="{REMINDER_SOUND}"/>"#)));
        assert!(xml.contains(r#"<text>Room 4</text>"#));
        assert!(xml.contains(r#"content="Join" arguments="flectar-mail-notification:1;join;2;;;8;0;1762592400000" activationType="foreground""#));
        assert!(xml.contains(r#"content="Dismiss" arguments="flectar-mail-notification:1;dismiss;2;;;8;0;1762592400000" activationType="background""#));
        assert_eq!(
            tag_and_group(reminder.id),
            ("reminder-8-0".into(), REMINDERS_GROUP.into())
        );
    }

    #[test]
    fn several_accounts_get_headers_and_quiet_toasts_stay_silent() {
        let xml = toast_xml(&alert(Some("work@example.com"), false));
        assert!(xml.contains(r#"<header id="account-2" title="work@example.com""#));
        assert!(xml.contains(r#"<audio silent="true"/>"#));
    }

    #[test]
    fn tags_and_groups_fit_windows_limits() {
        for id in [
            AlertId::Message {
                account_id: i64::MAX,
                message_id: i64::MAX,
            },
            AlertId::Reminder {
                account_id: i64::MAX,
                event_id: i64::MAX,
                occurrence: i64::MIN,
            },
        ] {
            let (tag, group) = tag_and_group(id);
            assert!(tag.len() <= 64 && group.len() <= 64, "{tag} {group}");
        }
        assert_eq!(
            tag_and_group(AlertId::Summary { account_id: 3 }),
            ("summary".into(), "account-3".into())
        );
    }

    #[test]
    fn the_introduction_stays_apart_from_mail() {
        for id in [
            AlertId::Message {
                account_id: 1,
                message_id: 1,
            },
            AlertId::Summary { account_id: 1 },
            AlertId::Reminder {
                account_id: 1,
                event_id: 1,
                occurrence: 0,
            },
        ] {
            assert_ne!(tag_and_group(id).1, INTRODUCTION_GROUP);
        }
    }

    #[test]
    fn unix_times_become_windows_times() {
        // The Unix epoch in Windows file time, as Microsoft documents it.
        assert_eq!(date_time(0).UniversalTime, 116_444_736_000_000_000);
        assert_eq!(
            date_time(15_000).UniversalTime - date_time(0).UniversalTime,
            150_000_000
        );
    }

    #[test]
    fn windows_times_become_unix_times() {
        for time in [0, 1, 15_000, 1_762_590_900_123, -1] {
            assert_eq!(unix_ms(date_time(time)), time);
        }
        // A time between milliseconds counts as the one before it.
        assert_eq!(
            unix_ms(DateTime {
                UniversalTime: UNIX_EPOCH - 1
            }),
            -1
        );
    }

    #[test]
    fn toast_times_read_back_to_the_second() {
        assert_eq!(
            read_timestamp(&timestamp(1_762_590_900_123)),
            Some(1_762_590_900_000)
        );
        assert_eq!(read_timestamp("soon"), None);
    }

    #[test]
    fn a_reminder_that_looks_the_same_keeps_its_look() {
        let xml = toast_xml(&alert(None, true));
        let kept = look(&xml, Some(5));
        // Windows refuses a scheduled toast's id longer than 15 characters.
        assert_eq!(kept.len(), 12);
        assert!(kept.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(look(&xml, Some(5)), kept);
        assert_ne!(look(&xml, Some(6)), kept);
        assert_ne!(look(&xml, None), kept);
        assert_ne!(look(&toast_xml(&alert(None, false)), Some(5)), kept);
    }

    #[test]
    fn a_reminder_in_the_center_goes_by_its_tag_and_time() {
        let id = AlertId::Reminder {
            account_id: 2,
            event_id: 8,
            occurrence: 0,
        };
        let at = 1_762_590_900_123;
        let toast = |shown_at| CenterToast {
            tag: tag_and_group(id).0,
            shown_at,
        };
        assert!(toast(Some(1_762_590_900_000)).is(id, at));
        assert!(toast(None).is(id, at));
        assert!(!toast(Some(at - 60_000)).is(id, at));
        let other = AlertId::Reminder {
            account_id: 2,
            event_id: 8,
            occurrence: 1,
        };
        assert!(!toast(Some(at)).is(other, at));
    }

    #[test]
    fn classes_are_written_as_the_registry_expects() {
        assert_eq!(
            guid_text(INSTALLED_ACTIVATOR),
            "{ED445996-CA23-4190-9817-4AABA2693036}"
        );
    }

    #[test]
    fn installed_and_portable_copies_register_their_own_app_ids() {
        assert_eq!(
            Install::Installed.registration(),
            Some((INSTALLED_AUMID, INSTALLED_ACTIVATOR))
        );
        assert_eq!(
            Install::Portable.registration(),
            Some((PORTABLE_AUMID, PORTABLE_ACTIVATOR))
        );
        let packaged = Install::Packaged {
            aumid: "Family!FlectarMail".into(),
        };
        assert_eq!(packaged.registration(), None);
        assert_eq!(
            app_model_id_key(INSTALLED_AUMID),
            r"Software\Classes\AppUserModelId\Flectar.FlectarMail"
        );
        assert_eq!(
            app_model_id_key(PORTABLE_AUMID),
            r"Software\Classes\AppUserModelId\Flectar.FlectarMail.Portable"
        );
        assert_ne!(
            guid_text(INSTALLED_ACTIVATOR),
            guid_text(PORTABLE_ACTIVATOR)
        );
    }
}
