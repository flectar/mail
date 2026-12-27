//! A question as an alert in the middle of the screen.
//!
//! Each one has a window of its own over the app's, as React Native's alerts
//! have. UIKit takes an alert away along with what it was presented over, and
//! the app would wait for its answer for ever.

use super::content::{self, CANCEL};
use crate::AlertRequest;
use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_foundation::NSString;
use objc2_ui_kit::{
    UIAlertAction, UIAlertActionStyle, UIAlertController, UIAlertControllerStyle, UIViewController,
    UIWindow, UIWindowLevelAlert,
};
use std::ptr::NonNull;

#[derive(Clone)]
pub(super) struct Alert {
    alert: Retained<UIAlertController>,
    window: Retained<UIWindow>,
    /// The app's window, which asks.
    behind: Retained<UIWindow>,
}

impl Alert {
    /// An alert needs the app's window on the screen.
    pub(super) fn new(window: &slint::Window, request: &AlertRequest, number: i32) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let behind = crate::platform::ui_view(window)?.window()?;
        let scene = behind.windowScene()?;
        let window = UIWindow::initWithWindowScene(UIWindow::alloc(main_thread), &scene);
        window.setRootViewController(Some(&UIViewController::new(main_thread)));
        // SAFETY: a constant of UIKit's.
        window.setWindowLevel(unsafe { UIWindowLevelAlert });
        let message = content::message(request);
        let alert = UIAlertController::alertControllerWithTitle_message_preferredStyle(
            Some(&NSString::from_str(&request.title)),
            (!message.is_empty())
                .then(|| NSString::from_str(&message))
                .as_deref(),
            UIAlertControllerStyle::Alert,
            main_thread,
        );
        // The window holds the alert, and the alert its answers.
        let over = Weak::from_retained(&window);
        let add = |answer, label: &str, style| {
            let over = over.clone();
            let chosen = RcBlock::new(move |_: NonNull<UIAlertAction>| {
                if let Some(window) = over.load() {
                    close(&window);
                }
                super::answered(number, answer);
            });
            let action = UIAlertAction::actionWithTitle_style_handler(
                Some(&NSString::from_str(label)),
                style,
                Some(&chosen),
                main_thread,
            );
            alert.addAction(&action);
            action
        };
        for button in content::buttons(request) {
            let style = if button.destructive {
                UIAlertActionStyle::Destructive
            } else {
                UIAlertActionStyle::Default
            };
            let action = add(button.answer, button.label, style);
            if button.preferred {
                alert.setPreferredAction(Some(&action));
            }
        }
        // UIKit has a place of its own for it, and Escape.
        add(CANCEL, &request.cancel_label, UIAlertActionStyle::Cancel);
        Some(Self {
            alert,
            window,
            behind,
        })
    }

    pub(super) fn begin(&self, number: i32) {
        // The style the app has chosen, which goes for its own window alone.
        self.window
            .setOverrideUserInterfaceStyle(self.behind.overrideUserInterfaceStyle());
        self.window.makeKeyAndVisible();
        if let Some(root) = self.window.rootViewController() {
            root.presentViewController_animated_completion(&self.alert, true, None);
        }
        // UIKit can have a reason not to, and nothing would ever answer then.
        if self.alert.presentingViewController().is_none() {
            close(&self.window);
            super::answered(number, CANCEL);
        }
    }

    pub(super) fn end(&self) {
        if let Some(root) = self.window.rootViewController() {
            root.dismissViewControllerAnimated_completion(false, None);
        }
        close(&self.window);
    }
}

/// The scene keeps a window until it's told not to.
fn close(window: &UIWindow) {
    window.setHidden(true);
    window.setWindowScene(None);
}
