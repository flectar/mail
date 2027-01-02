// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Tells a window which part of it the on-screen keyboard covers. UIKit keeps a
// view at the upper edge of the keyboard by the keyboard's layout guide, so this
// view has the place where the keyboard rests. iPadOS 18 can put it there ahead of
// the keyboard. So a second view moves there as iOS tells that the keyboard does,
// and its layer tells how much is covered in each frame on the way.
//
// On an iPad a window can be smaller than the screen and be moved there. On
// iPadOS 27 UIKit then goes on to lay out the guide for the place that the window
// had before. So such a window goes by the second view, and by its own place on
// the screen in each frame that it draws. It goes by the guide only as the device
// turns, while its size is animated and until iOS tells where the keyboard is on
// the turned screen.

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
    UIKeyboardFrameEndUserInfoKey, UIKeyboardIsLocalUserInfoKey,
    UIKeyboardWillChangeFrameNotification, UIKeyboardWillHideNotification,
    UIKeyboardWillShowNotification, UIScreen, UIView, UIViewAnimationOptions, UIViewAutoresizing,
};

use crate::winitwindowadapter::WinitWindowAdapter;

struct KeyboardAreaIvars {
    window_adapter: Weak<WinitWindowAdapter>,
    /// Lies at the upper edge of the keyboard, or at the end of the window.
    edge: OnceCell<Retained<UIView>>,
    /// Its `y` is how far up from the end of the screen the keyboard reaches, as
    /// iOS tells it.
    reach: Retained<UIView>,
    /// Whether the window has yet to be told where the keyboard is.
    moves: Cell<bool>,
    /// Whether the window has a text to type in.
    text_is_edited: Cell<bool>,
    /// Whether the keyboard came for this window, and UIKit didn't tell since that
    /// it has gone.
    is_ours: Cell<bool>,
    /// Whether iOS's last word left no docked keyboard here, and in a time of 0.
    gone_at_once: Cell<bool>,
}

impl KeyboardArea {
    /// From the first text on that is edited, and not as the window is made, because
    /// UIKit loads its whole keyboard for a view that is laid out by the guide.
    fn follow_guide(&self) {
        self.ivars().edge.get_or_init(|| {
            let mtm = self.mtm();
            let edge = UIView::new(mtm);
            // Its place until UIKit first lays it out.
            edge.setCenter(NSPoint::new(0., self.bounds().size.height));
            edge.setTranslatesAutoresizingMaskIntoConstraints(false);
            self.addSubview(&edge);
            let keyboard = self.keyboardLayoutGuide();
            // While no keyboard shows, the guide lies at the end of the window and
            // not at that of the safe area.
            keyboard.setUsesBottomSafeArea(false);
            NSLayoutConstraint::activateConstraints(
                &NSArray::from_retained_slice(&[
                    edge.topAnchor().constraintEqualToAnchor(&keyboard.topAnchor()),
                    edge.leadingAnchor().constraintEqualToAnchor(&self.leadingAnchor()),
                    edge.widthAnchor().constraintEqualToConstant(0.),
                    edge.heightAnchor().constraintEqualToConstant(0.),
                ]),
                mtm,
            );
            edge
        });
    }

    /// Moves `reach` to where the keyboard comes to, or to 0 as it goes, in the
    /// time and with the curve that iOS tells.
    fn follow_notification(&self, notification: &NSNotification, comes: bool) {
        // It comes from the screen that the keyboard is on. With a second display that
        // can be another one than the window's. After a gesture on the keyboard iPadOS
        // 27 names a second object for the same screen, so their sizes are compared.
        let own = self.window().map(|window| window.screen());
        let named = notification.object().and_then(|it| it.downcast::<UIScreen>().ok());
        let is_on_this = own
            .as_ref()
            .zip(named.as_ref())
            .is_none_or(|(own, named)| own.nativeBounds() == named.nativeBounds());
        let Some(screen) = own.or(named) else { return };
        let window = self.convertRect_toCoordinateSpace(self.bounds(), &screen.coordinateSpace());
        let end = told::<NSValue>(notification, unsafe { UIKeyboardFrameEndUserInfoKey })
            .map_or(NSRect::ZERO, |end| unsafe { end.rectValue() });
        let size = screen.bounds().size;
        // As the device turns, iOS 27 can name a place on the turned screen before that
        // has turned. It says nothing about the screen as it still is.
        let is_turned =
            (end.size.width - size.height).abs() < 1. && (end.max().y - size.width).abs() < 1.;
        // A keyboard that floats, and a bar that ends above the screen's end, leave the
        // guide at the end of the window as well. As the device turns, iPadOS 26 names
        // only the part of the keyboard that lies in a smaller window.
        let is_docked = !end.is_empty()
            && !is_turned
            && end.size.width >= window.size.width - 1.
            && (end.max().y >= size.height - 1. || (end.max().y - window.max().y).abs() < 1.);
        let reach = match comes && is_on_this && is_docked {
            true => (size.height - end.origin.y).max(0.),
            false => 0.,
        };
        let duration =
            told::<NSNumber>(notification, unsafe { UIKeyboardAnimationDurationUserInfoKey })
                .map_or(0., |duration| duration.as_f64());
        let curve = told::<NSNumber>(notification, unsafe { UIKeyboardAnimationCurveUserInfoKey })
            .map_or(0, |curve| curve.as_usize());
        self.ivars().gone_at_once.set(reach == 0. && duration == 0.);
        let view = self.ivars().reach.clone();
        let changes = RcBlock::new(move || view.setCenter(NSPoint::new(0., reach)));
        // iOS can tell this inside an animation of its own, whose time the view would
        // take over. The option against that isn't enough for a time of 0.
        if duration == 0. {
            UIView::performWithoutAnimation(&changes, self.mtm());
        } else {
            UIView::animateWithDuration_delay_options_animations_completion(
                duration,
                0.,
                UIViewAnimationOptions(curve << 16)
                    | UIViewAnimationOptions::BeginFromCurrentState
                    | UIViewAnimationOptions::OverrideInheritedDuration,
                &changes,
                None,
                self.mtm(),
            );
        }
    }

    /// Whether the window has a text to type in, or a view that has the keyboard.
    /// As the user comes back from another app beside this one, iOS gives it to the
    /// view that had it last, also if that touch has taken the cursor away.
    fn uses_keyboard(&self) -> bool {
        self.ivars().text_is_edited.get()
            || self.superview().is_some_and(|view| {
                view.isFirstResponder()
                    || view.subviews().to_vec().iter().any(|view| view.isFirstResponder())
            })
    }

    fn tell_window(&self) {
        let ivars = self.ivars();
        if ivars.edge.get().is_some() {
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

        // Comes before each of the next two. After a window was moved, iOS 18 can name a
        // wrong place with the next one, and the right one only here.
        #[unsafe(method(slintKeyboardWillChangeFrame:))]
        fn keyboard_will_change_frame(&self, notification: &NSNotification) {
            self.follow_notification(notification, true);
            self.tell_window();
        }

        // Told of another app's keyboard as well, while both apps show.
        #[unsafe(method(slintKeyboardWillShow:))]
        fn keyboard_will_show(&self, notification: &NSNotification) {
            // Once another app had the keyboard, iOS can tell of this app's when no view
            // has it any more. None shows then.
            self.ivars().is_ours.set(is_this_apps(notification) && self.uses_keyboard());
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
            self.ivars().is_ours.set(false);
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
            edge: OnceCell::new(),
            reach: reach.clone(),
            moves: Cell::new(false),
            text_is_edited: Cell::new(false),
            is_ours: Cell::new(false),
            gone_at_once: Cell::new(false),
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
                (sel!(slintKeyboardWillChangeFrame:), UIKeyboardWillChangeFrameNotification),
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
        let ivars = self.0.ivars();
        if text_is_edited {
            self.0.follow_guide();
            // Once the window's keyboard has gone, the next one comes from below the
            // screen, also while `reach` is still on its way there. If iOS hasn't told so
            // by now, it turns the keyboard round where it is.
            if !ivars.is_ours.get() {
                ivars.reach.layer().removeAllAnimations();
            }
        }
        ivars.text_is_edited.set(text_is_edited);
        // A keyboard that isn't this text's counts from now on, or no longer.
        self.0.tell_window();
    }

    /// Whether `covered_part` has something to tell, as the keyboard still moves or
    /// was sent elsewhere since it was last asked.
    pub(crate) fn moves(&self) -> bool {
        self.0.ivars().moves.get()
    }

    /// The part of the window that the keyboard covers in this frame. `None` if
    /// there is nothing to tell.
    pub(crate) fn covered_part(&self) -> Option<NSRect> {
        let ivars = self.0.ivars();
        let edge = ivars.edge.get()?;
        let mut part = self.0.bounds();
        // The screen of a window that is smaller. The sums are equal in one that fills
        // the screen also while only one of the two has turned with the device.
        let larger_screen = self.0.window().map(|window| window.screen()).filter(|screen| {
            let size = screen.bounds().size;
            part.size.width + part.size.height < size.width + size.height - 1.
        });
        // A smaller one may have been moved since.
        if larger_screen.is_none() && !ivars.moves.get() {
            return None;
        }
        // UIKit leaves the guide up for another app's keyboard that has gone without a
        // word, and for one of this app's that iOS tells of and doesn't show. So
        // nothing covers the window from when its keyboard has gone until the next one
        // comes for it. This isn't asked while a text is edited, as iOS also tells that
        // the keyboard has gone as the device turns and it stays.
        if !ivars.text_is_edited.get() && !ivars.is_ours.get() {
            ivars.moves.set(false);
            return Some(NSRect::ZERO);
        }
        // How far up the keyboard is to reach, from the end of the screen by what iOS
        // has told, and from that of the window by the guide.
        let end = ivars.reach.center().y;
        let guided = part.size.height - edge.center().y;
        // As the device turns or the window gets another size with an animation,
        // the window is laid out for the end of that at once, and UIKit shows the
        // way there. So the keyboard is told to be at its end as well.
        let is_resized = is_animated(&self.0);
        // A smaller window can keep its size as the device turns. Then iOS tells in a
        // time of 0 that no keyboard is docked at its old place any more. Until it tells
        // of the new one, the guide has the keyboard.
        let turns =
            is_resized || larger_screen.is_some() && ivars.gone_at_once.get() && guided >= 1.;
        let by_reach = match larger_screen {
            Some(_) => !turns,
            // On iPadOS 17, and with iOS 26 on a phone held sideways, the guide can rest 3
            // or 4 points lower than the keyboard, which is where iOS tells that it is. The
            // bar beside a hardware keyboard begins where the guide is, though iPadOS 18
            // can tell a place 3 points below that. UIKit's own way can go on for a moment
            // after the device has turned, and after a keyboard was sent away while it
            // still came.
            None => (-1.0..5.0).contains(&(end - guided)),
        };
        let followed = if by_reach { &ivars.reach } else { edge };
        let moves = !turns && is_animated(followed);
        // What a smaller window goes by can change once its animation is over.
        ivars.moves.set(moves || is_resized && larger_screen.is_some());
        // The view itself has the place at which the animation ends. What shows of it
        // is there from its first frame on.
        let layer = followed.layer();
        let shown = if moves { unsafe { layer.presentationLayer() }? } else { layer };
        let at = shown.position().y;
        let height = match larger_screen {
            _ if !by_reach => part.size.height - at,
            // 0 is no keyboard, also in a window that ends below the screen.
            Some(screen) if at > 0. => {
                let end = NSPoint::new(0., part.size.height);
                let end = self.0.convertPoint_toCoordinateSpace(end, &screen.coordinateSpace());
                at + end.y - screen.bounds().size.height
            }
            _ => at,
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
