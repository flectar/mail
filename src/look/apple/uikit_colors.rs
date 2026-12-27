//! UIKit's colors on an iPhone and an iPad, as the look draws with them. They
//! are the ones of the system's version, and stronger with Increase Contrast.
//!
//! The app can be light on a dark device or the other way round, so it has them
//! for both.

use crate::{AppWindow, AppleColors, PhoneColors, SystemColors};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSNotification, NSNotificationCenter};
use objc2_ui_kit::{
    UIAccessibilityContrast, UIAccessibilityDarkerSystemColorsEnabled,
    UIAccessibilityDarkerSystemColorsStatusDidChangeNotification, UIColor, UIMutableTraits,
    UITraitCollection, UIUserInterfaceStyle,
};
use slint::{Color, ComponentHandle};
use std::ptr::NonNull;

/// Draw with UIKit's colors, now and as the contrast changes. The main window
/// is the only one there.
pub(super) fn follow(app: &AppWindow) {
    show(app);
    let app = app.as_weak();
    let changed = RcBlock::new(move |_: NonNull<NSNotification>| {
        let _ = app.upgrade_in_event_loop(|app| show(&app));
    });
    // SAFETY: the name is a constant of UIKit's, and the block only asks the
    // event loop, which any thread may do.
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(UIAccessibilityDarkerSystemColorsStatusDidChangeNotification),
            None,
            None,
            &changed,
        )
    };
    // It lasts as long as the app.
    std::mem::forget(observer);
}

fn show(app: &AppWindow) {
    let system = app.global::<SystemColors>();
    if let Some((light, phone)) = colors(UIUserInterfaceStyle::Light) {
        system.set_light(light);
        system.set_phone_light(phone);
    }
    if let Some((dark, phone)) = colors(UIUserInterfaceStyle::Dark) {
        system.set_dark(dark);
        system.set_phone_dark(phone);
    }
}

/// UIKit's colors in that appearance, with the contrast chosen in Settings.
fn colors(style: UIUserInterfaceStyle) -> Option<(AppleColors, PhoneColors)> {
    let contrast = if UIAccessibilityDarkerSystemColorsEnabled() {
        UIAccessibilityContrast::High
    } else {
        UIAccessibilityContrast::Normal
    };
    let set = RcBlock::new(
        move |traits: NonNull<ProtocolObject<dyn UIMutableTraits>>| {
            // SAFETY: UIKit passes the traits to set, for as long as the call.
            let traits = unsafe { traits.as_ref() };
            traits.setUserInterfaceStyle(style);
            traits.setAccessibilityContrast(contrast);
        },
    );
    // SAFETY: the block is a valid one, which UIKit calls before it returns.
    let traits = unsafe { UITraitCollection::traitCollectionWithTraits(RcBlock::as_ptr(&set)) };
    let in_these =
        |color: Retained<UIColor>| srgb(&color.resolvedColorWithTraitCollection(&traits));
    let accent = in_these(UIColor::systemBlueColor())?;
    let gray4 = in_these(UIColor::systemGray4Color())?;
    let colors = AppleColors {
        content: in_these(UIColor::systemBackgroundColor())?,
        label: in_these(UIColor::labelColor())?,
        secondary_label: in_these(UIColor::secondaryLabelColor())?,
        tertiary_label: in_these(UIColor::tertiaryLabelColor())?,
        link: in_these(UIColor::linkColor())?,
        accent,
        selected_content: gray4,
        unemphasized_selection: gray4,
        focus: accent.with_alpha(0.5),
        separator: in_these(UIColor::separatorColor())?,
        fill: in_these(UIColor::systemFillColor())?,
        secondary_fill: in_these(UIColor::secondarySystemFillColor())?,
        tertiary_fill: in_these(UIColor::tertiarySystemFillColor())?,
        quaternary_fill: in_these(UIColor::quaternarySystemFillColor())?,
        red: in_these(UIColor::systemRedColor())?,
        gray: in_these(UIColor::systemGrayColor())?,
    };
    let phone = PhoneColors {
        card: in_these(UIColor::secondarySystemBackgroundColor())?,
        green: in_these(UIColor::systemGreenColor())?,
        gray2: in_these(UIColor::systemGray2Color())?,
        gray3: in_these(UIColor::systemGray3Color())?,
        gray4,
    };
    Some((colors, phone))
}

fn srgb(color: &UIColor) -> Option<Color> {
    let (mut red, mut green, mut blue, mut alpha) = (0.0, 0.0, 0.0, 0.0);
    // SAFETY: the pointers are to values that outlive the call.
    let known =
        unsafe { color.getRed_green_blue_alpha(&mut red, &mut green, &mut blue, &mut alpha) };
    known.then(|| Color::from_argb_f32(alpha as f32, red as f32, green as f32, blue as f32))
}
