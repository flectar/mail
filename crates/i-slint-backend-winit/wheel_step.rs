// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! How far one step of a mouse wheel scrolls.

/// The height of a line, in logical pixels. Three lines, which is what systems start with, are
/// then 100 pixels, as on web pages.
const LINE: f32 = 100. / 3.;

/// What the system says that a step of the wheel scrolls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelStep {
    Lines(u32),
    /// One screen at a time.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Page,
}

impl Default for WheelStep {
    fn default() -> Self {
        Self::Lines(3)
    }
}

impl WheelStep {
    /// The distance in logical pixels for `steps`, which a wheel with finer steps gives in parts.
    /// `window` is the window's size in the same direction. The Flickable that scrolls goes no
    /// further than its own at a time, so a whole step for a page is a page of the list. Parts of
    /// one can add up to more in a list that is lower than the window.
    pub fn distance(self, steps: f32, window: f32) -> f32 {
        match self {
            Self::Lines(lines) => steps * lines as f32 * LINE,
            Self::Page => steps * window,
        }
    }

    /// How far the content goes for each pixel that a Wayland compositor reports for a touchpad.
    ///
    /// GTK 4 goes 2.5 pixels. Qt counts ten as a step of the wheel, with lines of 20 pixels, and so
    /// follows the number of lines that is set in KDE.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub fn touchpad_scale(self, kde: bool) -> f32 {
        match self {
            Self::Lines(lines) if kde => lines as f32 * 20. / 10.,
            _ => 2.5,
        }
    }

    /// How the content glides on after a swipe on a touchpad. The one of KDE's apps goes by the
    /// speed of the fingers, whatever the number of lines.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub fn touchpad_glide(self, kde: bool) -> i_slint_core::input::SwipeGlide {
        use i_slint_core::input::SwipeGlide;
        if kde {
            SwipeGlide::Kirigami {
                scale: self.touchpad_scale(kde),
            }
        } else {
            SwipeGlide::Gtk
        }
    }
}
