//! A question as a sheet of its window, so it holds up that window alone.

use super::content::{self, ALTERNATIVE, CANCEL, CONFIRM, NONE};
use crate::AlertRequest;
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSAlert, NSButton, NSModalResponse, NSModalResponseAbort, NSWindow};
use objc2_foundation::{NSString, ns_string};

#[derive(Clone)]
pub(super) struct Alert {
    alert: Retained<NSAlert>,
    window: Retained<NSWindow>,
}

impl Alert {
    /// A window that doesn't show can't have a sheet.
    pub(super) fn new(
        window: &slint::Window,
        request: &AlertRequest,
        _number: i32,
    ) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let window = crate::window_chrome::view(window)?.window()?;
        if !window.isVisible() || window.isMiniaturized() {
            return None;
        }
        let alert = NSAlert::new(main_thread);
        // Quitting and logging out would wait for the answer. Without this
        // AppKit asks the app's delegate, which knows what can't be lost.
        alert
            .window()
            .setPreventsApplicationTerminationWhenModal(false);
        alert.setMessageText(&NSString::from_str(&request.title));
        alert.setInformativeText(&NSString::from_str(&content::message(request)));
        for button in content::buttons(request) {
            let native = add(&alert, button.answer, button.label);
            native.setHasDestructiveAction(button.destructive);
            // The first one has Return from AppKit.
            if button.answer == CONFIRM && !button.preferred {
                native.setKeyEquivalent(ns_string!(""));
            }
        }
        // AppKit gives Escape only to a button that says Cancel in English.
        add(&alert, CANCEL, &request.cancel_label).setKeyEquivalent(ns_string!("\u{1b}"));
        Some(Self { alert, window })
    }

    pub(super) fn begin(&self, number: i32) {
        let answered = RcBlock::new(move |response: NSModalResponse| {
            let answer = match i32::try_from(response) {
                Ok(answer @ (ALTERNATIVE | CONFIRM)) => answer,
                // Quitting takes the alert away before AppKit asks the app
                // whether it can. If it stays open, the question comes back.
                _ if response == NSModalResponseAbort => NONE,
                _ => CANCEL,
            };
            super::answered(number, answer);
        });
        self.alert
            .beginSheetModalForWindow_completionHandler(&self.window, Some(&answered));
    }

    pub(super) fn end(&self) {
        let sheet = self.alert.window();
        if sheet.sheetParent().is_some() {
            self.window.endSheet(&sheet);
        }
    }
}

/// Add a button, whose tag is what the alert answers with.
fn add(alert: &NSAlert, answer: i32, label: &str) -> Retained<NSButton> {
    let button = alert.addButtonWithTitle(&NSString::from_str(label));
    button.setTag(answer as isize);
    button
}
