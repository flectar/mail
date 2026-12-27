// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Backgrounds that aren't painted yet. Most of them end up below another one: a window's below a
//! pane's, a pane's below a row's or a picture. What nothing covers is painted right before
//! something is drawn on it, line by line, or at the end of the frame.

use super::PhysicalRect;
use alloc::vec::Vec;
use i_slint_core::lengths::PhysicalPx;

type PhysicalBox = euclid::Box2D<i16, PhysicalPx>;

/// More fills than this aren't kept, so that looking through them for each letter stays quick.
const MAX_FILLS: usize = 16;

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

    /// Takes the lines of a fill that have to be painted before something is drawn in `rect`, as
    /// wide as the fill, so that what follows on the same lines, such as the next letter, finds
    /// nothing left there. The lines above and below them stay.
    pub fn take_below(&mut self, rect: &PhysicalRect) -> Option<(PhysicalBox, P)> {
        let rect = rect.to_box2d();
        let at = self.fills.iter().position(|(fill, _)| fill.intersects(&rect))?;
        let (fill, pixel) = self.fills.swap_remove(at);
        let (top, bottom) = (fill.min.y.max(rect.min.y), fill.max.y.min(rect.max.y));
        let lines = |top, bottom| {
            PhysicalBox::new(euclid::point2(fill.min.x, top), euclid::point2(fill.max.x, bottom))
        };
        let rest = [lines(fill.min.y, top), lines(bottom, fill.max.y)];
        self.fills.extend(rest.iter().filter(|p| !p.is_empty()).map(|part| (*part, pixel)));
        Some((lines(top, bottom), pixel))
    }

    /// Takes the smallest fill if there are too many to keep.
    pub fn take_surplus(&mut self) -> Option<(PhysicalBox, P)> {
        if self.fills.len() <= MAX_FILLS {
            return None;
        }
        let area = |fill: &PhysicalBox| fill.width() as i32 * fill.height() as i32;
        let smallest = (0..self.fills.len()).min_by_key(|at| area(&self.fills[*at].0))?;
        Some(self.fills.swap_remove(smallest))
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
    assert!(kept.take_below(&test_box(59, 49, 61, 50).to_rect()).is_none());
}

#[test]
fn only_the_lines_below_something_are_painted() {
    let mut kept = KeptFills::default();
    kept.add(test_box(10, 0, 90, 100), 1);
    // A letter that begins left of the fill.
    let letter = test_box(5, 40, 15, 52).to_rect();
    assert_eq!(kept.take_below(&letter), Some((test_box(10, 40, 90, 52), 1)));
    assert_eq!(kept.take_below(&letter), None);
    assert_eq!(kept.take_below(&test_box(70, 40, 80, 52).to_rect()), None);
    assert_eq!(kept.fills, [(test_box(10, 0, 90, 40), 1), (test_box(10, 52, 90, 100), 1)]);
    // Something that reaches past the end of a fill takes what is there.
    assert_eq!(kept.take_below(&test_box(0, 90, 20, 120).to_rect()).unwrap().0.height(), 10);
    assert_eq!(kept.fills.len(), 2);
}

#[test]
fn the_largest_fills_are_kept() {
    let mut kept = KeptFills::default();
    // Taller than an i16 can multiply, and the third one is the smallest.
    let height = |at: i16| if at == 2 { 900 } else { 1000 + at };
    for at in 0..MAX_FILLS as i16 {
        kept.add(test_box(at * 100, 0, at * 100 + 99, height(at)), at);
        assert_eq!(kept.take_surplus(), None);
    }
    kept.add(test_box(5000, 0, 5099, 2000), 500);
    assert_eq!(kept.take_surplus(), Some((test_box(200, 0, 299, 900), 2)));
    assert_eq!(kept.take_surplus(), None);
    assert_eq!(kept.fills.len(), MAX_FILLS);
}
