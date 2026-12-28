//! Show the window when the user opens Flectar Mail again from the Dock,
//! Finder or Spotlight.
//!
//! macOS does not start a second process for an application that is already
//! running; it sends the running one a reopen Apple Event. AppKit forwards
//! that event to `applicationShouldHandleReopen:`, which winit's application
//! delegate does not implement, so a window hidden in the tray would stay
//! hidden. The event is handled here instead.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{
    NSAppleEventManager, NSNotification, NSObject, NSObjectProtocol, NSOperationQueue, NSString,
};
use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;

/// `kCoreEventClass` and `kAEReopenApplication`.
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const REOPEN_APPLICATION: u32 = u32::from_be_bytes(*b"rapp");

thread_local! {
    /// NSAppleEventManager does not retain its handlers.
    static HANDLER: OnceCell<Retained<ReopenHandler>> = const { OnceCell::new() };
    static CALLBACK: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    /// Whether the app has hidden its Dock icon and not shown it again since.
    static DOCK_ICON_HIDDEN: Cell<bool> = const { Cell::new(false) };
    /// The last other `Regular` application that was frontmost before Flectar
    /// Mail became active, so hiding the Dock icon can hand keyboard focus
    /// back even after a direct `launchd` sign-in start (#1891).
    static PREVIOUS_APP: RefCell<Option<Retained<NSRunningApplication>>> = const { RefCell::new(None) };
    /// Keeps the workspace activation observer alive for the life of the app.
    static ACTIVATION_OBSERVER: OnceCell<Retained<ProtocolObject<dyn NSObjectProtocol>>> = const { OnceCell::new() };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailReopenHandler"]
    struct ReopenHandler;

    impl ReopenHandler {
        #[unsafe(method(handleReopen:withReplyEvent:))]
        fn handle_reopen(&self, _event: &AnyObject, _reply: &AnyObject) {
            CALLBACK.with(|callback| {
                if let Some(callback) = callback.borrow().as_ref() {
                    callback();
                }
            });
        }
    }
);

/// Call `callback` whenever the application is reopened. Install it once the
/// event loop runs: AppKit registers its own handler while it finishes
/// launching, and the later registration replaces it.
pub(super) fn on_reopen(callback: impl Fn() + 'static) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    CALLBACK.with(|slot| *slot.borrow_mut() = Some(Box::new(callback)));
    HANDLER.with(|handler| {
        let handler = handler.get_or_init(|| {
            // SAFETY: `init` is NSObject's designated initializer.
            unsafe { msg_send![ReopenHandler::alloc(main_thread), init] }
        });
        let manager = NSAppleEventManager::sharedAppleEventManager();
        // SAFETY: the handler implements the selector with the signature
        // NSAppleEventManager calls, and HANDLER keeps it alive for the life
        // of the thread.
        unsafe {
            let _: () = msg_send![
                &manager,
                setEventHandler: &**handler,
                andSelector: sel!(handleReopen:withReplyEvent:),
                forEventClass: CORE_EVENT_CLASS,
                andEventID: REOPEN_APPLICATION,
            ];
        }
    });
}

/// Record the frontmost `Regular` application before Flectar Mail activates,
/// and keep it updated whenever another application activates.
///
/// When macOS `launchd` starts Flectar Mail directly at sign-in (outside
/// Launch Services), switching to `Accessory` on the first window close hides
/// the Dock icon without transferring activation away from Flectar Mail
/// (#1891). Remembering the previously frontmost app lets us hand keyboard
/// focus back cleanly.
pub(super) fn track_previous_app() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    ACTIVATION_OBSERVER.with(|slot| {
        if slot.get().is_some() {
            return;
        }
        let workspace = NSWorkspace::sharedWorkspace();
        if let Some(frontmost) = workspace.frontmostApplication() {
            remember_if_eligible(frontmost);
        }
        let block = RcBlock::new(|notification: NonNull<NSNotification>| {
            // SAFETY: AppKit passes a valid NSNotification to the observer block.
            let notification = unsafe { notification.as_ref() };
            let Some(user_info) = notification.userInfo() else {
                return;
            };
            // SAFETY: `NSWorkspaceApplicationKey` is a static AppKit constant.
            let key = unsafe { NSWorkspaceApplicationKey };
            let Some(object) = user_info.objectForKey(key) else {
                return;
            };
            if let Ok(activated) = object.downcast::<NSRunningApplication>() {
                remember_if_eligible(activated);
            }
        });
        let center = workspace.notificationCenter();
        let main_queue = NSOperationQueue::mainQueue();
        // SAFETY: `NSWorkspaceDidActivateApplicationNotification` is a static
        // AppKit constant, and delivering on `mainQueue` ensures the block
        // only touches main-thread state.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidActivateApplicationNotification),
                None,
                Some(&main_queue),
                &block,
            )
        };
        let _ = slot.set(observer);
    });
}

fn is_eligible_previous_app(
    candidate: &NSRunningApplication,
    current: &NSRunningApplication,
) -> bool {
    super::should_remember_previous_app(
        candidate == current,
        candidate.activationPolicy() == NSApplicationActivationPolicy::Regular,
        candidate.isTerminated(),
    )
}

fn remember_if_eligible(candidate: Retained<NSRunningApplication>) {
    let current = NSRunningApplication::currentApplication();
    if is_eligible_previous_app(&candidate, &current) {
        PREVIOUS_APP.with(|slot| *slot.borrow_mut() = Some(candidate));
    }
}

fn previous_app_to_activate() -> Option<Retained<NSRunningApplication>> {
    let current = NSRunningApplication::currentApplication();
    let remembered = PREVIOUS_APP.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_deref()
            .is_some_and(|candidate| is_eligible_previous_app(candidate, &current))
        {
            slot.clone()
        } else {
            *slot = None;
            None
        }
    });
    if remembered.is_some() {
        return remembered;
    }
    // If the previously active app exited or none was active yet at sign-in,
    // fall back to Finder or any other running `Regular` app so keyboard focus
    // does not stay stranded in a windowless `Accessory` process.
    let finder_id = NSString::from_str("com.apple.finder");
    let finders = NSRunningApplication::runningApplicationsWithBundleIdentifier(&finder_id);
    if let Some(finder) = finders
        .iter()
        .find(|candidate| is_eligible_previous_app(candidate, &current))
    {
        return Some(finder);
    }
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .find(|candidate| is_eligible_previous_app(candidate, &current))
}

fn hand_off_activation(app: &NSApplication) {
    let Some(target) = previous_app_to_activate() else {
        return;
    };
    app.yieldActivationToApplication(&target);
    let _ = target.activateWithOptions(NSApplicationActivationOptions::empty());
}

/// Show or hide the application's Dock icon by switching its activation policy
/// between `Regular` (Dock, app switcher, main menu bar) and `Accessory`
/// (menu bar item only).
pub(super) fn set_dock_icon_visible(visible: bool) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    let was_active = app.isActive();
    let desired = if visible {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    if app.activationPolicy() != desired && !app.setActivationPolicy(desired) {
        tracing::warn!(visible, "macOS did not change the Dock icon");
        return;
    }
    if !visible && was_active {
        hand_off_activation(&app);
    }
    // Opening the running app again can bring its Dock icon back before this
    // is called, so the policy doesn't tell whether the icon was hidden.
    if DOCK_ICON_HIDDEN.with(|hidden| super::dock_icon_returns(hidden, visible)) {
        // When macOS recreates the Dock tile on `Accessory -> Regular`,
        // the Dock drops the custom app icon and unread badge even though
        // AppKit still holds them in-process. Re-apply the chosen icon,
        // and clear + re-set any non-empty badge label (re-assigning the
        // same string alone is a no-op).
        crate::app_icon::restore_dock_icon(main_thread);
        let tile = app.dockTile();
        if let Some(badge) = tile.badgeLabel()
            && badge.length() > 0
        {
            tile.setBadgeLabel(None);
            tile.setBadgeLabel(Some(&badge));
        }
    }
}
