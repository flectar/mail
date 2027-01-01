// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Tells a window which part of it the on-screen keyboard covers. UIKit lays a
// view out behind the keyboard by the keyboard's layout guide, and animates it
// together with the keyboard. So its layer tells how much the keyboard covers in
// each frame.
//
// On an iPad a window can be smaller than the screen and be moved there. On
// iPadOS 27 UIKit then lays out the guide for the place that the window had before,
// or not at all. So such a window goes by where iOS tells that the keyboard comes
// to, and by its own place on the screen in each frame.

// cSpell: ignore Subview Superview

use std::cell::{Cell, OnceCell};
use std::rc::Weak;

use block2::RcBlock;
use i_slint_core::platform::WindowAdapter as _;
use objc2::rc::Retained;
use objc2::{DefinedClass, DowncastTarget, MainThreadOnly, define_class, msg_send, sel};
use objc2_foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSNumber, NSPoint, NSRect, NSString, NSValue,
};
use objc2_ui_kit::{
    NSLayoutConstraint, UICoordinateSpace as _, UIKeyboardAnimationCurveUserInfoKey,
    UIKeyboardAnimationDurationUserInfoKey, UIKeyboardDidHideNotification,
    UIKeyboardFrameEndUserInfoKey, UIKeyboardIsLocalUserInfoKey, UIKeyboardWillHideNotification,
    UIKeyboardWillShowNotification, UIScreen, UIView, UIViewAnimationOptions, UIViewAutoresizing,
};

use crate::winitwindowadapter::WinitWindowAdapter;

struct KeyboardAreaIvars {
    window_adapter: Weak<WinitWindowAdapter>,
    /// Lies behind the keyboard.
    covered: OnceCell<Retained<UIView>>,
    /// Its `y` is how far up from the end of the screen the keyboard reaches, as
    /// iOS tells it.
    reach: Retained<UIView>,
    /// Whether the window has yet to be told where the keyboard is.
    moves: Cell<bool>,
    /// Whether the window has a text to type in.
    text_is_edited: Cell<bool>,
    /// Whether UIKit told that the keyboard has gone, and of no other one since.
    is_gone: Cell<bool>,
    /// Whether the last keyboard that came is another app's.
    is_another_apps: Cell<bool>,
}

impl KeyboardArea {
    /// From the first keyboard on, and not as the window is made, because UIKit
    /// loads its whole keyboard for a view that is laid out by the guide.
    fn follow_guide(&self) {
        self.ivars().covered.get_or_init(|| {
            let mtm = self.mtm();
            let covered = UIView::new(mtm);
            covered.setTranslatesAutoresizingMaskIntoConstraints(false);
            self.addSubview(&covered);
            let keyboard = self.keyboardLayoutGuide();
            // While no keyboard shows, the guide lies at the end of the window and
            // not at that of the safe area.
            keyboard.setUsesBottomSafeArea(false);
            NSLayoutConstraint::activateConstraints(
                &NSArray::from_retained_slice(&[
                    covered.topAnchor().constraintEqualToAnchor(&keyboard.topAnchor()),
                    covered.bottomAnchor().constraintEqualToAnchor(&self.bottomAnchor()),
                    covered.leadingAnchor().constraintEqualToAnchor(&self.leadingAnchor()),
                    covered.trailingAnchor().constraintEqualToAnchor(&self.trailingAnchor()),
                ]),
                mtm,
            );
            covered
        });
    }

    /// Moves `reach` to where the keyboard comes to, or to 0 as it goes, in the
    /// time and with the curve that iOS tells.
    fn follow_notification(&self, notification: &NSNotification, comes: bool) {
        // It comes from the screen that the keyboard is on. With a second display that
        // can be another one than the window's.
        let Some(screen) = notification.object().and_then(|it| it.downcast::<UIScreen>().ok())
        else {
            return;
        };
        let is_on_this = self.window().is_none_or(|window| window.screen() == screen);
        let screen = screen.bounds().size;
        let end = told::<NSValue>(notification, unsafe { UIKeyboardFrameEndUserInfoKey })
            .map_or(NSRect::ZERO, |end| unsafe { end.rectValue() });
        // One that floats, or is only a short bar, leaves the guide at the end of the
        // window as well.
        let is_docked = end.size.width >= screen.width - 1.
            && end.origin.y + end.size.height >= screen.height - 1.;
        let reach =
            if comes && is_on_this && is_docked { screen.height - end.origin.y } else { 0. };
        let duration =
            told::<NSNumber>(notification, unsafe { UIKeyboardAnimationDurationUserInfoKey })
                .map_or(0., |duration| duration.as_f64());
        let curve = told::<NSNumber>(notification, unsafe { UIKeyboardAnimationCurveUserInfoKey })
            .map_or(0, |curve| curve.as_usize());
        let view = self.ivars().reach.clone();
        UIView::animateWithDuration_delay_options_animations_completion(
            duration,
            0.,
            UIViewAnimationOptions(curve << 16) | UIViewAnimationOptions::BeginFromCurrentState,
            &RcBlock::new(move || view.setCenter(NSPoint::new(0., reach))),
            None,
            self.mtm(),
        );
    }

    fn tell_window(&self) {
        let ivars = self.ivars();
        if ivars.covered.get().is_some() {
            ivars.moves.set(true);
            if let Some(adapter) = ivars.window_adapter.upgrade() {
                adapter.request_redraw();
            }
        }
    }
}

define_class!(
    // Fills the window, so that UIKit lays out this view for the keyboard and
    // not winit's own, which takes each layout for a new size of the window.
    #[unsafe(super = UIView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = KeyboardAreaIvars]
    struct KeyboardArea;

    impl KeyboardArea {
        #[unsafe(method(layoutSubviews))]
        fn layout_subviews(&self) {
            let _: () = unsafe { msg_send![super(self), layoutSubviews] };
            self.tell_window();
        }

        // Told of another app's keyboard as well, while both apps show.
        #[unsafe(method(slintKeyboardWillShow:))]
        fn keyboard_will_show(&self, notification: &NSNotification) {
            self.follow_guide();
            self.ivars().is_gone.set(false);
            self.ivars().is_another_apps.set(!is_this_apps(notification));
            self.follow_notification(notification, true);
            // The guide may already be where this keyboard comes to, so that nothing
            // is laid out for it.
            self.tell_window();
        }

        #[unsafe(method(slintKeyboardWillHide:))]
        fn keyboard_will_hide(&self, notification: &NSNotification) {
            self.follow_notification(notification, false);
            self.tell_window();
        }

        #[unsafe(method(slintKeyboardDidHide:))]
        fn keyboard_did_hide(&self, _notification: &NSNotification) {
            self.ivars().is_gone.set(true);
            self.tell_window();
        }
    }
);

/// Follows the on-screen keyboard for as long as it lives.
pub(crate) struct KeyboardTracker(Retained<KeyboardArea>);

impl KeyboardTracker {
    pub(crate) fn new(content_view: &UIView, window_adapter: Weak<WinitWindowAdapter>) -> Self {
        let reach = UIView::new(content_view.mtm());
        let area = KeyboardArea::alloc(content_view.mtm()).set_ivars(KeyboardAreaIvars {
            window_adapter,
            covered: OnceCell::new(),
            reach: reach.clone(),
            moves: Cell::new(false),
            text_is_edited: Cell::new(false),
            is_gone: Cell::new(false),
            is_another_apps: Cell::new(false),
        });
        let area: Retained<KeyboardArea> =
            unsafe { msg_send![super(area), initWithFrame: content_view.bounds()] };
        area.setAutoresizingMask(
            UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
        );
        area.setUserInteractionEnabled(false);
        area.addSubview(&reach);
        content_view.addSubview(&area);

        let center = NSNotificationCenter::defaultCenter();
        for (selector, name) in unsafe {
            [
                (sel!(slintKeyboardWillShow:), UIKeyboardWillShowNotification),
                (sel!(slintKeyboardWillHide:), UIKeyboardWillHideNotification),
                (sel!(slintKeyboardDidHide:), UIKeyboardDidHideNotification),
            ]
        } {
            unsafe {
                center.addObserver_selector_name_object(&area, selector, Some(name), None);
            }
        }
        Self(area)
    }

    /// Has to be told before UIKit hears of it, as the keyboard can come or go at
    /// once.
    pub(crate) fn set_text_is_edited(&self, text_is_edited: bool) {
        if text_is_edited {
            self.0.follow_guide();
        }
        self.0.ivars().text_is_edited.set(text_is_edited);
        // A keyboard that isn't this text's counts from now on, or no longer.
        self.0.tell_window();
    }

    /// Whether `covered_part` has something to tell, as the keyboard still moves or
    /// was sent elsewhere since it was last asked.
    pub(crate) fn moves(&self) -> bool {
        self.0.ivars().moves.get()
    }

    /// The part of the window that the keyboard covers in this frame. `None` if
    /// it is where it was.
    pub(crate) fn covered_part(&self) -> Option<NSRect> {
        let ivars = self.0.ivars();
        let covered = ivars.covered.get()?;
        let mut part = self.0.bounds();
        // The screen of a window that is smaller. The sums are equal in one that fills
        // the screen also while only one of the two has turned with the device.
        let larger_screen = self.0.window().map(|window| window.screen()).filter(|screen| {
            let size = screen.bounds().size;
            part.size.width + part.size.height < size.width + size.height - 1.
        });
        // Nothing tells of a window that was moved.
        if larger_screen.is_none() && !ivars.moves.get() {
            return None;
        }
        // UIKit can leave the guide where a keyboard was that is sent away while
        // it still comes. So once the keyboard has gone, nothing covers the window
        // until the next one comes. Nor does UIKit always tell that another app's
        // has gone. A text that is edited has its keyboard all the same, as UIKit
        // also tells that it has gone as the device turns.
        if !ivars.text_is_edited.get() && (ivars.is_gone.get() || ivars.is_another_apps.get()) {
            ivars.moves.set(false);
            return Some(NSRect::ZERO);
        }
        // As the device turns or the window gets another size with an animation,
        // the window is laid out for the end of that at once, and UIKit shows the
        // way there. So the keyboard is told to be at its end as well.
        let followed = if larger_screen.is_some() { &ivars.reach } else { covered };
        let moves = !is_animated(&self.0) && is_animated(followed);
        ivars.moves.set(moves);
        // The view itself has the place at which the animation ends.
        let layer = followed.layer();
        let shown = unsafe { layer.presentationLayer() }.filter(|_| moves).unwrap_or(layer);
        let height = match larger_screen {
            None => shown.bounds().size.height,
            Some(screen) => {
                let end = NSPoint::new(0., part.size.height);
                let end = self.0.convertPoint_toCoordinateSpace(end, &screen.coordinateSpace());
                let reach = shown.position().y;
                // 0 is no keyboard, also in a window that ends below the screen.
                if reach > 0. { reach + end.y - screen.bounds().size.height } else { 0. }
            }
        };
        let height = height.min(part.size.height);
        part.origin.y = part.size.height - height;
        part.size.height = height;
        Some(if height > 0. { part } else { NSRect::ZERO })
    }
}

/// What iOS tells of the keyboard under this key.
fn told<T: DowncastTarget>(notification: &NSNotification, key: &NSString) -> Option<Retained<T>> {
    notification.userInfo()?.objectForKey(key)?.downcast().ok()
}

/// Whether it tells of this app's own keyboard.
fn is_this_apps(notification: &NSNotification) -> bool {
    told::<NSNumber>(notification, unsafe { UIKeyboardIsLocalUserInfoKey })
        .is_none_or(|is_local| is_local.as_bool())
}

fn is_animated(view: &UIView) -> bool {
    view.layer().animationKeys().is_some_and(|keys| !keys.is_empty())
}

impl Drop for KeyboardTracker {
    fn drop(&mut self) {
        self.0.removeFromSuperview();
    }
}
