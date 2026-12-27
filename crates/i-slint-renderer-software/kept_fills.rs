// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Backgrounds that aren't painted yet. Most of them end up below another one: a window's below a
//! pane's, a pane's below a row's or a picture. What nothing covers is painted right before
//! something is drawn on it, or at the end of the frame.

use super::PhysicalRect;
use alloc::vec::Vec;
use i_slint_core::lengths::PhysicalPx;

type PhysicalBox = euclid::Box2D<i16, PhysicalPx>;

/// More fills than this aren't kept, so that looking through them stays quick.
const MAX_FILLS: usize = 32;

/// Fills of one pixel value each. They don't overlap.
pub(super) struct KeptFills<P> {
    fills: Vec<(PhysicalBox, P)>,
    /// Holds all fills.
    bounds: PhysicalBox,
}

impl<P> Default for KeptFills<P> {
    fn default() -> Self {
        Self { fills: Vec::new(), bounds: Default::default() }
    }
}

impl<P: Copy> KeptFills<P> {
    /// Whether one of the fills may be in `rect`.
    #[inline]
    pub fn may_touch(&self, rect: &PhysicalRect) -> bool {
        !self.fills.is_empty() && self.bounds.intersects(&rect.to_box2d())
    }

    /// Adds a fill, which hides those below it.
    pub fn add(&mut self, fill: PhysicalBox, pixel: P) {
        if fill.is_empty() {
            return;
        }
        self.hide(fill);
        self.bounds = if self.fills.is_empty() { fill } else { self.bounds.union(&fill) };
        self.fills.push((fill, pixel));
    }

    /// Cuts away what an opaque `cover` hides.
    pub fn hide(&mut self, cover: PhysicalBox) {
        let mut at = 0;
        while let Some(&(fill, pixel)) = self.fills.get(at) {
            let Some(hidden) = fill.intersection(&cover) else {
                at += 1;
                continue;
            };
            self.fills.swap_remove(at);
            // Above and below as wide as the fill, and what is left beside the cover.
            let parts = [
                PhysicalBox::new(fill.min, euclid::point2(fill.max.x, hidden.min.y)),
                PhysicalBox::new(euclid::point2(fill.min.x, hidden.max.y), fill.max),
                PhysicalBox::new(
                    euclid::point2(fill.min.x, hidden.min.y),
                    euclid::point2(hidden.min.x, hidden.max.y),
                ),
                PhysicalBox::new(
                    euclid::point2(hidden.max.x, hidden.min.y),
                    euclid::point2(fill.max.x, hidden.max.y),
                ),
            ];
            self.fills.extend(parts.iter().filter(|p| !p.is_empty()).map(|part| (*part, pixel)));
        }
    }

    /// Takes a fill that has to be painted before something is drawn in `rect`.
    pub fn take_below(&mut self, rect: &PhysicalRect) -> Option<(PhysicalBox, P)> {
        let rect = rect.to_box2d();
        let at = self.fills.iter().position(|(fill, _)| fill.intersects(&rect))?;
        Some(self.fills.swap_remove(at))
    }

    /// Takes a fill if there are too many to keep.
    pub fn take_surplus(&mut self) -> Option<(PhysicalBox, P)> {
        if self.fills.len() > MAX_FILLS { self.take() } else { None }
    }

    /// Takes any fill.
    pub fn take(&mut self) -> Option<(PhysicalBox, P)> {
        self.fills.pop()
    }
}

#[cfg(test)]
fn test_box(left: i16, top: i16, right: i16, bottom: i16) -> PhysicalBox {
    PhysicalBox::new(euclid::point2(left, top), euclid::point2(right, bottom))
}

#[test]
fn covered_fills_are_never_painted() {
    let mut kept = KeptFills::default();
    kept.add(test_box(0, 0, 100, 100), 1);
    kept.add(test_box(0, 0, 100, 100), 2);
    assert_eq!(kept.fills, [(test_box(0, 0, 100, 100), 2)]);

    // A cover in the middle leaves a frame around it, whose parts don't overlap.
    kept.hide(test_box(20, 30, 60, 50));
    assert_eq!(kept.fills.len(), 4);
    assert_eq!(kept.fills.iter().map(|(fill, _)| fill.area()).sum::<i16>(), 10000 - 800);
    assert!(kept.take_below(&test_box(20, 30, 60, 50).to_rect()).is_none());
    assert!(kept.take_below(&test_box(59, 49, 61, 50).to_rect()).is_some());
    assert_eq!(kept.fills.len(), 3);
}

#[test]
fn few_fills_are_kept() {
    let mut kept = KeptFills::default();
    for at in 0..MAX_FILLS as i16 {
        kept.add(test_box(at * 2, 0, at * 2 + 1, 1), at);
        assert!(kept.take_surplus().is_none());
    }
    kept.add(test_box(500, 0, 501, 1), 500);
    assert!(kept.take_surplus().is_some());
}
